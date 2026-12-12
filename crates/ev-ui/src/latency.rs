//! input-to-present latency runs from the oldest event's OS timestamp
//! to the moment the frame that showed it reached the screen.
//!
//! keep up to eight unresolved submissions in order. the driver polls
//! during normal frames or on demand, without scheduling more work.
//! counts cover the measurement span. only the last 256 presentation
//! times contribute to the rolling summary, sorted on the stack.

use std::time::Duration;

use ev_host::Time;

/// How many samples the rolling window keeps.
pub const SAMPLES: usize = 256;
/// How many presented frames can wait for their presented time.
pub const PENDING: usize = 8;

/// A summary of the rolling window.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Latency {
    /// How many samples the summary covers, at most [`SAMPLES`].
    pub samples: u32,
    /// The median.
    pub p50: Duration,
    /// The 95th percentile.
    pub p95: Duration,
    /// The largest.
    pub max: Duration,
}

/// outcomes of submissions carrying timestamped input since the last
/// [reset](crate::Driver::reset_latency). frames without a new submission
/// serial do not enter these counts. several events can share one frame.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct LatencyCounts {
    /// collected display times, including samples outside [`Latency`].
    pub presented: u64,
    /// explicit drop reports. missing feedback alone never counts as a drop.
    pub dropped: u64,
    /// oldest unresolved submissions displaced at capacity. later reports
    /// for these serials no longer count.
    pub evicted: u64,
    /// submissions still awaiting feedback, at most eight. unsupported
    /// feedback and offscreen draws can remain here until eviction.
    pub pending: usize,
}

impl LatencyCounts {
    /// total submissions carrying timestamped input in this span.
    pub fn submitted(self) -> u64 {
        self.presented + self.dropped + self.evicted + self.pending as u64
    }
}

/// a submitted frame awaiting a presentation report.
#[derive(Copy, Clone, Default)]
struct Pending {
    serial: u64,
    input: u64,
}

/// The rolling window of input-to-present samples, in nanoseconds.
pub(crate) struct LatencyRing {
    ring: [u64; SAMPLES],
    len: usize,
    next: usize,
    // the spare slot lets a new report arrive before we evict anything.
    pending: [Pending; PENDING + 1],
    pub counts: LatencyCounts,
}

impl LatencyRing {
    pub fn new() -> Self {
        Self {
            ring: [0; SAMPLES],
            len: 0,
            next: 0,
            pending: [Pending::default(); PENDING + 1],
            counts: LatencyCounts::default(),
        }
    }

    /// reset the measurement without clearing unused storage.
    pub fn reset(&mut self) {
        self.len = 0;
        self.next = 0;
        self.counts = LatencyCounts::default();
    }

    /// collect older reports before admitting a new input. an immediate
    /// report needs no slot, even if all eight older inputs are unresolved.
    pub fn poll(
        &mut self,
        submitted: Option<(u64, Time)>,
        presented: impl Fn(u64) -> Option<Time>,
        dropped: impl Fn(u64) -> bool,
    ) {
        let mut waiting = self.counts.pending;
        if let Some((serial, input)) = submitted {
            self.pending[waiting] = Pending {
                serial,
                input: input.as_nanos(),
            };
            waiting += 1;
        } else if waiting == 0 {
            return;
        }

        let mut kept = 0;
        for i in 0..waiting {
            let entry = self.pending[i];
            if let Some(at) = presented(entry.serial) {
                self.ring[self.next] = at.as_nanos().saturating_sub(entry.input);
                self.next = (self.next + 1) % SAMPLES;
                self.len = (self.len + 1).min(SAMPLES);
                self.counts.presented += 1;
            } else if dropped(entry.serial) {
                self.counts.dropped += 1;
            } else {
                self.pending[kept] = entry;
                kept += 1;
            }
        }
        if kept > PENDING {
            self.pending.copy_within(1.., 0);
            self.counts.evicted += 1;
            kept -= 1;
        }
        self.counts.pending = kept;
    }

    /// The percentiles of the window; zeros when it is empty.
    pub fn summary(&self) -> Latency {
        if self.len == 0 {
            return Latency::default();
        }
        let mut sorted = [0u64; SAMPLES];
        let sorted = &mut sorted[..self.len];
        sorted.copy_from_slice(&self.ring[..self.len]);
        sorted.sort_unstable();
        let at = |percent: usize| Duration::from_nanos(sorted[(self.len - 1) * percent / 100]);
        Latency {
            samples: u32::try_from(self.len).unwrap_or(u32::MAX),
            p50: at(50),
            p95: at(95),
            max: at(100),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ns(n: u64) -> Time {
        Time::from_nanos(n)
    }

    #[test]
    fn a_frame_becomes_a_sample_once_its_time_is_known() {
        let mut ring = LatencyRing::new();
        ring.poll(Some((1, ns(1_000))), |_| None, |_| false);
        assert_eq!(ring.summary().samples, 0);
        ring.poll(None, |serial| (serial == 1).then(|| ns(9_000)), |_| false);
        let l = ring.summary();
        assert_eq!(
            (l.samples, l.p50, l.max),
            (1, Duration::from_nanos(8_000), l.p50)
        );
        // a sample is taken once
        ring.poll(None, |_| panic!("no pending frames"), |_| unreachable!());
        assert_eq!(ring.summary().samples, 1);
    }

    #[test]
    fn only_nine_unresolved_inputs_can_force_an_eviction() {
        let mut ring = LatencyRing::new();
        let input = |serial| Some((serial, ns(serial)));
        for serial in 1..=8 {
            ring.poll(input(serial), |_| None, |_| false);
        }
        ring.poll(input(9), |s| (s == 9).then(|| ns(100)), |_| false);
        ring.poll(input(10), |_| None, |s| s == 10);
        assert_eq!(
            ring.counts,
            LatencyCounts {
                presented: 1,
                dropped: 1,
                pending: 8,
                evicted: 0
            }
        );

        // free two slots in the middle and reuse both before evicting.
        ring.poll(input(11), |s| (s == 4).then(|| ns(100)), |s| s == 7);
        ring.poll(input(12), |_| None, |_| false);
        assert_eq!(ring.counts.evicted, 0);
        ring.poll(input(13), |_| None, |_| false);
        assert_eq!(
            ring.counts,
            LatencyCounts {
                presented: 2,
                dropped: 2,
                pending: 8,
                evicted: 1
            }
        );

        // a late report for serial 1 must not reenter the sample window.
        ring.poll(None, |_| Some(ns(100)), |_| unreachable!());
        assert_eq!(ring.counts.submitted(), 13);
        assert_eq!(ring.counts.presented, 10);
        assert_eq!(ring.counts.pending, 0);
        assert_eq!(ring.summary().max, Duration::from_nanos(98));
    }

    #[test]
    fn percentiles_of_a_full_window_ignore_the_oldest_samples() {
        let mut ring = LatencyRing::new();
        for i in 0..(SAMPLES as u64 + 100) {
            ring.poll(
                Some((i + 1, ns(0))),
                |serial| Some(ns(serial * 1_000)),
                |_| false,
            );
        }
        let l = ring.summary();
        assert_eq!(ring.counts.presented, SAMPLES as u64 + 100);
        assert_eq!(l.samples as usize, SAMPLES);
        // the window holds serials 101..=356
        assert_eq!(l.max, Duration::from_micros(356));
        assert_eq!(l.p50, Duration::from_micros(228));
        assert_eq!(l.p95, Duration::from_micros(343));
    }
}
