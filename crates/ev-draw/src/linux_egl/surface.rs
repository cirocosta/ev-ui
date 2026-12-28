//! One coherent, atomically published drawable configuration. The window
//! owner writes; the render worker can reject superseded packets without
//! consulting the UI or taking a lock.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const BITS: u32 = 14;
const MASK: u64 = (1 << BITS) - 1;
/// The most pixels per axis that one published size can hold. The driver
/// can support less. See `RetainedGl::max_drawable`.
pub(super) const MAX_SIDE: i32 = (1 << BITS) - 1;
/// The most pixels per axis that a caller can request at startup.
const MAX_REQUEST: i32 = 4096;
const SHIFT: u32 = BITS * 2;
const MAX_EPOCH: u64 = u64::MAX >> SHIFT;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Configure(u64);

impl Configure {
    pub(super) fn pixels(self) -> Option<(i32, i32)> {
        let w = ((self.0 >> BITS) & MASK) as i32;
        let h = (self.0 & MASK) as i32;
        (w != 0 && h != 0).then_some((w, h))
    }

    fn pack(epoch: u64, size: Option<(i32, i32)>) -> Option<Self> {
        #[allow(clippy::cast_sign_loss)] // the size guard accepts only positive dimensions
        let dims = match size {
            Some((w, h)) if (1..=MAX_SIDE).contains(&w) && (1..=MAX_SIDE).contains(&h) => {
                ((w as u64) << BITS) | h as u64
            }
            None => 0,
            _ => return None,
        };
        (epoch <= MAX_EPOCH).then_some(Self((epoch << SHIFT) | dims))
    }
}

pub(super) struct Surface {
    /// the first configuration since the window last came back
    visible_from: AtomicU64,
    current: AtomicU64,
    /// the X server can have cleared a part of the window
    exposed: AtomicBool,
    /// runs once in the worker between reading a capture and the check that
    /// its size is still current.
    #[cfg(test)]
    pub(super) before_capture: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Surface {
    pub(super) fn new(size: (i32, i32)) -> Result<Self, String> {
        let config = Configure::pack(1, Some(size))
            .filter(|_| size.0.max(size.1) <= MAX_REQUEST)
            .ok_or("drawable exceeds 4096 pixels")?;
        Ok(Self {
            visible_from: AtomicU64::new(config.0),
            current: AtomicU64::new(config.0),
            exposed: AtomicBool::new(false),
            #[cfg(test)]
            before_capture: std::sync::Mutex::default(),
        })
    }

    pub(super) fn current(&self) -> Configure {
        Configure(self.current.load(Ordering::Acquire))
    }

    /// The next frame has to show every pixel, even at the same size.
    pub(super) fn expose(&self) {
        self.exposed.store(true, Ordering::Release);
    }

    /// Only for a frame that is certain to draw. If it is discarded later,
    /// the renderer itself draws the next one whole.
    pub(super) fn take_exposed(&self) -> bool {
        self.exposed.swap(false, Ordering::AcqRel)
    }

    /// Only the native event owner may publish. Duplicate native events
    /// for one geometry do not supersede accepted work.
    #[cfg(feature = "linux-preview")]
    pub(super) fn publish(&self, size: Option<(i32, i32)>) -> Result<bool, String> {
        let previous = self.current();
        if previous.pixels() == size {
            return Ok(false);
        }
        let next = Configure::pack((previous.0 >> SHIFT) + 1, size)
            .ok_or("unsupported drawable size or exhausted epoch")?;
        if previous.pixels().is_none() {
            self.visible_from.store(next.0, Ordering::Release);
        }
        self.current.store(next.0, Ordering::Release);
        Ok(true)
    }

    /// Whether the window stayed visible since `old`, and at most its size
    /// changed. An epoch is in the high bits, so newer ones compare higher.
    pub(super) fn only_resized(&self, old: Configure) -> bool {
        self.current().pixels().is_some() && old.0 >= self.visible_from.load(Ordering::Acquire)
    }
}

#[cfg(all(test, feature = "linux-preview"))]
mod tests {
    use super::*;

    #[test]
    fn moves_back_to_the_same_pixels_without_reviving_old_packets() {
        let state = Surface::new((1200, 800)).unwrap();
        let oldest = state.current();
        assert!(!state.publish(Some((1200, 800))).unwrap());
        assert_eq!(oldest, state.current());
        assert!(state.publish(Some((900, 600))).unwrap());
        assert_eq!(state.current().pixels(), Some((900, 600)));
        assert!(state.publish(None).unwrap());
        assert_eq!(state.current().pixels(), None);
        assert!(state.publish(Some((1200, 800))).unwrap());
        assert_ne!(oldest, state.current());
        assert_eq!(state.current().pixels(), oldest.pixels());
        assert!(state.publish(Some((16384, 200))).is_err());
    }

    #[test]
    fn only_a_visible_window_counts_as_resized() {
        let state = Surface::new((1200, 800)).unwrap();
        let first = state.current();
        state.publish(Some((900, 600))).unwrap();
        state.publish(Some((1200, 800))).unwrap();
        assert!(state.only_resized(first));
        state.publish(None).unwrap();
        assert!(!state.only_resized(first));
        state.publish(Some((1200, 800))).unwrap();
        assert!(!state.only_resized(first));
        let back = state.current();
        state.publish(Some((900, 600))).unwrap();
        assert!(state.only_resized(back));
        assert!(!state.only_resized(first));
    }

    #[test]
    fn a_window_can_outgrow_the_largest_request() {
        assert!(Surface::new((4097, 200)).is_err());
        let state = Surface::new((4096, 4096)).unwrap();
        for size in [(5120, 1440), (16383, 1), (1, 16383), (16383, 16383)] {
            let epoch = state.current().0 >> SHIFT;
            assert!(state.publish(Some(size)).unwrap());
            assert_eq!(state.current().pixels(), Some(size));
            assert_eq!(state.current().0 >> SHIFT, epoch + 1);
        }
    }
}
