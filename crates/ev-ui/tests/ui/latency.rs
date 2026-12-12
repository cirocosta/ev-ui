//! Input-to-present accounting through the driver, with a presenter that
//! reports a presented time for every frame it was given.

use crate::common;

use std::sync::Arc;
use std::time::Duration;

use common::TestApp;
use common::events::{at, pointer_move};
use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::color::Palette;
use ev_draw::frame::Frame;
use ev_draw::render::{NullRenderer, RenderStats, Renderer};
use ev_draw::text::FixedShaper;
use ev_host::{FrameTime, Script, Time, Window, WindowOptions};
use ev_ui::{Driver, Id, Presenter, Role, Sizing, Style, Theme, Ui};

/// Frame `n` is presented at `n` seconds, so a latency is easy to read.
struct Tracking {
    inner: NullRenderer,
    serial: u64,
    skip_next: bool,
}

impl Presenter for Tracking {
    fn present(
        &mut self,
        frame: &Frame,
        palette: &Palette,
        _window: &mut dyn Window,
        _time: &FrameTime,
    ) -> RenderStats {
        if std::mem::take(&mut self.skip_next) {
            return RenderStats {
                skipped: true,
                ..RenderStats::default()
            };
        }
        self.serial += 1;
        self.inner.render(frame, palette)
    }

    fn serial(&self) -> u64 {
        self.serial
    }

    fn presented_at(&self, serial: u64) -> Option<Time> {
        (serial > 0 && serial <= self.serial).then(|| Time::from_nanos(serial * 1_000_000_000))
    }
}

fn script() -> Script<Driver<TestApp, Tracking>> {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 14);
    let atlas = Atlas::default();
    let presenter = Tracking {
        inner: NullRenderer::new(arena.clone(), heap, atlas.clone()),
        serial: 0,
        skip_next: false,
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
    script.handler_mut().presenter_mut().skip_next = true;

    script.send(window, at(pointer_move(50.0, 20.0), 1_500_000_000));
    assert!(script.frame(window));
    assert!(script.handler().stats().render.skipped);
    assert_eq!(script.handler().presenter().serial(), serial);
    assert_eq!(script.handler().latency().samples, 0);
}
