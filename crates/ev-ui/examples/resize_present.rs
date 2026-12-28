//! Measure display feedback on a visible macOS window. Redirect stdout to CSV.
//! Run with `-- timer`, `-- grow`, `-- hold` or `-- drag`, optionally
//! followed by a new path for the Chrome trace.

#[cfg(target_os = "macos")]
mod native {
    use std::fs::OpenOptions;
    use std::io::{BufWriter, Write};
    use std::path::PathBuf;
    use std::time::Duration;

    use ev_ui::draw::color::Rgba;
    use ev_ui::draw::geom::{Scale, Size};
    use ev_ui::host::mac::MacWindow;
    use ev_ui::host::{Command, FrameKind, Time, Window, WindowOptions};
    use ev_ui::selection_measure::{self, DRAIN_TIMER};
    use ev_ui::{App, Context, EventCx, Id, Sizing, Style, Ui};

    const START: u64 = 1;
    const TICK: u64 = 2;
    const DRAIN: Duration = Duration::from_millis(400);
    const RUN: Duration = Duration::from_secs(10);
    const RECORDS: usize = 8192;
    const LARGE: (f32, f32) = (760., 480.);
    const SMALL: (f32, f32) = (440., 300.);

    #[derive(Default, Clone, Copy)]
    #[allow(clippy::struct_excessive_bools)] // Independent observed facts, not exclusive states.
    struct Geometry {
        now: Time,
        size: Size,
        scale: Scale,
        changed: bool,
        gesture: usize,
        live: bool,
        transaction: bool,
        visible: bool,
        drawable: (f64, f64),
    }

    // The API exposes the end but not native start; measure a lower bound.
    #[derive(Default)]
    struct Gesture {
        sequence: usize,
        ended: Option<Time>,
        interrupted: bool,
    }

    #[derive(Debug, Default)]
    struct Outcomes {
        confirmed: usize,
        dropped: usize,
        skipped: usize,
        missing: usize,
        unsubmitted: usize,
    }

    impl Outcomes {
        fn record(&mut self, draw: &selection_measure::Draw) {
            if draw.presented.is_some() {
                self.confirmed += 1;
            } else if draw.dropped {
                self.dropped += 1;
            } else if draw.skipped {
                self.skipped += 1;
            } else if draw.serial.is_some() {
                self.missing += 1;
            } else {
                self.unsubmitted += 1;
            }
        }

        fn total(&self) -> usize {
            self.confirmed + self.dropped + self.skipped + self.missing + self.unsubmitted
        }
    }

