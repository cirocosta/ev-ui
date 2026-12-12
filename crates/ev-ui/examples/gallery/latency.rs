//! The latency run (`--latency`): scroll-wheel events made through the
//! operating system's event machinery, 120 a second, drive the feed, and
//! the run reports how long each took from its OS timestamp to the screen,
//! and how many frames reached the screen later than the others did.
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
//! times that became known. A frame is late when it reached the screen
//! more than half a refresh after the median of (presented time minus
//! target) of the run: the median is how far behind its target a frame
//! normally lands with that configuration, so a late frame is one that
//! missed a refresh it could have made.
//!
//! Usage: `gallery --latency [--lead-ms=none|N] [--drawables=2|3]`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use ev_host::Time;
use ev_host::mac::ScrollInjector;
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
    input: Option<Time>,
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
    interval: u64,
    /// The render phase of each counted frame, nanoseconds.
    render: Vec<u64>,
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
            interval: 0,
            render: Vec::with_capacity(2048),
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

    fn finish(&mut self) -> ! {
        let from = self.counted_from.unwrap_or(0);
        let counted: Vec<Rec> = self.recs[from..]
            .iter()
            .copied()
            .filter(|r| r.shown.is_some())
            .collect();
        let ns = |t: Time| i64::try_from(t.as_nanos()).unwrap_or(0);
        let mut behind: Vec<i64> = counted
            .iter()
            .filter_map(|r| Some(ns(r.shown?) - ns(r.target)))
            .collect();
        behind.sort_unstable();
        let typical = behind.get(behind.len() / 2).copied().unwrap_or(0);
        let interval = i64::try_from(self.interval).unwrap_or(0);
        let late = behind
            .iter()
            .filter(|&&b| b > typical + interval / 2)
            .count();
        let mut latencies: Vec<i64> = counted
            .iter()
            .filter_map(|r| Some(ns(r.shown?) - ns(r.input?)))
            .collect();
        latencies.sort_unstable();
        let pick = |v: &[i64], p: usize| {
            if v.is_empty() {
                0.0
            } else {
                v[(v.len() - 1) * p / 100] as f64 / 1e6
            }
        };
        self.render.sort_unstable();
        let render = self.render.get(self.render.len() / 2).copied().unwrap_or(0) as f64 / 1e6;
        println!(
            "{:<26} events {:>3}  input-to-present ms p50/p95/max {:.1}/{:.1}/{:.1}  late frames {late} of {}  behind target {:.1} ms  render phase p50 {render:.1} ms",
            self.label,
            latencies.len(),
            pick(&latencies, 50),
            pick(&latencies, 95),
            pick(&latencies, 100),
            behind.len(),
            typical as f64 / 1e6,
        );
        std::process::exit(i32::from(latencies.is_empty()));
    }
}

impl Script for LatencyRun {
    fn frame(&mut self, g: &mut Gallery, ui: &mut Ui, _sample: Option<&FrameSample>) {
        let n = self.recs.len();
        self.interval = ui.frame_time().interval;
        if let Some(last) = self.recs.last_mut() {
            last.input = ui.stats().oldest_input;
        }
        self.recs.push(Rec {
            target: ui.frame_time().target,
            input: None,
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
                if self.counted_from.is_some() {
                    self.render.push(ui.stats().phases.render);
                }
                if posted >= EVENTS {
                    // frames only come with input: the last ones need a
                    // few more to report their presented times
                    ui.request_frame_at(ui.frame_time().now + Duration::from_millis(20));
                    let tail = self.recs.len() - self.counted_from.unwrap_or(0);
                    if tail > (EVENTS - WARM) as usize + 2 * DEPTH {
                        self.finish();
                    }
                }
                if self
                    .started
                    .is_some_and(|s| s.elapsed() > Duration::from_secs(12))
                {
                    self.finish();
                }
            }
        }
    }
}
