//! open a static window while another animates. measure the caller's
//! entire open and the first window's real presentation intervals.
//!
//! the handler queues the request until it dispatches the animated
//! window's next clock frame. use `--direct` for a timer-driven open, or
//! `--no-open` for the matched primary-only control.

#[cfg(any(target_os = "macos", test))]
mod cadence {
    use std::time::Duration;

    use ev_ui::host::Time;

    // Every mode observes the same request-relative window. A later
    // drain can collect feedback but cannot extend this measurement.
    pub(super) const OBSERVATION_REFRESHES: u32 = 12;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum Secondary {
        NotRequested,
        OpenNotStarted,
        InWindow(Duration),
        Late(Duration),
        Missing,
    }

    pub(super) fn observation_end(requested: Time, refresh: Duration) -> Time {
        requested + refresh * OBSERVATION_REFRESHES
    }

    pub(super) fn secondary(first: Option<Time>, requested: Time, until: Time) -> Secondary {
        match first {
            Some(at) if (requested..until).contains(&at) => Secondary::InWindow(at - requested),
            Some(at) if at >= until => Secondary::Late(at - requested),
            _ => Secondary::Missing,
        }
    }

    pub(super) fn verdict(
        open_time: Duration,
        max_gap: Duration,
        refresh: Duration,
        secondary: Secondary,
    ) -> Result<(), &'static str> {
        if open_time >= refresh || max_gap > refresh + refresh / 2 {
            return Err("missed the budget on this display");
        }
        match secondary {
            Secondary::NotRequested | Secondary::InWindow(_) => Ok(()),
            Secondary::OpenNotStarted => Err("inconclusive: no open within observation window"),
            Secondary::Late(_) => {
                Err("inconclusive: first secondary presentation after observation")
            }
            Secondary::Missing => Err("inconclusive: no confirmed secondary presentation"),
        }
    }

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
    fn drain_receipts_do_not_extend_the_observation_window() {
        let t = Time::from_nanos;
        let refresh = Duration::from_nanos(100);
        let requested = t(900);
        let until = observation_end(requested, refresh);
        assert_eq!(until, t(2100));
        let frames: [_; 23] = std::array::from_fn(|i| t(i as u64 * 100));
        assert_eq!(measure(&frames, requested, until, refresh), Ok(refresh));
        assert!(measure(&frames[..21], requested, until, refresh).is_err());
        assert_eq!(
            secondary(Some(t(2099)), requested, until),
            Secondary::InWindow(Duration::from_nanos(1199))
        );
        assert_eq!(
            secondary(Some(t(2100)), requested, until),
            Secondary::Late(Duration::from_nanos(1200))
        );
        assert_eq!(secondary(None, requested, until), Secondary::Missing);
    }

    #[test]
    fn the_report_requires_comparable_receipts_and_preserves_cadence_budgets() {
        let ms = Duration::from_millis;
        let refresh = ms(16);
        let classify = |open, gap, secondary| verdict(open, gap, refresh, secondary);
        let in_window = Secondary::InWindow(ms(50));
        assert_eq!(classify(ms(1), refresh, in_window), Ok(()));
        assert_eq!(
            classify(Duration::ZERO, refresh, Secondary::NotRequested),
            Ok(())
        );
        assert!(
            classify(ms(1), refresh, Secondary::Late(ms(490)))
                .unwrap_err()
                .contains("after observation")
        );
        assert!(
            classify(ms(1), refresh, Secondary::Missing)
                .unwrap_err()
                .contains("no confirmed")
        );
        assert!(
            classify(Duration::ZERO, refresh, Secondary::OpenNotStarted)
                .unwrap_err()
                .contains("no open")
        );
        assert!(
            classify(refresh, refresh, in_window)
                .unwrap_err()
                .contains("missed the budget")
        );
        assert_eq!(classify(ms(1), ms(24), in_window), Ok(()));
        assert!(
            classify(Duration::ZERO, ms(25), Secondary::NotRequested)
                .unwrap_err()
                .contains("missed the budget")
        );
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

    use super::cadence::{
        Secondary, matches_refresh, measure, observation_end, secondary, verdict,
    };

    const OPEN: u64 = 1;
    const DRAIN: u64 = 2;
    const FINISH: u64 = 3;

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
                "--direct" if probe.mode == Mode::Aligned => probe.mode = Mode::Direct,
                "--no-open" if probe.mode == Mode::Aligned => probe.mode = Mode::NoOpen,
                "--serials" => probe.serials = true,
                _ => {
                    return Err(format!(
                        "unknown or conflicting option {arg}, use --direct or --no-open, optionally --serials"
                    ));
                }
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

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    enum Mode {
        #[default]
        Aligned,
        Direct,
        NoOpen,
    }

    #[derive(Default)]
    struct Probe {
        result: Rc<Cell<Option<Outcome>>>,
        windows: Vec<Tracked>,
        mode: Mode,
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
            let until = observation_end(requested, refresh);
            println!(
                "mode={:?} observation={:.3?} refresh={refresh:.3?}",
                self.mode,
                until - requested
            );
            let first = if let Some(peer) = self.windows.get_mut(1) {
                let shown = peer.presented("secondary", self.serials);
                let first = secondary(shown.first().copied(), requested, until);
                println!(
                    "open first={:.3?} second={:.3?}",
                    self.elapsed[0], self.elapsed[1]
                );
                println!(
                    "open_entry={:.3?} open_return={:.3?} secondary={first:?}",
                    self.start - requested,
                    self.start + self.elapsed[1] - requested
                );
                first
            } else {
                let first = if self.mode == Mode::NoOpen {
                    Secondary::NotRequested
                } else {
                    Secondary::OpenNotStarted
                };
                println!("secondary={first:?}");
                first
            };
            let max = measure(&primary, requested, until, refresh)?;
            println!("primary_max_gap={max:.3?}");
            verdict(self.elapsed[1], max, refresh, first).map_err(str::to_owned)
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
                    open = self.windows.len() == 1 && self.mode == Mode::Aligned;
                }
            }
            if let Some(window) = self.windows.iter_mut().find(|w| w.id == id) {
                window.driver.event(host, id, event);
                window.poll();
            }
            // finish the primary draw before doing synchronous AppKit work.
            if open
                && self
                    .requested
                    .is_some_and(|requested| host.now() < observation_end(requested, self.refresh))
            {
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
                    if self.refresh.is_zero() {
                        return self.finish(host, Err("no initial display ticks".into()));
                    }
                    let requested = host.now();
                    self.requested = Some(requested);
                    // Keep the primary drawing past the comparison boundary
                    // for the closing interval; the drain does not count.
                    host.set_timer(
                        observation_end(requested, self.refresh) + self.refresh * 4,
                        DRAIN,
                    );
                    if self.mode == Mode::Direct {
                        self.open(host);
                    }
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
