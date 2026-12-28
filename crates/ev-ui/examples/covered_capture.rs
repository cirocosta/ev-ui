//! Native probe for screen suppression, offscreen capture and idle reveal.

#[cfg(target_os = "macos")]
mod native {
    use std::time::Duration;

    use ev_ui::draw::color::Rgba;
    use ev_ui::host::mac::is_confirmed_occluded;
    use ev_ui::host::{Command, FrameTime, Time, WindowId, WindowOptions};
    use ev_ui::selection_measure::{self, DRAIN_TIMER};
    use ev_ui::{App, Capture, EventCx, Id, Sizing, Style, Theme, Ui};

    const MARKERS: [u32; 4] = [0xff00_00ff, 0x00ff_00ff, 0xff00_ffff, 0x00ff_ffff];
    const LAST: usize = MARKERS.len() - 1;
    const TICK: Duration = Duration::from_millis(100);
    const TIMEOUT: Duration = Duration::from_secs(8);

    enum Stage {
        Warm,
        Cover(WindowId),
        Updating(WindowId),
        Reveal(Time),
        Done,
    }

    struct Probe {
        stage: Stage,
        deadline: Time,
        marker: usize,
        frames: Vec<(FrameTime, usize)>,
        capture_at: Option<FrameTime>,
        captured: bool,
    }

    impl App for Probe {
        fn start(&mut self, cx: &mut EventCx) {
            selection_measure::start_draws(cx.window());
            self.deadline = cx.now() + TIMEOUT;
            arm(cx, 3 * TICK);
        }

        fn build(&mut self, ui: &mut Ui) {
            let time = *ui.frame_time();
            self.frames.push((time, self.marker));
            let marker = Style::column()
                .size(Sizing::Fixed(400.0), Sizing::Fixed(300.0))
                .fill(Rgba::hex(MARKERS[self.marker]));
            ui.container(Id::new("marker"), &marker, |_| {});
            if matches!(self.stage, Stage::Updating(_))
                && self.marker == LAST
                && self.capture_at.is_none()
            {
                self.capture_at = Some(time);
                ui.capture(LAST as u64);
            }
        }

        fn captured(&mut self, tag: u64, pixels: &Capture) {
            assert_eq!(tag, LAST as u64);
            let offset = ((pixels.height / 2 * pixels.width) + pixels.width / 2) as usize * 4;
            let expected = [255, 255, 0, 255];
            assert_eq!(&pixels.bgra[offset..offset + 4], &expected);
            println!("current covered marker BGRA={expected:?}");
            self.captured = true;
        }

        fn command(&mut self, cx: &mut EventCx, command: Command) {
            if command != Command::Timer(DRAIN_TIMER) {
                return;
            }
            assert!(cx.now() < self.deadline, "covered capture probe timed out");
            match self.stage {
                Stage::Warm => {
                    let report = selection_measure::stop().expect("warm draw trace");
                    selection_measure::start_draws(cx.window());
                    if report.draws.iter().any(|draw| draw.presented.is_some()) {
                        self.stage = Stage::Cover(cx.host().open_window(WindowOptions {
                            title: "covered capture shield".into(),
                            size: (840.0, 620.0),
                            ..WindowOptions::default()
                        }));
                    } else {
                        // presentation can arrive after the first timer on a busy display
                        cx.request_frame();
                    }
                }
                Stage::Cover(cover) => {
                    if cx.native_window().is_some_and(is_confirmed_occluded) {
                        self.stage = Stage::Updating(cover);
                    }
                }
                Stage::Updating(cover) if self.captured => {
                    self.stage = Stage::Reveal(cx.now());
                    // No producer updates or redraw requests after this point.
                    cx.host().close_window(cover);
                }
                Stage::Updating(_) if self.marker < LAST => {
                    assert!(cx.native_window().is_some_and(is_confirmed_occluded));
                    self.marker += 1;
                    cx.request_frame();
                }
                Stage::Updating(_) => {}
                Stage::Reveal(revealed) => {
                    if cx.now() - revealed >= 6 * TICK {
                        self.check(revealed);
                        self.stage = Stage::Done;
                        if std::env::var_os("EV_COVERED_CAPTURE_STAY").is_none() {
                            cx.host().quit();
                        }
                        return;
                    }
                }
                Stage::Done => return,
            }
            arm(cx, TICK);
        }
    }

    impl Probe {
        fn check(&self, revealed: Time) {
            let trace = selection_measure::stop().expect("draw trace");
            assert_eq!(trace.evicted, 0);
            assert_eq!(trace.overflow, 0);
            let capture_at = self.capture_at.expect("a covered frame requested capture");
            for marker in 1..=LAST {
                let time = self
                    .frames
                    .iter()
                    .find(|(_, value)| *value == marker)
                    .unwrap()
                    .0;
                let covered = trace.draws.iter().find(|draw| draw.time == time).unwrap();
                assert!(covered.skipped, "covered marker {marker} drew to screen");
                assert!(covered.serial.is_none());
                assert!(
                    covered.render_timing.is_none(),
                    "covered frame attempted acquisition"
                );
                assert!(time.now <= capture_at.now);
                println!("covered marker={marker} screen serial delta=none drawable attempt=none");
            }
            let mut submissions = trace
                .draws
                .iter()
                .filter(|draw| draw.time.now >= revealed && draw.serial.is_some());
            let first = submissions
                .next()
                .expect("reveal requested a screen submission");
            assert!(
                first.presented.is_some(),
                "reveal submission did not present"
            );
            assert!(
                submissions.next().is_none(),
                "reveal issued another submission"
            );
            assert_eq!(
                self.frames
                    .iter()
                    .find(|(time, _)| *time == first.time)
                    .unwrap()
                    .1,
                LAST,
            );
            println!(
                "first visible presentation serial={:?} marker={LAST}",
                first.serial
            );
        }
    }

    fn arm(cx: &mut EventCx, delay: Duration) {
        let at = cx.now() + delay;
        cx.host().set_timer(at, DRAIN_TIMER);
    }

    pub fn run() -> ! {
        ev_ui::run(
            |_| Probe {
                stage: Stage::Warm,
                deadline: Time::default(),
                marker: 0,
                frames: Vec::new(),
                capture_at: None,
                captured: false,
            },
            WindowOptions {
                title: "covered capture probe".into(),
                size: (400.0, 300.0),
                ..WindowOptions::default()
            },
            |cx| Theme::dark(&*cx.shaper),
        )
    }
}

#[cfg(target_os = "macos")]
fn main() {
    native::run();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("covered_capture requires macOS");
    std::process::exit(1);
}
