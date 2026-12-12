//! The presented times of the latest frames, written by a drawable's
//! presented handler (a Metal thread) and read by the UI thread.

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

/// One entry: a sequence number guarding a (serial, time) pair.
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
struct Entry {
    seq: AtomicU64,
    serial: AtomicU64,
    bits: AtomicU64,
}

/// Reads that retry while a writer holds an entry, before giving up: a
/// presented time is a latency sample, and a missing one is allowed.
const READ_ATTEMPTS: usize = 4;

#[derive(Default)]
pub(super) struct Presented {
    entries: [Entry; RING],
}

impl Presented {
    /// Records that frame `serial` reached the screen at `seconds`. A time
    /// that is not positive (the system dropped the frame, or it is not
    /// presented yet) records nothing: such a frame reports no time.
    pub(super) fn publish(&self, serial: u64, seconds: f64) {
        self.publish_with(serial, seconds, |_| {});
    }

    /// [`Presented::publish`], calling `pause` between its stores.
    pub(super) fn publish_with(&self, serial: u64, seconds: f64, mut pause: impl FnMut(Step)) {
        if seconds <= 0.0 || serial == 0 {
            return;
        }
        let entry = &self.entries[index(serial)];
        // two presented handlers of frames 16 apart may meet here: the
        // second waits for the first to unlock
        let sequence = loop {
            let current = entry.seq.load(Ordering::Relaxed);
            if current.is_multiple_of(2)
                && entry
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
        entry.serial.store(serial, Ordering::Relaxed);
        pause(Step::SerialStored);
        entry.bits.store(seconds.to_bits(), Ordering::Relaxed);
        pause(Step::TimeStored);
        entry.seq.store(sequence + 2, Ordering::Release);
    }

    /// When frame `serial` was presented, in seconds, if it is still
    /// remembered and was presented. Never another frame's time.
    pub(super) fn get(&self, serial: u64) -> Option<f64> {
        if serial == 0 {
            return None;
        }
        let entry = &self.entries[index(serial)];
        for _ in 0..READ_ATTEMPTS {
            let before = entry.seq.load(Ordering::Acquire);
            if before % 2 == 1 {
                std::hint::spin_loop();
                continue;
            }
            let found = entry.serial.load(Ordering::Relaxed);
            let seconds = f64::from_bits(entry.bits.load(Ordering::Relaxed));
            fence(Ordering::Acquire);
            if entry.seq.load(Ordering::Relaxed) != before {
                continue;
            }
            // a stable pair: it is frame `serial`'s or another frame's
            return (found == serial && seconds > 0.0).then_some(seconds);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        use std::sync::atomic::AtomicBool;

        // the time the writer publishes for a frame: unique per serial
        let time_of = |serial: u64| 1000.0 + f64::from(u32::try_from(serial).unwrap_or(0)) * 0.25;
        let ring = Presented::default();
        let done = AtomicBool::new(false);
        let found = AtomicU64::new(0);
        std::thread::scope(|scope| {
            for _ in 0..3 {
                scope.spawn(|| {
                    while !done.load(Ordering::Relaxed) {
                        for serial in 1..=64u64 {
                            if let Some(seconds) = ring.get(serial) {
                                assert_eq!(seconds, time_of(serial), "frame {serial}");
                                found.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    }
                });
            }
            for serial in 1..=200_000u64 {
                ring.publish(serial % 64 + 1, time_of(serial % 64 + 1));
            }
            done.store(true, Ordering::Relaxed);
        });
        assert!(found.load(Ordering::Relaxed) > 0, "no reader ever hit");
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
