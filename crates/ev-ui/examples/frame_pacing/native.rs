use std::cell::Cell;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::rc::Rc;
use std::time::Duration;

use ev_ui::draw::color::Rgba;
use ev_ui::host::{
    self, Command, Event, FrameKind, FrameTime, Handler, Host, Time, WindowId, WindowOptions,
};
use ev_ui::selection_measure::{self, DRAIN_TIMER, Report};
use ev_ui::{App, Context, Driver, Id, MetalPresenter, Style, Ui, WindowConfig};

const RECORD: u64 = 1;
const TRIGGER: u64 = 2;
const PULSE: u64 = 3;
const TIMEOUT: u64 = 4;
const INITIAL_RED: u8 = 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Steady,
    Miss,
    Wake,
    Idle,
}

struct Run {
    mode: Mode,
    duration: Duration,
    options: WindowOptions,
}

pub(super) fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let mode = match args.next().as_deref() {
        Some("steady") => Mode::Steady,
        Some("miss") => Mode::Miss,
        Some("wake") => Mode::Wake,
        Some("idle") => Mode::Idle,
        _ => return Err("choose steady, miss, wake or idle".into()),
    };
    let mut options = WindowOptions {
        title: format!("Frame pacing / {mode:?}"),
        size: (640., 360.),
        ..WindowOptions::default()
    };
    let mut seconds = 60;
    let mut trace = None;
    let mut check = false;
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .ok_or_else(|| format!("missing value for {arg}"))
        };
        match arg.as_str() {
            "--seconds" => {
                seconds = value()?
                    .parse()
                    .ok()
                    .filter(|n| (2..=60).contains(n))
                    .ok_or("use 2 to 60 seconds")?;
            }
            "--lead-us" => {
                let us = value()?.parse().map_err(|_| "expected microseconds")?;
                options.frame_lead = Some(Duration::from_micros(us));
            }
            "--drawables" => {
                options.drawable_count = value()?
                    .parse()
                    .ok()
                    .filter(|n| (2..=3).contains(n))
                    .ok_or("use 2 or 3 drawables")?;
            }
            "--trace" if trace.is_none() => trace = Some(value()?),
            "--check" => check = true,
            _ => return Err(format!("unexpected argument {arg}")),
        }
    }
    if let Some(path) = &trace
        && std::path::Path::new(path)
            .try_exists()
            .map_err(|e| e.to_string())?
    {
        return Err(format!("trace already exists: {path}"));
    }
    let duration = Duration::from_secs(seconds);
    let result = Rc::new(Cell::new(None));
    let probe = Probe {
        run: Run {
            mode,
            duration,
            options,
        },
        window: None,
        phase: Phase::Warmup,
        wake: None,
        covered: false,
        result: Rc::clone(&result),
    };
    host::mac::run(probe);
    let recording = result.take().ok_or("measurement interrupted")??;
    recording.analyze(mode, duration, trace.as_deref(), check)
}

impl Recording {
    fn analyze(
        &self,
        mode: Mode,
        duration: Duration,
        trace: Option<&str>,
        check: bool,
    ) -> Result<(), String> {
        let report = &self.report;
        if let Some(path) = trace {
            let mut file =
                BufWriter::new(File::create_new(path).map_err(|e| format!("{path}: {e}"))?);
            report
                .write_chrome_trace_with_budget(&mut file, super::metrics::AGE_BUDGET)
                .and_then(|()| file.flush())
                .map_err(|e| format!("{path}: {e}"))?;
            println!("trace {path}");
        }
        if report.evicted != 0 || report.overflow != 0 {
            return Err(format!(
                "{} evicted, {} overflow, try a shorter run",
                report.evicted, report.overflow
            ));
        }
        if self.covered {
            return Err("window lost visibility during the run".into());
        }
        let first = self.trigger;
        let draw = report
            .draws
            .iter()
            .find(|d| d.time == first && d.serial.is_some())
            .ok_or("trigger frame did not submit")?;
        if draw.presented.is_none() {
            return Err("trigger frame did not reach the display".into());
        }
        if matches!(mode, Mode::Wake | Mode::Idle) {
            let wake = self.wake.ok_or("no data wake")?;
            if wake < draw.end || wake >= first.target {
                return Err("wake outside the immediate frame's refresh".into());
            }
            let (serial, latency) =
                super::metrics::displayed_update(&report.draws, draw, wake, self.first_update)?;
            println!(
                "data wake {:?} after dispatch  serial {serial}  wake to display {latency:?}",
                wake - first.now
            );
        } else if mode == Mode::Miss && draw.begin <= first.target {
            return Err("did not miss the target".into());
        }
        let trigger = if mode == Mode::Steady {
            None
        } else {
            draw.presented
        };
        super::metrics::summarize(
            &report.draws,
            first.now,
            first.now + duration,
            trigger,
            check,
        )
    }
}

struct Animation {
    _context: Context,
    active: bool,
    pending_red: Option<u8>,
    red: u8,
    first_update: Option<FrameTime>,
    step: u8,
}

impl App for Animation {
    fn build(&mut self, ui: &mut Ui) {
        for event in ui.events() {
            event.consume();
        }
        self.step = self.step.wrapping_add(1);
        if self.red != INITIAL_RED {
            self.first_update.get_or_insert(*ui.frame_time());
        }
        let color = Rgba::new(self.red, 96, 110 + self.step.abs_diff(128), 255);
        ui.container(
            Id::new("color"),
            &Style::column().grow().fill(color),
            |_| {},
        );
        if self.active {
            ui.request_frame();
        }
    }

    fn wake(&mut self) -> bool {
        let Some(red) = self.pending_red.take() else {
            return false;
        };
        self.red = red;
        self.active = true;
        true
    }
}

