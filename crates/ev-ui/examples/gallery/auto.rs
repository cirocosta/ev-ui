//! The scripted run (`--auto`): phases of a few seconds, each steering the
//! application from frame callbacks, with a report per phase.
//!
//! The script is called at the start of every frame with the sample of the
//! frame before (its CPU time, its allocations on the UI thread, the time
//! since the frame before it), so a sample belongs to the phase that was
//! active when that frame was built: the script adds it before it
//! changes phase. Samples go into vectors sized for the longest phase and
//! reused by every phase, so recording one allocates nothing; the
//! allocations of a phase's first two frames are left out of its report.
//!
//! Nothing here sends OS input events: the scripted phases move the views
//! through the application's methods, so there is no input-to-present
//! latency to report; the status bar shows it for a human at the window.

use std::path::PathBuf;
use std::time::Duration;

use ev_ui::host::Time;
use ev_ui::surface::Anchor;
use ev_ui::{Capture, Ui};

use super::app::{FrameSample, Gallery, Script};

/// What a phase does each frame.
#[derive(Copy, Clone, PartialEq, Eq)]
enum Kind {
    Idle,
    Steady,
    Stream,
    Scroll,
    Fling,
    Tabs,
    Fold,
    Sidebar,
    Resize,
}

struct Def {
    name: &'static str,
    kind: Kind,
    seconds: f64,
    /// Frames come from the display clock (not from events), so a frame
    /// that arrives late is a missed refresh.
    continuous: bool,
    /// The phase must not allocate on the UI thread.
    zero_alloc: bool,
}

const PHASES: [Def; 9] = [
    Def {
        name: "idle",
        kind: Kind::Idle,
        seconds: 2.0,
        continuous: false,
        zero_alloc: false,
    },
    Def {
        name: "steady",
        kind: Kind::Steady,
        seconds: 2.5,
        continuous: true,
        zero_alloc: true,
    },
    Def {
        name: "stream",
        kind: Kind::Stream,
        seconds: 2.5,
        continuous: true,
        zero_alloc: false,
    },
    Def {
        name: "scroll 2000 px/s",
        kind: Kind::Scroll,
        seconds: 3.0,
        continuous: true,
        zero_alloc: true,
    },
    Def {
        name: "fling 40000 px/s",
        kind: Kind::Fling,
        seconds: 2.5,
        continuous: true,
        zero_alloc: false,
    },
    Def {
        name: "tab switch 500 ms",
        kind: Kind::Tabs,
        seconds: 3.5,
        continuous: false,
        zero_alloc: false,
    },
    Def {
        name: "fold large group",
        kind: Kind::Fold,
        seconds: 3.5,
        continuous: false,
        zero_alloc: false,
    },
    Def {
        name: "sidebar 3000 px/s",
        kind: Kind::Sidebar,
        seconds: 3.0,
        continuous: true,
        zero_alloc: true,
    },
    Def {
        name: "resize sweep",
        kind: Kind::Resize,
        seconds: 3.0,
        continuous: true,
        zero_alloc: false,
    },
];

/// Capture tags, in the order they are taken.
const SHOTS: [&str; 5] = [
    "01-light",
    "02-dark",
    "03-scroll",
    "04-tab-switch",
    "05-fold-open",
];

#[derive(Default)]
struct Samples {
    cpu: Vec<u64>,
    gpu: Vec<u64>,
    present: Vec<u64>,
    allocs: Vec<u64>,
    placeholders: Vec<u64>,
    missed: u32,
    /// Frame numbers (within the phase) that allocated.
    allocating: Vec<u32>,
    frames: u32,
}

impl Samples {
    /// Empties the vectors and keeps their room, so a phase that starts
    /// allocates nothing the next frame's sample would count.
    fn reset(&mut self) {
        self.cpu.clear();
        self.gpu.clear();
        self.present.clear();
        self.allocs.clear();
        self.placeholders.clear();
        self.allocating.clear();
        self.missed = 0;
        self.frames = 0;
    }

