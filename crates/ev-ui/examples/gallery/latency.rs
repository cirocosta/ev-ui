//! The latency run (`--latency`): scroll-wheel events made through the
//! operating system's event machinery, 120 a second, drive the feed, and
//! the run reports the oldest routed input to known presentation, receipt
//! coverage, and both fixed-reference lateness and median-relative jitter.
//!
//! The events come from a thread (`ScrollInjector`: a `CGEvent` stamped
//! when the thread makes it, handed to the view from the main queue; see
//! its documentation for why it does not go through the window server)
//! once the first rows are prepared. There is one event in every 8.33 ms
//! slot, at a pseudo-random point of the slot (the same sequence in every
//! run), so that over a run the events meet every phase of the display's
//! refresh; at an exact 120 a second the phase would stay where the run
//! began and the numbers would depend on it. The first second of events
//! warms the path and is not counted.
//!
//! Each frame records its refresh target and the oldest input it showed.
//! The presented times arrive later (more with a deeper drawable queue), so
//! every frame looks at the eight frames before the last and takes the
//! times that became known. Count post-warm injection attempts separately
//! from input-bearing draws and known presentation pairs. Drain-only frames
//! can teach the receipt history but do not enter input-driven statistics.
//! For clocked pairs, fixed late means more than 1.5 of that draw's refresh
//! intervals behind its target; relative late means more than half an
//! interval behind the run's median lag. An absent receipt is unobserved,
//! not a confirmed drop or a successfully presented frame.
//!
//! Usage: `gallery --latency [--lead-ms=none|N] [--drawables=2|3]`.

use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use ev_host::mac::ScrollInjector;
use ev_host::{FrameKind, Time};
use ev_ui::Ui;
use ev_ui::surface::Anchor;

use super::app::{FrameSample, Gallery, Script};

/// Events a second.
const RATE: u64 = 120;
/// Events in all, and the first of them that count.
const EVENTS: u32 = 300;
const WARM: u32 = 120;
/// Pixels of each event: 2,000 px/s at 120 events a second.
const STEP: i32 = 17;
/// How many frames back a presented time is looked for.
const DEPTH: usize = 8;

/// What a frame was, judged when its presented time is known.
#[derive(Copy, Clone)]
struct Rec {
    target: Time,
    /// The clock interval, when the target comes from a real clock frame.
    interval: Option<NonZeroU64>,
    input: Option<Time>,
    render_ns: u64,
    /// When the frame reached the screen, once known.
    shown: Option<Time>,
}

enum Stage {
    Boot { settled: u32 },
    Run,
}

/// The run, as a script of the gallery.
pub struct LatencyRun {
    label: String,
    go: Arc<AtomicBool>,
    posted: Arc<AtomicU32>,
    stage: Stage,
    recs: Vec<Rec>,
    /// Frame index at which the counted events began.
    counted_from: Option<usize>,
    started: Option<Instant>,
}

/// A xorshift sequence: the same offsets in every run.
fn offsets() -> impl Iterator<Item = u64> {
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    std::iter::repeat_with(move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    })
}

impl LatencyRun {
    /// A run labelled `label`; starts the injector thread, which waits
    /// for the script to say go. Call it on the main thread.
    pub fn new(label: String) -> Option<LatencyRun> {
        let injector = ScrollInjector::at_main_display_center()?;
        let go = Arc::new(AtomicBool::new(false));
        let posted = Arc::new(AtomicU32::new(0));
        {
            let (go, posted) = (Arc::clone(&go), Arc::clone(&posted));
            std::thread::spawn(move || {
                while !go.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                let slot = Duration::from_nanos(1_000_000_000 / RATE);
                let t0 = Instant::now() + Duration::from_millis(50);
                let mut random = offsets();
                for k in 0..EVENTS {
                    let jitter =
                        random.next().unwrap_or(0) % u64::try_from(slot.as_nanos()).unwrap_or(1);
                    let due = t0 + slot * k + Duration::from_nanos(jitter);
                    // sleep most of the way, spin the rest
                    while let Some(left) = due.checked_duration_since(Instant::now()) {
                        if left > Duration::from_micros(500) {
                            std::thread::sleep(left.saturating_sub(Duration::from_micros(400)));
                        } else {
                            std::hint::spin_loop();
                        }
                    }
                    injector.scroll(STEP);
                    posted.store(k + 1, Ordering::Release);
                }
            });
        }
        Some(LatencyRun {
            label,
            go,
            posted,
            stage: Stage::Boot { settled: 0 },
            recs: Vec::with_capacity(8192),
            counted_from: None,
            started: None,
        })
    }