struct Recording {
    trigger: FrameTime,
    report: Report,
    wake: Option<Time>,
    first_update: Option<FrameTime>,
    covered: bool,
}

#[derive(Clone, Copy)]
enum Phase {
    Warmup,
    Recording,
    Armed,
    Paused,
    AwaitImmediate,
    Measuring(FrameTime),
}

struct Probe {
    run: Run,
    window: Option<(WindowId, Driver<Animation, MetalPresenter>)>,
    phase: Phase,
    wake: Option<Time>,
    covered: bool,
    result: Rc<Cell<Option<Result<Recording, String>>>>,
}

impl Probe {
    fn finish(&self, host: &mut dyn Host, outcome: Result<Recording, String>) {
        self.result.set(Some(outcome));
        host.quit();
    }

    fn prepare(&mut self, host: &mut dyn Host, time: FrameTime) -> bool {
        let app = self.window.as_mut().unwrap().1.app_mut();
        match self.phase {
            Phase::Armed if time.kind == FrameKind::Clock => {
                let interval = Duration::from_nanos(time.interval);
                match self.run.mode {
                    Mode::Miss => {
                        // one deliberate miss before entering the driver.
                        std::thread::sleep((time.target + interval / 5).since(host.now()));
                    }
                    Mode::Wake | Mode::Idle => {
                        app.active = false;
                        self.phase = Phase::Paused;
                        host.set_timer(time.target + interval * 27 / 10, PULSE);
                        return false;
                    }
                    Mode::Steady => {}
                }
            }
            Phase::AwaitImmediate if time.kind == FrameKind::Immediate => {
                // in idle mode only the subsequent data wake asks to redraw.
                app.active = self.run.mode == Mode::Wake;
            }
            Phase::Measuring(first) => {
                app.active = time.now < first.now + self.run.duration;
                return false;
            }
            _ => return false,
        }
        self.phase = Phase::Measuring(time);
        host.set_timer(
            time.now + self.run.duration + Duration::from_millis(250),
            DRAIN_TIMER,
        );
        matches!(self.run.mode, Mode::Wake | Mode::Idle)
    }
}

impl Handler for Probe {
    fn start(&mut self, host: &mut dyn Host) {
        let config = WindowConfig {
            options: self.run.options.clone(),
            ..WindowConfig::default()
        };
        let app = |cx: &Context| Animation {
            _context: cx.clone(),
            active: true,
            pending_red: None,
            red: INITIAL_RED,
            first_update: None,
            step: 0,
        };
        match config.open(host, app, Context::system_theme) {
            Ok(window) => self.window = Some(window),
            Err(e) => return self.finish(host, Err(e)),
        }
        host.set_timer(host.now() + Duration::from_secs(1), RECORD);
        host.set_timer(
            host.now() + self.run.duration + Duration::from_secs(5),
            TIMEOUT,
        );
    }

    fn event(&mut self, host: &mut dyn Host, id: WindowId, event: Event) {
        if matches!(event, Event::CloseRequested) {
            return self.finish(host, Err("window closed".into()));
        }
        if matches!(event, Event::Visibility(false)) && !matches!(self.phase, Phase::Warmup) {
            self.covered = true;
        }
        let pulse = matches!(event, Event::Frame(time) if self.prepare(host, time));
        let driver = &mut self.window.as_mut().unwrap().1;
        driver.event(host, id, event);
        if pulse {
            driver.app_mut().pending_red = Some(208);
            host.waker().wake();
        }
    }

    fn wake(&mut self, host: &mut dyn Host) {
        let driver = &mut self.window.as_mut().unwrap().1;
        if driver.app().pending_red.is_some() {
            self.wake = Some(host.now());
        }
        driver.wake(host);
    }

    fn command(&mut self, host: &mut dyn Host, command: Command) {
        let (id, driver) = self.window.as_mut().unwrap();
        match command {
            Command::Timer(RECORD) => {
                // one minute at 480 Hz plus pre-trigger context and drain.
                selection_measure::start_draws_with_capacity(*id, 32_768);
                self.phase = Phase::Recording;
                host.set_timer(host.now() + Duration::from_millis(500), TRIGGER);
            }
            Command::Timer(TRIGGER) => self.phase = Phase::Armed,
            Command::Timer(PULSE) => {
                self.phase = Phase::AwaitImmediate;
                host.window(*id).unwrap().request_frame();
            }
            Command::Timer(DRAIN_TIMER) => {
                driver.command(host, command);
                let Phase::Measuring(trigger) = self.phase else {
                    unreachable!()
                };
                let report = selection_measure::stop().unwrap();
                let first_update = driver.app().first_update;
                self.finish(
                    host,
                    Ok(Recording {
                        trigger,
                        report,
                        wake: self.wake,
                        first_update,
                        covered: self.covered,
                    }),
                );
            }
            Command::Timer(TIMEOUT) => self.finish(host, Err("frame clock timed out".into())),
            _ => driver.command(host, command),
        }
    }
}

#[test]
fn ongoing_animation_cannot_stand_in_for_a_data_update() {
    let tick = 16_666_667;
    let mut draws = super::metrics::tests::samples(tick, 20);
    draws[0].time.kind = FrameKind::Immediate;
    let recording = Recording {
        trigger: draws[0].time,
        wake: Some(draws[0].end),
        first_update: None,
        covered: false,
        report: Report {
            received: vec![],
            applied: vec![],
            edge_changes: 0,
            draws,
            evicted: 0,
            overflow: 0,
        },
    };
    for mode in [Mode::Wake, Mode::Idle] {
        assert_eq!(
            recording.analyze(mode, Duration::from_nanos(20 * tick), None, true),
            Err("data wake did not update a frame".into())
        );
    }
}