    fn new() -> Samples {
        let room = 4096;
        Samples {
            cpu: Vec::with_capacity(room),
            gpu: Vec::with_capacity(room),
            present: Vec::with_capacity(room),
            allocs: Vec::with_capacity(room),
            placeholders: Vec::with_capacity(room),
            missed: 0,
            allocating: Vec::with_capacity(room),
            frames: 0,
        }
    }
}

enum Stage {
    /// Waiting for the first rows to be prepared.
    Boot {
        settled: u32,
    },
    /// Taking the light and the dark screenshot.
    Shots {
        next: usize,
    },
    Phase,
    Done,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shot {
    Pending,
    Requested,
    Written,
}

/// The scripted run.
pub struct Auto {
    screenshots: Option<PathBuf>,
    stage: Stage,
    index: usize,
    started: Option<Time>,
    last: Option<Time>,
    samples: Samples,
    frames0: u64,
    idle_frames: u64,
    switches: u32,
    shots: [Shot; SHOTS.len()],
    skip_sample: bool,
    report: Vec<String>,
    failures: Vec<String>,
    step: u32,
}

impl Auto {
    /// A run; with `screenshots`, it asks for frame captures.
    pub fn new(screenshots: Option<PathBuf>) -> Auto {
        Auto {
            screenshots,
            stage: Stage::Boot { settled: 0 },
            index: 0,
            started: None,
            last: None,
            samples: Samples::new(),
            frames0: 0,
            idle_frames: 0,
            switches: 0,
            shots: [Shot::Pending; SHOTS.len()],
            skip_sample: false,
            report: Vec::new(),
            failures: Vec::new(),
            step: 0,
        }
    }

    fn record(&mut self, g: &mut Gallery, sample: &FrameSample, interval: u64, display: u64) {
        if std::mem::take(&mut self.skip_sample) {
            return;
        }
        let s = &mut self.samples;
        s.frames += 1;
        s.cpu.push(sample.cpu);
        s.present.push(sample.present);
        if let Some(gpu) = sample.gpu {
            s.gpu.push(gpu);
        }
        // the first two frames of a phase follow a change of rhythm and
        // pay for the phase's own bookkeeping: they are not counted
        if s.frames > 2 {
            s.allocs.push(sample.allocs);
        }
        s.placeholders.push(u64::from(g.feed_counts().1));
        // the first two frames of a phase follow a change of rhythm
        if s.frames > 2 {
            if sample.allocs > 0 {
                s.allocating.push(s.frames);
            }
            if PHASES[self.index].continuous && interval > display * 3 / 2 {
                s.missed += 1;
            }
        }
    }

    fn begin_phase(&mut self, g: &mut Gallery, ui: &mut Ui) {
        let def = &PHASES[self.index];
        self.samples.reset();
        self.started = Some(ui.frame_time().now);
        self.last = self.started;
        self.frames0 = ui.stats().frames;
        self.switches = 0;
        self.step = 0;
        // the status counters allocate when they change: freeze them where
        // the toolkit's own allocations are the question
        // the stream phase is not held to zero (a new block is prepared on
        // the UI thread), but its counters would hide what it allocates
        g.freeze_status(def.zero_alloc || def.kind == Kind::Stream);
        match def.kind {
            Kind::Stream => {
                g.feed().surface_mut().scroll_to(Anchor::Tail);
                g.set_streaming(true);
            }
            Kind::Steady | Kind::Scroll | Kind::Fling => {
                g.feed().surface_mut().scroll_to(Anchor::Tail);
            }
            Kind::Fold => g.show_big_group(),
            Kind::Sidebar => g.sidebar().surface_mut().scroll_to_top(),
            Kind::Idle | Kind::Tabs | Kind::Resize => {}
        }
    }