    /// Takes the presented times that became known.
    fn learn(&mut self, ui: &Ui, n: usize) {
        for (k, shown) in ui.stats().presented.iter().enumerate() {
            let Some(f) = n.checked_sub(2 + k) else {
                break;
            };
            if let (Some(at), None) = (shown, self.recs[f].shown) {
                self.recs[f].shown = Some(*at);
            }
        }
    }

    fn finish(&mut self, timed_out: bool) -> ! {
        let from = self.counted_from.unwrap_or(self.recs.len());
        let posted = self.posted.load(Ordering::Acquire).saturating_sub(WARM);
        let (line, count) = report(&self.label, &self.recs[from..], posted, timed_out);
        println!("{line}");
        std::process::exit(i32::from(count == 0));
    }
}

fn milliseconds(value: Option<i128>) -> String {
    value.map_or_else(|| "n/a".into(), |ns| format!("{:.1}", ns as f64 / 1e6))
}

fn report(label: &str, recs: &[Rec], posted: u32, timed_out: bool) -> (String, usize) {
    let mut attempts = 0;
    let mut latencies = Vec::new();
    let mut behind = Vec::new();
    let mut render = Vec::new();
    let ns = |t: Time| i128::from(t.as_nanos());
    for r in recs {
        let Some(input) = r.input else { continue };
        attempts += 1;
        render.push(i128::from(r.render_ns));
        if let Some(shown) = r.shown {
            latencies.push(ns(shown) - ns(input));
            if let Some(interval) = r.interval {
                behind.push((ns(shown) - ns(r.target), i128::from(interval.get())));
            }
        }
    }
    behind.sort_unstable_by_key(|&(lag, _)| lag);
    latencies.sort_unstable();
    render.sort_unstable();
    let typical = behind.get(behind.len() / 2).map(|&(lag, _)| lag);
    let fixed_late = behind
        .iter()
        .filter(|&&(lag, interval)| lag > interval + interval / 2)
        .count();
    let relative_late = behind
        .iter()
        .filter(|&&(lag, interval)| typical.is_some_and(|median| lag > median + interval / 2))
        .count();
    let pick = |p: usize| {
        milliseconds(
            latencies
                .len()
                .checked_sub(1)
                .map(|last| latencies[last * p / 100]),
        )
    };
    let known = latencies.len();
    let line = format!(
        "{label} ({})  post-warm injections {posted}/{}  input-bearing draws {attempts}  known pairs {known}  unobserved {}\n  oldest input-to-present ms p50/p95/max {}/{}/{}  fixed late {fixed_late}/{}  median-relative late {relative_late}/{}  behind clock target median {} ms  input-bearing render median {} ms",
        if timed_out { "timed out" } else { "finished" },
        EVENTS - WARM,
        attempts - known,
        pick(50),
        pick(95),
        pick(100),
        behind.len(),
        behind.len(),
        milliseconds(typical),
        milliseconds(render.get(render.len() / 2).copied()),
    );
    (line, known)
}

