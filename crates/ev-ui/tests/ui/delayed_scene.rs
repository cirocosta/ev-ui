//! Causal scene tests: submission, physical display, and input delivery are independent.
use std::sync::Arc;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::color::Palette;
use ev_draw::frame::Frame;
use ev_draw::geom::Point;
use ev_draw::render::RenderStats;
use ev_draw::text::FixedShaper;
use ev_host::{Event, FrameTime, PointerKind, Script, Time, Window, WindowOptions};
use ev_ui::{Align, Anchor, App, Driver, EventCx, Id, Presenter, Role, Sizing, Style, Theme, Ui};

const A: Id = Id::new("a");
const B: Id = Id::new("b");
/// A control in a decoration.
const CLOSE: Id = Id::new("close");

/// What floats over the button.
#[derive(Clone, Copy, Default, PartialEq)]
enum Over {
    #[default]
    Nothing,
    Decoration,
    /// A decoration with a control of its own.
    Control,
    Layer,
}

#[derive(Default)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent switches vary the test scene and event handling"
)]
struct View {
    show_b: bool,
    background_height: f32,
    over: Over,
    intercept: bool,
    early: Vec<Id>,
    early_releases: Vec<Id>,
    mock_modal: bool,
    modal_open: bool,
    release_pending: bool,
    reader_scrolls: u32,
    clicked: Vec<Id>,
}

impl App for View {
    fn build(&mut self, ui: &mut Ui) {
        let id = if self.show_b { B } else { A };
        let style = Style::row().size(Sizing::Fixed(100.0), Sizing::Fixed(40.0));
        if ui
            .clickable(id, Role::Button, "target", &style, |_, _| {})
            .clicked()
        {
            self.clicked.push(id);
        }
        // Change a different part of the scene without moving the button.
        ui.spacer(Sizing::Fixed(5.0), Sizing::Fixed(self.background_height));
        let (over, badge) = (self.over, Id::new("badge"));
        let at = Anchor::Inside {
            id,
            x: Align::Start,
            y: Align::Start,
            offset: Point::default(),
        };
        match over {
            Over::Nothing => {}
            Over::Layer => ui.floating(badge, at, &style, |_| {}),
            Over::Decoration | Over::Control => ui.floating_decoration(badge, at, &style, |ui| {
                if over == Over::Control
                    && ui
                        .clickable(CLOSE, Role::Button, "close", &style, |_, _| {})
                        .clicked()
                {
                    self.clicked.push(CLOSE);
                }
            }),
        }
    }

    fn pre_input(&mut self, cx: &mut EventCx, target: Option<Id>, e: &Event) {
        if self.mock_modal {
            match e {
                Event::Pointer(p) if p.kind == PointerKind::Down && target == Some(A) => {
                    self.modal_open = true;
                    self.release_pending = true;
                    cx.handled();
                    return;
                }
                Event::Pointer(p) if p.kind == PointerKind::Up && self.release_pending => {
                    self.release_pending = false;
                    cx.handled();
                    return;
                }
                Event::Key(k) if k.key == ev_host::Key::Escape => {
                    self.modal_open = false;
                    cx.handled();
                    return;
                }
                Event::Scroll(_) if self.release_pending || self.modal_open => {
                    cx.handled();
                    return;
                }
                _ => {}
            }
        }
        if self.intercept
            && let Event::Pointer(p) = e
            && let Some(id) = target
        {
            match p.kind {
                PointerKind::Down => {
                    self.early.push(id);
                    cx.handled();
                }
                PointerKind::Up => self.early_releases.push(id),
                _ => {}
            }
        }
    }

    fn pointer_gesture_canceled(&mut self, _: &mut EventCx) {
        self.release_pending = false;
    }

    fn event(&mut self, _: &mut EventCx, _: Option<Id>, event: &Event) {
        if matches!(event, Event::Scroll(_)) {
            self.reader_scrolls += 1;
        }
    }
}

#[derive(Default)]
struct Delayed {
    submitted: u64,
    displayed: Vec<(Time, u64)>,
    skip_next: bool,
}

impl Presenter for Delayed {
    fn retains_output(&self) -> bool {
        true
    }

    fn present(
        &mut self,
        _frame: &Frame,
        _palette: &Palette,
        _window: &mut dyn Window,
        _time: &FrameTime,
    ) -> RenderStats {
        if std::mem::take(&mut self.skip_next) {
            return RenderStats {
                skipped: true,
                ..RenderStats::default()
            };
        }
        self.submitted += 1;
        RenderStats::default()
    }

    fn serial(&self) -> u64 {
        self.submitted
    }

    fn presented_at(&self, serial: u64) -> Option<Time> {
        self.displayed
            .iter()
            .find_map(|&(at, s)| (s == serial).then_some(at))
    }

    fn has_pointer_scene(&self) -> bool {
        true
    }

    fn pointer_scene_at(&self, when: Time) -> Option<u64> {
        self.displayed
            .iter()
            .rev()
            .find_map(|&(at, s)| (at <= when).then_some(s))
    }
}

struct Rig {
    script: Script<Driver<View, Delayed>>,
    window: ev_host::WindowId,
    point: (f32, f32),
}

