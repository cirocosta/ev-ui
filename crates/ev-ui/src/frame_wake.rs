//! a driver waits for the work visible in its current frame. host wakes are
//! process-wide, so each driver also needs its own pending bit.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use ev_host::Waker;

/// the UI thread changes the generation. workers can only set its low bit.
#[derive(Default)]
pub(crate) struct FrameWakes {
    owner: Arc<AtomicU64>,
    hidden: bool,
}

/// a completion can request a frame until its owner repaints or goes away.
#[derive(Clone)]
pub(crate) struct FrameWake {
    owner: Weak<AtomicU64>,
    generation: u64,
    host: Waker,
}

/// which frame waited for a result, without keeping its host alive.
#[derive(Clone)]
pub(crate) struct FrameWait {
    owner: Weak<AtomicU64>,
    generation: u64,
}

impl FrameWakes {
    pub(crate) fn begin(&self, host: Waker) -> FrameWake {
        FrameWake {
            generation: self.invalidate(),
            // a queued frame may still run after the host hid its window.
            owner: if self.hidden {
                Weak::new()
            } else {
                Arc::downgrade(&self.owner)
            },
            host,
        }
    }

    pub(crate) fn set_visible(&mut self, visible: bool) {
        self.hidden = !visible;
        self.invalidate();
    }

    pub(crate) fn visible(&self) -> bool {
        !self.hidden
    }

    fn invalidate(&self) -> u64 {
        let next = (self.owner.load(Ordering::Relaxed) & !1).wrapping_add(2);
        self.owner.store(next, Ordering::Release);
        next
    }

    pub(crate) fn take(&self) -> bool {
        if self.owner.load(Ordering::Acquire) & 1 == 0 {
            return false;
        }
        // a frame is now requested. no further wakes are needed before it.
        self.invalidate();
        true
    }
}

impl FrameWake {
    pub(crate) fn wait(&self) -> FrameWait {
        FrameWait {
            owner: self.owner.clone(),
            generation: self.generation,
        }
    }

    /// a result can land after begin retired its wake, but before paint
    /// takes it. only the very next frame of the same window can claim it.
    pub(crate) fn follows(&self, wait: &FrameWait) -> bool {
        self.generation == wait.generation.wrapping_add(2)
            && self.owner.ptr_eq(&wait.owner)
            && self.current()
    }

    /// a later build can rearm work still visible in that frame.
    pub(crate) fn current(&self) -> bool {
        self.owner
            .upgrade()
            .is_some_and(|owner| owner.load(Ordering::Acquire) & !1 == self.generation)
    }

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
    fn only_the_same_windows_next_visible_frame_can_claim_a_result() {
        let host = Waker::new(Arc::default(), Arc::new(|| {}));
        let mut driver = FrameWakes::default();
        let other = FrameWakes::default();
        let wait = driver.begin(host.clone()).wait();
        let other_wait = other.begin(host.clone()).wait();
        let next = driver.begin(host.clone());
        assert!(next.follows(&wait));
        assert!(!next.follows(&other_wait));
        assert!(!driver.begin(host.clone()).follows(&wait));
        assert!(!next.follows(&wait));
        driver.set_visible(false);
        let hidden = driver.begin(host.clone()).wait();
        assert!(!driver.begin(host).follows(&hidden));
    }

    #[test]
    fn only_the_current_frame_can_signal_its_driver_once() {
        let pending = Arc::new(AtomicBool::new(false));
        let host = Waker::new(pending.clone(), Arc::new(|| {}));
        let driver = FrameWakes::default();
        let old = driver.begin(host.clone());
        let current = driver.begin(host.clone());
        assert!(!old.current());
        assert!(current.current());
        old.wake();
        assert!(!pending.load(Ordering::Acquire));
        current.wake();
        assert!(current.current());
        assert!(pending.swap(false, Ordering::AcqRel));
        current.wake();
        assert!(driver.take());
        assert!(!current.current());
        current.wake();
        assert!(!driver.take());
        assert!(!pending.load(Ordering::Acquire));
        let closing = driver.begin(host);
        drop(driver);
        closing.wake();
        assert!(!pending.load(Ordering::Acquire));
    }
}
