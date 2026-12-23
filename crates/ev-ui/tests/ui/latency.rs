//! Input-to-present accounting through the driver, with control over
//! submission attempts and the arrival of presentation reports.

use crate::common;

use std::cell::Cell;
use std::sync::{Arc, Weak};
use std::time::Duration;

use common::TestApp;
use common::events::{at, pointer_move, right_down};
use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::color::{Paint, Palette, Rgba};
use ev_draw::frame::Frame;
use ev_draw::render::{NullRenderer, RenderStats, Renderer};
use ev_draw::text::FixedShaper;
use ev_host::{Command, Event, FrameKind, FrameTime, Host, Script, Time, Window, WindowOptions};
use ev_ui::{Driver, Id, LatencyCounts, Presentation, Presenter, Role, Sizing, Style, Theme, Ui};

#[derive(Clone, Copy)]
enum DropAt {
    Submit(Presentation),
    Reuse,
    Capture,
}

/// Frame `n` is presented at `n` seconds, so a latency is easy to read.
struct Tracking {
    inner: NullRenderer,
    retains: bool,
    serial: u64,
    next: Presentation,
    last: Presentation,
    reports_through: u64,
    capture_attempts: u32,
    dropped: Cell<[u64; 2]>,
    repeat: bool,
    lookups: Cell<usize>,
    drop_signal: Cell<Option<Weak<dyn Fn() + Send + Sync>>>,
    drop_at: Option<DropAt>,
    image_ready: std::rc::Rc<Cell<bool>>,
}

impl Tracking {
    fn report_drop(&self, serial: u64) {
        self.dropped.set([serial, self.dropped.get()[0]]);
        if serial == self.serial
            && let Some(signal) = self.drop_signal.take().and_then(|signal| signal.upgrade())
        {
            signal();
        }
    }
}

impl Presenter for Tracking {
    fn wake_on_drop(&mut self, signal: Option<&Arc<dyn Fn() + Send + Sync>>) -> bool {
        self.drop_signal.set(signal.map(Arc::downgrade));
        signal.is_some()
    }

    fn retains_output(&self) -> bool {
        self.retains
    }

    fn images_need_retry(&self) -> bool {
        self.image_ready.get()
    }

    fn reuse_frame(&mut self, frame: &mut Frame, _: &mut dyn Window) -> bool {
        if self.was_dropped(self.serial) {
            return false;
        }
        // feedback can arrive just after the reuse decision.
        if let Some(DropAt::Reuse) = self.drop_at {
            self.drop_at = None;
            self.report_drop(self.serial);
        }
        frame.image_draws().is_empty()
    }

    fn capture(&mut self, _: &Frame, _: &Palette) -> Option<ev_ui::Capture> {
        self.capture_attempts += 1;
        if let Some(DropAt::Capture) = self.drop_at {
            self.drop_at = None;
            self.report_drop(self.serial);
            self.serial += 1;
        }
        None
    }

    fn present(
        &mut self,
        frame: &Frame,
        palette: &Palette,
        window: &mut dyn Window,
        time: &FrameTime,
    ) -> RenderStats {
        self.image_ready.set(false);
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
        if !self.repeat {
            self.serial += 1;
        }
        if let Some(DropAt::Submit(next)) = self.drop_at {
            self.drop_at = None;
            self.report_drop(self.serial);
            self.next = next;
        }
        self.inner.render(frame, palette)
    }

    fn disposition(&self, _stats: &RenderStats) -> Presentation {
        self.last
    }

    fn serial(&self) -> u64 {
        self.serial
    }

    fn presented_at(&self, serial: u64) -> Option<Time> {
        self.lookups.set(self.lookups.get() + 1);
        (serial > 0
            && serial <= self.serial
            && serial <= self.reports_through
            && !self.was_dropped(serial))
        .then(|| Time::from_nanos(serial * 1_000_000_000))
    }

    fn was_dropped(&self, serial: u64) -> bool {
        serial > 0 && self.dropped.get().contains(&serial)
    }
}

fn script() -> Script<Driver<TestApp, Tracking>> {
    script_with(false, Atlas::default())
}

