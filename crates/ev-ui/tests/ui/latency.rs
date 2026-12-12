//! Input-to-present accounting through the driver, with control over
//! submission attempts and the arrival of presentation reports.

use crate::common;

use std::sync::Arc;
use std::time::Duration;

use common::TestApp;
use common::events::{at, pointer_move, right_down};
use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::color::{Paint, Palette, Rgba};
use ev_draw::frame::Frame;
use ev_draw::render::{NullRenderer, RenderStats, Renderer};
use ev_draw::text::FixedShaper;
use ev_host::{Command, Event, FrameKind, FrameTime, Script, Time, Window, WindowOptions};
use ev_ui::{Driver, Id, Presentation, Presenter, Role, Sizing, Style, Theme, Ui};

/// Frame `n` is presented at `n` seconds, so a latency is easy to read.
struct Tracking {
    inner: NullRenderer,
    serial: u64,
    next: Presentation,
    last: Presentation,
    reports_through: u64,
    capture_attempts: u32,
}

impl Presenter for Tracking {
    fn present(
        &mut self,
        frame: &Frame,
        palette: &Palette,
        window: &mut dyn Window,
        time: &FrameTime,
    ) -> RenderStats {
        self.last = if time.kind == FrameKind::Resize || window.is_visible() {
            std::mem::replace(&mut self.next, Presentation::Submitted)
        } else {
            Presentation::Covered
        };
        if self.last != Presentation::Submitted {
            return RenderStats {
                skipped: true,
                atlas_pending: self.last == Presentation::Deferred,
                ..RenderStats::default()
            };
        }
        self.serial += 1;
        self.inner.render(frame, palette)
    }

    fn disposition(&self, _stats: &RenderStats) -> Presentation {
        self.last
    }

    fn serial(&self) -> u64 {
        self.serial
    }

    fn capture(&mut self, _: &Frame, _: &Palette) -> Option<ev_ui::Capture> {
        self.capture_attempts += 1;
        None
    }

    fn presented_at(&self, serial: u64) -> Option<Time> {
        (serial > 0 && serial <= self.serial && serial <= self.reports_through)
            .then(|| Time::from_nanos(serial * 1_000_000_000))
    }
}

fn script() -> Script<Driver<TestApp, Tracking>> {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 14);
    let atlas = Atlas::default();
    let presenter = Tracking {
        inner: NullRenderer::new(arena.clone(), heap, atlas.clone()),
        serial: 0,
        next: Presentation::Submitted,
        last: Presentation::Submitted,
        reports_through: u64::MAX,
        capture_attempts: 0,
    };
    let shaper = Arc::new(FixedShaper);
    let theme = Theme::dark(&*shaper);
    let app = TestApp {
        build: Box::new(|ui: &mut Ui| {
            let style = Style::row().size(Sizing::Fixed(100.0), Sizing::Fixed(40.0));
            ui.clickable(Id::new("b"), Role::Button, "b", &style, |_, _| {});
        }),
        paint: None,
        paint_float: None,
        events: Vec::new(),
        commands: Vec::new(),
        wakes: 0,
        wake_result: false,
        drain_before_wake: false,
        on_wake: None,
        builds: 0,
        on_start: None,
        after_build: None,
        on_command: None,
        starts: Vec::new(),
    };
    let driver = Driver::new(
        app,
        presenter,
        shaper,
        atlas,
        arena,
        WindowOptions::default(),
        theme,
    );
    Script::new(driver)
}

#[test]
fn latency_is_presented_time_minus_the_oldest_input_of_each_frame() {
    let mut script = script();
    let window = script.windows()[0];
    while script.frame(window) {}
    // the first frame had no input: no sample
    assert_eq!(script.handler().latency().samples, 0);

    // frame 2 shows a hover that began at 1.5 s: 0.5 s; two events of the
    // frame count from the older one
    script.send(window, at(pointer_move(50.0, 20.0), 1_500_000_000));
    while script.frame(window) {}
    // frame 3: the pointer leaves at 2.25 s, presented at 3 s
    script.send(window, at(pointer_move(500.0, 500.0), 2_250_000_000));
    while script.frame(window) {}

    let latency = script.handler().latency();
    assert_eq!(latency.samples, 2);
    assert_eq!(latency.p50, Duration::from_millis(500));
    assert_eq!(latency.max, Duration::from_millis(750));
    assert_eq!(
        script.handler().stats().presented[0],
        Some(Time::from_nanos(2_000_000_000)),
        "the frame before the last, as the presenter reports it"
    );

    script.handler_mut().reset_latency();
    assert_eq!(script.handler().latency().samples, 0);
}

