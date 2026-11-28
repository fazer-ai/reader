//! Ownership of the active read.
//!
//! `generation` is bumped by every new read and every stop; `active` holds
//! the id of the read in progress (0 when idle). Every lifecycle change that
//! depends on who owns the request (start, stop, showing the overlay,
//! cleanup at the end of a read, immediate unload, a model switch) runs
//! under one lock, so a stop cannot land between a worker's ownership check
//! and the overlay it then shows, and a finishing read cannot clean up
//! (hide the overlay of, unload the engine of) the read that started after
//! it.
//!
//! Hot-path checks stay lock-free (`is_active`); only transitions lock.
//! Never block on the main thread or on the engine dispatch gate while
//! holding the lock.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

pub struct RequestState {
    pub generation: Arc<AtomicU64>,
    pub active: Arc<AtomicU64>,
    /// Model switches between their stop and their commit. No read is
    /// admitted while non-zero.
    switches_pending: AtomicU64,
    lock: Mutex<()>,
}

impl Default for RequestState {
    fn default() -> Self {
        Self::new()
    }
}

impl RequestState {
    pub fn new() -> Self {
        Self {
            generation: Arc::new(AtomicU64::new(0)),
            active: Arc::new(AtomicU64::new(0)),
            switches_pending: AtomicU64::new(0),
            lock: Mutex::new(()),
        }
    }

    /// Holds off every transition (e.g. for a model switch: no read can be
    /// admitted until the switch commits).
    pub fn lock(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn is_active(&self, id: u64) -> bool {
        self.generation.load(Ordering::SeqCst) == id && self.active.load(Ordering::SeqCst) == id
    }

    pub fn active_id(&self) -> u64 {
        self.active.load(Ordering::SeqCst)
    }

    /// Marks a model switch as pending. Caller holds [`Self::lock`]. The
    /// lock is then released while the switch waits for the synthesis in
    /// flight to drain, so a stop or cancel never waits on that, and
    /// [`Self::try_begin_locked`] refuses reads until the returned guard
    /// drops (at the commit).
    pub fn begin_switch_locked(&self) -> SwitchPending<'_> {
        self.switches_pending.fetch_add(1, Ordering::SeqCst);
        SwitchPending { state: self }
    }

    /// Starts a new read unless a model switch is pending. Caller holds
    /// [`Self::lock`].
    pub fn try_begin_locked(&self) -> Option<u64> {
        if self.switches_pending.load(Ordering::SeqCst) != 0 {
            return None;
        }
        Some(self.begin_locked())
    }

    /// Starts a new read. Caller holds [`Self::lock`].
    pub fn begin_locked(&self) -> u64 {
        let id = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.active.store(id, Ordering::SeqCst);
        id
    }

    #[cfg(test)]
    pub fn begin(&self) -> u64 {
        let _guard = self.lock();
        self.begin_locked()
    }

    /// Stops the active read (if any). Caller holds [`Self::lock`].
    /// Returns the id that was active.
    pub fn stop_locked(&self) -> Option<u64> {
        let id = self.active.swap(0, Ordering::SeqCst);
        if id != 0 {
            self.generation.fetch_add(1, Ordering::SeqCst);
            Some(id)
        } else {
            None
        }
    }

    /// Stops the active read and runs `cleanup` (hide the overlay, stop the
    /// sink) under the lock. (The manager composes `lock` + `stop_locked`.)
    #[cfg(test)]
    pub fn stop(&self, cleanup: impl FnOnce(Option<u64>)) {
        let _guard = self.lock();
        cleanup(self.stop_locked());
    }

    /// Runs `work` (show the overlay, enter Speaking) only while `id` owns
    /// the request, under the lock: a stop either happens before (and
    /// `work` does not run) or after (and undoes it).
    pub fn with_owned<R>(&self, id: u64, work: impl FnOnce() -> R) -> Option<R> {
        let _guard = self.lock();
        self.is_active(id).then(work)
    }

    /// Ends read `id` and runs `cleanup` under the lock, only if it still
    /// owns the request. Returns `None` (cleanup skipped) otherwise.
    pub fn finish<R>(&self, id: u64, cleanup: impl FnOnce() -> R) -> Option<R> {
        let _guard = self.lock();
        if !self.is_active(id) {
            return None;
        }
        self.active.store(0, Ordering::SeqCst);
        Some(cleanup())
    }

    /// Runs `work` (an immediate unload) only if no read is active and,
    /// when `after` is given, no read started since that one. Under the
    /// lock, so a read cannot start in between.
    pub fn when_idle<R>(&self, after: Option<u64>, work: impl FnOnce() -> R) -> Option<R> {
        let _guard = self.lock();
        let idle = self.active.load(Ordering::SeqCst) == 0;
        let still_last = after.is_none_or(|id| self.generation.load(Ordering::SeqCst) == id);
        (idle && still_last).then(work)
    }
}