impl Rig {
    fn new(intercept: bool) -> Self {
        let heap = Arc::new(HeapBlocks::new());
        let arena = Arena::new(heap, 1 << 14);
        let atlas = Atlas::default();
        let shaper = Arc::new(FixedShaper);
        let theme = Theme::dark(&*shaper);
        let mut script = Script::new(Driver::new(
            View {
                intercept,
                ..View::default()
            },
            Delayed::default(),
            shaper,
            atlas,
            arena,
            WindowOptions::default(),
            theme,
        ));
        let window = script.windows()[0];
        assert!(script.frame_now(window));
        let rect = script.handler().geometry().get(A).unwrap().rect();
        let mut rig = Self {
            script,
            window,
            point: (rect.x + 15.0, rect.y + 12.0),
        };
        rig.display(10);
        rig
    }

    fn display(&mut self, at: u64) {
        let presenter = self.script.handler_mut().presenter_mut();
        presenter
            .displayed
            .push((Time::from_nanos(at), presenter.submitted));
    }

    #[allow(
        clippy::float_cmp,
        reason = "the fixture toggles between two exact heights"
    )]
    fn rebuild(&mut self, show_b: bool) {
        let app = self.script.handler_mut().app_mut();
        app.show_b = show_b;
        app.background_height = if app.background_height == 10.0 {
            20.0
        } else {
            10.0
        };
        self.script.send(self.window, Event::Visibility(true));
        assert!(self.script.frame_now(self.window));
    }

    fn pointer(&mut self, kind: PointerKind, at: u64) {
        let p = ev_host::Pointer::new(kind, self.point)
            .with_button(ev_host::Button::Left)
            .with_clicks(1)
            .with_time(Time::from_nanos(at));
        self.script.send(self.window, Event::Pointer(p));
    }

    fn click(&mut self, at: u64) {
        self.pointer(PointerKind::Down, at);
        self.pointer(PointerKind::Up, at + 1);
    }

    fn finish(&mut self) -> (&[Id], &[Id]) {
        let show_b = self.script.handler().app().show_b;
        self.rebuild(show_b);
        let app = self.script.handler().app();
        (&app.early, &app.clicked)
    }
}

#[test]
fn equal_pixels_do_not_merge_distinct_pointer_scenes() {
    let mut rig = Rig::new(false);
    rig.rebuild(false);
    let serial = rig.script.handler().presenter().serial();
    rig.rebuild(true);
    assert_eq!(rig.script.handler().presenter().serial(), serial + 1);
    assert_eq!(rig.script.handler().elided_frames(), 0);
    rig.click(15);
    assert_eq!(rig.finish(), (&[][..], &[][..]));
}

#[test]
fn both_routes_reject_replacement_b_when_the_event_occurred_on_a() {
    for intercept in [false, true] {
        let mut rig = Rig::new(intercept);
        rig.rebuild(true);
        rig.click(15);
        assert_eq!(rig.finish(), (&[][..], &[][..]));
    }
}

#[test]
fn both_routes_keep_a_stable_button_when_an_unrelated_frame_is_queued() {
    for intercept in [false, true] {
        let mut rig = Rig::new(intercept);
        rig.rebuild(false);
        rig.click(15);
        assert_eq!(
            rig.finish(),
            if intercept {
                (&[A][..], &[][..])
            } else {
                (&[][..], &[A][..])
            },
        );
    }
}

#[test]
fn an_earlier_scene_gives_input_to_what_the_latest_would() {
    let close = Id::within(Id::new("badge"), CLOSE);
    for intercept in [false, true] {
        for (over, early, clicked) in [
            (Over::Decoration, Some(A), Some(A)),
            (Over::Control, Some(close), Some(CLOSE)),
            // a layer is no control, and still covers the button
            (Over::Layer, None, None),
        ] {
            let mut rig = Rig::new(intercept);
            rig.script.handler_mut().app_mut().over = over;
            rig.rebuild(false);
            rig.display(20);
            // the scene on screen is the latest one, and then a newer waits
            for (n, at) in [21, 25].into_iter().enumerate() {
                rig.click(at);
                let seen = |id: Option<Id>| vec![id; n + 1].into_iter().flatten().collect();
                let expected: (Vec<_>, Vec<_>) = if intercept {
                    (seen(early), Vec::new())
                } else {
                    (Vec::new(), seen(clicked))
                };
                assert_eq!(rig.finish(), (&expected.0[..], &expected.1[..]));
            }
        }
    }
}

#[test]
fn release_cannot_retarget_a_pressed_control_after_b_becomes_visible() {
    for intercept in [false, true] {
        let mut rig = Rig::new(intercept);
        rig.pointer(PointerKind::Down, 12);
        rig.rebuild(true);
        rig.display(20);
        rig.pointer(PointerKind::Up, 21);
        assert_eq!(
            rig.finish(),
            (if intercept { &[A][..] } else { &[][..] }, &[][..])
        );
        assert_eq!(rig.script.handler().app().early_releases, [] as [Id; 0]);
    }
}

#[test]
fn late_delivery_does_not_choose_the_scene_visible_at_dequeue() {
    let mut rig = Rig::new(false);
    rig.rebuild(true);
    rig.display(20);
    rig.click(15); // delivered after B, stamped while A was visible
    rig.click(21); // genuine B click is not discarded
    assert_eq!(rig.finish(), (&[][..], &[B][..]));
}

