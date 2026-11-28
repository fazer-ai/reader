//! The single slot that holds the loaded speech engine.
//!
//! Engine, model id and generation live together under one lock, so a reader
//! never sees an engine paired with the wrong model id. The generation is
//! bumped (under the same lock) on every model switch and every unload; every
//! operation that could install or hand out an engine checks it:
//!
//! - a load publishes only if no switch happened since it began;
//! - a chunk checks the engine out for the generation its read started on,
//!   and checks again right before synthesizing;
//! - an engine coming back from a synthesis is reinstalled only if its
//!   generation is still current and the slot is empty.
//!
//! A generation check alone cannot stop a chunk that passed it from being
//! descheduled and entering `synthesize` after a switch finished. So model
//! switches are serialized with dispatch through a gate: a chunk holds the
//! gate's read side from its final check until its synthesis returns
//! ([`EngineSlot::dispatch`]), and a switch takes the write side for the
//! selection change and the invalidation ([`EngineSlot::switch`]). Once a
//! switch returns, no synthesis on the previous engine can start.
//!
//! The type is generic over the engine so the rules are unit-tested without
//! loading a model.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock, RwLockReadGuard};
use std::time::{Duration, Instant};

struct Resident<E> {
    generation: u64,
    model_id: String,
    voices: Vec<String>,
    /// `None` while a synthesis has the engine checked out.
    engine: Option<E>,
}

struct SlotState<E> {
    generation: u64,
    /// Generation a load thread is running for, if any.
    loading: Option<u64>,
    resident: Option<Resident<E>>,
}

pub struct EngineSlot<E> {
    state: Mutex<SlotState<E>>,
    changed: Condvar,
    /// Read side: a synthesis in flight. Write side: a model switch.
    gate: RwLock<()>,
}

/// An engine taken out of the slot for one synthesis. Give it back with
/// [`EngineSlot::give_back`]. Dropped without that (a panic in the
/// synthesis), it discards the resident model instead of leaving the slot
/// busy forever, so the next read reloads it.
pub struct CheckedOut<'a, E> {
    slot: &'a EngineSlot<E>,
    pub generation: u64,
    pub model_id: String,
    engine: Option<E>,
}

impl<E> CheckedOut<'_, E> {
    pub fn engine_mut(&mut self) -> &mut E {
        self.engine
            .as_mut()
            .expect("engine is present until given back")
    }

    #[cfg(test)]
    fn engine(&self) -> &E {
        self.engine
            .as_ref()
            .expect("engine is present until given back")
    }
}

impl<E> Drop for CheckedOut<'_, E> {
    fn drop(&mut self) {
        if let Some(engine) = self.engine.take() {
            drop(engine);
            self.slot.discard_checkout(self.generation);
        }
    }
}

/// Permission to start one synthesis: holds the gate's read side so a model
/// switch waits for it. Dropped when the synthesis returns.
pub struct Dispatch<'a> {
    _read: Option<RwLockReadGuard<'a, ()>>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum LoadWait {
    Ready,
    Cancelled,
    TimedOut,
}

/// A load in progress for one generation; ends the load when dropped.
pub struct LoadTicket<E> {
    slot: Arc<EngineSlot<E>>,
    pub generation: u64,
}

impl<E> Drop for LoadTicket<E> {
    fn drop(&mut self) {
        self.slot.end_load(self.generation);
    }
}

pub enum Checkout<'a, E> {
    Ready(CheckedOut<'a, E>),
    /// Another synthesis has the engine; it will be given back.
    Busy,
    /// Nothing is loaded for this generation (switched, unloaded or never loaded).
    Stale,
}

impl<E> Default for EngineSlot<E> {
    fn default() -> Self {
        Self::new()
    }
}

