//! open a static window while another animates. measure the caller's
//! entire open and the first window's real presentation intervals.
//!
//! the handler queues the request until it dispatches the animated
//! window's next clock frame. use `--direct` for a timer-driven open.

#[cfg(any(target_os = "macos", test))]
mod cadence {
    use std::time::Duration;

    use ev_ui::host::Time;

    // include both intervals that cross the measurement boundaries.
    // without a presentation on either side the result is inconclusive.
    fn max_gap(times: &[Time], start: Time, until: Time) -> Option<Duration> {
        let begin = times.partition_point(|&at| at < start).checked_sub(1)?;
        let end = times.partition_point(|&at| at < until);
        times
            .get(begin..=end)?
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .max()
    }

    // allow 1% timestamp jitter on a fixed-rate display.
    pub(super) fn matches_refresh(gap: Duration, refresh: Duration) -> bool {
        gap.abs_diff(refresh) <= refresh / 100
    }

    pub(super) fn measure(
        times: &[Time],
        requested: Time,
        until: Time,
        refresh: Duration,
    ) -> Result<Duration, &'static str> {
        if refresh.is_zero() {
            return Err("no initial display ticks");
        }
        let before = times.partition_point(|&at| at < requested);
        let baseline = times[..before]
            .last_chunk::<9>()
            .ok_or("need eight primary intervals before the open request")?;
        if !baseline
            .windows(2)
            .all(|pair| matches_refresh(pair[1] - pair[0], refresh))
        {
            return Err("primary cadence already unstable before the open request");
        }
        max_gap(times, requested, until).ok_or("missing primary presentations around the open")
    }

    #[test]
    fn require_a_steady_primary_before_the_request() {
        let t = Time::from_nanos;
        let mut frames: [_; 12] = std::array::from_fn(|i| t(i as u64 * 100));
        let refresh = Duration::from_nanos(100);
        let check = |times: &[Time]| measure(times, t(900), t(1100), refresh);
        assert_eq!(check(&frames), Ok(refresh));
        assert!(check(&frames[1..]).is_err());
        frames[9] = t(951);
        assert_eq!(check(&frames), Ok(Duration::from_nanos(151)));
        frames[9] = t(900);
        frames[4] = t(401);
        assert_eq!(check(&frames), Ok(refresh));
        frames[4] = t(402);
        assert!(check(&frames).is_err());
        assert!(measure(&frames, t(900), t(1100), Duration::ZERO).is_err());
    }

    #[test]
    fn measure_across_the_call_and_through_first_paint() {
        let t = Time::from_nanos;
        let times = [0, 1, 4, 5, 9, 11].map(t);
        let measure = |times| max_gap(times, t(2), t(8));
        assert_eq!(measure(&times), Some(Duration::from_nanos(4)));
        assert_eq!(measure(&times[2..]), None);
        assert_eq!(measure(&times[..4]), None);
        assert_eq!(max_gap(&times, t(2), t(4)), Some(Duration::from_nanos(3)));
    }
}

#[cfg(target_os = "macos")]
mod native {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::time::Duration;

    use ev_ui::draw::color::Rgba;
    use ev_ui::host::{
        self, Command, Event, FrameKind, Handler, Host, Time, WindowId, WindowOptions,
    };
    use ev_ui::{App, Context, Driver, Id, MetalPresenter, Presenter, Style, Ui, WindowConfig};

    use super::cadence::{matches_refresh, measure};

    const OPEN: u64 = 1;
    const DRAIN: u64 = 2;
    const FINISH: u64 = 3;
    const TIMEOUT: u64 = 4;

    struct Panel {
        // keep each window's preparation workers alive until it closes.
        _context: Context,
        animate: bool,
        phase: u8,
    }

    impl App for Panel {
        fn build(&mut self, ui: &mut Ui) {
            if self.animate {
                self.phase = self.phase.wrapping_add(1);
                ui.request_frame();
            } else {
                // an unhandled appearance event would request a second
                // draw and could mask a dropped first submission.
                for event in ui.events() {
                    event.consume();
                }
            }
            let fill = Rgba::new(40, 80, 95 + self.phase.abs_diff(128), 255);
            ui.container(Id::new("panel"), &Style::column().grow().fill(fill), |_| {});
        }
    }

    type Outcome = Result<(), String>;

