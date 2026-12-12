//! Serial-tagged timings, written by Metal callbacks and read on the UI thread.

use std::sync::Weak;
use std::sync::atomic::{AtomicU64, Ordering, fence};

/// How many frames' presented times the renderer remembers.
pub(super) const RING: usize = 16;

/// The entry of the ring that frame `serial` uses.
#[allow(clippy::cast_possible_truncation)] // the remainder is below 16
fn index(serial: u64) -> usize {
    (serial % RING as u64) as usize
}

/// Where a writer is, for a test that pauses it.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum Step {
    /// The entry is locked (its sequence is odd); nothing stored yet.
    Locked,
    /// The serial is stored; about to store the time.
    SerialStored,
    /// Both are stored; about to unlock.
    TimeStored,
}

/// A sequence number guarding a (serial, time) pair. The payload holds
/// drawable timestamp bits or elapsed GPU nanoseconds.
///
/// A seqlock. `seq` is even while the pair is stable and odd while a writer
/// changes it; it only grows. Memory orderings, which carry the proof:
///
/// - A writer takes the lock with a compare-exchange from an even `s` to
///   `s + 1` (`Acquire`: later writers' stores cannot move before the
///   lock). A `Release` fence follows, so a reader that sees any of the
///   pair's new values also sees the odd sequence or a later one (the
///   fence orders the lock store before the data stores). The writer
///   stores the pair `Relaxed`, then unlocks with a `Release` store of
///   `s + 2`, which publishes the pair to a reader that loads that
///   sequence with `Acquire`.
/// - A reader loads `seq` with `Acquire`, retries (here: gives up) on an
///   odd value, loads the pair `Relaxed`, issues an `Acquire` fence, and
///   loads `seq` again `Relaxed`. If both sequences are equal and even no
///   writer ran between them: the pair it read is exactly the one stored
///   under that sequence, never a mix of two writers' values.
///
/// So a returned (serial, time) pair is always one a writer published as a
/// pair, and a reader that races a writer reports "not available" rather
/// than a time of another frame.
#[derive(Default)]
pub(super) struct Stamp {
    seq: AtomicU64,
    serial: AtomicU64,
    bits: AtomicU64,
}

#[derive(Default)]
struct Entry {
    time: Stamp,
    // independent of the pair, so a drop never evicts a positive time.
    dropped: AtomicU64,
}

/// Reads that retry while a writer holds an entry, before giving up: a
/// presented time is a latency sample, and a missing one is allowed.
const READ_ATTEMPTS: usize = 4;

#[derive(Default)]
pub(super) struct Presented {
    entries: [Entry; RING],
    watch: AtomicU64,
}

impl Presented {
    /// arm before registering the drawable handler. zero cancels a watch.
    pub(super) fn watch(&self, serial: u64) {
        self.watch.store(serial, Ordering::Release);
    }

    pub(super) fn report(
        &self,
        serial: u64,
        seconds: f64,
        signal: Option<&Weak<dyn Fn() + Send + Sync>>,
    ) {
        self.publish(serial, seconds);
        // publish before waking. an older callback cannot consume a
        // newer watch, and an abandoned driver owns no live signal.
        if serial != 0
            && let Some(signal) = signal
            && self
                .watch
                .compare_exchange(serial, 0, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            && seconds == 0.0
            && let Some(wake) = signal.upgrade()
        {
            wake();
        }
    }

    /// Record a drawable's presented callback. A zero time in this
    /// callback reports a skipped drawable and supplies no latency sample.
    pub(super) fn publish(&self, serial: u64, seconds: f64) {
        self.publish_with(serial, seconds, |_| {});
    }

    /// only a callback for this exact serial can establish a drop.
    pub(super) fn was_dropped(&self, serial: u64) -> bool {
        serial != 0 && self.entries[index(serial)].dropped.load(Ordering::Acquire) == serial
    }

    /// [`Presented::publish`], calling `pause` between its stores.
    pub(super) fn publish_with(&self, serial: u64, seconds: f64, pause: impl FnMut(Step)) {
        if seconds < 0.0 || serial == 0 {
            return;
        }
        let entry = &self.entries[index(serial)];
        if seconds == 0.0 {
            entry.dropped.fetch_max(serial, Ordering::Release);
            return;
        }
        entry.time.store(serial, seconds.to_bits(), pause);
    }

    /// When frame `serial` was presented, in seconds, if it is still
    /// remembered and was presented. Never another frame's time.
    pub(super) fn get(&self, serial: u64) -> Option<f64> {
        self.entries[index(serial)]
            .time
            .get(serial)
            .map(f64::from_bits)
            .filter(|&s| s > 0.0)
    }
}

impl Stamp {
    pub(super) fn store(&self, serial: u64, bits: u64, mut pause: impl FnMut(Step)) {
        // Reject stale callbacks before locking. A late write must not
        // hide the result from a reader that already observed completion.
        let sequence = loop {
            let current = self.seq.load(Ordering::Acquire);
            if serial <= self.serial.load(Ordering::Relaxed) {
                return;
            }
            if current.is_multiple_of(2)
                && self
                    .seq
                    .compare_exchange_weak(
                        current,
                        current + 1,
                        Ordering::Acquire,
                        Ordering::Relaxed,
                    )
                    .is_ok()
            {
                break current;
            }
            std::hint::spin_loop();
        };
        fence(Ordering::Release);
        pause(Step::Locked);
        self.serial.store(serial, Ordering::Relaxed);
        pause(Step::SerialStored);
        self.bits.store(bits, Ordering::Relaxed);
        pause(Step::TimeStored);
        self.seq.store(sequence + 2, Ordering::Release);
    }

