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
//! The type is generic over the engine so the rules are unit-tested without
//! loading a model.

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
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
}

/// An engine taken out of the slot for one synthesis.
pub struct CheckedOut<E> {
    pub generation: u64,
    pub model_id: String,
    pub engine: E,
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

pub enum Checkout<E> {
    Ready(CheckedOut<E>),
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
        }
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

    pub fn checkout(&self, generation: u64) -> Checkout<E> {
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
                generation,
                model_id: resident.model_id.clone(),
                engine,
            }),
            None => Checkout::Busy,
        }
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
    pub fn give_back(&self, checked_out: CheckedOut<E>) -> bool {
        let mut state = self.lock();
        let current = state.generation == checked_out.generation;
        match state.resident.as_mut() {
            Some(resident)
                if current
                    && resident.generation == checked_out.generation
                    && resident.engine.is_none() =>
            {
                resident.engine = Some(checked_out.engine);
                true
            }
            _ => {
                drop(state);
                drop(checked_out);
                false
            }
        }
    }

    /// Idle unload: only when the engine sits in the slot, never mid-synthesis.
    pub fn unload_idle(&self) -> bool {
        let dropped = {
            let mut state = self.lock();
            let idle = state.resident.as_ref().is_some_and(|r| r.engine.is_some());
            if !idle {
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

    fn checkout_ready(slot: &EngineSlot<Engine>, generation: u64) -> super::CheckedOut<Engine> {
        match slot.checkout(generation) {
            Checkout::Ready(c) => c,
            Checkout::Busy => panic!("unexpected Busy"),
            Checkout::Stale => panic!("unexpected Stale"),
        }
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
        assert_eq!(c.engine, Engine("r"));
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
        assert_eq!(current.engine, Engine("new"));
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
        assert!(!slot.unload_idle());
        assert!(slot.give_back(c));
        assert!(slot.unload_idle());
        assert!(slot.loaded().is_none());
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
