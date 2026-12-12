use ev_draw::color::Rgba;
use ev_host::{Command, Event, Handler, Host, Script, Time, WindowId, WindowOptions};
use ev_ui::{
    App, Context, Driver, Id, MetalPresenter, Presenter, Style, Ui, WindowConfig, selection_measure,
};
use std::time::{Duration, Instant};

const OPEN: u64 = 1;
const CLOSE: u64 = 2;
const END: u64 = 3;

struct Panel {
    _context: Context,
    animate: bool,
    phase: u8,
}

impl App for Panel {
    fn build(&mut self, ui: &mut Ui) {
        if !self.animate {
            for event in ui.events() {
                event.consume();
            }
        }
        let color = if self.animate {
            self.phase = self.phase.wrapping_add(1);
            ui.request_frame();
            Rgba::new(40, 80, 95 + self.phase.abs_diff(128), 255)
        } else {
            Rgba::new(53, 96, 97, 255)
        };
        ui.container(
            Id::new("panel"),
            &Style::column().grow().fill(color),
            |_| {},
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Default,
    Early,
    EarlyAfter,
    AfterPrimary,
}
struct Item {
    index: usize,
    kind: &'static str,
    at: Time,
    elapsed: Duration,
    width: f32,
    scale: f32,
    paint: u64,
    render: u64,
    serial: u64,
    presented: Option<Time>,
    dropped: bool,
}
struct Opening {
    start: Time,
    end: Time,
    elapsed: Duration,
    first_draw: Option<Duration>,
    first_presented: Option<Time>,
    mode: Mode,
}
struct Probe {
    causes: Vec<(usize, Time, &'static str, u64)>,
    wakes: Vec<(usize, Time, u64, bool, Option<Time>)>,
    native: bool,
    modes: Vec<Mode>,
    entries: Vec<Item>,
    wait_open: bool,
    limit: bool,
    rounds: usize,
    windows: Vec<(WindowId, Driver<Panel, MetalPresenter>)>,
    opens: Vec<Opening>,
}

impl Probe {
    fn open(&mut self, host: &mut dyn Host) {
        let first = self.windows.is_empty();
        let mode = self.mode();
        let mut config = WindowConfig {
            options: WindowOptions {
                size: if first { (300., 180.) } else { (240., 156.) },
                title: if first {
                    "window cadence"
                } else {
                    "open probe"
                }
                .into(),
                ..WindowOptions::default()
            },
            ..WindowConfig::default()
        };
        if matches!(mode, Mode::Early | Mode::EarlyAfter) {
            config.options.title.push_str(" early");
        }
        let start = host.now();
        let t = Instant::now();
        let window = config
            .open(
                host,
                |cx| Panel {
                    _context: cx.clone(),
                    animate: first,
                    phase: 0,
                },
                Context::system_theme,
            )
            .expect("open");
        let elapsed = t.elapsed();
        let end = host.now();

        self.windows.push(window);
        self.opens.push(Opening {
            start,
            end,
            elapsed,
            first_draw: None,
            first_presented: None,
            mode,
        });
    }

    fn mode(&self) -> Mode {
        if self.opens.is_empty() {
            Mode::Default
        } else {
            self.modes[(self.opens.len() - 1) % self.modes.len()]
        }
    }

    fn report(&self) {
        for &(index, at, reason, serial) in &self.causes {
            println!(
                "cause,{},{},{},{},{}",
                std::process::id(),
                index,
                at.as_nanos(),
                reason,
                serial
            );
        }
        for &(index, at, serial, dropped, shown) in &self.wakes {
            println!(
                "wake,{},{},{},{},{},{}",
                std::process::id(),
                index,
                at.as_nanos(),
                serial,
                dropped,
                shown.map_or(0, Time::as_nanos)
            );
        }
        for (i, s) in self.opens.iter().enumerate() {
            let present = s.first_presented.map_or(0, Time::as_nanos);
            println!(
                "open,{},{},{},{},{},{},{}",
                std::process::id(),
                i + 1,
                s.start.as_nanos(),
                s.end.as_nanos(),
                s.elapsed.as_nanos(),
                s.first_draw.unwrap_or_default().as_nanos(),
                present
            );

            println!("case,{},{},{:?}", std::process::id(), i + 1, s.mode);
        }
        for e in &self.entries {
            println!(
                "event,{},{},{},{},{},{},{},{},{},{},{},{}",
                std::process::id(),
                e.index,
                e.kind,
                e.at.as_nanos(),
                e.elapsed.as_nanos(),
                e.width,
                e.scale,
                e.paint,
                e.render,
                e.serial,
                e.presented.map_or(0, Time::as_nanos),
                e.dropped
            );
        }
        if let Some(report) = selection_measure::stop() {
            println!(
                "totals,{},{},{},{}",
                std::process::id(),
                report.draws.len(),
                report.evicted,
                report.overflow
            );
            for draw in report.draws {
                println!(
                    "draw,{},{},{},{},{},{},{},{}",
                    std::process::id(),
                    draw.time.now.as_nanos(),
                    draw.time.interval,
                    draw.serial.unwrap_or_default(),
                    draw.begin.as_nanos(),
                    draw.end.as_nanos(),
                    draw.presented.map_or(0, Time::as_nanos),
                    draw.skipped
                );
            }
        }
    }
}

impl Handler for Probe {
    fn start(&mut self, host: &mut dyn Host) {
        self.open(host);
        if self.native {
            host.set_timer(host.now() + Duration::from_secs(32), END);
            selection_measure::start_draws(self.windows[0].0);
        }
        host.set_timer(host.now() + Duration::from_millis(900), OPEN);
    }
    fn event(&mut self, host: &mut dyn Host, id: WindowId, event: Event) {
        if let Some(i) = self.windows.iter().position(|(window, _)| *window == id) {
            let (kind, width, scale) = match &event {
                Event::Frame(time) => (
                    match time.kind {
                        ev_host::FrameKind::Resize => "resize_frame",
                        ev_host::FrameKind::Immediate => "immediate",
                        ev_host::FrameKind::Clock => "clock",
                    },
                    0.,
                    0.,
                ),
                Event::Resized { size, scale } => ("resized", size.0, *scale),
                Event::Focus(true) => ("focus", 0., 0.),
                Event::Focus(false) => ("blur", 0., 0.),
                Event::Visibility(true) => ("show", 0., 0.),
                Event::Visibility(false) => ("hide", 0., 0.),
                _ => ("other", 0., 0.),
            };
            let frame = matches!(event, Event::Frame(_));
            let which = if i == 0 { 0 } else { self.opens.len() - 1 };

            let driver = &mut self.windows[i].1;
            let previous = driver.presenter().serial();
            let at = host.now();
            let t = Instant::now();
            let deliver = i == 0 || !frame || !self.limit || previous == 0;
            if deliver {
                driver.event(host, id, event);
            }
            let elapsed = t.elapsed();
            let after = driver.presenter().serial();
            if i > 0 && frame {
                self.causes
                    .push((which + 1, at, driver.stats().cause.kind, after));
            }
            if frame && deliver {
                self.opens[which].first_draw.get_or_insert(elapsed);
                if self.opens[which].first_presented.is_none() {
                    self.opens[which].first_presented = driver.presenter().presented_at(1);
                }
            }
            if i > 0 || !frame || after <= 5 {
                let phases = if frame && deliver {
                    driver.stats().phases
                } else {
                    Default::default()
                };
                self.entries.push(Item {
                    index: which + 1,
                    kind,
                    at,
                    elapsed,
                    width,
                    scale,
                    paint: phases.paint,
                    render: phases.render,
                    serial: if previous == after { 0 } else { after },
                    presented: None,
                    dropped: false,
                });
            }
            if i == 0 && frame {
                if self.wait_open {
                    self.wait_open = false;
                    self.open(host);
                    host.set_timer(host.now() + Duration::from_millis(340), CLOSE);
                }
            }
        }
    }
    fn wake(&mut self, host: &mut dyn Host) {
        if let Some((_, driver)) = self.windows.get(1) {
            let p = driver.presenter();
            let s = p.serial();
            self.wakes.push((
                self.opens.len(),
                host.now(),
                s,
                p.was_dropped(s),
                p.presented_at(s),
            ));
        }
        for (_, driver) in &mut self.windows {
            driver.wake(host);
        }
    }
    fn command(&mut self, host: &mut dyn Host, command: Command) {
        match command {
            Command::Timer(OPEN) => {
                if matches!(self.mode(), Mode::AfterPrimary | Mode::EarlyAfter) && self.native {
                    self.wait_open = true;
                } else {
                    self.open(host);
                    host.set_timer(host.now() + Duration::from_millis(340), CLOSE);
                }
            }
            Command::Timer(CLOSE) => {
                let (id, mut driver) = self.windows.pop().unwrap();
                let current = self.opens.len();
                for e in self
                    .entries
                    .iter_mut()
                    .filter(|e| e.index == current && e.serial != 0)
                {
                    e.presented = driver.presenter().presented_at(e.serial);
                    e.dropped = driver.presenter().was_dropped(e.serial);
                    if let Some(at) = e.presented {
                        self.opens
                            .last_mut()
                            .unwrap()
                            .first_presented
                            .get_or_insert(at);
                    }
                }
                driver.cancel_frame_timer(host);
                host.close_window(id);
                host.set_timer(
                    host.now() + Duration::from_millis(240 + (current as u64 * 13) % 37),
                    if self.opens.len() > self.rounds {
                        END
                    } else {
                        OPEN
                    },
                );
            }
            Command::Timer(END) => {
                self.report();
                host.quit();
            }
            _ => self.windows[0].1.command(host, command),
        }
    }
}
fn main() {
    let mut args = std::env::args().skip(1);
    let native = match args.next().as_deref() {
        Some("--script") => false,
        Some("--native") => true,
        _ => panic!("choose --script or --native"),
    };
    let rounds = args.next().map_or(8, |arg| arg.parse::<usize>().unwrap());
    assert!((1..=32).contains(&rounds));
    let modes = match args.next().as_deref() {
        Some("mixed") => vec![
            Mode::Default,
            Mode::EarlyAfter,
            Mode::Early,
            Mode::AfterPrimary,
            Mode::EarlyAfter,
            Mode::Default,
            Mode::AfterPrimary,
            Mode::Early,
        ],
        Some("after") => vec![Mode::AfterPrimary],
        Some("timer") => vec![Mode::Default],
        _ => panic!("choose mixed, timer or after"),
    };
    let probe = Probe {
        causes: Vec::with_capacity(2048),
        wakes: Vec::with_capacity(2048),
        modes,
        entries: Vec::with_capacity(1024),
        wait_open: false,
        limit: args.next().as_deref() != Some("--all"),
        native,
        rounds,
        windows: Vec::with_capacity(2),
        opens: Vec::with_capacity(rounds + 1),
    };
    if native {
        ev_host::mac::run(probe);
    } else {
        let mut script = Script::new(probe);
        script.advance(Duration::from_secs(60));
    }
}