impl<E> EngineSlot<E> {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(SlotState {
                generation: 0,
                loading: None,
                resident: None,
            }),
            changed: Condvar::new(),
            gate: RwLock::new(()),
        }
    }

    /// Final check before a synthesis on `generation`'s engine. On success the
    /// returned permit must be held until the synthesis returns: a model
    /// switch waits for it.
    pub fn dispatch(&self, generation: u64) -> Option<Dispatch<'_>> {
        let read = self.gate.read().unwrap_or_else(|p| p.into_inner());
        if self.is_current(generation) {
            Some(Dispatch { _read: Some(read) })
        } else {
            None
        }
    }

    /// Model switch: runs `change` (persisting the new selection) while no
    /// synthesis is in flight and invalidates the slot when it returns true.
    /// Waits for the synthesis in flight, so callers cancel the active read
    /// first. After this returns, no synthesis on the previous engine starts.
    /// Returns the generation the invalidation created (for the events
    /// about it), or `None` when nothing changed.
    pub fn switch(&self, change: impl FnOnce() -> bool) -> Option<u64> {
        let _write = self.gate.write().unwrap_or_else(|p| p.into_inner());
        if change() {
            Some(self.invalidate())
        } else {
            None
        }
    }

    /// The engine's config changes (the remote engine is saved or removed):
    /// like [`EngineSlot::switch`], runs `apply` under the gate's write side
    /// and then invalidates the slot, whatever `apply` returned (a failed
    /// removal may have written part of its change). Waits for the synthesis
    /// in flight; once this returns, no synthesis reaches the previous server
    /// or key, and the next load reads the new config.
    pub fn reconfigure<T>(&self, apply: impl FnOnce() -> T) -> (T, u64) {
        let _write = self.gate.write().unwrap_or_else(|p| p.into_inner());
        let out = apply();
        (out, self.invalidate())
    }

    /// Waits for a load of the current generation, giving up when
    /// `cancelled` turns true (checked every `poll`) or after `timeout`.
    pub fn wait_for_load(
        &self,
        timeout: Duration,
        poll: Duration,
        cancelled: impl Fn() -> bool,
    ) -> LoadWait {
        let deadline = Instant::now() + timeout;
        let mut state = self.lock();
        while state.loading == Some(state.generation) {
            if cancelled() {
                return LoadWait::Cancelled;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return LoadWait::TimedOut;
            }
            state = self
                .changed
                .wait_timeout(state, remaining.min(poll))
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
        LoadWait::Ready
    }

    /// A checkout dropped without being given back (its synthesis panicked):
    /// the engine may be in a bad state, so the resident model is discarded
    /// instead of leaving the slot busy forever. The next read reloads it.
    fn discard_checkout(&self, generation: u64) {
        let dropped = {
            let mut state = self.lock();
            let owned = state
                .resident
                .as_ref()
                .is_some_and(|r| r.generation == generation && r.engine.is_none());
            if owned {
                state.resident.take()
            } else {
                None
            }
        };
        self.changed.notify_all();
        drop(dropped);
    }

    fn lock(&self) -> MutexGuard<'_, SlotState<E>> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn generation(&self) -> u64 {
        self.lock().generation
    }

    /// Model switch or unload: bumps the generation, drops the resident engine
    /// and forgets any load in flight (its publish will be rejected).
    pub fn invalidate(&self) -> u64 {
        let (generation, dropped) = {
            let mut state = self.lock();
            state.generation = state.generation.wrapping_add(1);
            state.loading = None;
            (state.generation, state.resident.take())
        };
        self.changed.notify_all();
        // Dropped outside the lock: tearing down a local model can take a while.
        drop(dropped);
        generation
    }

    /// Invalidates the slot only if it is still on `generation` (a read
    /// that captured an old engine must not discard the one a switch
    /// published since). Returns whether it did.
    pub fn invalidate_if(&self, generation: u64) -> bool {
        let dropped = {
            let mut state = self.lock();
            if state.generation != generation {
                return false;
            }
            state.generation = state.generation.wrapping_add(1);
            state.loading = None;
            state.resident.take()
        };
        self.changed.notify_all();
        drop(dropped);
        true
    }

    /// Marks a load as started for the current generation. `None` when the
    /// current generation is already loaded or already loading.
    pub fn begin_load(&self) -> Option<u64> {
        let mut state = self.lock();
        let generation = state.generation;
        let loaded = state
            .resident
            .as_ref()
            .is_some_and(|r| r.generation == generation);
        if loaded || state.loading == Some(generation) {
            return None;
        }
        state.loading = Some(generation);
        Some(generation)
    }

    /// `begin_load` for a load thread: the returned ticket ends the load when
    /// dropped, so a panicking load cannot leave readers waiting forever.
    pub fn begin_load_ticket(slot: &Arc<Self>) -> Option<LoadTicket<E>> {
        slot.begin_load().map(|generation| LoadTicket {
            slot: Arc::clone(slot),
            generation,
        })
    }

    /// Installs a freshly loaded engine. Rejected (engine handed back to be
    /// dropped) when the generation moved on or something is already resident.
    pub fn publish(
        &self,
        generation: u64,
        model_id: String,
        voices: Vec<String>,
        engine: E,
    ) -> Result<(), E> {
        let mut state = self.lock();
        if state.generation != generation || state.resident.is_some() {
            return Err(engine);
        }
        state.resident = Some(Resident {
            generation,
            model_id,
            voices,
            engine: Some(engine),
        });
        Ok(())
    }

    /// Ends the load started by `begin_load`, successful or not.
    pub fn end_load(&self, generation: u64) {
        let mut state = self.lock();
        if state.loading == Some(generation) {
            state.loading = None;
            drop(state);
            self.changed.notify_all();
        }
    }

    pub fn is_loading(&self) -> bool {
        let state = self.lock();
        state.loading == Some(state.generation)
    }

    /// Blocks while a load for the current generation runs. Returns `false` on timeout.
    pub fn wait_while_loading(&self, timeout: Option<Duration>) -> bool {
        let deadline = timeout.map(|t| Instant::now() + t);
        let mut state = self.lock();
        while state.loading == Some(state.generation) {
            match deadline {
                None => {
                    state = self.changed.wait(state).unwrap_or_else(|p| p.into_inner());
                }
                Some(deadline) => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return false;
                    }
                    state = self
                        .changed
                        .wait_timeout(state, remaining)
                        .unwrap_or_else(|p| p.into_inner())
                        .0;
                }
            }
        }
        true
    }

    /// Generation and model id of the engine loaded for the current
    /// generation, including while it is checked out.
    pub fn loaded(&self) -> Option<(u64, String)> {
        let state = self.lock();
        state
            .resident
            .as_ref()
            .filter(|r| r.generation == state.generation)
            .map(|r| (r.generation, r.model_id.clone()))
    }

    pub fn voices(&self) -> Vec<String> {
        let state = self.lock();
        state
            .resident
            .as_ref()
            .filter(|r| r.generation == state.generation)
            .map(|r| r.voices.clone())
            .unwrap_or_default()
    }

    pub fn checkout(&self, generation: u64) -> Checkout<'_, E> {
        let mut state = self.lock();
        if state.generation != generation {
            return Checkout::Stale;
        }
        let Some(resident) = state.resident.as_mut() else {
            return Checkout::Stale;
        };
        if resident.generation != generation {
            return Checkout::Stale;
        }
        match resident.engine.take() {
            Some(engine) => Checkout::Ready(CheckedOut {
                slot: self,
                generation,
                model_id: resident.model_id.clone(),
                engine: Some(engine),
            }),
            None => Checkout::Busy,
        }
    }

    /// Runs `work` under the slot lock, only while `generation` is current
    /// and loaded: an invalidation cannot land between the check and
    /// `work` (queueing a chunk's audio). `work` must not block.
    pub fn with_current<R>(&self, generation: u64, work: impl FnOnce() -> R) -> Option<R> {
        let state = self.lock();
        let current = state.generation == generation
            && state
                .resident
                .as_ref()
                .is_some_and(|r| r.generation == generation);
        let out = current.then(work);
        drop(state);
        out
    }

    /// Whether `generation` is still current and loaded. Called right before
    /// a synthesis starts, under the lock `invalidate` takes.
    pub fn is_current(&self, generation: u64) -> bool {
        let state = self.lock();
        state.generation == generation
            && state
                .resident
                .as_ref()
                .is_some_and(|r| r.generation == generation)
    }

    /// Puts an engine back after a synthesis. Returns whether it was reinstalled.
    pub fn give_back(&self, mut checked_out: CheckedOut<'_, E>) -> bool {
        let Some(engine) = checked_out.engine.take() else {
            return false;
        };
        let mut state = self.lock();
        let current = state.generation == checked_out.generation;
        match state.resident.as_mut() {
            Some(resident)
                if current
                    && resident.generation == checked_out.generation
                    && resident.engine.is_none() =>
            {
                resident.engine = Some(engine);
                true
            }
            _ => {
                drop(state);
                drop(engine);
                false
            }
        }
    }

    /// Idle unload: only when the engine sits in the slot, never mid-synthesis.
    pub fn unload_idle(&self) -> Option<u64> {
        let (generation, dropped) = {
            let mut state = self.lock();
            let idle = state.resident.as_ref().is_some_and(|r| r.engine.is_some());
            if !idle {
                return None;
            }
            state.generation = state.generation.wrapping_add(1);
            state.loading = None;
            (state.generation, state.resident.take())
        };
        self.changed.notify_all();
        drop(dropped);
        Some(generation)
    }
}

