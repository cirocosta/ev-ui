//! Input-to-present latency: how long from an input event's OS timestamp
//! to the moment the frame that showed it reached the screen.
//!
//! Contract: the driver registers each presented frame together with the
//! oldest input it showed ([`LatencyRing::submit`]) and asks the presenter
//! for the presented time of the pending frames every frame
//! ([`LatencyRing::poll`]), because the system reports it a refresh or two
//! after the frame was submitted. Samples go into a ring of the last
//! [`SAMPLES`]; [`LatencyRing::summary`] sorts a copy on the stack. Nothing
//! here allocates.
//!
//! Limits: a frame that the system dropped never reports a time and its
//! sample is lost; at most [`PENDING`] frames wait for their time.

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

/// A presented frame that waits for its time.
#[derive(Copy, Clone, Default)]
struct Pending {
    /// The presenter's serial for the frame; zero for an empty entry.
    serial: u64,
    input: u64,
}

/// The rolling window of input-to-present samples, in nanoseconds.
pub(crate) struct LatencyRing {
    ring: [u64; SAMPLES],
    len: usize,
    next: usize,
    pending: [Pending; PENDING],
    next_pending: usize,
}

impl LatencyRing {
    pub fn new() -> Self {
        Self {
            ring: [0; SAMPLES],
            len: 0,
            next: 0,
            pending: [Pending::default(); PENDING],
            next_pending: 0,
        }
    }

    /// Forgets the samples and the frames that wait, for a new
    /// measurement.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Registers the frame `serial`, which showed `input` (the oldest
    /// input event it consumed). A frame with no input has no latency.
    pub fn submit(&mut self, serial: u64, input: Option<Time>) {
        let Some(input) = input.filter(|_| serial != 0) else {
            return;
        };
        self.pending[self.next_pending] = Pending {
            serial,
            input: input.as_nanos(),
        };
        self.next_pending = (self.next_pending + 1) % PENDING;
    }

    /// Turns the frames whose presented time is known into samples.
    pub fn poll(&mut self, presented: impl Fn(u64) -> Option<Time>) {
        for k in 0..PENDING {
            let entry = self.pending[k];
            if entry.serial == 0 {
                continue;
            }
            if let Some(at) = presented(entry.serial) {
                self.pending[k].serial = 0;
                self.ring[self.next] = at.as_nanos().saturating_sub(entry.input);
                self.next = (self.next + 1) % SAMPLES;
                self.len = (self.len + 1).min(SAMPLES);
            }
        }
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
        ring.submit(1, Some(ns(1_000)));
        ring.submit(2, None);
        ring.poll(|_| None);
        assert_eq!(ring.summary().samples, 0);
        ring.poll(|serial| (serial == 1).then(|| ns(9_000)));
        let l = ring.summary();
        assert_eq!(
            (l.samples, l.p50, l.max),
            (1, Duration::from_nanos(8_000), l.p50)
        );
        // a sample is taken once
        ring.poll(|_| Some(ns(50_000)));
        assert_eq!(ring.summary().samples, 1);
    }

    #[test]
    fn percentiles_of_a_full_window_ignore_the_oldest_samples() {
        let mut ring = LatencyRing::new();
        for i in 0..(SAMPLES as u64 + 100) {
            ring.submit(i + 1, Some(ns(0)));
            ring.poll(|serial| Some(ns(serial * 1_000)));
        }
        let l = ring.summary();
        assert_eq!(l.samples as usize, SAMPLES);
        // the window holds serials 101..=356
        assert_eq!(l.max, Duration::from_micros(356));
        assert_eq!(l.p50, Duration::from_micros(228));
        assert_eq!(l.p95, Duration::from_micros(343));
    }
}
