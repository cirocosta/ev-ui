//! The cross-thread wake. Any thread flips an atomic flag; the one that
//! finds it clear also queues a block on the main dispatch queue. This
//! wake does not guarantee delivery in `NSModalPanelRunLoopMode`; a deferred
//! termination decision needs an independent modal-capable signal. The main
//! thread clears the flag right before it calls the handler, so a wake that
//! lands during the callback runs again.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use dispatch2::DispatchQueue;

use super::app;
use crate::Waker;

/// Builds the waker and the flag the main thread clears.
pub(super) fn waker() -> (Waker, Arc<AtomicBool>) {
    let pending = Arc::new(AtomicBool::new(false));
    let signal: Arc<dyn Fn() + Send + Sync> =
        Arc::new(|| DispatchQueue::main().exec_async(app::deliver_wake));
    (Waker::new(Arc::clone(&pending), signal), pending)
}