impl Script for LatencyRun {
    fn frame(&mut self, g: &mut Gallery, ui: &mut Ui, _sample: Option<&FrameSample>) {
        let n = self.recs.len();
        if let Some(last) = self.recs.last_mut() {
            last.input = ui.stats().oldest_input;
            last.render_ns = ui.stats().phases.render;
        }
        let frame = ui.frame_time();
        self.recs.push(Rec {
            target: frame.target,
            interval: if frame.kind == FrameKind::Clock {
                NonZeroU64::new(frame.interval)
            } else {
                None
            },
            input: None,
            render_ns: 0,
            shown: None,
        });
        self.learn(ui, n);
        match self.stage {
            Stage::Boot { settled } => {
                ui.request_frame();
                let (_, placeholders) = g.feed_counts();
                let ready = ui.stats().frames > 10 && placeholders == 0;
                self.stage = Stage::Boot {
                    settled: if ready { settled + 1 } else { 0 },
                };
                if settled >= 30 {
                    g.freeze_status(true);
                    g.feed().surface_mut().scroll_to(Anchor::Tail);
                    self.go.store(true, Ordering::Release);
                    self.started = Some(Instant::now());
                    self.stage = Stage::Run;
                }
            }
            Stage::Run => {
                let posted = self.posted.load(Ordering::Acquire);
                if self.counted_from.is_none() && posted >= WARM {
                    self.counted_from = Some(n);
                }
                if posted >= EVENTS {
                    // frames only come with input: the last ones need a
                    // few more to report their presented times
                    ui.request_frame_at(ui.frame_time().now + Duration::from_millis(20));
                    let tail = self.recs.len() - self.counted_from.unwrap_or(0);
                    if tail > (EVENTS - WARM) as usize + 2 * DEPTH {
                        self.finish(false);
                    }
                }
                if self
                    .started
                    .is_some_and(|s| s.elapsed() > Duration::from_secs(12))
                {
                    self.finish(true);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INTERVAL: u64 = 8_333_333;

    fn input_draw(lag: u64, interval: Option<u64>) -> Rec {
        let target = 1_000_000_000;
        Rec {
            target: Time::from_nanos(target),
            interval: interval.and_then(NonZeroU64::new),
            input: Some(Time::from_nanos(target - INTERVAL)),
            render_ns: 1_000_000,
            shown: Some(Time::from_nanos(target + lag)),
        }
    }

    #[test]
    fn uniform_extra_refresh_is_not_hidden_by_median_relative_jitter() {
        let (healthy, _) = report(
            "synthetic",
            &[input_draw(INTERVAL, Some(INTERVAL)); 4],
            4,
            false,
        );
        let (late, _) = report(
            "synthetic",
            &[input_draw(2 * INTERVAL, Some(INTERVAL)); 4],
            4,
            false,
        );
        assert!(
            healthy.contains("fixed late 0/4  median-relative late 0/4"),
            "{healthy}"
        );
        assert!(
            late.contains("fixed late 4/4  median-relative late 0/4"),
            "{late}"
        );
        assert!(
            healthy.contains("behind clock target median 8.3 ms"),
            "{healthy}"
        );
        assert!(
            late.contains("behind clock target median 16.7 ms"),
            "{late}"
        );
    }

    #[test]
    fn missing_receipt_and_drain_do_not_become_events_or_latency_samples() {
        let input = input_draw(INTERVAL, Some(INTERVAL));
        let mut missing = input_draw(3 * INTERVAL, Some(INTERVAL));
        missing.shown = None;
        let mut drain = input_draw(20 * INTERVAL, Some(INTERVAL));
        drain.input = None;
        drain.render_ns = 100_000_000;
        let (text, count) = report("synthetic", &[input, input, missing, drain], 5, false);
        assert_eq!(count, 2);
        assert!(
            text.contains(
                "post-warm injections 5/180  input-bearing draws 3  known pairs 2  unobserved 1"
            ),
            "{text}"
        );
        assert!(
            text.contains("fixed late 0/2  median-relative late 0/2"),
            "{text}"
        );
        assert!(
            text.contains("input-bearing render median 1.0 ms"),
            "{text}"
        );
    }

    #[test]
    fn latency_percentile_can_improve_when_slowest_receipt_is_missing() {
        let mut rows = [
            input_draw(INTERVAL, Some(INTERVAL)),
            input_draw(2 * INTERVAL, Some(INTERVAL)),
            input_draw(3 * INTERVAL, Some(INTERVAL)),
            input_draw(4 * INTERVAL, Some(INTERVAL)),
        ];
        let (complete, _) = report("synthetic", &rows, 4, false);
        rows[3].shown = None;
        let (partial, _) = report("synthetic", &rows, 4, false);
        assert!(
            complete.contains("known pairs 4  unobserved 0"),
            "{complete}"
        );
        assert!(partial.contains("known pairs 3  unobserved 1"), "{partial}");
        assert!(
            complete.contains("p50/p95/max 25.0/33.3/41.7"),
            "{complete}"
        );
        assert!(partial.contains("p50/p95/max 25.0/25.0/33.3"), "{partial}");
    }

    #[test]
    fn two_injections_can_share_one_presented_draw() {
        let (text, count) = report(
            "synthetic",
            &[input_draw(INTERVAL, Some(INTERVAL))],
            2,
            false,
        );
        assert_eq!(count, 1);
        assert!(
            text.contains("post-warm injections 2/180  input-bearing draws 1  known pairs 1"),
            "{text}"
        );
    }

    #[test]
    fn fixed_verdict_uses_each_clock_interval_and_excludes_estimates() {
        let rows = [
            input_draw(INTERVAL + INTERVAL / 2, Some(INTERVAL)), // exactly on threshold
            input_draw(2 * INTERVAL, Some(INTERVAL)),            // late at 120 Hz
            input_draw(2 * INTERVAL, Some(2 * INTERVAL)),        // healthy at 60 Hz
            input_draw(3 * INTERVAL, None),                      // estimated target
        ];
        let (text, count) = report("synthetic", &rows, 4, false);
        assert_eq!(count, 4);
        assert!(text.contains("fixed late 1/3"), "{text}");
    }

    #[test]
    fn empty_or_timed_out_run_does_not_report_zero_latency() {
        let (text, count) = report("synthetic", &[], 0, true);
        assert_eq!(count, 0);
        assert!(text.contains("(timed out)"), "{text}");
        assert!(text.contains("p50/p95/max n/a/n/a/n/a"), "{text}");
    }
}