    fn end_phase(&mut self, g: &mut Gallery, ui: &Ui) {
        let def = &PHASES[self.index];
        g.set_streaming(false);
        let s = &mut self.samples;
        if def.kind == Kind::Idle {
            // the frame that ends the phase is the timer's own
            self.idle_frames = ui.stats().frames.saturating_sub(self.frames0 + 1);
            self.report.push(format!(
                "{:<20} frames drawn {}",
                def.name, self.idle_frames
            ));
            if self.idle_frames != 0 {
                self.failures
                    .push(format!("idle drew {} frames", self.idle_frames));
            }
            return;
        }
        let missed = if def.continuous {
            s.missed.to_string()
        } else {
            "-".into()
        };
        let (gaps, render) = if cfg!(target_os = "linux") {
            ("callback gaps", "render submit")
        } else {
            ("missed", "present")
        };
        let line = format!(
            "{:<20} frames {:>4}  {gaps} {:>3}  cpu us p50/p95/p99/max {}  allocs p50/max {}/{}  {render} us p50 {}  gpu us p50 {}  placeholders mean/max {}",
            def.name,
            s.frames,
            missed,
            percentiles(&mut s.cpu, 1000.0),
            percentile(&mut s.allocs, 50),
            percentile(&mut s.allocs, 100),
            percentile(&mut s.present, 50) / 1000,
            if s.gpu.is_empty() {
                "n/a".into()
            } else {
                (percentile(&mut s.gpu, 50) / 1000).to_string()
            },
            mean_max(&s.placeholders),
        );
        self.report.push(line);
        if def.zero_alloc && !s.allocating.is_empty() {
            self.failures.push(format!(
                "{} allocated on the UI thread in {} frames: {:?}",
                def.name,
                s.allocating.len(),
                &s.allocating[..s.allocating.len().min(40)]
            ));
        }
    }

    fn finish(&mut self) -> ! {
        println!("ev-ui gallery --auto report");
        #[cfg(target_os = "linux")]
        println!("software clock, callback gaps over 1.5 intervals, no display feedback");
        println!("input-to-present: n/a (scripted phases send no input events)");
        for line in &self.report {
            println!("{line}");
        }
        if self.screenshots.is_some() {
            for (name, status) in SHOTS.into_iter().zip(self.shots) {
                if status != Shot::Written {
                    self.failures.push(format!("missing capture {name}.png"));
                }
            }
        }
        for failure in &self.failures {
            println!("FAIL: {failure}");
        }
        std::process::exit(i32::from(!self.failures.is_empty()));
    }

    /// Takes the screenshots that belong to the phase and moment.
    fn shoot(&mut self, ui: &mut Ui, shot: usize) {
        if self.screenshots.is_some() && self.shots[shot] == Shot::Pending {
            self.shots[shot] = Shot::Requested;
            ui.capture(shot as u64);
            self.skip_sample = true;
        }
    }