#[test]
fn a_skipped_frame_cannot_reuse_the_previous_presentation_time() {
    let mut script = script();
    let window = script.windows()[0];
    while script.frame(window) {}
    let serial = script.handler().presenter().serial();
    script.handler_mut().presenter_mut().next = Presentation::Unavailable;
    script.handler_mut().presenter_mut().reports_through = serial;

    script.send(window, at(pointer_move(50.0, 20.0), 1_500_000_000));
    assert!(script.frame(window));
    assert!(script.handler().stats().render.skipped);
    assert_eq!(script.handler().presenter().serial(), serial);
    assert_eq!(script.handler().latency().samples, 0);
    assert!(script.frame(window));
    assert_eq!(script.handler().presenter().serial(), serial + 1);
    assert_eq!(script.handler().latency().samples, 0);
    assert!(!script.frame(window));

    // a later draw can collect the delayed report without crediting its own serial
    script.handler_mut().presenter_mut().reports_through = serial + 1;
    script.send(window, Event::Visibility(true));
    assert!(script.frame(window));
    assert_eq!(script.handler().latency().samples, 1);
    assert_eq!(script.handler().latency().max, Duration::from_millis(500));
}

#[test]
fn retry_a_visible_skipped_scene() {
    let mut script = script();
    let window = script.windows()[0];
    while script.frame(window) {}
    let serial = script.handler().presenter().serial();

    script.handler_mut().app_mut().build = Box::new(|ui| {
        let style = Style::row().size(Sizing::Fixed(100.0), Sizing::Fixed(40.0));
        ui.clickable(Id::new("b"), Role::Button, "changed", &style, |_, _| {});
    });
    script.handler_mut().presenter_mut().next = Presentation::Unavailable;
    script.send(window, Event::Visibility(true));
    assert!(script.frame(window));
    assert!(script.handler().stats().render.skipped);
    assert_eq!(script.handler().presenter().serial(), serial);
    assert!(script.frame(window), "the new scene is stranded");
    assert_eq!(script.handler().presenter().serial(), serial + 1);
    assert_eq!(script.handler().stats().cause.kind, "retry");
    assert!(!script.frame(window));
}

#[test]
fn a_newer_scene_replaces_a_miss_and_carries_the_oldest_input_once() {
    let mut script = script();
    let window = script.windows()[0];
    while script.frame(window) {}
    script.handler_mut().presenter_mut().next = Presentation::Unavailable;
    script.send(window, at(right_down(50.0, 20.0), 1_500_000_000));
    assert!(script.frame(window));
    assert_eq!(script.handler().app().events.len(), 1);
    assert_eq!(script.handler().latency().samples, 0);

    let fill = Rgba::new(10, 20, 30, 255);
    script.handler_mut().app_mut().build = Box::new(move |ui| {
        let style = Style::row()
            .size(Sizing::Fixed(100.0), Sizing::Fixed(40.0))
            .fill(fill);
        ui.clickable(Id::new("b"), Role::Button, "new", &style, |_, _| {});
    });
    script.send(window, at(pointer_move(500.0, 500.0), 1_750_000_000));
    assert!(script.frame(window));
    let driver = script.handler();
    assert!(
        driver
            .presenter()
            .inner
            .resolved()
            .any(|(instance, _)| instance.fill_paint() == Paint::Literal(fill))
    );
    assert_eq!(
        driver.app().events.len(),
        1,
        "the click was delivered twice"
    );
    assert_eq!(driver.latency().samples, 1);
    assert_eq!(driver.latency().max, Duration::from_millis(500));
    assert_eq!(
        driver.stats().oldest_input,
        Some(Time::from_nanos(1_500_000_000))
    );
    script.send(window, Event::Visibility(true));
    assert!(script.frame(window));
    assert_eq!(script.handler().latency().samples, 1);
    assert_eq!(script.handler().stats().oldest_input, None);
    assert!(!script.frame(window));
}

#[test]
fn presentation_history_leaves_holes_for_missed_attempts() {
    let mut script = script();
    let window = script.windows()[0];
    while script.frame(window) {}
    let first = Some(Time::from_nanos(1_000_000_000));
    script.handler_mut().presenter_mut().next = Presentation::Unavailable;
    script.send(window, Event::Visibility(true));
    assert!(script.frame(window));
    assert_eq!(script.handler().stats().presented[0], first);

    // a separate offscreen capture advances the serial between screen attempts
    script.handler_mut().presenter_mut().serial += 1;
    script.send(window, Event::Visibility(true));
    assert!(script.frame(window));
    assert_eq!(&script.handler().stats().presented[..2], &[None, first]);
}