#[cfg(test)]
mod tests {
    use super::{Checkout, EngineSlot};
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    #[derive(Debug, PartialEq)]
    struct Engine(&'static str);

    fn loaded_slot(model: &str, name: &'static str) -> (EngineSlot<Engine>, u64) {
        let slot = EngineSlot::new();
        let generation = slot.begin_load().expect("first load starts");
        slot.publish(generation, model.into(), vec!["v".into()], Engine(name))
            .expect("publish for the current generation");
        slot.end_load(generation);
        (slot, generation)
    }

    fn checkout_ready(slot: &EngineSlot<Engine>, generation: u64) -> super::CheckedOut<'_, Engine> {
        match slot.checkout(generation) {
            Checkout::Ready(c) => c,
            Checkout::Busy => panic!("unexpected Busy"),
            Checkout::Stale => panic!("unexpected Stale"),
        }
    }

    #[test]
    fn a_stale_read_cannot_discard_the_engine_published_after_it() {
        let (slot, a) = loaded_slot("kokoro", "a");
        // A switch to B lands after the read captured A.
        let b = slot.invalidate();
        let ticket = slot.begin_load().unwrap();
        assert_eq!(ticket, b);
        slot.publish(b, "remote".into(), vec![], Engine("b"))
            .unwrap();
        slot.end_load(b);
        assert!(!slot.invalidate_if(a), "B was discarded by the read on A");
        assert_eq!(slot.loaded(), Some((b, "remote".into())));
        assert!(slot.invalidate_if(b));
        assert!(slot.loaded().is_none());
    }