    pub(super) fn get(&self, serial: u64) -> Option<u64> {
        if serial == 0 {
            return None;
        }
        for _ in 0..READ_ATTEMPTS {
            let before = self.seq.load(Ordering::Acquire);
            if before % 2 == 1 {
                std::hint::spin_loop();
                continue;
            }
            let found = self.serial.load(Ordering::Relaxed);
            let bits = self.bits.load(Ordering::Relaxed);
            fence(Ordering::Acquire);
            if self.seq.load(Ordering::Relaxed) != before {
                continue;
            }
            // a stable pair: it is frame `serial`'s or another frame's
            return (found == serial).then_some(bits);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_watched_drop_wakes_once_after_publication() {
        use std::sync::Arc;

        let ring = Arc::new(Presented::default());
        let calls = Arc::new(AtomicU64::new(0));
        let seen = calls.clone();
        let observed = ring.clone();
        let signal: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            assert!(observed.was_dropped(2));
            seen.fetch_add(1, Ordering::Relaxed);
        });
        let weak = Arc::downgrade(&signal);
        let report = |serial, seconds| ring.report(serial, seconds, Some(&weak));
        ring.watch(1);
        ring.watch(2);
        report(1, 0.0);
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        report(2, 0.0);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        report(2, 0.0);
        ring.watch(3);
        report(3, 4.0);
        ring.watch(4);
        ring.watch(0);
        report(4, 0.0);
        report(0, 0.0);
        ring.watch(5);
        drop(signal);
        report(5, 0.0);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(ring.get(3), Some(4.0));
        assert!(ring.was_dropped(1) && ring.was_dropped(4) && ring.was_dropped(5));
    }

    #[test]
    fn failed_work_retires_without_timing_or_reusing_a_previous_sample() {
        use crate::arena::Arena;
        use crate::atlas::Atlas;
        use crate::metal::{MetalBlocks, MetalRenderer};
        use objc2_metal::MTLCommandBufferStatus as Status;
        use std::sync::Arc;
        use std::time::Duration;

        let Some(device) = MetalRenderer::system_device() else {
            eprintln!("skipped: no Metal device");
            return;
        };
        let blocks = Arc::new(MetalBlocks::new(device.clone()));
        let arena = Arena::new(blocks.clone(), 256);
        let renderer = MetalRenderer::new(device, arena, blocks, Atlas::default()).unwrap();
        let completion = &renderer.completion;
        assert_eq!(renderer.last_gpu_time(), None);
        completion.finish(1, Status::Completed, 2., 2.125);
        assert_eq!(renderer.last_gpu_time(), Some(Duration::from_millis(125)));
        completion.finish(2, Status::Error, 3., 3.25);
        assert_eq!(renderer.completed_serial(), 2);
        assert_eq!(renderer.last_gpu_time(), None);
        for (i, (start, end)) in [
            (0., 1.),
            (1., 1.),
            (2., 1.),
            (f64::NAN, 3.),
            (1., f64::INFINITY),
            (1., 1.000_000_000_01),
        ]
        .into_iter()
        .enumerate()
        {
            completion.finish(i as u64 + 3, Status::Completed, start, end);
            assert_eq!(renderer.completed_serial(), i as u64 + 3);
            assert_eq!(renderer.last_gpu_time(), None);
        }
        completion.finish(7, Status::Completed, 4., 4.75);
        assert_eq!(renderer.last_gpu_time(), None);
        completion.finish(10, Status::Completed, 5., 5.5);
        completion.finish(9, Status::Completed, 4., 4.75);
        assert_eq!(renderer.completed_serial(), 10);
        assert_eq!(renderer.last_gpu_time(), Some(Duration::from_millis(500)));
    }

    /// The writer of frame 17 reuses the slot of frame 1 and stops between
    /// its stores: a reader asking for frame 1 must not get frame 17's
    /// time.
    #[test]
    fn a_reader_never_gets_another_frames_time_while_the_writer_pauses() {
        let ring = Presented::default();
        ring.publish(1, 100.0);
        assert_eq!(ring.get(1), Some(100.0));
        let mut seen = Vec::new();
        ring.publish_with(17, 117.0, |step| {
            seen.push((step, ring.get(1), ring.get(17)));
        });
        assert_eq!(seen.len(), 3);
        for (step, one, seventeen) in seen {
            assert!(
                one.is_none() || one == Some(100.0),
                "{step:?}: frame 1 read {one:?}"
            );
            assert!(
                seventeen.is_none() || seventeen == Some(117.0),
                "{step:?}: frame 17 read {seventeen:?}"
            );
        }
        assert_eq!(ring.get(17), Some(117.0));
        assert_eq!(ring.get(1), None, "frame 1 was replaced");
    }