#[test]
fn discard_and_resize_do_not_relabel_a_frame_or_keep_a_press() {
    let mut rig = Rig::new(false);
    rig.script.handler_mut().presenter_mut().skip_next = true;
    rig.rebuild(true); // new table, but no new frame serial
    rig.click(15);
    assert_eq!(rig.finish(), (&[][..], &[][..]));
    rig.display(20);
    rig.pointer(PointerKind::Down, 21);
    assert!(rig.script.resize(rig.window, (500.0, 400.0), 1.0));
    rig.display(23);
    rig.pointer(PointerKind::Up, 24);
    assert_eq!(rig.finish(), (&[][..], &[][..]));
}

#[test]
fn press_on_a_survives_unrelated_redraw_and_feedback() {
    for intercept in [false, true] {
        let mut rig = Rig::new(intercept);
        rig.pointer(PointerKind::Down, 12);
        rig.rebuild(false);
        rig.display(20);
        rig.pointer(PointerKind::Up, 21);
        assert_eq!(
            rig.finish(),
            if intercept {
                (&[A][..], &[][..])
            } else {
                (&[][..], &[A][..])
            },
        );
        if intercept {
            assert_eq!(rig.script.handler().app().early_releases, [A]);
        }
    }
}

#[test]
fn no_stamp_or_expired_scene_cannot_start_a_press() {
    let mut rig = Rig::new(false);
    rig.click(0);
    for _ in 0..6 {
        rig.rebuild(false);
    }
    rig.click(15); // original A scene ran out of history before delivery
    assert_eq!(rig.finish(), (&[][..], &[][..]));
}

#[test]
fn canceled_release_does_not_keep_a_closed_modal_capturing_reader_scroll() {
    let mut rig = Rig::new(false);
    rig.script.handler_mut().app_mut().mock_modal = true;
    rig.pointer(PointerKind::Down, 12);
    assert!(rig.script.handler().app().release_pending);
    rig.rebuild(true);
    rig.display(20);
    rig.pointer(PointerKind::Up, 21);
    rig.script.send(
        rig.window,
        Event::Key(ev_host::KeyEvent::new(
            ev_host::KeyState::Down,
            ev_host::Key::Escape,
        )),
    );
    rig.rebuild(false); // close transition committed; ordinary input can resume.
    rig.script.send(
        rig.window,
        Event::Scroll(
            ev_host::Scroll::new((0.0, 40.0), ev_host::ScrollUnit::Pixels).with_position(rig.point),
        ),
    );
    assert_eq!(rig.finish().1, &[]);
    let app = rig.script.handler().app();
    assert!(!app.modal_open);
    assert_eq!(
        app.reader_scrolls, 1,
        "closed modal must not swallow the next reader scroll"
    );
}

mod selectable {
    use std::ops::Range;
    use std::time::Duration;

    use super::*;
    use ev_draw::color::Paint;
    use ev_draw::geom::{Point, Rect, Scale, Size};
    use ev_draw::text::{FontId, Lines, ShapeCache, StyleRun, TextStyle};
    use ev_host::{Button, Key, Modifiers, Pointer};
    use ev_ui::surface::{Change, Pool, Prepare, PrepareCx, Prepared, Row, RowList, Surface};
    use ev_ui::{PaintCx, SurfaceView};

    const FEED: Id = Id::new("selectable-feed");
    const FROM: (f32, f32) = (8.0, 14.0);
    const TO: (f32, f32) = (38.0, 14.0);
    const CLIPPER: Id = Id::new("clipper");

    #[derive(Clone, Copy)]
    struct TextRow {
        id: u64,
        revision: u32,
        text: &'static str,
    }

    impl Row for TextRow {
        fn id(&self) -> u64 {
            self.id
        }

        fn rev(&self) -> u32 {
            self.revision
        }

        fn depth(&self) -> u8 {
            u8::from(self.id == 4)
        }
    }

    #[derive(Clone)]
    struct Rows(TextRow, Option<TextRow>, Option<TextRow>);

    impl RowList for Rows {
        type Row = TextRow;

        fn len(&self) -> usize {
            1 + usize::from(self.1.is_some()) + usize::from(self.2.is_some())
        }

        fn get(&self, index: usize) -> Option<TextRow> {
            match index {
                0 => Some(self.0),
                1 => self.1,
                2 => self.2,
                _ => None,
            }
        }
    }

    struct Text(ShapeCache);

    impl Prepare for Text {
        type Row = TextRow;

        fn estimate(&self, row: &TextRow, _: f32) -> f32 {
            if row.id == 4 && row.revision == 1 {
                0.0
            } else {
                40.0
            }
        }

        fn prepare(&self, row: &TextRow, cx: &mut PrepareCx<'_>) -> Prepared {
            let style = TextStyle {
                font: FontId(0),
                size: 10.0,
                line_height: 12.0,
                paint: Paint::indexed(2),
                underline: false,
                strike: false,
                background: None,
            };
            let shaped = self.0.shape(
                cx.shaper,
                row.text,
                &[StyleRun {
                    len: u32::try_from(row.text.len()).unwrap(),
                    style,
                }],
            );
            let mut lines = Lines::default();
            shaped.wrap(None, &mut lines);
            cx.builder.text(
                Point::new(8.0, 8.0),
                &shaped,
                &Arc::new(lines),
                cx.shaper,
                cx.atlas,
                cx.scale,
            );
            cx.builder.select_last_text(0);
            cx.builder
                .hit(Rect::new(0.0, 0.0, cx.width, 40.0), row.id());
            Prepared {
                height: 40.0,
                chunk: cx.builder.finish(Size::new(cx.width, 40.0), cx.arena),
            }
        }
    }