#[test]
fn repeated_misses_park_until_new_demand() {
    let mut script = script();
    let window = script.windows()[0];
    while script.frame(window) {}
    let serial = script.handler().presenter().serial();
    script.send(window, Event::Visibility(true));
    for _ in 0..2 {
        script.handler_mut().presenter_mut().next = Presentation::Unavailable;
        assert!(script.frame(window));
        assert_eq!(script.handler().presenter().serial(), serial);
    }
    assert!(!script.frame(window));
    assert!(script.next_timer_delay().is_none());
    // an unrelated update still gets its own draw, without restarting a loop
    script.command(Command::Menu(1));
    script.handler_mut().presenter_mut().next = Presentation::Unavailable;
    assert!(script.frame(window));
    assert!(!script.frame(window));

    script.send(window, Event::Visibility(true));
    script.handler_mut().presenter_mut().next = Presentation::Unavailable;
    assert!(script.frame(window));
    assert!(script.frame(window));
    assert_eq!(script.handler().presenter().serial(), serial + 1);
    assert!(!script.frame(window));
}

#[test]
fn covered_updates_park_until_reveal_without_losing_pending_input() {
    let mut script = script();
    let window = script.windows()[0];
    while script.frame(window) {}
    let serial = script.handler().presenter().serial();
    script.handler_mut().presenter_mut().next = Presentation::Unavailable;
    script.send(window, at(pointer_move(50.0, 20.0), 1_500_000_000));
    assert!(script.frame(window));
    script.send(window, Event::Visibility(false));
    // the already requested retry now sees a covered window
    assert!(script.frame(window));
    assert!(!script.frame(window));
    script.command(Command::Menu(1));
    assert!(script.frame(window));
    assert!(script.handler().stats().render.skipped);
    assert_eq!(script.handler().presenter().serial(), serial);
    assert_eq!(script.handler().latency().samples, 0);
    assert!(!script.frame(window));

    script.send(window, Event::Visibility(true));
    assert!(script.frame(window));
    assert_eq!(script.handler().presenter().serial(), serial + 1);
    assert_eq!(script.handler().latency().samples, 1);
    assert_eq!(script.handler().latency().max, Duration::from_millis(500));
    assert!(!script.frame(window));
}

#[test]
fn a_covered_resize_submits_pending_input_once_and_stays_idle() {
    let mut script = script();
    let window = script.windows()[0];
    while script.frame(window) {}
    let serial = script.handler().presenter().serial();
    script.handler_mut().presenter_mut().reports_through = serial;
    script.send(window, at(pointer_move(50.0, 20.0), 1_500_000_000));
    script.send(window, Event::Visibility(false));
    assert!(script.frame(window));
    assert_eq!(script.handler().presenter().last, Presentation::Covered);
    assert!(!script.frame(window));

    // only the resize transaction draws while the window is covered
    assert!(script.resize(window, (500.0, 400.0), 2.0));
    assert_eq!(script.handler().presenter().serial(), serial + 1);
    assert_eq!(script.handler().latency().samples, 0);
    assert!(!script.frame(window));
    script.command(Command::Menu(1));
    assert!(script.frame(window));
    assert_eq!(script.handler().presenter().last, Presentation::Covered);
    assert_eq!(script.handler().presenter().serial(), serial + 1);
    assert!(!script.frame(window));
    assert!(script.next_timer_delay().is_none());

    // the delayed resize report owns the input even after a fresh reveal
    script.handler_mut().presenter_mut().reports_through = u64::MAX;
    script.send(window, Event::Visibility(true));
    assert!(script.frame(window));
    assert_eq!(script.handler().presenter().serial(), serial + 2);
    assert_eq!(script.handler().stats().oldest_input, None);
    assert_eq!(script.handler().latency().samples, 1);
    assert_eq!(script.handler().latency().max, Duration::from_millis(500));
    assert!(!script.frame(window));
}