    /// A writer cycles frames through the ring while readers ask for every
    /// serial: any time a reader gets is the one the writer published for
    /// that serial.
    #[test]
    fn readers_only_see_published_pairs_under_a_cycling_writer() {
        const LAST: u64 = 200_000;

        // the time the writer publishes for a frame: unique per serial
        let time_of = |serial: u64| 1000.0 + f64::from(u32::try_from(serial).unwrap_or(0)) * 0.25;
        let ring = Presented::default();
        let newest = AtomicU64::new(0);
        std::thread::scope(|scope| {
            for _ in 0..3 {
                scope.spawn(|| {
                    loop {
                        let last = newest.load(Ordering::Acquire);
                        for serial in last.saturating_sub(63)..=last {
                            if let Some(seconds) = ring.get(serial) {
                                assert_eq!(seconds, time_of(serial), "frame {serial}");
                            }
                        }
                        if last == LAST {
                            assert_eq!(ring.get(last), Some(time_of(last)));
                            break;
                        }
                    }
                });
            }
            for serial in 1..=LAST {
                ring.publish(serial, time_of(serial));
                newest.store(serial, Ordering::Release);
            }
        });
    }

    #[test]
    fn a_late_callback_cannot_displace_a_newer_time_in_the_same_slot() {
        let ring = Presented::default();
        ring.publish(17, 17.5);
        ring.publish_with(1, 1.5, |_| panic!("a stale callback acquired the entry"));
        assert_eq!(ring.get(17), Some(17.5));
        assert_eq!(ring.get(1), None);
    }

    #[test]
    fn a_dropped_drawable_is_distinct_from_missing_feedback() {
        let ring = Presented::default();
        assert!(!ring.was_dropped(0));
        ring.publish(1, 2.5);
        assert!(!ring.was_dropped(17));
        ring.publish(17, 0.0);
        assert!(ring.was_dropped(17));
        assert_eq!(ring.get(17), None);
        assert_eq!(ring.get(1), Some(2.5));
        ring.publish(2, 0.0);
        ring.publish(1, 0.0);
        assert!(ring.was_dropped(2));
        assert!(ring.was_dropped(17));
        assert!(!ring.was_dropped(1));
        assert!(!ring.was_dropped(18));
        ring.publish(18, 3.0);
        ring.publish(3, 0.0);
        assert!(!ring.was_dropped(18));
    }

    #[test]
    fn a_reported_drop_keeps_the_frame_intact_for_resubmission() {
        use crate::arena::Arena;
        use crate::atlas::Atlas;
        use crate::color::{Palette, Rgba};
        use crate::frame::{Frame, Slot};
        use crate::geom::{Scale, Size};
        use crate::metal::{MetalBlocks, MetalRenderer, Present, Target};
        use std::sync::Arc;

        let Some(device) = MetalRenderer::system_device() else {
            eprintln!("skipped: no Metal device");
            return;
        };
        let blocks = Arc::new(MetalBlocks::new(device.clone()));
        let arena = Arena::new(blocks.clone(), 256);
        let mut renderer = MetalRenderer::new(device, arena, blocks, Atlas::default()).unwrap();
        renderer.track_presentation(true);
        let mut target = renderer.create_offscreen(1, 1).unwrap();
        let mut submit = |renderer: &mut MetalRenderer, frame: &Frame| {
            let stats = renderer.render_to(
                frame,
                &Palette::default(),
                Target::Offscreen(&mut target),
                Present::Now,
            );
            assert!(!stats.skipped);
            target.read().unwrap();
            renderer.submitted_serial()
        };
        let mut frame = Frame::new();
        frame.begin(Size::new(1.0, 1.0), Scale(1.0), Rgba::TRANSPARENT);
        frame.slot(Slot::default());
        let first = submit(&mut renderer, &frame);
        // inject the drawable callback that an offscreen draw never gets.
        renderer.completion.ring.publish(first, 0.0);
        assert!(!renderer.reuse_frame(&mut frame));
        assert_eq!(frame.slots().len(), 1);
        assert!(submit(&mut renderer, &frame) > first);
        assert!(renderer.reuse_frame(&mut frame));
        assert_eq!(frame.slots(), []);
    }

    #[test]
    fn a_time_of_zero_is_absent() {
        let ring = Presented::default();
        ring.publish(5, 0.0);
        ring.publish(5, -1.0);
        assert_eq!(ring.get(5), None);
        ring.publish(5, 2.5);
        assert_eq!(ring.get(5), Some(2.5));
        // a later dropped frame in the same entry leaves the earlier time
        ring.publish(21, 0.0);
        assert_eq!(ring.get(21), None);
        assert_eq!(ring.get(5), Some(2.5));
        assert_eq!(ring.get(0), None);
    }
}