    pub fn run() -> Outcome {
        let mut probe = Probe::default();
        for arg in std::env::args().skip(1) {
            match arg.as_str() {
                "--direct" => probe.direct = true,
                "--serials" => probe.serials = true,
                _ => return Err(format!("unknown option {arg}, use --direct or --serials")),
            }
        }
        let result = Rc::clone(&probe.result);
        host::mac::run(probe);
        result.take().ok_or("measurement interrupted")?
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Feedback {
        Shown(Time),
        Dropped,
        Missing,
    }

    struct Tracked {
        id: WindowId,
        driver: Driver<Panel, MetalPresenter>,
        reports: Vec<Feedback>,
        settled: usize,
    }

    impl Tracked {
        // the renderer keeps a short history. save results before later
        // submissions reuse its slots, then poll again after animation stops.
        fn poll(&mut self) {
            let presenter = self.driver.presenter();
            let count = usize::try_from(presenter.serial()).expect("short measurement");
            self.reports.resize(count, Feedback::Missing);
            for (index, report) in self.reports.iter_mut().enumerate().skip(self.settled) {
                if *report == Feedback::Missing {
                    let serial = index as u64 + 1;
                    if let Some(at) = presenter.presented_at(serial) {
                        *report = Feedback::Shown(at);
                    } else if presenter.was_dropped(serial) {
                        *report = Feedback::Dropped;
                    }
                }
                // reports can arrive out of order. retire only a complete prefix.
                if index == self.settled && *report != Feedback::Missing {
                    self.settled += 1;
                }
            }
        }

        fn presented(&mut self, name: &str, details: bool) -> Vec<Time> {
            self.poll();
            let mut shown = Vec::new();
            let mut dropped = 0;
            let mut missing = 0;
            for (serial, report) in (1..).zip(&self.reports) {
                match report {
                    Feedback::Shown(at) => shown.push(*at),
                    Feedback::Dropped => dropped += 1,
                    Feedback::Missing => missing += 1,
                }
                if details {
                    println!("{name} serial={serial} {report:?}");
                }
            }
            println!(
                "{name} shown={} dropped={dropped} missing={missing}",
                shown.len()
            );
            shown.sort_unstable();
            shown
        }
    }

    #[derive(Default)]
    struct Probe {
        result: Rc<Cell<Option<Outcome>>>,
        windows: Vec<Tracked>,
        direct: bool,
        serials: bool,
        refresh: Duration,
        requested: Option<Time>,
        start: Time,
        elapsed: [Duration; 2],
    }

    impl Probe {
        fn open(&mut self, host: &mut dyn Host) {
            let index = self.windows.len();
            let first = index == 0;
            let config = WindowConfig {
                options: WindowOptions {
                    size: if first { (740., 480.) } else { (320., 200.) },
                    title: if first { "animation" } else { "open probe" }.into(),
                    ..WindowOptions::default()
                },
                ..WindowConfig::default()
            };
            let start = host.now();
            let (id, driver) = match config.open(
                host,
                |cx| Panel {
                    _context: cx.clone(),
                    animate: first,
                    phase: 0,
                },
                Context::system_theme,
            ) {
                Ok(window) => window,
                Err(error) => return self.finish(host, Err(error)),
            };
            self.elapsed[index] = host.now() - start;
            self.windows.push(Tracked {
                id,
                driver,
                reports: Vec::with_capacity(512),
                settled: 0,
            });
            if first {
                host.set_timer(host.now() + Duration::from_secs(1), OPEN);
            } else {
                self.start = start;
                host.set_timer(host.now() + self.refresh * 12, DRAIN);
            }
        }

        fn finish(&self, host: &mut dyn Host, result: Outcome) {
            self.result.set(Some(result));
            host.quit();
        }

        fn report(&mut self) -> Outcome {
            let refresh = self.refresh;
            let requested = self.requested.ok_or("missing open request")?;
            let primary = self.windows[0].presented("primary", self.serials);
            let peer = self.windows[1].presented("secondary", self.serials);
            let first = peer.first().map(|&at| at - requested);
            println!(
                "open first={:.3?} second={:.3?} refresh={refresh:.3?}",
                self.elapsed[0], self.elapsed[1]
            );
            println!(
                "wait_before_open={:.3?} request_to_secondary={first:.3?}",
                self.start - requested
            );
            // include time spent waiting for a frame as well as the open.
            let until = self.start + self.elapsed[1] + refresh * 8;
            let max = measure(&primary, requested, until, refresh)?;
            println!("primary_max_gap={max:.3?}");
            first.ok_or("no confirmed secondary presentation")?;
            if self.elapsed[1] >= refresh || max > refresh + refresh / 2 {
                return Err("missed the budget on this display".into());
            }
            Ok(())
        }
    }

    impl Handler for Probe {
        fn start(&mut self, host: &mut dyn Host) {
            self.open(host);
        }

        fn event(&mut self, host: &mut dyn Host, id: WindowId, event: Event) {
            let mut open = false;
            if let Event::Frame(frame) = &event
                && self.windows.first().is_some_and(|w| w.id == id)
                && frame.kind == FrameKind::Clock
            {
                let interval = Duration::from_nanos(frame.interval);
                if self.requested.is_none() {
                    self.refresh = interval;
                } else if !matches_refresh(interval, self.refresh) {
                    return self.finish(host, Err("primary refresh rate changed".into()));
                } else {
                    open = self.windows.len() == 1 && !self.direct;
                }
            }
            if let Some(window) = self.windows.iter_mut().find(|w| w.id == id) {
                window.driver.event(host, id, event);
                window.poll();
            }
            // finish the primary draw before doing synchronous AppKit work.
            if open {
                host.cancel_timer(TIMEOUT);
                self.open(host);
            }
        }

        fn wake(&mut self, host: &mut dyn Host) {
            for window in &mut self.windows {
                window.driver.wake(host);
            }
        }

        fn command(&mut self, host: &mut dyn Host, command: Command) {
            match command {
                Command::Timer(OPEN) => {
                    self.requested = Some(host.now());
                    if self.direct {
                        self.open(host);
                    } else {
                        // an occluded window can stop receiving frames.
                        host.set_timer(host.now() + Duration::from_secs(1), TIMEOUT);
                    }
                }
                Command::Timer(TIMEOUT) => {
                    self.finish(host, Err("no clock tick after the open request".into()));
                }
                Command::Timer(DRAIN) => {
                    self.windows[0].driver.app_mut().animate = false;
                    host.set_timer(host.now() + Duration::from_millis(300), FINISH);
                }
                Command::Timer(FINISH) => {
                    let outcome = self.report();
                    self.finish(host, outcome);
                }
                _ => {
                    let index = self
                        .windows
                        .iter()
                        .position(|w| command == Command::Timer(w.driver.frame_timer()))
                        .unwrap_or(0);
                    self.windows[index].driver.command(host, command);
                }
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn main() -> Result<(), String> {
    native::run()
}

#[cfg(not(target_os = "macos"))]
fn main() -> Result<(), String> {
    Err("window_open requires macOS".into())
}