    #[test]
    fn load_started_before_a_switch_cannot_publish() {
        let slot = EngineSlot::new();
        let old = slot.begin_load().unwrap();
        let new = slot.invalidate();
        assert!(new > old);
        assert!(slot
            .publish(old, "kokoro".into(), vec![], Engine("old"))
            .is_err());
        assert!(slot.loaded().is_none());
    }

    #[test]
    fn switch_during_a_load_starts_the_new_load() {
        let slot: EngineSlot<Engine> = EngineSlot::new();
        let old = slot.begin_load().unwrap();
        assert!(
            slot.begin_load().is_none(),
            "same generation is already loading"
        );
        let new = slot.invalidate();
        assert_eq!(slot.begin_load(), Some(new));
        // The stale load finishing must not end the new one.
        slot.end_load(old);
        assert!(slot.is_loading());
        slot.end_load(new);
        assert!(!slot.is_loading());
    }

    #[test]
    fn begin_load_is_a_no_op_when_current_generation_is_loaded() {
        let (slot, _) = loaded_slot("kokoro", "k");
        assert!(slot.begin_load().is_none());
    }

    #[test]
    fn checkout_carries_generation_and_model_id_together() {
        let (slot, generation) = loaded_slot("remote", "r");
        let c = checkout_ready(&slot, generation);
        assert_eq!(c.generation, generation);
        assert_eq!(c.model_id, "remote");
        assert_eq!(c.engine(), &Engine("r"));
        // Still reported as loaded (with its id) while checked out.
        assert_eq!(slot.loaded(), Some((generation, "remote".to_string())));
        assert_eq!(slot.voices(), vec!["v".to_string()]);
        assert!(matches!(slot.checkout(generation), Checkout::Busy));
        assert!(slot.give_back(c));
        assert!(matches!(slot.checkout(generation), Checkout::Ready(_)));
    }

