//! Cancellation token of one read: `stop`, a model switch or the end of the
//! read cancel it, and an LLM request in flight is aborted right away
//! instead of running to its timeout.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::Notify;

#[derive(Clone, Default)]
pub struct CancelToken(Arc<Inner>);

#[derive(Default)]
struct Inner {
    cancelled: AtomicBool,
    notify: Notify,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::SeqCst);
        self.0.notify.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::SeqCst)
    }

    /// Resolves once the token is cancelled.
    pub async fn cancelled(&self) {
        loop {
            let mut notified = std::pin::pin!(self.0.notify.notified());
            // Register before checking the flag, so a cancel in between is
            // not missed.
            notified.as_mut().enable();
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::CancelToken;
    use std::time::{Duration, Instant};

    #[test]
    fn cancel_wakes_a_waiter() {
        let token = CancelToken::new();
        assert!(!token.is_cancelled());
        let waiter = {
            let token = token.clone();
            std::thread::spawn(move || {
                let started = Instant::now();
                tauri::async_runtime::block_on(token.cancelled());
                started.elapsed()
            })
        };
        std::thread::sleep(Duration::from_millis(30));
        token.cancel();
        assert!(waiter.join().unwrap() < Duration::from_secs(2));
        assert!(token.is_cancelled());
        // Already cancelled: resolves immediately.
        tauri::async_runtime::block_on(token.cancelled());
    }
}