/// A pending model switch. Dropping it (at the commit, or on a panic)
/// lets reads be admitted again.
pub struct SwitchPending<'a> {
    state: &'a RequestState,
}

impl Drop for SwitchPending<'_> {
    fn drop(&mut self) {
        let _guard = self.state.lock();
        self.state.switches_pending.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Generation of the overlay's visibility: every show and every hide takes
/// a new epoch. A deferred show (queued for the main thread) or a delayed
/// hide (after the fade-out) runs only if no newer show or hide happened.
#[derive(Default)]
pub struct OverlayEpoch(AtomicU64);

impl OverlayEpoch {
    pub const fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    pub fn next(&self) -> u64 {
        self.0.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn is_current(&self, epoch: u64) -> bool {
        self.0.load(Ordering::SeqCst) == epoch
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::thread;
    use std::time::{Duration, Instant};

    #[test]
    fn a_stop_cannot_interleave_with_owned_work() {
        let state = Arc::new(RequestState::new());
        let visible = Arc::new(AtomicBool::new(false));
        let id = state.begin();
        let worker = {
            let state = Arc::clone(&state);
            let visible = Arc::clone(&visible);
            thread::spawn(move || {
                state.with_owned(id, || {
                    // Ownership checked; the overlay is shown a moment later.
                    thread::sleep(Duration::from_millis(60));
                    visible.store(true, Ordering::SeqCst);
                })
            })
        };
        thread::sleep(Duration::from_millis(15));
        state.stop(|_| visible.store(false, Ordering::SeqCst));
        worker.join().unwrap();
        assert!(
            !visible.load(Ordering::SeqCst),
            "overlay came back after stop"
        );
        // Once stopped, owned work does not run.
        assert!(state.with_owned(id, || ()).is_none());
    }

    #[test]
    fn a_finished_read_cannot_clean_up_the_next_one() {
        let state = RequestState::new();
        let first = state.begin();
        state.stop(|_| ());
        let second = state.begin();
        let visible = AtomicBool::new(true);
        assert!(state
            .finish(first, || visible.store(false, Ordering::SeqCst))
            .is_none());
        assert!(visible.load(Ordering::SeqCst));
        assert!(state.is_active(second));
        assert!(state.finish(second, || ()).is_some());
        assert!(!state.is_active(second));
    }

    #[test]
    fn no_read_is_admitted_while_a_switch_holds_the_lock() {
        let state = Arc::new(RequestState::new());
        let guard = state.lock();
        let starter = {
            let state = Arc::clone(&state);
            thread::spawn(move || {
                let t = Instant::now();
                state.begin();
                t.elapsed()
            })
        };
        thread::sleep(Duration::from_millis(60));
        drop(guard);
        assert!(starter.join().unwrap() >= Duration::from_millis(50));
    }

    #[test]
    fn immediate_unload_only_when_idle_and_still_the_last_read() {
        let state = RequestState::new();
        let first = state.begin();
        assert!(state.when_idle(None, || ()).is_none(), "a read is active");
        assert!(state.finish(first, || ()).is_some());
        assert!(state.when_idle(Some(first), || ()).is_some());
        state.begin();
        state.stop(|_| ());
        assert!(
            state.when_idle(Some(first), || ()).is_none(),
            "another read started after the first"
        );
        assert!(
            state.when_idle(None, || ()).is_some(),
            "cancellation: idle now"
        );
    }

    #[test]
    fn a_pending_switch_refuses_reads_without_holding_the_lock() {
        let state = RequestState::new();
        let first = state.begin();
        let pending = {
            let _guard = state.lock();
            state.stop_locked();
            state.begin_switch_locked()
        };
        // While the switch waits for the dispatch to drain, the lock is
        // free (a cancel does not wait) but no read is admitted.
        {
            let _guard = state.lock();
            assert!(
                state.try_begin_locked().is_none(),
                "read admitted mid-switch"
            );
        }
        assert!(!state.is_active(first));
        drop(pending);
        let _guard = state.lock();
        assert!(state.try_begin_locked().is_some());
    }

    #[test]
    fn a_stale_delayed_hide_or_deferred_show_is_skipped() {
        let epoch = OverlayEpoch::new();
        let hide = epoch.next();
        assert!(epoch.is_current(hide));
        let show = epoch.next();
        assert!(!epoch.is_current(hide), "a show after the hide wins");
        assert!(epoch.is_current(show));
        let hide_again = epoch.next();
        assert!(!epoch.is_current(show), "a hide after a queued show wins");
        assert!(epoch.is_current(hide_again));
    }
}