    fn copy(
        row: &TextRow,
        _: Option<&TextRow>,
        bytes: Range<u32>,
        _: u8,
        _: bool,
        out: &mut String,
    ) -> bool {
        let end = bytes.end.min(u32::try_from(row.text.len()).unwrap());
        let Some(text) = row.text.get(bytes.start as usize..end as usize) else {
            return false;
        };
        out.push_str(text);
        true
    }

    struct Reader {
        view: SurfaceView<Rows, Text>,
        extra_views: Vec<SurfaceView<Rows, Text>>,
        clip_extra_views: bool,
        other_height: f32,
        clip_height: f32,
        view_height: f32,
        early_held: usize,
        public_held: usize,
        clicks: usize,
        canceled: usize,
        awaiting_release: bool,
        build_field: Option<crate::common::Build>,
    }

    impl App for Reader {
        fn build(&mut self, ui: &mut Ui) {
            self.public_held += ui.events().filter(|e| {
                matches!(&e.event, Event::Pointer(p) if p.kind == PointerKind::Moved || p.kind == PointerKind::Up)
            }).count();
            let style = Style::column()
                .size(Sizing::Fixed(240.0), Sizing::Fixed(self.clip_height))
                .clip();
            ui.container(CLIPPER, &style, |ui| {
                let reply = self.view.declare_sized(
                    ui,
                    Sizing::Fixed(240.0),
                    Sizing::Fixed(self.view_height),
                );
                self.clicks += usize::from(reply.click.is_some());
                if let Some((_, text)) = reply.selection_copy {
                    ui.clipboard_set(&text);
                }
            });
            ui.spacer(Sizing::Fixed(5.0), Sizing::Fixed(self.other_height));
            if let Some(build) = &mut self.build_field {
                build(ui);
            }
            if !self.extra_views.is_empty() {
                let height = if self.clip_extra_views {
                    Sizing::Fixed(0.0)
                } else {
                    Sizing::FIT
                };
                let style = Style::column().size(Sizing::Fixed(240.0), height).clip();
                ui.container(Id::new("extra-clips"), &style, |ui| {
                    for view in &mut self.extra_views {
                        view.declare_sized(ui, Sizing::Fixed(240.0), Sizing::Fixed(4.0));
                    }
                });
            }
        }

        fn paint(&mut self, cx: &mut PaintCx) {
            self.view.paint(cx);
            for view in &mut self.extra_views {
                view.paint(cx);
            }
        }

        fn pre_input(&mut self, _: &mut EventCx, _: Option<Id>, e: &Event) {
            if let Event::Pointer(p) = e {
                match p.kind {
                    PointerKind::Down => self.awaiting_release = true,
                    PointerKind::Moved | PointerKind::Entered => self.early_held += 1,
                    PointerKind::Up => {
                        self.early_held += 1;
                        self.awaiting_release = false;
                    }
                    PointerKind::Left => {}
                }
            }
        }

        fn pointer_gesture_canceled(&mut self, _: &mut EventCx) {
            self.canceled += 1;
            self.awaiting_release = false;
        }
    }

    fn text_view(id: Id, pool: &Pool, two: bool) -> SurfaceView<Rows, Text> {
        let mut surface = Surface::new(Arc::new(Text(ShapeCache::default())), pool);
        surface.set_rows(
            Rows(
                TextRow {
                    id: 1,
                    revision: 0,
                    text: "alpha beta",
                },
                two.then_some(TextRow {
                    id: 2,
                    revision: 0,
                    text: "delta beta",
                }),
                None,
            ),
            &[Change {
                old: 0..0,
                new: 0..if two { 2 } else { 1 },
            }],
        );
        surface.scroll_to_top();
        let mut view = SurfaceView::new(id, surface);
        view.enable_selection(Paint::indexed(4), copy);
        view
    }

    struct Test {
        script: Script<Driver<Reader, Delayed>>,
        window: ev_host::WindowId,
        pool: Pool,
    }

    impl Test {
        fn new() -> Self {
            Self::with_rows(false)
        }

        fn with_rows(two: bool) -> Self {
            let arena = Arena::new(Arc::new(HeapBlocks::new()), 1 << 14);
            let atlas = Atlas::default();
            let shaper = Arc::new(FixedShaper);
            let pool = Pool::inline(shaper.clone(), atlas.clone(), arena.clone());
            let view = text_view(FEED, &pool, two);
            let mut script = Script::new(Driver::new(
                Reader {
                    view,
                    extra_views: Vec::new(),
                    clip_extra_views: false,
                    other_height: 10.0,
                    clip_height: 80.0,
                    view_height: 80.0,
                    early_held: 0,
                    public_held: 0,
                    clicks: 0,
                    canceled: 0,
                    awaiting_release: false,
                    build_field: None,
                },
                Delayed::default(),
                shaper.clone(),
                atlas,
                arena,
                WindowOptions {
                    size: (320.0, 200.0),
                    ..WindowOptions::default()
                },
                Theme::dark(&*shaper),
            ));
            let window = script.windows()[0];
            script.host_mut().clipboard = Some("untouched".into());
            assert!(script.frame_now(window));
            let mut this = Self {
                script,
                window,
                pool,
            };
            this.display(10);
            this
        }