fn script_with(retains: bool, atlas: Atlas) -> Script<Driver<TestApp, Tracking>> {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 14);
    let presenter = Tracking {
        inner: NullRenderer::new(arena.clone(), heap, atlas.clone()),
        retains,
        serial: 0,
        next: Presentation::Submitted,
        last: Presentation::Submitted,
        reports_through: u64::MAX,
        capture_attempts: 0,
        dropped: Cell::new([0; 2]),
        repeat: false,
        lookups: Cell::new(0),
        drop_signal: Cell::default(),
        drop_at: None,
        image_ready: std::rc::Rc::default(),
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
fn the_oldest_of_eight_pending_inputs_can_report_on_the_ninth_frame() {
    let mut script = script();
    let window = script.windows()[0];
    while script.frame(window) {}
    let first = script.handler().presenter().serial() + 1;
    script.handler_mut().presenter_mut().reports_through = 0;
    for i in 0..=8 {
        if i == 8 {
            script.handler_mut().presenter_mut().reports_through = first;
        }
        let x = if i % 2 == 0 { 50.0 } else { 500.0 };
        let input = (first + i) * 1_000_000_000 - 500_000_000;
        script.send(window, at(pointer_move(x, 20.0), input));
        let before = script.handler().presenter().lookups.get();
        assert!(script.frame(window));
        let presenter = script.handler().presenter();
        assert_eq!(presenter.serial(), first + i);
        // at most one read per previous serial and one for the new input.
        assert!(presenter.lookups.get() - before <= 9);
        assert_eq!(
            script.handler().stats().oldest_input,
            Some(Time::from_nanos(input))
        );
    }
    let driver = script.handler();
    assert_eq!(
        driver.stats().presented[7],
        driver.presenter().presented_at(first)
    );
    assert!(driver.stats().presented[7].is_some());
    assert_eq!(
        driver.latency_counts(),
        LatencyCounts {
            presented: 1,
            pending: 8,
            ..LatencyCounts::default()
        }
    );
    assert_eq!(driver.latency().samples, 1);
    assert_eq!(driver.latency().max, Duration::from_millis(500));
    assert!(!script.frame(window));
}

#[test]
fn idle_collection_counts_out_of_order_displays_and_drops_once() {
    let mut script = script();
    let window = script.windows()[0];
    while script.frame(window) {}
    let first = script.handler().presenter().serial() + 1;
    script.handler_mut().presenter_mut().reports_through = 0;
    for i in 0..4 {
        let x = if i % 2 == 0 { 50.0 } else { 500.0 };
        let input = (first + i) * 1_000_000_000 - (i + 1) * 100_000_000;
        script.send(window, at(pointer_move(x, 20.0), input));
        assert!(script.frame(window));
    }
    let frames = script.frames_delivered(window);
    let driver = script.handler_mut();
    assert_eq!(driver.latency_counts().pending, 4);
    driver.presenter().dropped.set([first + 3, first + 1]);
    driver.presenter_mut().reports_through = first;
    let counts = driver.poll_latency();
    assert_eq!(
        counts,
        LatencyCounts {
            presented: 1,
            dropped: 2,
            evicted: 0,
            pending: 1
        }
    );
    assert_eq!(counts.submitted(), 4);
    assert_eq!(driver.poll_latency(), counts);
    driver.presenter_mut().reports_through = u64::MAX;
    let counts = driver.poll_latency();
    assert_eq!(
        counts,
        LatencyCounts {
            presented: 2,
            dropped: 2,
            evicted: 0,
            pending: 0
        }
    );
    assert_eq!(driver.latency().samples, 2);
    assert_eq!(driver.latency().p50, Duration::from_millis(100));
    assert_eq!(driver.latency().max, Duration::from_millis(300));
    assert!(!script.wake_pending());
    assert!(script.next_timer_delay().is_none());
    assert!(!script.frame(window));
    assert_eq!(script.frames_delivered(window), frames);

    script.handler_mut().app_mut().build =
        Box::new(move |ui| assert_eq!(ui.latency_counts(), counts));
    script.send(window, Event::Visibility(true));
    assert!(script.frame(window));
    assert_eq!(script.handler().latency_counts(), counts);
}

#[test]
fn a_repeated_serial_cannot_claim_another_input_or_cross_a_reset() {
    let mut script = script();
    let window = script.windows()[0];
    while script.frame(window) {}
    script.handler_mut().presenter_mut().reports_through = 0;
    script.send(window, at(pointer_move(50.0, 20.0), 1_500_000_000));
    assert!(script.frame(window));
    script.handler_mut().presenter_mut().repeat = true;
    script.send(window, at(pointer_move(500.0, 20.0), 1_750_000_000));
    assert!(script.frame(window));
    let driver = script.handler_mut();
    assert_eq!(driver.latency_counts().submitted(), 1);
    assert_eq!(driver.latency_counts().pending, 1);
    driver.reset_latency();
    driver.presenter_mut().reports_through = u64::MAX;
    assert_eq!(driver.poll_latency(), LatencyCounts::default());
    driver.presenter_mut().repeat = false;
    driver.presenter_mut().serial = 0;
    script.send(window, at(pointer_move(50.0, 20.0), 750_000_000));
    assert!(script.frame(window));
    assert_eq!(script.handler().latency_counts().submitted(), 1);
    assert_eq!(script.handler().latency().max, Duration::from_millis(250));
}

#[test]
fn a_restarted_presenter_cannot_credit_a_frame_before_the_reset() {
    let mut script = script_with(true, Atlas::default());
    let window = script.windows()[0];
    while script.frame(window) {}
    script.handler_mut().force_present();
    script.command(Command::Menu(1));
    assert!(script.frame(window));
    let first = Some(Time::from_nanos(1_000_000_000));
    assert_eq!(script.handler().stats().presented[0], first);

    // the replacement reuses serial 1 and draws identical pixels.
    let driver = script.handler_mut();
    driver.presenter_mut().serial = 0;
    driver.reset_latency();
    let at_reset = driver.stats().presented;
    script.command(Command::Menu(1));
    assert!(script.frame(window));
    assert_eq!(
        script.handler().last_presentation(),
        Some(Presentation::Submitted)
    );
    assert_eq!(script.handler().presenter().serial(), 1);
    assert_eq!(script.handler().stats().presented, [None; 8]);
    assert_eq!(at_reset, [None; 8]);

    script.command(Command::Menu(1));
    assert!(script.frame(window));
    assert_eq!(script.handler().last_presentation(), None);
    let mut expected = [None; 8];
    expected[0] = first;
    assert_eq!(script.handler().stats().presented, expected);

    // a measurement reset alone leaves the current pixels reusable.
    script.handler_mut().reset_latency();
    script.command(Command::Menu(1));
    assert!(script.frame(window));
    assert_eq!(script.handler().last_presentation(), None);
    assert_eq!(script.handler().stats().presented, [None; 8]);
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

    // input-free frames can age the submission out of frame history
    // without displacing its still-pending latency measurement.
    for _ in 0..9 {
        script.send(window, Event::Visibility(true));
        assert!(script.frame(window));
    }
    assert_eq!(script.handler().latency_counts().pending, 1);
    // a later draw can collect the delayed report without crediting its own serial
    script.handler_mut().presenter_mut().reports_through = serial + 1;
    script.send(window, Event::Visibility(true));
    assert!(script.frame(window));
    assert_eq!(script.handler().latency().samples, 1);
    assert_eq!(script.handler().latency().max, Duration::from_millis(500));
}

#[test]
fn an_idle_drop_retries_the_latest_visible_submission_once_after_elision() {
    let mut script = script_with(true, Atlas::default());
    let window = script.windows()[0];
    script.handler_mut().presenter_mut().reports_through = 0;
    assert!(script.frame(window));
    let first = script.handler().presenter().serial();
    script.command(Command::Menu(1));
    assert!(script.frame(window));
    assert_eq!(script.handler().elided_frames(), 1);
    assert!(!script.frame(window));

    script.handler().presenter().report_drop(first);
    assert!(script.wake_pending());
    assert!(script.frame(window), "the dropped submission was left idle");
    assert_eq!(script.handler().presenter().serial(), first + 1);
    script.handler().presenter().report_drop(first + 1);
    assert!(!script.wake_pending());
    script.host().waker().wake();
    assert!(script.wake_pending());
    assert!(!script.frame(window));
    assert!(script.next_timer_delay().is_none());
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
fn a_parked_submission_keeps_its_surface_wait_until_hidden() {
    use crate::surface_support::{Rig, VIEW, everything, rows};
    use std::cell::Cell;
    use std::rc::Rc;

    for hide in [false, true] {
        let mut script = script();
        let window = script.windows()[0];
        while script.frame(window) {}
        let serial = script.handler().presenter().serial();
        let rig = Rig::new();
        let pool = rig.inline_pool();
        let mut surface = rig.surface(&pool);
        let list = rows(1);
        surface.set_rows(list.clone(), &everything(&list));
        let waiting = Rc::new(Cell::new(false));
        let seen = waiting.clone();
        script.handler_mut().app_mut().paint = Some(Box::new(move |cx| {
            seen.set(surface.layout_in(cx, VIEW, Duration::ZERO).awaiting_worker);
        }));

        script.handler_mut().presenter_mut().next = Presentation::Unavailable;
        script.send(window, at(pointer_move(50.0, 20.0), 1_500_000_000));
        assert!(script.frame(window));
        if hide {
            script.send(window, Event::Visibility(false));
        } else {
            script.handler_mut().presenter_mut().next = Presentation::Unavailable;
        }
        assert!(script.frame(window));
        assert!(!script.frame(window));
        assert!(waiting.get());
        assert_eq!(script.handler().presenter().serial(), serial);
        assert_eq!(pool.run_pending(1), 1);
        assert_eq!(script.wake_pending(), !hide);
        if hide {
            assert!(!script.frame(window));
            script.send(window, Event::Visibility(true));
        }
        assert!(script.frame(window));
        assert!(!waiting.get());
        assert!(!script.frame(window));
        assert_eq!(script.handler().presenter().serial(), serial + 1);
        assert_eq!(script.handler().latency().samples, 1);
    }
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
fn a_rejected_headless_replay_discards_input_without_requesting_a_retry() {
    use ev_draw::chunk::ChunkBuilder;
    use ev_draw::frame::Slot;
    use ev_draw::geom::Size;
    use ev_draw::instance::Instance;

    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 64);
    let mut builder = ChunkBuilder::new();
    builder.back(Instance::default());
    let mut stale = Frame::new();
    let slot = stale.slot(Slot::default());
    stale.draw(&builder.finish(Size::default(), &arena), slot);
    let parts = (Atlas::default(), arena.clone(), heap);
    let mut rig = common::Rig::with_parts(240.0, 160.0, 1.0, parts, |ui| {
        let row = Style::row().size(Sizing::Fixed(100.0), Sizing::Fixed(40.0));
        ui.clickable(Id::new("target"), Role::Button, "target", &row, |_, _| {});
    });
    rig.script.command(Command::Menu(1));
    rig.settle();
    assert_eq!(arena.stats().pending, 0);

    rig.app().paint = Some(Box::new(move |cx| std::mem::swap(cx.frame(), &mut stale)));
    // Unclaimed text requests another application frame independently of
    // presentation. A pointer move needs only the frame that receives it.
    rig.send(at(pointer_move(50.0, 20.0), 1_500_000_000));
    assert!(rig.frame());
    assert!(rig.driver().stats().render.skipped);
    assert!(rig.driver().stats().oldest_input.is_some());
    assert_eq!(
        (rig.driver().last_presentation(), rig.wants_frame()),
        (Some(Presentation::Failed), false)
    );
    rig.app().paint = None;
    rig.script.command(Command::Menu(1));
    assert!(rig.frame());
    assert_eq!(
        rig.driver().last_presentation(),
        Some(Presentation::Submitted)
    );
    assert_eq!(rig.driver().stats().oldest_input, None);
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
fn a_submission_after_atlas_progress_can_recover_from_a_drop() {
    let mut script = script();
    let window = script.windows()[0];
    assert!(script.frame(window));
    script.command(Command::Menu(1));
    for _ in 0..3 {
        script.handler_mut().presenter_mut().next = Presentation::Deferred;
        assert!(script.frame(window));
        assert_eq!(script.handler().presenter().serial(), 1);
    }
    assert!(script.frame(window));
    assert_eq!(script.handler().stats().cause.kind, "atlas");
    script.handler().presenter().report_drop(2);
    assert!(
        script.wake_pending(),
        "the uploaded scene lost its drop watch"
    );
    assert!(script.frame(window));
    assert_eq!(script.handler().presenter().serial(), 3);
    script.handler().presenter().report_drop(3);
    assert!(!script.wake_pending());
    assert!(!script.frame(window));
}

#[test]
fn atlas_restarts_are_bounded_but_a_steady_upload_can_finish() {
    let atlas = Atlas::with_page_limit(1, 1);
    let mut script = script_with(false, atlas.clone());
    let window = script.windows()[0];
    let retry = |script: &mut Script<Driver<TestApp, Tracking>>| {
        script.handler_mut().presenter_mut().next = Presentation::Deferred;
        assert!(script.frame(window));
    };
    // alternating a lost epoch with a quiet tick must still converge.
    for _ in 0..9 {
        atlas.image(1, 1, &[255; 4]);
        retry(&mut script);
        retry(&mut script);
    }
    atlas.image(1, 1, &[255; 4]);
    retry(&mut script);
    assert!(!script.frame(window));

    // An owner request after parking runs alone. It still gets a fresh
    // upload allowance even when there is no input event.
    script
        .host_mut()
        .window(window)
        .unwrap()
        .request_clock_frame();
    for _ in 0..10 {
        // background work without a redraw must not renew the budget.
        script.host().waker().wake();
        assert!(script.wake_pending());
        atlas.image(1, 1, &[255; 4]);
        retry(&mut script);
    }
    assert!(!script.frame(window));

    let timer = script.handler().frame_timer();
    script.command(Command::Timer(timer));
    for _ in 0..9 {
        atlas.image(1, 1, &[255; 4]);
        retry(&mut script);
    }
    // an independent owner request can join the last scheduled retry.
    script.host_mut().window(window).unwrap().request_frame();
    atlas.image(1, 1, &[255; 4]);
    retry(&mut script);
    for _ in 0..64 {
        retry(&mut script);
    }
    assert!(script.frame(window));
    assert_eq!(script.handler().presenter().serial(), 1);
    assert!(!script.frame(window));
}

#[test]
fn atlas_progress_preserves_the_drawable_retry_and_input_receipt() {
    let mut script = script();
    let window = script.windows()[0];
    while script.frame(window) {}
    let serial = script.handler().presenter().serial();
    script.send(window, at(right_down(50.0, 20.0), 1_500_000_000));
    script.handler_mut().app_mut().build = scene(Some("pending"));
    for _ in 0..4 {
        script.handler_mut().presenter_mut().next = Presentation::Deferred;
        assert!(script.frame(window));
        assert_eq!(script.handler().presenter().serial(), serial);
        assert_eq!(script.handler().latency().samples, 0);
        assert!(script.window(window).unwrap().semantics().is_none());
    }
    script.handler_mut().app_mut().build = scene(Some("latest"));
    script.handler_mut().presenter_mut().next = Presentation::Unavailable;
    assert!(script.frame(window));
    assert_eq!(script.handler().stats().cause.kind, "atlas");
    assert!(script.window(window).unwrap().semantics().is_none());
    assert!(script.frame(window));
    assert_eq!(script.handler().stats().cause.kind, "retry");
    assert_eq!(script.window(window).unwrap().announcements(), ["latest"]);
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

fn semantic_button(label: &str, announcement: &str) -> Arc<ev_host::Semantics> {
    Arc::new(ev_host::Semantics {
        nodes: vec![ev_host::SemanticNode {
            key: 7,
            role: ev_host::SemanticRole::Button,
            parent: None,
            label: label.into(),
            value: String::new(),
            rect: ev_host::Rect::default(),
            actions: vec![],
            focused: false,
            enabled: true,
        }],
        announcement: announcement.into(),
    })
}

// applications publish changes once. a retry need not restate the snapshot.
fn scene(label: Option<&'static str>) -> common::Build {
    let mut update = Some(label.map(|name| semantic_button(name, name)));
    Box::new(move |ui| {
        if let Some(label) = label {
            ui.button(Id::new("b"), label);
        }
        if let Some(snapshot) = update.take() {
            ui.set_semantics(snapshot);
        }
    })
}

#[test]
fn paint_semantics_replace_build_and_wait_for_a_visible_scene() {
    let mut script = script();
    let window = script.windows()[0];
    script.handler_mut().app_mut().build = scene(Some("build"));
    let mut update = Some(semantic_button("paint", "ready"));
    script.handler_mut().app_mut().paint = Some(Box::new(move |cx| {
        if let Some(snapshot) = update.take() {
            cx.set_semantics(Some(snapshot));
        }
    }));
    script.handler_mut().presenter_mut().next = Presentation::Unavailable;
    assert!(script.frame(window));
    assert!(script.window(window).unwrap().semantics().is_none());
    assert!(script.frame(window));
    let host = script.window(window).unwrap();
    assert_eq!(host.semantics().unwrap().nodes[0].label, "paint");
    assert_eq!(host.announcements(), ["ready"]);
    assert_eq!(host.semantics_updates(), 1);
}

#[test]
fn semantics_supersede_a_missed_scene_without_announcing_it() {
    let mut script = script();
    let window = script.windows()[0];
    script.handler_mut().app_mut().build = scene(Some("A"));
    while script.frame(window) {}
    let serial = script.handler().presenter().serial();
    script.handler_mut().presenter_mut().reports_through = serial;
    script.handler_mut().app_mut().build = scene(Some("B"));
    script.handler_mut().presenter_mut().next = Presentation::Unavailable;
    script.send(window, Event::Visibility(true));
    assert!(script.frame(window));
    assert_eq!(script.handler().presenter().serial(), serial);
    assert!(script.handler().stats().render.skipped);
    let host = script.window(window).unwrap();
    assert_eq!(host.semantics().unwrap().nodes[0].label, "A");
    assert_eq!(host.announcements(), ["A"]);

    script.handler_mut().app_mut().build = scene(Some("C"));
    assert!(script.frame(window));
    assert_eq!(script.handler().presenter().serial(), serial + 1);
    let host = script.window(window).unwrap();
    assert_eq!(host.semantics().unwrap().nodes[0].label, "C");
    assert_eq!(host.announcements(), ["A", "C"]);
    assert_eq!(host.semantics_updates(), 2);
    assert!(!script.frame(window));
}

#[test]
fn semantics_park_an_explicit_clear_until_a_visible_retry() {
    let mut script = script();
    let window = script.windows()[0];
    script.handler_mut().app_mut().build = scene(Some("A"));
    while script.frame(window) {}
    script.handler_mut().app_mut().build = scene(None);
    script.handler_mut().presenter_mut().next = Presentation::Unavailable;
    script.send(window, Event::Visibility(true));
    assert!(script.frame(window));
    assert!(script.window(window).unwrap().semantics().is_some());
    script.send(window, Event::Visibility(false));
    assert!(script.frame(window));
    assert!(!script.frame(window));
    assert!(script.window(window).unwrap().semantics().is_some());

    script.send(window, Event::Visibility(true));
    assert!(script.frame(window));
    let host = script.window(window).unwrap();
    assert!(host.semantics().is_none());
    assert_eq!(host.announcements(), ["A"]);
    assert_eq!(host.semantics_updates(), 2);
}

#[test]
fn semantics_survive_a_retry_without_republication() {
    let mut script = script();
    let window = script.windows()[0];
    script.handler_mut().app_mut().build = scene(Some("A"));
    script.handler_mut().presenter_mut().next = Presentation::Unavailable;
    assert!(script.frame(window));
    assert!(script.window(window).unwrap().semantics().is_none());
    assert!(script.frame(window));
    assert!(!script.frame(window));
    let host = script.window(window).unwrap();
    assert_eq!(host.semantics().unwrap().nodes[0].label, "A");
    assert_eq!(host.announcements(), ["A"]);
}

#[test]
fn semantics_wait_for_reveal_after_a_covered_resize_submission() {
    let mut script = script();
    let window = script.windows()[0];
    script.handler_mut().app_mut().build = scene(Some("A"));
    while script.frame(window) {}
    let serial = script.handler().presenter().serial();
    script.send(window, Event::Visibility(false));
    script.handler_mut().app_mut().build = scene(Some("B"));
    assert!(script.resize(window, (500.0, 400.0), 2.0));
    assert_eq!(script.handler().presenter().serial(), serial + 1);
    let host = script.window(window).unwrap();
    assert_eq!(host.semantics().unwrap().nodes[0].label, "A");
    assert_eq!(host.announcements(), ["A"]);
    assert!(!script.frame(window));

    script.send(window, Event::Visibility(true));
    assert!(script.frame(window));
    let host = script.window(window).unwrap();
    assert_eq!(host.semantics().unwrap().nodes[0].label, "B");
    assert_eq!(host.announcements(), ["A", "B"]);
    assert_eq!(host.semantics_updates(), 2);
}

#[test]
fn semantics_publish_on_untracked_success() {
    let mut rig = common::Rig::new(100.0, 50.0, 1.0, scene(Some("A")));
    assert_eq!(rig.script.handler().presenter().serial(), 0);
    rig.send(Event::Visibility(false));
    rig.script.handler_mut().app_mut().build = scene(Some("B"));
    rig.script.command(Command::Menu(1));
    assert!(rig.frame());
    assert!(!rig.frame());
    let host = rig.script.window(rig.window).unwrap();
    assert_eq!(host.semantics().unwrap().nodes[0].label, "A");
    assert_eq!(host.announcements(), ["A"]);

    rig.send(Event::Visibility(true));
    rig.settle();
    let host = rig.script.window(rig.window).unwrap();
    assert_eq!(host.semantics().unwrap().nodes[0].label, "B");
    assert_eq!(host.announcements(), ["A", "B"]);
}

#[test]
fn semantics_wait_when_after_build_hides_the_window() {
    let mut rig = common::Rig::new(100.0, 50.0, 1.0, scene(Some("A")));
    rig.app().build = scene(Some("B"));
    rig.app().after_build = Some(Box::new(|cx| cx.native_window().unwrap().hide()));
    assert_parked_until_reveal(rig);
}

#[test]
fn semantics_wait_when_a_driver_adopts_a_hidden_window() {
    let mut rig = common::Rig::new(100.0, 50.0, 1.0, scene(Some("A")));
    rig.send(Event::Visibility(false));
    let mut replacement = common::driver(scene(Some("B")), 100.0, 50.0);
    replacement.adopt_window(rig.window);
    *rig.script.handler_mut() = replacement;
    assert_parked_until_reveal(rig);
}

fn assert_parked_until_reveal(mut rig: common::Rig) {
    rig.script.command(Command::Menu(1));
    assert!(rig.frame());
    let host = rig.script.window(rig.window).unwrap();
    assert!(!host.is_visible());
    assert_eq!(host.semantics().unwrap().nodes[0].label, "A");
    assert_eq!(host.announcements(), ["A"]);

    rig.app().after_build = None;
    rig.send(Event::Visibility(true));
    rig.settle();
    let host = rig.script.window(rig.window).unwrap();
    assert_eq!(host.semantics().unwrap().nodes[0].label, "B");
    assert_eq!(host.announcements(), ["A", "B"]);
}

#[test]
fn semantics_keep_the_visual_change_after_terminal_failure() {
    let mut script = script();
    let window = script.windows()[0];
    script.handler_mut().app_mut().build = scene(Some("A"));
    while script.frame(window) {}
    for (prior, next) in [("A", Some("B")), ("B", None)] {
        script.handler_mut().app_mut().build = scene(next);
        script.handler_mut().presenter_mut().next = Presentation::Failed;
        script.command(Command::Menu(1));
        assert!(script.frame(window));
        assert!(!script.frame(window));
        let host = script.window(window).unwrap();
        assert_eq!(host.semantics().unwrap().nodes[0].label, prior);
        assert_eq!(host.announcements(), ["A"]);

        // a later frame succeeds without the app repeating the change.
        script.command(Command::Menu(2));
        assert!(script.frame(window));
        let host = script.window(window).unwrap();
        assert_eq!(host.semantics().map(|s| s.nodes[0].label.as_str()), next);
        assert_eq!(host.announcements(), ["A"]);
    }
}

#[test]
fn semantics_disclose_current_content_without_a_frame() {
    let mut script = script();
    let window = script.windows()[0];
    script.handler_mut().app_mut().build = scene(Some("A"));
    while script.frame(window) {}
    let serial = script.handler().presenter().serial();
    script
        .host_mut()
        .window(window)
        .unwrap()
        .set_semantics(Some(semantic_button("A", "Details available")));
    assert!(!script.frame(window));
    assert_eq!(script.handler().presenter().serial(), serial);
    let host = script.window(window).unwrap();
    assert_eq!(host.semantics().unwrap().nodes[0].label, "A");
    assert_eq!(host.announcements(), ["A", "Details available"]);
}

mod drops;
mod elision;
