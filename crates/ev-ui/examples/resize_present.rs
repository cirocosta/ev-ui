//! Measure display feedback on a visible macOS window. Redirect stdout to CSV.
//! Run with `-- timer`, `-- grow`, `-- hold` or `-- drag`.

#[cfg(target_os = "macos")]
mod native {
    use std::time::Duration;

    use ev_draw::color::Rgba;
    use ev_draw::geom::{Scale, Size};
    use ev_host::mac::MacWindow;
    use ev_host::{Command, Time, WindowOptions};
    use ev_ui::selection_measure::{self, DRAIN_TIMER};
    use ev_ui::{App, Context, EventCx, Id, Sizing, Style, Ui};

    const START: u64 = 1;
    const TICK: u64 = 2;
    const DRAIN: Duration = Duration::from_millis(400);
    const LARGE: (f32, f32) = (760., 480.);
    const SMALL: (f32, f32) = (440., 300.);

    #[derive(Default, Clone, Copy)]
    struct Geometry {
        now: Time,
        size: Size,
        scale: Scale,
        changed: bool,
    }

    #[derive(Default)]
    struct Probe {
        mode: String,
        start: Option<Time>,
        end: Time,
        next: Time,
        interval: Duration,
        current: Geometry,
        frames: Vec<Geometry>,
    }

    impl App for Probe {
        fn start(&mut self, cx: &mut EventCx) {
            let now = cx.now();
            if self.mode == "drag" {
                eprintln!("Drag a window corner for ten seconds.");
                cx.host()
                    .set_timer(now + Duration::from_secs(60), DRAIN_TIMER);
            } else {
                cx.host().set_timer(now + Duration::from_secs(1), START);
            }
        }

        fn build(&mut self, ui: &mut Ui) {
            let (size, scale) = (ui.input().size, ui.input().scale);
            self.interval = Duration::from_nanos(ui.frame_time().interval);
            self.current = Geometry {
                now: ui.input().time,
                size,
                scale,
                changed: self.current.size != size || self.current.scale != scale,
            };
            let phase = (self.current.now - Time::default()).as_secs_f64();
            #[allow(clippy::cast_possible_truncation)]
            let width = size.w * (0.5 + 0.45 * (phase * 4.).sin() as f32);
            let stripe = Style::column()
                .size(Sizing::Fixed(width), Sizing::GROW)
                .fill(Rgba::hex(0x1287_baff));
            ui.container(Id::new("stripe"), &stripe, |_| {});
            ui.request_frame();
        }

        fn after_build(&mut self, cx: &mut EventCx) {
            if self.mode == "drag" {
                // Observe AppKit's gesture here. Only a timer changes geometry.
                let (gesture, ended) = cx
                    .native_window()
                    .unwrap()
                    .as_any()
                    .downcast_mut::<MacWindow>()
                    .unwrap()
                    .measured_resize_gesture();
                if self.start.is_none() && gesture > 0 && ended.is_none() {
                    self.record(cx, self.current.now);
                }
                if let Some(end) = ended
                    && end < self.end
                {
                    self.end = end;
                    cx.host().set_timer(end + DRAIN, DRAIN_TIMER);
                }
            }
            if self.start.is_some() {
                self.frames.push(self.current);
            }
        }

        fn command(&mut self, cx: &mut EventCx, command: Command) {
            match command {
                Command::Timer(START) => {
                    self.record(cx, cx.now());
                    if self.mode != "hold" {
                        self.tick(cx);
                    }
                }
                Command::Timer(TICK) => self.tick(cx),
                Command::Timer(DRAIN_TIMER) => {
                    self.report();
                    cx.host().quit();
                }
                Command::QuitRequested => cx.host().quit(),
                _ => {}
            }
        }
    }

    impl Probe {
        fn record(&mut self, cx: &mut EventCx, now: Time) {
            self.start = Some(now);
            self.next = now;
            self.end = now + Duration::from_secs(10);
            selection_measure::start_draws(cx.window());
            cx.host().set_timer(self.end + DRAIN, DRAIN_TIMER);
        }