        fn display(&mut self, at: u64) {
            let presenter = self.script.handler_mut().presenter_mut();
            presenter
                .displayed
                .push((Time::from_nanos(at), presenter.submitted));
        }

        fn present_frames(&mut self, times: Range<u64>) {
            for at in times {
                self.pool.run_pending(64);
                self.script.wake_pending();
                self.script.send(self.window, Event::Visibility(true));
                assert!(self.script.frame_now(self.window));
                self.display(at);
            }
        }

        fn redraw(&mut self, replacement: bool) {
            let app = self.script.handler_mut().app_mut();
            app.other_height = 12.0;
            if replacement {
                app.view.surface_mut().set_rows(
                    Rows(
                        TextRow {
                            id: 1,
                            revision: 1,
                            text: "gamma beta",
                        },
                        None,
                        None,
                    ),
                    &[Change {
                        old: 0..1,
                        new: 0..1,
                    }],
                );
            }
            self.script.send(self.window, Event::Visibility(true));
            assert!(self.script.frame_now(self.window));
            if replacement {
                for _ in 0..4 {
                    if self.row_hit_is_current() {
                        break;
                    }
                    self.pool.run_pending(16);
                    self.script.wake_pending();
                    assert!(self.script.frame_now(self.window));
                }
                assert!(
                    self.row_hit_is_current(),
                    "replacement pixels were prepared"
                );
            }
            self.display(20);
        }

        fn absolute(&self, local: (f32, f32)) -> (f32, f32) {
            let rect = self
                .script
                .handler()
                .geometry()
                .get(Id::within(CLIPPER, FEED))
                .unwrap()
                .rect();
            (rect.x + local.0, rect.y + local.1)
        }

        fn pointer(&mut self, kind: PointerKind, at: u64, local: (f32, f32)) {
            self.pointer_absolute(kind, at, self.absolute(local));
        }

        fn pointer_absolute(&mut self, kind: PointerKind, at: u64, pos: (f32, f32)) {
            self.pointer_with_button(kind, at, pos, Some(Button::Left));
        }

        fn pointer_with_button(
            &mut self,
            kind: PointerKind,
            at: u64,
            pos: (f32, f32),
            button: Option<Button>,
        ) {
            let mut p = Pointer::new(kind, pos)
                .with_clicks(1)
                .with_time(Time::from_nanos(at));
            p.button = button;
            self.script.send(self.window, Event::Pointer(p));
        }

        fn drag_end(&mut self, at: u64) {
            self.pointer(PointerKind::Moved, at, TO);
            self.pointer(PointerKind::Up, at + 1, TO);
        }

        fn copy(&mut self) -> (&str, u64) {
            self.script.send(
                self.window,
                crate::common::events::key_down_with(Key::char('c'), Modifiers::META),
            );
            assert!(self.script.frame_now(self.window));
            let host = self.script.host();
            (host.clipboard.as_deref().unwrap(), host.clipboard_writes())
        }

        fn row_hit_is_current(&self) -> bool {
            let surface = self.script.handler().app().view.surface();
            surface
                .hit(Point::new(FROM.0, FROM.1))
                .is_some_and(|hit| surface.hit_is_current(&hit))
        }

        fn presented_chunk(&self) -> *const ev_draw::chunk::Chunk {
            let surface = self.script.handler().app().view.surface();
            std::ptr::from_ref(surface.shown_rows().next().unwrap().chunk.unwrap())
        }

        fn presented_row(&self) -> (u64, u32, Rect) {
            let surface = self.script.handler().app().view.surface();
            let shown = surface.shown_rows().next().unwrap();
            assert!(shown.chunk.is_some());
            (shown.id, surface.row_at(0).unwrap().rev(), shown.rect)
        }
    }

    #[test]
    fn selectable_drag_copies_exact_text_with_one_presented_scene() {
        let mut rig = Test::new();
        rig.pointer(PointerKind::Down, 12, FROM);
        rig.drag_end(13);
        assert_eq!(rig.copy(), ("alpha", 1));
    }

    #[test]
    fn selectable_drag_cancels_on_replacement_and_fresh_gesture_can_copy() {
        for stale_motion in [false, true] {
            let mut rig = Test::new();
            let before = rig.presented_row();
            rig.pointer(PointerKind::Down, 12, FROM);
            rig.redraw(true);
            assert_eq!(rig.presented_row(), (before.0, 1, before.2));
            rig.drag_end(if stale_motion { 15 } else { 21 });
            assert_eq!(rig.copy(), ("untouched", 0));
            let app = rig.script.handler().app();
            assert_eq!((app.canceled, app.clicks), (1, 0));
            rig.display(25); // the canceled gesture still caused a repaint
            rig.pointer(PointerKind::Down, 26, FROM);
            rig.drag_end(27);
            assert_eq!(rig.copy(), ("gamma", 1));
        }
    }