    #[test]
    fn engine_returned_after_a_switch_is_dropped_not_reinstalled() {
        let (slot, old) = loaded_slot("remote", "old");
        let c = checkout_ready(&slot, old);
        let new = slot.invalidate();
        let begun = slot.begin_load().unwrap();
        assert_eq!(begun, new);
        slot.publish(new, "kokoro".into(), vec![], Engine("new"))
            .unwrap();
        slot.end_load(new);
        assert!(!slot.give_back(c), "old engine must not come back");
        let current = checkout_ready(&slot, new);
        assert_eq!(current.engine(), &Engine("new"));
        assert_eq!(current.model_id, "kokoro");
    }

    #[test]
    fn engine_returned_after_a_switch_is_dropped_even_with_the_slot_empty() {
        let (slot, old) = loaded_slot("remote", "old");
        let c = checkout_ready(&slot, old);
        slot.invalidate();
        assert!(!slot.give_back(c));
        assert!(slot.loaded().is_none());
    }

    #[test]
    fn read_bound_to_an_old_generation_cannot_check_out_the_new_engine() {
        let (slot, old) = loaded_slot("remote", "old");
        let new = slot.invalidate();
        slot.begin_load();
        slot.publish(new, "kokoro".into(), vec![], Engine("new"))
            .unwrap();
        assert!(matches!(slot.checkout(old), Checkout::Stale));
        assert!(matches!(slot.checkout(new), Checkout::Ready(_)));
    }

    #[test]
    fn pre_synthesis_check_fails_once_the_model_switched() {
        let (slot, generation) = loaded_slot("remote", "r");
        let c = checkout_ready(&slot, generation);
        assert!(slot.is_current(generation));
        slot.invalidate();
        assert!(!slot.is_current(generation));
        assert!(!slot.give_back(c));
    }

    #[test]
    fn idle_unload_skips_a_checked_out_engine() {
        let (slot, generation) = loaded_slot("kokoro", "k");
        let c = checkout_ready(&slot, generation);
        assert!(slot.unload_idle().is_none());
        assert!(slot.give_back(c));
        assert!(slot.unload_idle().is_some());
        assert!(slot.loaded().is_none());
    }

    #[test]
    fn mutations_report_the_generation_they_created() {
        let (slot, loaded) = loaded_slot("kokoro", "k");
        // A switch reports the generation it created, even if another
        // switch lands before its event is emitted.
        let switched = slot.switch(|| true).expect("changed");
        assert!(switched > loaded);
        let later = slot.invalidate();
        assert!(later > switched);
        assert_eq!(slot.switch(|| false), None);

        let generation = slot.begin_load().unwrap();
        slot.publish(generation, "kokoro".into(), vec![], Engine("k2"))
            .unwrap();
        slot.end_load(generation);
        let unloaded = slot.unload_idle().expect("idle engine unloaded");
        assert!(unloaded > generation);
        slot.invalidate();
        assert_ne!(slot.generation(), unloaded);
    }

    #[derive(Debug, PartialEq, Clone, Copy)]
    enum Event {
        SynthesisStarted(u64),
        SwitchReturned,
    }