        fn tick(&mut self, cx: &mut EventCx) {
            let now = cx.now();
            if now >= self.end {
                return;
            }
            let phase = (now - self.start.unwrap()).as_secs_f32() * std::f32::consts::TAU / 2.5;
            let t = if self.mode == "grow" {
                -phase.cos()
            } else {
                phase.cos()
            };
            let mix = |lo, hi| lo + (hi - lo) * (0.5 + 0.5 * t);
            cx.native_window()
                .unwrap()
                .set_size(mix(SMALL.0, LARGE.0), mix(SMALL.1, LARGE.1));
            // Keep a separate timer cadence. Skip overdue ticks without a burst.
            self.next = self.next + self.interval;
            if self.next <= cx.now() {
                self.next = cx.now() + self.interval;
            }
            cx.host().set_timer(self.next, TICK);
        }

        fn report(&self) {
            let (Some(start), Some(trace)) = (self.start, selection_measure::stop()) else {
                eprintln!("No live resize frames before timeout.");
                return;
            };
            if trace.overflow != 0 || trace.draws.len() != self.frames.len() {
                eprintln!("Incomplete trace, could not pair frames with draws.");
                return;
            }
            let (mut total, mut changed, mut moving) = (0, 0, 0);
            let (mut dropped, mut skipped) = (0, 0);
            let mut shown = Vec::new();
            println!(
                "frame_ns,target_ns,interval_ns,w,h,scale,changed,serial,skipped,dropped,presented_ns,driver_ns,drawable_ns"
            );
            for (draw, frame) in trace.draws.iter().zip(&self.frames) {
                assert_eq!(draw.time.now, frame.now);
                if !(start..self.end).contains(&frame.now) {
                    continue;
                }
                total += 1;
                changed += usize::from(frame.changed);
                if let Some(at) = draw.presented {
                    shown.push((at, Duration::from_nanos(draw.time.interval)));
                    moving += usize::from(frame.changed);
                } else if draw.dropped {
                    dropped += 1;
                } else if draw.skipped {
                    skipped += 1;
                }
                let wait = draw
                    .render_timing
                    .and_then(|t| t.drawable)
                    .map_or(0, |span| span.end.saturating_sub(span.begin).as_nanos());
                println!(
                    "{},{},{},{},{},{},{},{},{},{},{},{},{wait}",
                    frame.now.as_nanos(),
                    draw.time.target.as_nanos(),
                    draw.time.interval,
                    frame.size.w,
                    frame.size.h,
                    frame.scale.0,
                    frame.changed,
                    draw.serial.unwrap_or_default(),
                    draw.skipped,
                    draw.dropped,
                    draw.presented.map_or(0, Time::as_nanos),
                    draw.driver_ns.unwrap_or_default()
                );
            }
            let missing = total - shown.len() - dropped - skipped;
            eprintln!(
                "{} {:?}, shown={}/{total} changed={moving}/{changed} held={}/{} dropped={dropped} skipped={skipped} missing={missing}",
                self.mode,
                self.end - start,
                shown.len(),
                shown.len() - moving,
                total - changed
            );
            shown.sort_unstable();
            if let Some(gap) = shown
                .windows(2)
                .map(|p| (p[1].0 - p[0].0).div_duration_f64(p[1].1))
                .reduce(f64::max)
            {
                eprintln!(
                    "max_gap={gap:.5} refreshes first={:?} tail={:?}",
                    shown[0].0 - start,
                    self.end - shown.last().unwrap().0
                );
            } else {
                eprintln!("No interval to measure. Keep the window visible.");
            }
        }
    }

    pub fn run() -> ! {
        let mut args = std::env::args().skip(1);
        let mode = args.next().unwrap_or_default();
        if !matches!(mode.as_str(), "timer" | "grow" | "hold" | "drag") || args.next().is_some() {
            eprintln!("usage: resize_present timer|grow|hold|drag");
            std::process::exit(2);
        }
        let options = WindowOptions {
            title: format!("Resize presentation - {mode}"),
            size: if mode == "grow" { SMALL } else { LARGE },
            ..WindowOptions::default()
        };
        ev_ui::run(
            move |_| Probe {
                mode,
                interval: Duration::from_secs_f64(1. / 60.),
                frames: Vec::with_capacity(8192),
                ..Probe::default()
            },
            options,
            Context::system_theme,
        )
    }
}

#[cfg(target_os = "macos")]
fn main() {
    native::run();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("resize_present requires macOS");
    std::process::exit(1);
}