    #[test]
    fn selectable_drag_survives_unrelated_presented_redraw() {
        let mut rig = Test::new();
        let before = rig.presented_row();
        let chunk = rig.presented_chunk();
        let serial = rig.script.handler().presenter().serial();
        rig.pointer(PointerKind::Down, 12, FROM);
        assert!(rig.script.handler().app().awaiting_release);
        rig.redraw(false);
        assert_eq!(rig.presented_row(), before);
        assert_eq!(rig.presented_chunk(), chunk, "same retained caret geometry");
        assert_ne!(rig.script.handler().presenter().serial(), serial);
        rig.drag_end(21);
        assert!(!rig.script.handler().app().awaiting_release);
        assert_eq!(rig.copy(), ("alpha", 1));
        let app = rig.script.handler().app();
        assert_eq!(
            (app.canceled, app.clicks, app.early_held, app.public_held),
            (1, 0, 0, 0)
        );
        rig.display(25);
        rig.pointer(PointerKind::Down, 26, FROM);
        rig.pointer(PointerKind::Up, 27, FROM);
        assert!(rig.script.frame_now(rig.window));
        let app = rig.script.handler().app();
        assert_eq!((app.clicks, app.canceled), (1, 1));
        assert!(!app.awaiting_release);
    }

    #[test]
    fn private_selection_preserves_public_field_event_indices() {
        use crate::common::events::{key_down, key_down_with, text_commit};
        use crate::common::field::single_style;
        use std::cell::RefCell;
        use std::rc::Rc;

        let field = Id::new("find");
        for bounded in [true, false] {
            let mut rig = Test::new();
            let state = Rc::new(RefCell::new(ev_ui::TextFieldState::new()));
            rig.script.handler_mut().app_mut().build_field = Some(Box::new({
                let state = state.clone();
                move |ui| {
                    let key_at = |wanted| {
                        ui.events()
                            .position(|e| matches!(&e.event, Event::Key(key) if key.key == wanted))
                    };
                    let Some(trigger) = key_at(Key::char('f')) else {
                        return;
                    };
                    let command = key_at(Key::char('k')).unwrap();
                    ui.events().nth(trigger).unwrap().consume();
                    let original_focus = ui.focused();
                    ui.route_field_input(field, trigger, bounded.then_some(command));
                    assert_eq!(
                        ui.focused(),
                        if bounded { original_focus } else { Some(field) }
                    );
                    ui.text_field_with_key(
                        field,
                        &mut state.borrow_mut(),
                        "",
                        &single_style(),
                        command,
                        |s| {
                            assert_eq!(s.text(), "a", "the preceding commit was forwarded");
                            s.set_text("A");
                            true
                        },
                    );
                }
            }));
            rig.pointer(PointerKind::Down, 12, FROM);
            rig.redraw(false);
            rig.drag_end(21);
            for event in [
                key_down_with(Key::char('f'), Modifiers::META),
                text_commit("a"),
                key_down(Key::char('k')),
                text_commit("b"),
            ] {
                rig.script.send(rig.window, event);
            }
            assert!(rig.script.frame_now(rig.window));
            assert_eq!(state.borrow().text(), if bounded { "A" } else { "Ab" });
        }
    }

    #[test]
    fn only_visible_candidates_count_toward_the_selection_proof_cap() {
        for (extras, clipped, can_continue) in
            [(16, true, true), (15, false, true), (16, false, false)]
        {
            let mut rig = Test::new();
            let app = rig.script.handler_mut().app_mut();
            app.clip_extra_views = clipped;
            app.extra_views = (0..extras)
                .map(|i| text_view(Id::new("another-reader").with(i), &rig.pool, false))
                .collect();
            rig.present_frames(11..18);
            for view in &rig.script.handler().app().extra_views {
                assert_eq!(view.presented_clip().is_empty(), clipped);
                if !clipped {
                    assert!(view.surface().shown_rows().any(|r| r.chunk.is_some()));
                }
            }

            rig.pointer(PointerKind::Down, 18, FROM);
            rig.redraw(false);
            rig.drag_end(21);
            let expected = if can_continue {
                ("alpha", 1)
            } else {
                ("untouched", 0)
            };
            assert_eq!(
                rig.copy(),
                expected,
                "{extras} other views, ancestor clip: {clipped}"
            );
        }
    }

    #[test]
    fn stale_motion_during_primary_capture_cannot_bypass_scene_check() {
        for (kind, button) in [
            (PointerKind::Moved, None),
            (PointerKind::Moved, Some(Button::Right)),
            (PointerKind::Entered, None),
        ] {
            let mut rig = Test::new();
            let to = rig.absolute(TO);
            rig.pointer(PointerKind::Down, 12, FROM);
            rig.redraw(false);
            rig.pointer_with_button(kind, 15, to, button);
            assert_eq!(rig.copy(), ("untouched", 0));
            let app = rig.script.handler().app();
            assert_eq!(
                (app.canceled, app.early_held),
                (1, 0),
                "{kind:?} {button:?}"
            );
        }
        let mut rig = Test::new();
        let to = rig.absolute(TO);
        rig.pointer_with_button(PointerKind::Moved, 11, to, None);
        assert_eq!(
            rig.script.handler().app().early_held,
            1,
            "passive hover reaches the app"
        );
    }