#[test]
fn terminal_failure_abandons_the_receipt() {
    let mut script = script();
    let window = script.windows()[0];
    while script.frame(window) {}
    script.handler_mut().presenter_mut().next = Presentation::Failed;
    script.send(window, at(pointer_move(50.0, 20.0), 1_500_000_000));
    assert!(script.frame(window));
    assert!(!script.frame(window));
    script.send(window, Event::Visibility(true));
    assert!(script.frame(window));
    assert_eq!(script.handler().latency().samples, 0);
    assert_eq!(script.handler().stats().oldest_input, None);
}

#[test]
fn a_failed_screen_attempt_cannot_start_a_second_upload_for_capture() {
    let mut script = script();
    let window = script.windows()[0];
    let mut request = Some(7);
    script.handler_mut().app_mut().build = Box::new(move |ui| {
        if let Some(tag) = request.take() {
            ui.capture(tag);
        }
    });
    script.handler_mut().presenter_mut().next = Presentation::Failed;
    assert!(script.frame(window));
    assert_eq!(script.handler().presenter().capture_attempts, 0);
    assert!(!script.frame(window));
    assert!(script.next_timer_delay().is_none());
    for _ in 0..2 {
        script.send(window, Event::Visibility(true));
        assert!(script.frame(window));
        assert_eq!(script.handler().presenter().capture_attempts, 1);
        assert!(!script.frame(window));
    }
}

#[test]
fn atlas_progress_preserves_the_drawable_retry_and_input_receipt() {
    let mut script = script();
    let window = script.windows()[0];
    while script.frame(window) {}
    let serial = script.handler().presenter().serial();
    script.send(window, at(right_down(50.0, 20.0), 1_500_000_000));
    for _ in 0..4 {
        script.handler_mut().presenter_mut().next = Presentation::Deferred;
        assert!(script.frame(window));
        assert_eq!(script.handler().presenter().serial(), serial);
        assert_eq!(script.handler().latency().samples, 0);
    }
    script.handler_mut().presenter_mut().next = Presentation::Unavailable;
    assert!(script.frame(window));
    assert_eq!(script.handler().stats().cause.kind, "atlas");
    assert!(script.frame(window));
    assert_eq!(script.handler().stats().cause.kind, "retry");
    assert_eq!(script.handler().presenter().serial(), serial + 1);
    assert_eq!(script.handler().latency().samples, 1);
    assert_eq!(script.handler().latency().max, Duration::from_millis(500));
    assert_eq!(script.handler().app().events.len(), 1);
    assert!(!script.frame(window));
}

#[cfg(target_os = "macos")]
mod atlas_capture {
    use super::*;
    use ev_draw::atlas::GlyphSlot;
    use ev_draw::frame::Slot;
    use ev_draw::geom::{Point, Rect};
    use ev_draw::instance::Instance;
    use ev_draw::metal::{MetalBlocks, MetalRenderer};
    use ev_ui::{App, Capture, MetalPresenter, PaintCx};

    // the scripted window has no native layer. simulate occlusion only,
    // using real Metal for every submitted frame and capture.
    struct Screen {
        metal: MetalPresenter,
        covered: bool,
    }

    impl Screen {
        fn uploaded(&self) -> usize {
            self.metal.renderer().last_atlas_cost().uploaded_bytes
        }
    }

    impl Presenter for Screen {
        fn present(
            &mut self,
            frame: &Frame,
            palette: &Palette,
            window: &mut dyn Window,
            time: &FrameTime,
        ) -> RenderStats {
            self.covered = !window.is_visible();
            if self.covered {
                return RenderStats {
                    skipped: true,
                    ..RenderStats::default()
                };
            }
            self.metal.present(frame, palette, window, time)
        }

        fn disposition(&self, stats: &RenderStats) -> Presentation {
            if self.covered {
                Presentation::Covered
            } else {
                self.metal.disposition(stats)
            }
        }

        fn serial(&self) -> u64 {
            self.metal.serial()
        }

        fn capture(&mut self, frame: &Frame, palette: &Palette) -> Option<Capture> {
            self.metal.capture(frame, palette)
        }

        fn finish_frame(&mut self, frame: &mut Frame) {
            if self.covered {
                self.metal.renderer_mut().discard_frame(frame);
            } else {
                self.metal.finish_frame(frame);
            }
        }
    }

    struct Picture {
        glyph: GlyphSlot,
        request: Option<u64>,
        received: Vec<u64>,
    }

    impl App for Picture {
        fn build(&mut self, ui: &mut Ui) {
            if let Some(tag) = self.request.take() {
                ui.capture(tag);
            }
        }

