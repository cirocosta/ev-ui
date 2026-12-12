//! A third drawable can hide an extra queued refresh from acquisition
//! timing. Look at when consecutive frames actually reached the display.

use crate::{FrameTime, Time};

#[derive(Clone, Copy, Default)]
enum State {
    #[default]
    Ready,
    Late,
    // a compositor that always takes this long must not halve our rate.
    Drained,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Feedback {
    // at most three drawables, plus one tick for callback delivery. keep
    // actual layer serials because captures can consume serials too.
    history: [(Time, u64); 4],
    interval: u64,
    state: State,
}

impl Feedback {
    /// Whether to give the display one tick to drain. Missing and dropped
    /// receipts provide no evidence of a full queue.
    pub(super) fn observe(
        &mut self,
        frame: FrameTime,
        serial: u64,
        presented_at: impl FnOnce(u64) -> Option<Time>,
    ) -> bool {
        let (last, previous) = self.history[3];
        let step = frame.target.as_nanos().saturating_sub(last.as_nanos());
        let tolerance = frame.interval / 100;
        if serial <= previous
            || self.interval.abs_diff(frame.interval) > tolerance
            || step.abs_diff(frame.interval) > tolerance
        {
            // after a discontinuity only use targets on the new cadence.
            self.history = [(Time::default(), 0); 4];
            self.interval = frame.interval;
            if matches!(self.state, State::Late) {
                self.state = State::Ready;
            }
        }
        let (target, probe) = self.history[0];
        self.history.rotate_left(1);
        self.history[3] = (frame.target, serial);
        if probe == 0 {
            return false;
        }
        let Some(shown) = presented_at(probe) else {
            if matches!(self.state, State::Late) {
                self.state = State::Ready;
            }
            return false;
        };
        // compare against the original link target, not dispatch time.
        // a late latch changes the latter by most of a refresh.
        let lag = shown.as_nanos().saturating_sub(target.as_nanos());
        if lag <= self.interval + self.interval / 2 {
            self.state = State::Ready;
            return false;
        }
        match self.state {
            State::Ready => self.state = State::Late,
            State::Late => {
                self.state = State::Drained;
                return true;
            }
            State::Drained => {}
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // simulate four callbacks of delivery latency. a capture also advances
    // the serial in every interval, without ever acquiring a drawable.
    fn run(periods: &[u64], delay: impl Fn(usize) -> Option<u64>) -> Vec<usize> {
        let mut feedback = Feedback::default();
        let mut targets = Vec::new();
        let mut claims = Vec::new();
        let mut now = Time::from_nanos(1_000_000_000);
        for (tick, &interval) in periods.iter().enumerate() {
            let target = Time::from_nanos(now.as_nanos() + interval);
            let frame = FrameTime::new(now, target, interval);
            let serial = u64::try_from(tick).unwrap() * 2 + 1;
            targets.push(target);
            if feedback.observe(frame, serial, |id| {
                assert!(tick >= 4);
                assert_eq!(id, serial - 8);
                let index = tick - 4;
                delay(index).map(|cycles| {
                    Time::from_nanos(targets[index].as_nanos() + periods[index] * cycles)
                })
            }) {
                claims.push(tick);
            }
            now = target;
        }
        claims
    }

    #[test]
    fn recover_only_after_adjacent_positive_late_receipts() {
        let frames = [16_666_667; 64];
        for healthy in [Some(1), None] {
            let delay = |i| if i % 4 == 0 { Some(2) } else { healthy };
            assert_eq!(run(&frames, delay), []);
        }
        assert_eq!(run(&frames, |_| Some(2)), [5]);
        let delay = |i| Some(if (10..20).contains(&i) { 1 } else { 2 });
        assert_eq!(run(&frames, delay), [5, 25]);
    }

    #[test]
    fn split_feedback_on_a_refresh_change() {
        let mut frames = [16_666_667; 24];
        frames[5..].fill(8_333_333);
        assert_eq!(run(&frames, |_| Some(2)), [10]);
        // a continuously changing cadence cannot prove a backed-up queue.
        for (i, frame) in frames.iter_mut().enumerate() {
            if i % 2 == 0 {
                *frame = 16_666_667;
            } else {
                *frame = 8_333_333;
            }
        }
        assert_eq!(run(&frames, |_| Some(2)), []);
    }
}