    #[test]
    fn private_selection_keeps_queued_moves_in_order() {
        for moves in [1, 64] {
            let mut rig = ready_tail_fixture();
            rig.pointer(PointerKind::Down, 12, FROM);
            rig.redraw(false);
            for i in 0..moves {
                let to = if i + 1 == moves {
                    TO
                } else {
                    (TO.0 + 30.0, TO.1)
                };
                rig.pointer(PointerKind::Moved, 21 + i, to);
            }
            append_below_unchanged_view(&mut rig);
            // Copy before Up so the test observes the last move, not the
            // release's position. Both use exactly the same private route.
            assert_eq!(rig.copy(), ("alpha", 1));
            let app = rig.script.handler().app();
            assert_eq!((app.early_held, app.public_held, app.clicks), (0, 0, 0));
        }
    }

    #[test]
    fn selectable_drag_outlives_history_but_stale_move_is_rejected() {
        for stale in [false, true] {
            let mut rig = Test::new();
            rig.pointer(PointerKind::Down, 12, FROM);
            let to = rig.absolute(TO);
            for at in 20..27 {
                rig.redraw(false);
                rig.display(at);
            }
            let at = if stale { 15 } else { 28 };
            rig.pointer_absolute(PointerKind::Moved, at, to);
            rig.pointer_absolute(PointerKind::Up, at + 1, to);
            assert_eq!(
                rig.copy(),
                if stale {
                    ("untouched", 0)
                } else {
                    ("alpha", 1)
                }
            );
        }
    }

    #[test]
    fn held_selectable_press_never_becomes_a_cross_scene_click() {
        let mut rig = Test::new();
        rig.pointer(PointerKind::Down, 12, FROM);
        rig.redraw(false);
        rig.pointer(PointerKind::Up, 21, FROM);
        assert_eq!(rig.copy(), ("untouched", 0));
        let app = rig.script.handler().app();
        assert_eq!((app.canceled, app.clicks, app.early_held), (1, 0, 0));
    }

    #[test]
    fn held_selection_stops_when_clip_changes_even_inside_both_clips() {
        let mut rig = Test::new();
        let before = rig.presented_row();
        let chunk = rig.presented_chunk();
        let to = rig.absolute(TO);
        rig.pointer(PointerKind::Down, 12, FROM);
        rig.script.handler_mut().app_mut().clip_height = 60.0;
        rig.redraw(false);
        assert_eq!(rig.presented_row(), before);
        assert_eq!(rig.presented_chunk(), chunk);
        assert_eq!(rig.script.handler().app().view.presented_clip().h, 60.0);
        rig.pointer_absolute(PointerKind::Moved, 21, to);
        rig.pointer_absolute(PointerKind::Up, 22, to);
        assert_eq!(rig.copy(), ("untouched", 0));
        assert_eq!(rig.script.handler().app().canceled, 1);
    }

    #[test]
    fn queued_drag_does_not_retarget_after_a_model_change_before_build() {
        let mut rig = Test::with_rows(true);
        rig.pointer(PointerKind::Down, 12, FROM);
        rig.redraw(false);
        let to = (TO.0, TO.1 + 40.0);
        rig.pointer(PointerKind::Moved, 21, to);
        rig.pointer(PointerKind::Up, 22, to);
        let app = rig.script.handler_mut().app_mut();
        assert_eq!((app.canceled, app.early_held), (1, 0), "private release");
        app.view.surface_mut().set_rows(
            Rows(
                TextRow {
                    id: 1,
                    revision: 0,
                    text: "alpha beta",
                },
                Some(TextRow {
                    id: 2,
                    revision: 1,
                    text: "omega beta",
                }),
                None,
            ),
            &[Change {
                old: 1..2,
                new: 1..2,
            }],
        );
        assert_eq!(rig.copy(), ("untouched", 0));
        assert_eq!(rig.script.handler().app().clicks, 0);
    }

    #[test]
    fn queued_drag_does_not_retarget_after_relayout_before_build() {
        let mut rig = Test::new();
        rig.pointer(PointerKind::Down, 12, FROM);
        rig.redraw(false);
        rig.drag_end(21);
        let app = rig.script.handler_mut().app_mut();
        assert_eq!((app.canceled, app.early_held), (1, 0), "private release");
        let surface = app.view.surface_mut();
        let rect = surface.shown_viewport().translate(12.0, 0.0);
        surface.layout(rect, Scale(1.0), Duration::ZERO);
        assert_eq!(surface.shown_viewport(), rect);
        assert_eq!(rig.copy(), ("untouched", 0));
    }

    fn ready_tail_fixture() -> Test {
        let mut rig = Test::with_rows(true);
        for now in 10..12 {
            rig.pool.run_pending(16);
            rig.script.wake_pending();
            rig.script.frame_now(rig.window);
            rig.display(now);
        }
        let surface = rig.script.handler().app().view.surface();
        let visible = surface
            .shown_rows()
            .map(|r| (r.id, r.chunk.is_some()))
            .collect::<Vec<_>>();
        assert_eq!(visible, [(1, true), (2, true)]);
        rig
    }

