//! The cross-thread wake. A flag makes wakes coalesce: only the wake that
//! finds it clear pays for the platform signal, so a storm of wakes costs
//! one atomic swap each.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Wakes the main thread from any thread. Cloning is cheap; `wake` never
/// blocks and never allocates.
#[derive(Clone)]
pub struct Waker {
    pending: Arc<AtomicBool>,
    signal: Arc<dyn Fn() + Send + Sync>,
}

impl Waker {
    /// Builds a waker that calls `signal` when a wake becomes pending. The
    /// owner clears `pending` on the main thread before it calls
    /// `Handler::wake`, so a wake during the callback is not lost.
    pub fn new(pending: Arc<AtomicBool>, signal: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self { pending, signal }
    }

    /// Whether both handles wake through the same host-owned flag and
    /// platform signal. A host's clones keep this identity across callbacks.
    pub fn same_source(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.pending, &other.pending) && Arc::ptr_eq(&self.signal, &other.signal)
    }

    /// Asks the main thread to call `Handler::wake`. Many calls before the
    /// main thread runs give one callback.
    pub fn wake(&self) {
        if !self.pending.swap(true, Ordering::AcqRel) {
            (self.signal)();
        }
    }
}

impl fmt::Debug for Waker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Waker")
            .field("pending", &self.pending.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}