    // Interior target slots, not a measurement of undispatched physical
    // refreshes. Mixed kinds, varying cadence, duplicate targets and
    // irregular spacing make the estimate unavailable.
    fn fixed_slots<'a>(
        mut draws: impl Iterator<Item = &'a selection_measure::Draw>,
    ) -> Option<u64> {
        let first = draws.next()?.time;
        let interval = first.interval;
        if first.kind != FrameKind::Clock || interval == 0 {
            return None;
        }
        let tolerance = (interval / 100).max(1);
        let mut slots = 1u64;
        let mut last = first.target.as_nanos();
        for draw in draws {
            let time = draw.time;
            if time.kind != FrameKind::Clock || time.interval.abs_diff(interval) > tolerance {
                return None;
            }
            let delta = time.target.as_nanos().checked_sub(last)?;
            let periods = delta.checked_add(interval / 2)? / interval;
            if periods == 0 || delta.abs_diff(periods.checked_mul(interval)?) > tolerance {
                return None;
            }
            slots = slots.checked_add(periods)?;
            last = time.target.as_nanos();
        }
        (slots > 1).then_some(slots)
    }

    fn complete_window(
        drag: bool,
        start: Option<Time>,
        end: Time,
        gesture: &Gesture,
        trace: &selection_measure::Report,
        frames: &[Geometry],
    ) -> Result<(), &'static str> {
        if trace.overflow != 0
            || trace.evicted != 0
            || trace.draws.len() != frames.len()
            || trace
                .draws
                .iter()
                .zip(frames)
                .any(|(draw, frame)| draw.time.now != frame.now)
        {
            return Err("overflow, evicted receipt or unpaired draw");
        }
        let start = start.ok_or("no observed start")?;
        let end = if drag {
            if gesture.sequence == 0 || gesture.interrupted {
                return Err("native gesture missing or interrupted");
            }
            gesture.ended.ok_or("native gesture end not observed")?
        } else {
            end
        };
        if end - start < RUN {
            return Err("duration below ten seconds");
        }
        let mut active = frames
            .iter()
            .filter(|f| (start..end).contains(&f.now))
            .peekable();
        if active.peek().is_none() {
            return Err("no paired active frame");
        }
        if active.any(|f| !f.visible || f.live != drag || (drag && f.gesture != gesture.sequence)) {
            return Err("active draw outside expected visible gesture");
        }
        Ok(())
    }

    fn displayed_in_window(times: &mut Vec<Time>, start: Time, end: Time) {
        times.retain(|at| (start..end).contains(at));
        times.sort_unstable();
        times.dedup();
    }

    fn export_trace(
        report: &selection_measure::Report,
        path: &std::path::Path,
    ) -> std::io::Result<()> {
        let file = OpenOptions::new().write(true).create_new(true).open(path)?;
        let mut out = BufWriter::new(file);
        report.write_chrome_trace(&mut out)?;
        out.flush()
    }

    fn write_row(draw: &selection_measure::Draw, frame: &Geometry, region: &str) {
        let wait = |span: Option<ev_ui::draw::render::RenderInterval>| {
            span.map_or(0, |span| span.end.saturating_sub(span.begin).as_nanos())
        };
        let drawable = wait(draw.render_timing.and_then(|t| t.drawable));
        let resize = wait(draw.render_timing.and_then(|t| t.resize_wait));
        println!(
            "{},{},{},{},{},{},{},{},{},{},{},{},{drawable},{},{},{},{},{},{},{},{:?},{},{},{},{},{},{resize}",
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
            draw.driver_ns.unwrap_or_default(),
            region,
            frame.gesture,
            frame.live,
            frame.transaction,
            frame.visible,
            frame.drawable.0,
            frame.drawable.1,
            draw.time.kind,
            draw.phases.build,
            draw.phases.layout,
            draw.phases.hash,
            draw.phases.paint,
            draw.phases.render
        );
    }

    #[derive(Default)]
    struct Probe {
        mode: String,
        trace_path: Option<PathBuf>,
        gesture: Gesture,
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
                eprintln!(
                    "Drag a window corner continuously for at least ten seconds, then release. The first observed draw bounds the measured duration."
                );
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
                ..Geometry::default()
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
            let window = cx
                .native_window()
                .unwrap()
                .as_any()
                .downcast_mut::<MacWindow>()
                .unwrap();
            let (sequence, ended) = window.measured_resize_gesture();
            let (live, transaction) = window.measured_resize_state();
            let drawable = window.metal_layer().drawableSize();
            self.current.gesture = sequence;
            self.current.live = live;
            self.current.transaction = transaction;
            self.current.visible = window.is_visible();
            self.current.drawable = (drawable.width, drawable.height);
            if self.mode == "drag" {
                if self.start.is_none() && sequence > 0 && ended.is_none() && live {
                    self.gesture.sequence = sequence;
                    self.record(cx, cx.now());
                } else if self.start.is_some() {
                    if sequence != self.gesture.sequence {
                        self.gesture.interrupted = true;
                    } else if let Some(end) = ended
                        && self.gesture.ended.is_none()
                    {
                        self.gesture.ended = Some(end);
                        let drain = cx.now() + DRAIN;
                        cx.host().set_timer(drain, DRAIN_TIMER);
                    }
                }
            }
            if self.start.is_some() && self.frames.len() < RECORDS {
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
                Command::QuitRequested => {
                    eprintln!("INVALID: run interrupted by quit");
                    cx.host().quit();
                }
                _ => {}
            }
        }
    }

    impl Probe {
        fn record(&mut self, cx: &mut EventCx, now: Time) {
            self.start = Some(now);
            self.next = now;
            self.end = now + RUN;
            selection_measure::start_draws_with_capacity(cx.window(), RECORDS);
            if self.mode != "drag" {
                cx.host().set_timer(self.end + DRAIN, DRAIN_TIMER);
            }
            // The drag watchdog set at startup is not replaced by a
            // ten-second timer. A complete gesture must actually end.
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
            let Some(trace) = selection_measure::stop() else {
                eprintln!("INVALID: no live resize frames before timeout.");
                return;
            };
            if let Some(path) = &self.trace_path {
                match export_trace(&trace, path) {
                    Ok(()) => eprintln!("Chrome trace: {}", path.display()),
                    Err(error) => eprintln!("Trace export failed: {error}"),
                }
            }
            eprintln!(
                "gesture={} first_observed_ns={} end_ns={} interrupted={} overflow={} evicted={} draws={} geometry={}",
                self.gesture.sequence,
                self.start.map_or(0, Time::as_nanos),
                self.gesture.ended.map_or(0, Time::as_nanos),
                self.gesture.interrupted,
                trace.overflow,
                trace.evicted,
                trace.draws.len(),
                self.frames.len()
            );
            let window = complete_window(
                self.mode == "drag",
                self.start,
                self.end,
                &self.gesture,
                &trace,
                &self.frames,
            );
            self.summarize(&trace, window);
        }

        fn summarize(&self, trace: &selection_measure::Report, window: Result<(), &'static str>) {
            let mut outcomes = Outcomes::default();
            let mut release = Outcomes::default();
            let (mut changed, mut moving, mut mismatched) = (0, 0, 0);
            let (mut first_change, mut last_change) = (None, None);
            let mut shown = Vec::new();
            let (mut before_start, mut after_end) = (0, 0);
            let start = self.start.unwrap_or_default();
            let end = if self.mode == "drag" {
                self.gesture.ended.unwrap_or(Time::from_nanos(u64::MAX))
            } else {
                self.end
            };
            println!(
                "frame_ns,target_ns,interval_ns,w,h,scale,changed,serial,skipped,dropped,presented_ns,driver_ns,drawable_ns,region,gesture,live,transaction,visible,drawable_w,drawable_h,kind,build_ns,layout_ns,hash_ns,paint_ns,render_ns,resize_wait_ns"
            );
            for (draw, frame) in trace.draws.iter().zip(&self.frames) {
                if draw.time.now != frame.now {
                    mismatched += 1;
                    continue;
                }
                let region = if (start..end).contains(&frame.now) {
                    outcomes.record(draw);
                    if frame.changed {
                        changed += 1;
                        first_change.get_or_insert(frame.now);
                        last_change = Some(frame.now);
                    }
                    if let Some(at) = draw.presented {
                        moving += usize::from(frame.changed);
                        if at < start {
                            before_start += 1;
                        } else if at >= end {
                            after_end += 1;
                        }
                    }
                    "active"
                } else if frame.now < start {
                    "initial"
                } else {
                    release.record(draw);
                    "drain"
                };
                if let Some(at) = draw.presented {
                    shown.push(at);
                }
                write_row(draw, frame, region);
            }
            // Confirmed active submissions can reach the screen after
            // mouse-up. Count unique display times inside [start, end)
            // separately from active dispatch receipts.
            displayed_in_window(&mut shown, start, end);
            let gap = shown.windows(2).map(|p| p[1] - p[0]).max();
            let due = window
                .is_ok()
                .then(|| {
                    fixed_slots(
                        trace
                            .draws
                            .iter()
                            .filter(|d| (start..end).contains(&d.time.now)),
                    )
                })
                .flatten();
            let motion_span = first_change.zip(last_change).map(|(a, b)| b - a);
            eprintln!(
                "{} attempted={} active_dispatch={outcomes:?} changed={moving}/{changed} motion_span={motion_span:?} drain={release:?} mismatched_pairs={mismatched} interior_target_slots={due:?}",
                self.mode,
                outcomes.total(),
            );
            // Do not imply a complete display interval if no end was observed.
            if let Err(reason) = window {
                eprintln!("INCOMPLETE recording: {reason}");
            } else {
                eprintln!(
                    "duration={:?} unique_in_window_presentations={} active_receipts_before_start={before_start} active_receipts_at_or_after_end={after_end} max_gap={gap:?} first_delay={:?} tail={:?}",
                    end - start,
                    shown.len(),
                    shown.first().map(|at| *at - start),
                    shown.last().map(|at| end - *at),
                );
                eprintln!(
                    "COMPLETE recording; verify fixed refresh, physical gesture continuity and presentation thresholds separately."
                );
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use ev_ui::host::FrameTime;

        fn at(ms: u64) -> Time {
            Time::from_nanos(ms * 1_000_000)
        }

        fn draw(ms: u64) -> selection_measure::Draw {
            selection_measure::Draw {
                time: FrameTime::new(at(ms), at(ms + 20), 20_000_000),
                phases: ev_ui::PhaseTimes::default(),
                begin: at(ms),
                end: at(ms + 1),
                serial: Some(ms + 1),
                skipped: false,
                repeats: false,
                render_timing: None,
                highlight: None,
                presented: Some(at(ms + 20)),
                dropped: false,
                browser_placement_ns: None,
                driver_ns: Some(1_000_000),
                build_begin: at(ms),
                cause: ev_ui::Cause::default(),
                next: None,
                render_stats: ev_ui::draw::render::RenderStats::default(),
                annotations: [None; 2],
            }
        }

        fn fixture() -> (Gesture, selection_measure::Report, Vec<Geometry>) {
            let draws = vec![draw(1_020), draw(1_040), draw(1_060), draw(11_020)];
            let frames = draws
                .iter()
                .map(|d| Geometry {
                    now: d.time.now,
                    size: Size::new(440., 300.),
                    scale: Scale(2.),
                    gesture: 1,
                    live: d.time.now < at(11_000),
                    visible: true,
                    ..Geometry::default()
                })
                .collect();
            (
                Gesture {
                    sequence: 1,
                    ended: Some(at(11_000)),
                    interrupted: false,
                },
                selection_measure::Report {
                    received: vec![],
                    applied: vec![],
                    edge_changes: 0,
                    draws,
                    evicted: 0,
                    overflow: 0,
                },
                frames,
            )
        }

        #[test]
        fn observed_end_and_lower_bound_are_required() {
            let (mut gesture, trace, frames) = fixture();
            let check = |gesture: &Gesture| {
                complete_window(true, Some(at(1_000)), at(11_000), gesture, &trace, &frames)
            };
            assert_eq!(check(&gesture), Ok(()));
            gesture.ended = None;
            assert_eq!(check(&gesture), Err("native gesture end not observed"));
            gesture.ended = Some(at(10_999));
            assert_eq!(check(&gesture), Err("duration below ten seconds"));
            gesture.ended = Some(at(11_000));
            gesture.interrupted = true;
            assert_eq!(
                check(&gesture),
                Err("native gesture missing or interrupted")
            );
        }

        #[test]
        fn incomplete_or_invalid_trace_cannot_pass() {
            let (gesture, mut trace, mut frames) = fixture();
            let check = |trace: &selection_measure::Report, frames: &[Geometry]| {
                complete_window(true, Some(at(1_000)), at(11_000), &gesture, trace, frames)
            };
            for (overflow, evicted) in [(1, 0), (0, 1)] {
                trace.overflow = overflow;
                trace.evicted = evicted;
                assert!(check(&trace, &frames).is_err());
            }
            trace.evicted = 0;
            assert!(check(&trace, &frames[1..]).is_err());
            frames[0].gesture = 2;
            assert!(check(&trace, &frames).is_err());
            frames[0].gesture = 1;
            frames[0].visible = false;
            assert!(check(&trace, &frames).is_err());
            trace.draws.drain(..3);
            frames.drain(..3);
            assert_eq!(check(&trace, &frames), Err("no paired active frame"));
        }

        #[test]
        fn outcomes_keep_unknown_receipts_and_unsubmitted_attempts() {
            let mut outcomes = Outcomes::default();
            let mut d = draw(1_020);
            outcomes.record(&d);
            d.presented = None;
            outcomes.record(&d);
            d.dropped = true;
            outcomes.record(&d);
            d.dropped = false;
            d.serial = None;
            outcomes.record(&d);
            d.skipped = true;
            outcomes.record(&d);
            assert_eq!(outcomes.total(), 5);
            assert_eq!(
                (
                    outcomes.confirmed,
                    outcomes.dropped,
                    outcomes.skipped,
                    outcomes.missing,
                    outcomes.unsubmitted
                ),
                (1, 1, 1, 1, 1)
            );
        }

        #[test]
        fn target_estimate_counts_interior_missing_slots_only_when_consistent() {
            let a = draw(1_020);
            let mut b = draw(1_060);
            assert_eq!(fixed_slots([&a, &b].into_iter()), Some(3));
            b.time.interval = 10_000_000;
            assert_eq!(fixed_slots([&a, &b].into_iter()), None);
            b.time.interval = a.time.interval;
            b.time.target = a.time.target;
            assert_eq!(fixed_slots([&a, &b].into_iter()), None);
            b.time.target = at(1_061);
            assert_eq!(fixed_slots([&a, &b].into_iter()), None);
            b.time.target = at(1_080);
            b.time.kind = FrameKind::Resize;
            assert_eq!(fixed_slots([&a, &b].into_iter()), None);
        }

        #[test]
        fn displayed_times_are_unique_and_exclude_release_boundary() {
            let mut shown = vec![
                at(11_001),
                at(1_000),
                at(1_000),
                at(999),
                at(11_000),
                at(10_999),
            ];
            displayed_in_window(&mut shown, at(1_000), at(11_000));
            assert_eq!(shown, vec![at(1_000), at(10_999)]);
        }

        #[test]
        fn existing_writer_exports_contiguous_and_missing_middle_receipts() {
            let (_, mut trace, _) = fixture();
            trace.draws.truncate(3);
            for missing_middle in [false, true] {
                if missing_middle {
                    trace.draws[1].presented = None;
                }
                let mut bytes = Vec::new();
                trace.write_chrome_trace(&mut bytes).unwrap();
                let json = String::from_utf8(bytes).unwrap();
                assert!(json.contains("traceEvents"));
                // Captured by the standalone profiler roundtrip.
                println!("MISSING_MIDDLE={missing_middle}\n{json}");
            }
        }
    }

    pub fn run() -> ! {
        let mut args = std::env::args().skip(1);
        let mode = args.next().unwrap_or_default();
        let trace_path = args.next().map(PathBuf::from);
        if !matches!(mode.as_str(), "timer" | "grow" | "hold" | "drag") || args.next().is_some() {
            eprintln!("usage: resize_present timer|grow|hold|drag [new-chrome-trace.json]");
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
                trace_path,
                interval: Duration::from_secs_f64(1. / 60.),
                frames: Vec::with_capacity(RECORDS),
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