        fn paint(&mut self, cx: &mut PaintCx) {
            let frame = cx.frame();
            let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
            let rect = Rect::new(0.0, 0.0, 16.0, 16.0);
            frame.over(
                Instance::image_glyph(rect, self.glyph, Paint::indexed(1)).color_bitmap(),
                slot,
            );
        }

        fn captured(&mut self, tag: u64, pixels: &Capture) {
            assert!(
                pixels
                    .bgra
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|&p| p == [0, 0, 255, 255])
            );
            self.received.push(tag);
        }
    }

    fn picture() -> Option<Script<Driver<Picture, Screen>>> {
        let Some(device) = MetalRenderer::system_device() else {
            eprintln!("skipped, no Metal device");
            return None;
        };
        let blocks = Arc::new(MetalBlocks::new(device.clone()));
        let arena = Arena::new(blocks.clone(), 256);
        let atlas = Atlas::new(512);
        let glyph = atlas.image(512, 512, &[255, 0, 0, 255].repeat(512 * 512));
        atlas.image(128, 128, &[0, 0, 255, 255].repeat(128 * 128));
        let renderer =
            MetalRenderer::new(device.clone(), arena.clone(), blocks, atlas.clone()).unwrap();
        let presenter = Screen {
            metal: MetalPresenter::offscreen(device, renderer, 16, 16).unwrap(),
            covered: false,
        };
        let app = Picture {
            glyph,
            request: Some(7),
            received: Vec::new(),
        };
        let options = WindowOptions {
            size: (16.0, 16.0),
            ..WindowOptions::default()
        };
        let driver = Driver::new(
            app,
            presenter,
            Arc::new(FixedShaper),
            atlas,
            arena,
            options,
            Theme::dark(&FixedShaper),
        );
        Some(Script::new(driver))
    }

    #[test]
    fn atlas_progress_retries_until_the_screen_and_capture_are_complete() {
        let Some(mut script) = picture() else { return };
        let window = script.windows()[0];
        for attempt in 1..=4 {
            if attempt == 2 {
                script.handler_mut().app_mut().request = Some(8);
            }
            assert!(script.frame(window), "stranded at attempt {attempt}");
            let driver = script.handler();
            assert_eq!(driver.stats().render.atlas_bytes, 256 * 1024);
            assert_eq!(driver.stats().render.atlas_pending, attempt != 4);
            if attempt != 4 {
                assert_eq!(driver.presenter().serial(), 0);
                assert_eq!(driver.app().received, [] as [u64; 0]);
            }
        }
        assert_eq!(script.handler().app().received, [8]);
        assert_eq!(
            script.handler().presenter().uploaded(),
            0,
            "capture spent a second allowance"
        );
        assert!(!script.frame(window));
        script.send(window, Event::Visibility(true));
        assert!(script.frame(window));
        assert_eq!(script.handler().stats().render.atlas_bytes, 128 * 128 * 4);
        assert!(!script.frame(window));
    }

    #[test]
    fn a_covered_capture_waits_for_reveal_if_the_atlas_is_still_pending() {
        let Some(mut script) = picture() else { return };
        let window = script.windows()[0];
        assert!(script.frame(window));
        assert!(script.handler().stats().render.atlas_pending);

        script.handler_mut().app_mut().request = Some(8);
        script.send(window, Event::Visibility(false));
        assert!(script.frame(window));
        let driver = script.handler();
        assert_eq!(driver.presenter().serial(), 0);
        assert_eq!(driver.stats().render.atlas_bytes, 0);
        assert_eq!(driver.presenter().uploaded(), 256 * 1024);
        assert_eq!(driver.app().received, [] as [u64; 0]);
        assert!(!script.frame(window));
        assert!(script.next_timer_delay().is_none());

        script.send(window, Event::Visibility(true));
        assert!(script.frame(window));
        assert!(script.handler().stats().render.atlas_pending);
        assert!(script.frame(window));
        assert_eq!(script.handler().app().received, [8]);
        assert_eq!(script.handler().presenter().uploaded(), 0);
        assert!(!script.frame(window));

        // a covered request that already has its pixels is immediate.
        script.handler_mut().app_mut().request = Some(9);
        script.send(window, Event::Visibility(false));
        script.command(Command::Menu(1));
        assert!(script.frame(window));
        assert_eq!(script.handler().app().received, [8, 9]);
        assert!(!script.frame(window));
        script.send(window, Event::Visibility(true));
        assert!(script.frame(window));
        assert_eq!(script.handler().app().received, [8, 9]);
        assert!(!script.frame(window));
    }
}