    /// A chunk that passed its final check is descheduled before it calls
    /// synthesize, while the model switch runs. The switch must not return
    /// until that synthesis is done, and no old-engine synthesis may start
    /// after it returns.
    #[test]
    fn no_synthesis_on_the_old_engine_starts_after_a_switch_returns() {
        let (slot, old) = loaded_slot("remote", "old");
        let slot = Arc::new(slot);
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let passed_check = Arc::new(std::sync::Barrier::new(2));

        let worker = {
            let slot = Arc::clone(&slot);
            let log = Arc::clone(&log);
            let passed_check = Arc::clone(&passed_check);
            thread::spawn(move || {
                let mut first = true;
                loop {
                    let c = match slot.checkout(old) {
                        Checkout::Ready(c) => c,
                        Checkout::Busy => continue,
                        Checkout::Stale => return,
                    };
                    let Some(permit) = slot.dispatch(old) else {
                        slot.give_back(c);
                        return;
                    };
                    if first {
                        first = false;
                        passed_check.wait();
                        // Lose the CPU between the check and synthesize.
                        thread::sleep(Duration::from_millis(80));
                    }
                    log.lock()
                        .unwrap()
                        .push(Event::SynthesisStarted(c.generation));
                    thread::sleep(Duration::from_millis(5));
                    drop(permit);
                    slot.give_back(c);
                }
            })
        };

        passed_check.wait();
        slot.switch(|| true);
        log.lock().unwrap().push(Event::SwitchReturned);
        worker.join().unwrap();

        let log = log.lock().unwrap();
        let switched_at = log
            .iter()
            .position(|e| *e == Event::SwitchReturned)
            .unwrap();
        assert!(
            log[switched_at + 1..]
                .iter()
                .all(|e| *e != Event::SynthesisStarted(old)),
            "old engine synthesized after the switch returned: {log:?}"
        );
        assert!(log[..switched_at].contains(&Event::SynthesisStarted(old)));
    }

