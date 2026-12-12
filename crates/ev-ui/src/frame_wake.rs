//! a driver waits for the work visible in its current frame. host wakes are
//! process-wide, so each driver also needs its own pending bit.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use ev_host::Waker;

/// the UI thread changes the generation. workers can only set its low bit.
#[derive(Default)]
pub(crate) struct FrameWakes(Arc<AtomicU64>);

/// a completion can request a frame until its owner repaints or goes away.
#[derive(Clone)]
pub(crate) struct FrameWake {
    owner: Weak<AtomicU64>,
    generation: u64,
    host: Waker,
}

impl FrameWakes {
    pub(crate) fn begin(&self, host: Waker) -> FrameWake {
        FrameWake {
            generation: self.invalidate(),
            owner: Arc::downgrade(&self.0),
            host,
        }
    }

    pub(crate) fn invalidate(&self) -> u64 {
        let next = (self.0.load(Ordering::Relaxed) & !1).wrapping_add(2);
        self.0.store(next, Ordering::Release);
        next
    }

    pub(crate) fn take(&self) -> bool {
        if self.0.load(Ordering::Acquire) & 1 == 0 {
            return false;
        }
        // a frame is now requested. no further wakes are needed before it.
        self.invalidate();
        true
    }
}

impl FrameWake {
    pub(crate) fn wake(&self) {
        if let Some(owner) = self.owner.upgrade()
            && owner
                .compare_exchange(
                    self.generation,
                    self.generation | 1,
                    Ordering::Release,
                    Ordering::Relaxed,
                )
                .is_ok()
        {
            self.host.wake();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;

    #[test]
    fn only_the_current_frame_can_signal_its_driver_once() {
        let pending = Arc::new(AtomicBool::new(false));
        let host = Waker::new(pending.clone(), Arc::new(|| {}));
        let driver = FrameWakes::default();
        let old = driver.begin(host.clone());
        let current = driver.begin(host.clone());
        old.wake();
        assert!(!pending.load(Ordering::Acquire));
        current.wake();
        assert!(pending.swap(false, Ordering::AcqRel));
        current.wake();
        assert!(driver.take());
        current.wake();
        assert!(!driver.take());
        assert!(!pending.load(Ordering::Acquire));
        let closing = driver.begin(host);
        drop(driver);
        closing.wake();
        assert!(!pending.load(Ordering::Acquire));
    }
}