    fn drive(&mut self, g: &mut Gallery, ui: &mut Ui, elapsed: Duration, dt: f64) {
        let ft_interval = ui.frame_time().interval;
        let def = &PHASES[self.index];
        match def.kind {
            Kind::Idle => ui.request_frame_at(self.started.unwrap_or_default() + secs(def.seconds)),
            Kind::Steady => ui.request_frame(),
            Kind::Stream => {}
            Kind::Scroll | Kind::Fling => {
                let speed = if def.kind == Kind::Scroll {
                    2000.0
                } else {
                    40000.0
                };
                g.feed().surface_mut().scroll_by(-(speed * dt) as f32);
                if def.kind == Kind::Scroll && elapsed > Duration::from_millis(1500) {
                    self.shoot(ui, 2);
                }
                ui.request_frame();
            }
            Kind::Tabs => {
                let due = (elapsed.as_millis() / 500) as u32;
                if due > self.switches {
                    self.switches = due;
                    g.switch_tab(g.active() + 1);
                    if g.active() == 2 {
                        self.shoot(ui, 3);
                    }
                }
                ui.request_frame_at(
                    self.started.unwrap_or_default()
                        + Duration::from_millis(u64::from(self.switches + 1) * 500),
                );
            }
            Kind::Fold => {
                let due = (elapsed.as_millis() / 300) as u32;
                if due > self.switches {
                    self.switches = due;
                    g.toggle_fold(super::content::BIG_GROUP);
                    // the first toggle folds, the second opens it again
                    if self.switches == 2 {
                        self.shoot(ui, 4);
                    }
                }
                ui.request_frame_at(
                    self.started.unwrap_or_default()
                        + Duration::from_millis(u64::from(self.switches + 1) * 300),
                );
            }
            Kind::Sidebar => {
                g.sidebar().surface_mut().scroll_by((3000.0 * dt) as f32);
                ui.request_frame();
            }
            Kind::Resize => {
                // one size per refresh: the frames come from the clock, and
                // each asks for the next size. A sweep from 900 to 1,500
                // px wide and back over the phase.
                let due =
                    u32::try_from(elapsed.as_nanos() as u64 / ft_interval.max(1)).unwrap_or(0);
                if due <= self.step {
                    ui.request_frame();
                    return;
                }
                self.step = due;
                let phase = (elapsed.as_secs_f32() / def.seconds as f32).min(1.0);
                let tri = 1.0 - (2.0 * phase - 1.0).abs();
                ui.request_window_size(900.0 + 600.0 * tri, 760.0);
                ui.request_frame();
            }
        }
    }
}

fn secs(s: f64) -> Duration {
    Duration::from_secs_f64(s)
}

fn percentile(v: &mut [u64], p: usize) -> u64 {
    if v.is_empty() {
        return 0;
    }
    v.sort_unstable();
    v[(v.len() - 1) * p / 100]
}

fn percentiles(v: &mut [u64], unit: f64) -> String {
    let mut f = |p| percentile(v, p) as f64 / unit;
    format!("{:.0}/{:.0}/{:.0}/{:.0}", f(50), f(95), f(99), f(100))
}

fn mean_max(v: &[u64]) -> String {
    let max = v.iter().copied().max().unwrap_or(0);
    let mean = v.iter().sum::<u64>() as f64 / v.len().max(1) as f64;
    format!("{mean:.1}/{max}")
}

impl Script for Auto {
    fn frame(&mut self, g: &mut Gallery, ui: &mut Ui, sample: Option<&FrameSample>) {
        let ft = *ui.frame_time();
        if let (Some(sample), Stage::Phase) = (sample, &self.stage) {
            self.record(g, sample, sample.interval, ft.interval);
        }
        match self.stage {
            Stage::Boot { settled } => {
                ui.request_frame();
                let (_, placeholders) = g.feed_counts();
                let ready = ui.stats().frames > 10 && placeholders == 0;
                self.stage = Stage::Boot {
                    settled: if ready { settled + 1 } else { 0 },
                };
                if settled >= 20 {
                    self.stage = Stage::Shots { next: 0 };
                }
            }
            Stage::Shots { next } => {
                // the second shot starts the phases: a frame requested
                // there would be drawn while the idle phase is measured
                if next == 0 {
                    ui.request_frame();
                }
                g.set_dark(ui, next == 1);
                self.shoot(ui, next);
                if next == 1 {
                    self.stage = Stage::Phase;
                    g.set_dark(ui, true);
                    self.begin_phase(g, ui);
                    self.drive(g, ui, Duration::ZERO, 0.0);
                } else {
                    self.stage = Stage::Shots { next: next + 1 };
                }
            }
            Stage::Phase => {
                let now = ft.now;
                let elapsed = now.since(self.started.unwrap_or(now));
                let dt = now.since(self.last.unwrap_or(now)).as_secs_f64().min(0.05);
                self.last = Some(now);
                if elapsed.as_secs_f64() >= PHASES[self.index].seconds {
                    self.end_phase(g, ui);
                    self.index += 1;
                    if self.index == PHASES.len() {
                        self.stage = Stage::Done;
                        self.finish();
                    }
                    self.begin_phase(g, ui);
                }
                let elapsed = ft.now.since(self.started.unwrap_or(ft.now));
                self.drive(g, ui, elapsed, dt);
            }
            Stage::Done => {}
        }
    }

    fn captured(&mut self, tag: u64, capture: &Capture) {
        let Some(dir) = &self.screenshots else { return };
        let index = tag as usize;
        let path = dir.join(format!("{}.png", SHOTS[index]));
        if let Err(e) = super::capture::write_png(&path, capture) {
            eprintln!("gallery: cannot write {}: {e}", path.display());
            std::process::exit(1);
        }
        self.shots[index] = Shot::Written;
    }
}