    fn append_below_unchanged_view(rig: &mut Test) {
        let surface = rig.script.handler_mut().app_mut().view.surface_mut();
        let before = surface.shown_rows().map(|r| r.id).collect::<Vec<_>>();
        assert_eq!(before, [1, 2], "row 3 must be strictly offscreen");
        surface.set_rows(
            Rows(
                TextRow {
                    id: 1,
                    revision: 0,
                    text: "alpha beta",
                },
                Some(TextRow {
                    id: 2,
                    revision: 0,
                    text: "delta beta",
                }),
                Some(TextRow {
                    id: 3,
                    revision: 0,
                    text: "offscreen tail",
                }),
            ),
            &[Change {
                old: 2..2,
                new: 2..3,
            }],
        );
    }

    fn folded_fixture(view_height: f32, child_revision: u32) -> Test {
        let mut rig = Test::with_rows(true);
        let app = rig.script.handler_mut().app_mut();
        app.view_height = view_height;
        let surface = app.view.surface_mut();
        surface.set_rows(
            Rows(
                TextRow {
                    id: 1,
                    revision: 0,
                    text: "alpha beta",
                },
                Some(TextRow {
                    id: 4,
                    revision: child_revision,
                    text: "HIDDEN CHILD",
                }),
                Some(TextRow {
                    id: 2,
                    revision: 0,
                    text: "delta beta",
                }),
            ),
            &[Change {
                old: 1..1,
                new: 1..2,
            }],
        );
        surface.set_folded(1, true);
        rig.present_frames(3..12);
        rig
    }

    #[test]
    fn queued_drag_does_not_copy_a_child_unfolded_after_dispatch() {
        // a newly unfolded child can still have a zero estimate at dispatch.
        for (unfold, revision) in [(false, 0), (true, 0), (true, 1)] {
            let mut rig = folded_fixture(80.0, revision);
            let surface = rig.script.handler().app().view.surface();
            assert_eq!(
                surface
                    .shown_rows()
                    .map(|r| (r.id, r.chunk.is_some()))
                    .collect::<Vec<_>>(),
                [(1, true), (2, true)],
            );
            rig.pointer(PointerKind::Down, 12, FROM);
            rig.redraw(false);
            let to = (TO.0, TO.1 + 40.0);
            rig.pointer(PointerKind::Moved, 21, to);
            rig.pointer(PointerKind::Up, 22, to);
            if unfold {
                rig.script
                    .handler_mut()
                    .app_mut()
                    .view
                    .surface_mut()
                    .set_folded(1, false);
            }
            assert_eq!(
                rig.copy(),
                if unfold {
                    ("untouched", 0)
                } else {
                    ("alpha betadelta", 1)
                }
            );
        }
    }

    #[test]
    fn private_drag_rejects_a_range_starting_outside_its_proof() {
        let mut rig = folded_fixture(40.0, 0);
        rig.pointer(PointerKind::Down, 12, FROM);
        rig.pointer(PointerKind::Up, 13, FROM);
        assert!(rig.script.frame_now(rig.window));
        rig.script
            .handler_mut()
            .app_mut()
            .view
            .surface_mut()
            .scroll_to(ev_ui::surface::Anchor::Row { id: 2, offset: 0.0 });
        rig.present_frames(15..20);
        let surface = rig.script.handler().app().view.surface();
        assert_eq!(surface.shown_rows().map(|r| r.id).collect::<Vec<_>>(), [2]);
        let mut shift_down = Pointer::new(PointerKind::Down, rig.absolute(FROM))
            .with_button(Button::Left)
            .with_clicks(1)
            .with_time(Time::from_nanos(19));
        shift_down.modifiers = Modifiers::SHIFT;
        rig.script.send(rig.window, Event::Pointer(shift_down));
        rig.redraw(false);
        rig.drag_end(21);
        let app = rig.script.handler_mut().app_mut();
        assert_eq!((app.canceled, app.early_held), (1, 1)); // initial Up and private cleanup
        app.view.surface_mut().set_folded(1, false);
        assert_eq!(rig.copy(), ("untouched", 0));
    }

    #[test]
    fn selectable_drag_survives_offscreen_tail_append_before_present() {
        let mut rig = ready_tail_fixture();
        let before = rig.presented_row();
        let chunk = rig.presented_chunk();
        rig.pointer(PointerKind::Down, 12, FROM);
        append_below_unchanged_view(&mut rig);
        rig.redraw(false);
        assert_eq!(rig.presented_row(), before);
        assert_eq!(rig.presented_chunk(), chunk);
        let visible = rig
            .script
            .handler()
            .app()
            .view
            .surface()
            .shown_rows()
            .map(|r| r.id)
            .collect::<Vec<_>>();
        assert_eq!(visible, [1, 2]);
        rig.drag_end(21);
        assert_eq!(rig.copy(), ("alpha", 1));
    }

    #[test]
    fn selectable_drag_survives_offscreen_tail_append_after_dispatch() {
        let mut rig = ready_tail_fixture();
        rig.pointer(PointerKind::Down, 12, FROM);
        rig.redraw(false);
        rig.drag_end(21);
        assert_eq!(
            rig.script.handler().app().canceled,
            1,
            "private release cleaned up app capture"
        );
        append_below_unchanged_view(&mut rig);
        assert_eq!(rig.copy(), ("alpha", 1));
    }
}