    /// A read is going on the remote engine with config A when config B is
    /// saved. The chunk in flight passed its final check and lost the CPU
    /// right before synthesizing. Once the save returns, no chunk may be
    /// synthesized with A: the rest of the read uses an engine built from B.
    #[test]
    fn no_synthesis_with_the_old_remote_config_after_a_save_returns() {
        let config = Arc::new(std::sync::Mutex::new("server-a"));
        let slot = Arc::new(EngineSlot::new());
        let first = slot.begin_load().unwrap();
        slot.publish(first, "remote".into(), vec![], Engine("server-a"))
            .unwrap();
        slot.end_load(first);

        #[derive(Debug, PartialEq)]
        enum Step {
            Synthesized(&'static str),
            SaveReturned,
        }
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let passed_check = Arc::new(std::sync::Barrier::new(2));

        let reader = {
            let slot = Arc::clone(&slot);
            let config = Arc::clone(&config);
            let log = Arc::clone(&log);
            let passed_check = Arc::clone(&passed_check);
            thread::spawn(move || {
                let mut generation = first;
                let mut paused = false;
                let mut with_b = 0;
                while with_b < 3 {
                    let c = match slot.checkout(generation) {
                        Checkout::Ready(c) => c,
                        Checkout::Busy => continue,
                        Checkout::Stale => {
                            // The next chunk loads the engine again, from
                            // the config on disk.
                            let Some(g) = slot.begin_load() else {
                                generation = slot.generation();
                                continue;
                            };
                            let name = *config.lock().unwrap();
                            let _ = slot.publish(g, "remote".into(), vec![], Engine(name));
                            slot.end_load(g);
                            generation = g;
                            continue;
                        }
                    };
                    let Some(permit) = slot.dispatch(c.generation) else {
                        slot.give_back(c);
                        continue;
                    };
                    if !paused {
                        paused = true;
                        passed_check.wait();
                        thread::sleep(Duration::from_millis(80));
                    }
                    let name = c.engine().0;
                    log.lock().unwrap().push(Step::Synthesized(name));
                    if name == "server-b" {
                        with_b += 1;
                    }
                    thread::sleep(Duration::from_millis(2));
                    drop(permit);
                    slot.give_back(c);
                }
            })
        };

        passed_check.wait();
        slot.reconfigure(|| *config.lock().unwrap() = "server-b");
        log.lock().unwrap().push(Step::SaveReturned);
        reader.join().unwrap();

        let log = log.lock().unwrap();
        let saved_at = log.iter().position(|s| *s == Step::SaveReturned).unwrap();
        assert!(
            !log[saved_at + 1..].contains(&Step::Synthesized("server-a")),
            "a chunk went to the old server after the save returned: {log:?}"
        );
        assert!(log[saved_at + 1..].contains(&Step::Synthesized("server-b")));
    }

    #[test]
    fn a_panicking_synthesis_does_not_leave_the_slot_busy() {
        let (slot, generation) = loaded_slot("kokoro", "k");
        let slot = Arc::new(slot);
        let synth = {
            let slot = Arc::clone(&slot);
            thread::spawn(move || {
                let _c = match slot.checkout(generation) {
                    Checkout::Ready(c) => c,
                    _ => unreachable!(),
                };
                panic!("synthesis panicked");
            })
        };
        assert!(synth.join().is_err());
        // Not Busy forever: the model is discarded and can be loaded again.
        assert!(matches!(slot.checkout(generation), Checkout::Stale));
        assert!(slot.loaded().is_none());
        assert!(slot.begin_load().is_some());
    }

    #[test]
    fn load_wait_is_bounded_and_cancellable() {
        use super::LoadWait;
        use std::sync::atomic::{AtomicBool, Ordering};

        let slot: Arc<EngineSlot<Engine>> = Arc::new(EngineSlot::new());
        assert_eq!(
            slot.wait_for_load(Duration::from_secs(1), Duration::from_millis(5), || false),
            LoadWait::Ready,
            "nothing loading"
        );

        slot.begin_load().unwrap();
        let started = std::time::Instant::now();
        assert_eq!(
            slot.wait_for_load(Duration::from_millis(60), Duration::from_millis(5), || {
                false
            }),
            LoadWait::TimedOut
        );
        assert!(started.elapsed() < Duration::from_secs(1));

        let cancelled = Arc::new(AtomicBool::new(false));
        let waiter = {
            let slot = Arc::clone(&slot);
            let cancelled = Arc::clone(&cancelled);
            thread::spawn(move || {
                slot.wait_for_load(Duration::from_secs(10), Duration::from_millis(5), || {
                    cancelled.load(Ordering::SeqCst)
                })
            })
        };
        thread::sleep(Duration::from_millis(20));
        cancelled.store(true, Ordering::SeqCst);
        assert_eq!(waiter.join().unwrap(), LoadWait::Cancelled);
    }

    #[test]
    fn a_panicking_load_still_ends_and_wakes_readers() {
        let slot: Arc<EngineSlot<Engine>> = Arc::new(EngineSlot::new());
        let ticket = EngineSlot::begin_load_ticket(&slot).unwrap();
        assert!(EngineSlot::begin_load_ticket(&slot).is_none());
        let loader = thread::spawn(move || {
            let _ticket = ticket;
            panic!("model failed to load");
        });
        assert!(loader.join().is_err());
        assert!(!slot.is_loading());
        assert!(slot.wait_while_loading(Some(Duration::from_millis(100))));
        // The next load can start.
        assert!(EngineSlot::begin_load_ticket(&slot).is_some());
    }

    #[test]
    fn waiters_wake_when_the_current_load_ends_or_is_invalidated() {
        let slot: Arc<EngineSlot<Engine>> = Arc::new(EngineSlot::new());
        let generation = slot.begin_load().unwrap();
        let waiter = {
            let slot = Arc::clone(&slot);
            thread::spawn(move || slot.wait_while_loading(Some(Duration::from_secs(5))))
        };
        thread::sleep(Duration::from_millis(20));
        slot.end_load(generation);
        assert!(waiter.join().unwrap());

        slot.invalidate();
        slot.begin_load().unwrap();
        let waiter = {
            let slot = Arc::clone(&slot);
            thread::spawn(move || slot.wait_while_loading(Some(Duration::from_secs(5))))
        };
        thread::sleep(Duration::from_millis(20));
        slot.invalidate();
        assert!(waiter.join().unwrap());

        slot.begin_load().unwrap();
        assert!(!slot.wait_while_loading(Some(Duration::from_millis(20))));
    }
}
