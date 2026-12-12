//! a real one-worker window pool with deterministic input while a
//! background shape is still in progress.

use std::sync::{Mutex, mpsc};
use std::thread::{self, ThreadId};

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::{Atlas, Bitmap, GlyphKey};
use ev_draw::render::NullRenderer;
use ev_draw::text::{FontMetrics, ShapedGlyph};
use ev_host::{
    Button, Event, Key, KeyEvent, KeyState, Modifiers, Pointer, PointerKind, Script, Scroll,
    ScrollPhase, ScrollUnit, TextEvent, Time, WindowOptions,
};

use super::*;
use crate::{App, Driver, Edges, Id, NullPresenter, PaintCx, TextFieldState, Theme, Ui};

const FIELD: Id = Id::new("draft");
const OTHER: Id = Id::new("other");
const LINE: &str = "abcdefghijklmnopqrstuvwxyz0123456789\n";
const MIDDLE: usize = 1500 * LINE.len();
const TIMEOUT: Duration = Duration::from_secs(5);

struct Gated {
    ui: ThreadId,
    gate: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Shaper for Gated {
    fn font(&self, family: &str, weight: u16, italic: bool) -> FontId {
        FixedShaper.font(family, weight, italic)
    }

    fn metrics(&self, font: FontId) -> FontMetrics {
        FixedShaper.metrics(font)
    }

    fn rasterize(&self, key: GlyphKey, out: &mut Bitmap) {
        FixedShaper.rasterize(key, out);
    }

    fn shape(&self, text: &str, runs: &[StyleRun], out: &mut Vec<ShapedGlyph>) {
        if thread::current().id() != self.ui {
            let gate = self.gate.lock().unwrap().take();
            if let Some(gate) = gate {
                gate();
            }
        }
        FixedShaper.shape(text, runs, out);
    }
}

struct Draft {
    state: TextFieldState,
    other: Option<TextFieldState>,
    style: TextFieldStyle,
    viewport: Rect,
}

impl App for Draft {
    fn build(&mut self, ui: &mut Ui) {
        ui.focus(FIELD);
        ui.text_field(FIELD, &mut self.state, "", &self.style);
        if let Some(other) = &mut self.other {
            ui.cached(Id::new("sibling"), 0, |ui| {
                ui.text_field(OTHER, other, "", &self.style);
            });
        }
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        self.viewport = cx.rect(Id::within(FIELD, Id::new("v"))).unwrap();
    }
}

type Window = Script<Driver<Draft, NullPresenter>>;

fn restore(other: Option<TextFieldState>, gate: impl FnOnce() + Send + 'static) -> Window {
    let shaper: Arc<dyn Shaper> = Arc::new(Gated {
        ui: thread::current().id(),
        gate: Mutex::new(Some(Box::new(gate))),
    });
    let mut state = TextFieldState::new();
    state.set_text(&LINE.repeat(2048));
    state.select(MIDDLE + 25, MIDDLE + 25);
    let mut field = style();
    field.max_lines = 4;
    field.padding = Edges::all(4.0);
    field.border = None;
    field.focus_border = None;
    let app = Draft {
        state,
        other,
        style: field,
        viewport: Rect::default(),
    };
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 14);
    let atlas = Atlas::default();
    let presenter = NullPresenter(NullRenderer::new(arena.clone(), heap, atlas.clone()));
    let options = WindowOptions {
        size: (150.0, 400.0),
        ..WindowOptions::default()
    };
    let theme = Theme::dark(&*shaper);
    let pool = Pool::new(
        1,
        shaper.clone(),
        atlas.clone(),
        arena.clone(),
        Arc::new(|| {}),
    );
    let mut driver = Driver::new(app, presenter, shaper, atlas, arena, options, theme);
    driver.draft_pool = Some(Arc::new(pool));
    let mut script = Script::new(driver);
    let id = script.windows()[0];
    script.send(id, Event::Visibility(true));
    assert!(script.frame(id));
    script
}

// only offscreen height may differ. hit targets, selection rectangles
// and the host's IME caret must agree in viewport coordinates.
fn compare(script: &Window) {
    let app = script.handler().app();
    let state = &app.state;
    let page = app.viewport;
    let mut exact = Layout::default();
    let mut field = app.style;
    field.max_lines = u32::MAX;
    exact.ensure(
        &mut state.buf.clone(),
        state.revision,
        &field,
        Some(page.w),
        &FixedShaper,
        Mask::Plain,
    );
    let actual = &state.layout;
    let at = state.buf.head;
    let caret = actual.caret(at, state.affinity);
    let target = exact.caret(at, state.affinity);
    let scroll = state.scroll + (target.y - caret.y);
    assert_eq!(caret.x, target.x);
    let input = script
        .window(script.windows()[0])
        .unwrap()
        .text_input()
        .unwrap();
    // at the start of a line the caret ends at the insertion point.
    let x = if target.x == 0.0 {
        input.rect.x + input.rect.width
    } else {
        input.rect.x
    };
    assert_eq!(
        (x, input.rect.y),
        (page.x + target.x, page.y + target.y - scroll)
    );
    for y in [0.0, 19.0, page.h - 1.0] {
        for x in [0.0, 13.0, page.w - 1.0] {
            assert_eq!(
                actual.index_at(Point::new(x, y + state.scroll)),
                exact.index_at(Point::new(x, y + scroll))
            );
        }
    }
    let rects = |layout: &Layout, top: f32| {
        let mut marks = Vec::new();
        layout.selection(
            state.buf.range(),
            layout.visible(top, page.h),
            6.0,
            &mut marks,
        );
        let mut rects = Vec::new();
        for mark in marks {
            mark.visit(top..top + page.h, |mut rect| {
                rect.y -= top;
                rects.push(rect);
            });
        }
        rects
    };
    assert_eq!(rects(actual, state.scroll), rects(&exact, scroll));
}

fn settle(script: &mut Window) {
    let id = script.windows()[0];
    let deadline = Instant::now() + TIMEOUT;
    while script.handler().app().state.layout.pending() {
        assert!(Instant::now() < deadline, "worker did not wake the window");
        script.wake_pending();
        if !script.frame(id) {
            thread::yield_now();
        }
    }
    script.wake_pending();
    assert!(!script.frame(id));
    compare(script);
}

fn hold(other: Option<TextFieldState>) -> (Window, mpsc::Sender<()>) {
    let (send, started) = mpsc::channel();
    let (resume, wait) = mpsc::channel();
    let script = restore(other, move || {
        send.send(()).unwrap();
        wait.recv_timeout(TIMEOUT).unwrap();
    });
    started.recv_timeout(TIMEOUT).unwrap();
    (script, resume)
}

#[test]
fn replacing_a_large_draft_with_a_trailing_break_retires_the_whole_table() {
    let (mut script, resume) = hold(None);
    let id = script.windows()[0];
    let state = &mut script.handler_mut().app_mut().state;
    // keep a witness outside the visible range so the renderer never
    // owns these glyphs. holding the worker also holds any retired table.
    state.layout.rewrap(source(&state.buf), 10..11);
    let old = Arc::downgrade(&state.layout.para(10).shaped);
    state.set_text("replacement\n");
    script.send(id, Event::Visibility(true));
    assert!(script.frame_now(id));
    assert_eq!(script.handler().app().state.layout.len(), 2);
    let retained = old.upgrade().is_some();
    resume.send(()).unwrap();
    assert!(retained, "dropped the table on the UI thread");
    let deadline = Instant::now() + TIMEOUT;
    while old.upgrade().is_some() {
        assert!(
            Instant::now() < deadline,
            "worker did not release the table"
        );
        thread::yield_now();
    }
}

#[test]
fn a_settled_draft_keeps_the_caret_when_its_paint_changes() {
    check_rebuild(|driver| driver.app_mut().style.text.paint = Paint::indexed(4));
}

#[test]
fn a_settled_draft_keeps_the_caret_when_it_leaves_the_pool() {
    check_rebuild(|driver| driver.draft_pool = None);
}

#[test]
fn a_click_after_disjoint_edits_hits_the_same_displayed_row() {
    // adding a hard line above the page moves the same byte to another
    // paragraph. a previous wheel event also changes which row is visible.
    for (prefix, wheel) in [("A", false), ("A\n", false), ("界\n", true)] {
        let mut script = restore(None, || {});
        let id = script.windows()[0];
        settle(&mut script);
        if wheel {
            script.send(id, wheel_step(-14.0));
        }
        let commit = |s: &str| Event::Text(TextEvent::Commit(s.into()), Time::default());
        script.send(id, commit("!"));
        script.send(
            id,
            Event::Key(KeyEvent::new(KeyState::Down, Key::Up).with_modifiers(Modifiers::META)),
        );
        script.send(id, commit(prefix));
        click_row(&mut script, 51.0);
        assert!(script.frame_now(id));
        assert!(script.handler().stats().texts_shaped < 10);
        let state = &script.handler().app().state;
        let added = MIDDLE + 25 + prefix.len();
        assert!(state.text().starts_with(prefix));
        assert_eq!(state.text().as_bytes()[added], b'!');
        let at = if wheel {
            MIDDLE + LINE.len() + 1 + prefix.len() + 2
        } else {
            added
        };
        assert_eq!(state.selection(), (at, at), "{prefix:?}");
        assert_eq!(state.multiline_caret().unwrap().y, 42.0);
        settle(&mut script);
        assert_eq!(
            script.handler().app().state.multiline_caret().unwrap().y,
            42.0
        );
    }
}

#[test]
fn a_rebuild_after_an_edit_above_the_page_keeps_the_partial_top_line() {
    for remove in [0, 1, 1600] {
        let mut script = restore(None, || {});
        let id = script.windows()[0];
        settle(&mut script);
        script.send(id, wheel_step(-59.0));
        assert!(script.frame_now(id));
        let state = &script.handler().app().state;
        let (at, side) = state.layout.index_at(Point::new(12.0, state.scroll + 4.0));
        assert_eq!(state.layout.caret(at, side).y - state.scroll, -3.0);
        // removing the pool forces a fresh table on the input path.
        script.handler_mut().draft_pool = None;
        let state = &mut script.handler_mut().app_mut().state;
        let target = if remove == 0 {
            state.insert("!\n");
            at + 2
        } else {
            state.select(0, remove * LINE.len());
            state.insert("");
            // deleting the top row itself exposes the new first row.
            if remove == 1600 { 2 } else { at - LINE.len() }
        };
        click_row(&mut script, 8.0);
        assert!(script.frame_now(id));
        let state = &script.handler().app().state;
        assert_eq!(state.selection(), (target, target));
        assert_eq!(state.multiline_caret().unwrap().y, -3.0);
        settle(&mut script);
    }
}

#[test]
fn a_click_queued_before_a_font_change_hits_the_painted_glyphs() {
    let mut script = restore(None, || {});
    let id = script.windows()[0];
    settle(&mut script);
    script.handler_mut().app_mut().style.text.size = 20.0;
    click_row(&mut script, 51.0);
    assert!(script.frame_now(id));
    let state = &script.handler().app().state;
    assert_eq!(state.selection(), (MIDDLE + 25, MIDDLE + 25));
    assert_eq!(state.multiline_caret().unwrap().y, 42.0);
    settle(&mut script);
}

#[test]
fn a_click_after_an_edit_and_restyle_hits_the_displayed_row() {
    check_edit_and_rebuild(true);
}

#[test]
fn an_edit_and_restyle_keep_the_caret_on_the_displayed_row() {
    check_edit_and_rebuild(false);
}

#[test]
fn a_selection_change_and_restyle_reveal_the_caret_from_the_displayed_page() {
    let mut script = restore(None, || {});
    let id = script.windows()[0];
    settle(&mut script);
    assert_eq!(
        script.handler().app().state.multiline_caret().unwrap().y,
        42.0
    );
    for (at, y, paint) in [
        (MIDDLE + 26, 42.0, 4),
        (0, 0.0, 5),
        (LINE.len() * 2048, 42.0, 6),
    ] {
        let app = script.handler_mut().app_mut();
        app.style.text.paint = Paint::indexed(paint);
        app.state.select(at, at);
        script.send(id, Event::Visibility(true));
        assert!(script.frame_now(id));
        let app = script.handler().app();
        let caret = app.state.multiline_caret().unwrap();
        assert_eq!(caret.y, y, "at {at}");
        let input = script.window(id).unwrap().text_input().unwrap();
        assert_eq!(input.rect.y, app.viewport.y + caret.y);
        settle(&mut script);
        assert_eq!(script.handler().app().state.multiline_caret(), Some(caret));
    }
}

fn check_edit_and_rebuild(click: bool) {
    for change in ["edit only", "pool", "paint"] {
        let mut script = restore(None, || {});
        let id = script.windows()[0];
        settle(&mut script);
        let app = script.handler().app();
        assert_eq!(app.state.multiline_caret().unwrap().y, 42.0);
        match change {
            "paint" => script.handler_mut().app_mut().style.text.paint = Paint::indexed(4),
            "pool" => script.handler_mut().draft_pool = None,
            _ => {}
        }
        script.send(
            id,
            Event::Text(TextEvent::Commit("!".into()), Time::default()),
        );
        if click {
            click_row(&mut script, 51.0);
        }
        assert!(script.frame_now(id));
        let at = MIDDLE + if click { 25 } else { 26 };
        let app = script.handler().app();
        assert_eq!(&app.state.text()[MIDDLE + 25..MIDDLE + 26], "!");
        assert_eq!(app.state.selection(), (at, at), "{change}");
        assert!(script.handler().stats().texts_shaped < 10);
        let caret = app.state.multiline_caret().unwrap();
        assert_eq!(caret.y, 42.0, "{change}");
        let input = script.window(id).unwrap().text_input().unwrap().clone();
        assert_eq!(input.rect.y, app.viewport.y + caret.y);
        settle(&mut script);
        assert_eq!(script.handler().app().state.multiline_caret(), Some(caret));
        assert_eq!(script.window(id).unwrap().text_input(), Some(&input));
    }
}

fn check_rebuild(change: impl FnOnce(&mut Driver<Draft, NullPresenter>)) {
    let mut script = restore(None, || {});
    let id = script.windows()[0];
    settle(&mut script);
    let at = MIDDLE + 24;
    script.handler_mut().app_mut().state.select(at, at);
    script.send(id, Event::Visibility(true));
    assert!(script.frame_now(id));
    let caret = script.handler().app().state.multiline_caret().unwrap();
    let input = script.window(id).unwrap().text_input().unwrap().clone();
    assert_eq!(caret.y, 42.0);
    let layout = &script.handler().app().state.layout;
    let old = layout.para(layout.para_of(at)).shaped.clone();
    change(script.handler_mut());
    script.send(id, Event::Visibility(true));
    assert!(script.frame_now(id));
    let state = &script.handler().app().state;
    assert_eq!(state.multiline_caret(), Some(caret));
    assert_eq!(script.window(id).unwrap().text_input(), Some(&input));
    let row = state.layout.para(state.layout.para_of(at));
    assert!(!Arc::ptr_eq(&row.shaped, &old));
    assert_eq!(
        row.shaped.style(0).paint,
        script.handler().app().style.text.paint
    );
    settle(&mut script);
    assert_eq!(script.handler().app().state.multiline_caret(), Some(caret));
    assert_eq!(script.window(id).unwrap().text_input(), Some(&input));
}

#[test]
fn a_restyle_preserves_the_partial_top_line_when_the_caret_is_offscreen() {
    let mut script = restore(None, || {});
    let id = script.windows()[0];
    settle(&mut script);
    script.send(id, wheel_step(-59.0));
    assert!(script.frame_now(id));
    let first = |script: &Window| {
        let state = &script.handler().app().state;
        let (at, side) = state.layout.index_at(Point::new(0.0, state.scroll));
        (at, state.layout.caret(at, side).y - state.scroll)
    };
    let before = first(&script);
    assert_eq!(before.1, -3.0);
    assert!(script.handler().app().state.multiline_caret().unwrap().y < 0.0);
    script.handler_mut().app_mut().style.text.paint = Paint::indexed(4);
    script.send(id, Event::Visibility(true));
    assert!(script.frame_now(id));
    assert_eq!(first(&script), before);
    settle(&mut script);
    assert_eq!(first(&script), before);
}

#[test]
fn shrinking_a_restored_page_keeps_the_caret_and_ime_inside_it() {
    check_shorter_page(14.0);
}

#[test]
fn taller_lines_in_the_same_page_keep_the_caret_and_ime_inside_it() {
    check_shorter_page(28.0);
}

fn check_shorter_page(line: f32) {
    let (mut script, resume) = hold(None);
    let id = script.windows()[0];
    assert!(script.frame_now(id)); // focus
    let app = script.handler_mut().app_mut();
    assert_eq!(app.state.multiline_caret().unwrap().y, 42.0);
    app.style.max_lines = 2;
    app.style.text.line_height = line;
    script.send(
        id,
        Event::Resized {
            size: (300.0, 400.0),
            scale: 1.0,
        },
    );
    assert!(script.frame_now(id));
    resume.send(()).unwrap();
    let app = script.handler().app();
    assert_eq!(app.viewport.h, 2.0 * line);
    assert_eq!(app.state.multiline_caret().unwrap().y, line);
    let input = script.window(id).unwrap().text_input().unwrap();
    assert_eq!(input.rect.y, app.viewport.y + line);
    settle(&mut script);
    assert_eq!(
        script.handler().app().state.multiline_caret().unwrap().y,
        line
    );
}

fn click_row(script: &mut Window, y: f32) {
    let id = script.windows()[0];
    for kind in [PointerKind::Down, PointerKind::Up] {
        script.send(
            id,
            Event::Pointer(Pointer {
                kind,
                position: (16.0, y),
                button: Some(Button::Left),
                clicks: 1,
                modifiers: Modifiers::NONE,
                time: Time::default(),
            }),
        );
    }
}

#[test]
fn a_blocked_worker_does_not_delay_input_or_revive_a_stale_wrap() {
    let (mut script, resume) = hold(None);
    let id = script.windows()[0];
    assert!(script.frame(id)); // focus
    assert!(!script.frame(id)); // no polling
    compare(&script);
    let text = |event| Event::Text(event, Time::default());
    let resize = |width| Event::Resized {
        size: (width, 400.0),
        scale: 1.0,
    };
    script.send(id, text(TextEvent::Commit("!".into())));
    assert!(script.frame(id));
    assert_eq!(
        script.handler().app().state.selection(),
        (MIDDLE + 26, MIDDLE + 26)
    );
    compare(&script);
    script.send(id, resize(300.0));
    click_row(&mut script, 51.0);
    assert!(script.frame(id));
    assert_eq!(
        script.handler().app().state.selection(),
        (MIDDLE + 25, MIDDLE + 25)
    );
    compare(&script);
    script.send(
        id,
        text(TextEvent::Compose {
            text: "界".into(),
            selection: (1, 1),
            replacement: None,
        }),
    );
    assert!(script.frame(id));
    assert_eq!(
        script.handler().app().state.composition(),
        Some((MIDDLE + 25, MIDDLE + 28))
    );
    compare(&script);
    script.send(id, resize(150.0));
    assert!(script.frame(id));
    compare(&script);
    script.send(id, text(TextEvent::Commit("ok".into())));
    assert!(script.frame(id));
    script.handler_mut().app_mut().state.select(0, MIDDLE + 25);
    script.send(id, Event::Visibility(true));
    assert!(script.frame(id));
    compare(&script);
    resume.send(()).unwrap();
    settle(&mut script);
}

fn wheel_step(dy: f32) -> Event {
    Event::Scroll(Scroll {
        delta: (0.0, dy),
        unit: ScrollUnit::Pixels,
        phase: ScrollPhase::None,
        position: (20.0, 20.0),
        modifiers: Modifiers::NONE,
        inverted: false,
        time: Time::default(),
    })
}

#[test]
fn switching_a_pending_draft_to_one_line_prepares_the_wheel_target() {
    let (mut script, resume) = hold(None);
    let id = script.windows()[0];
    assert!(script.frame_now(id)); // focus
    let app = script.handler_mut().app_mut();
    assert!(app.state.layout.paras.get(0).is_none());
    app.style = app.style.single_line();
    script.send(id, wheel_step(-14.0));
    assert!(script.frame_now(id));
    resume.send(()).unwrap();
    assert_eq!(script.handler().stats().texts_shaped, 1);
    assert_eq!(script.handler().stats().texts_wrapped, 1);
    let app = script.handler().app();
    assert_eq!(app.state.layout.len(), 1);
    assert_eq!(app.state.layout.para(0).wrapped_to, None);
    assert_eq!(app.state.text(), LINE.replace('\n', " ").repeat(2048));
    assert_eq!(app.state.selection(), (MIDDLE + 25, MIDDLE + 25));
}

#[test]
fn two_restored_drafts_discard_pending_wraps_and_settle_on_worker_wakes() {
    let mut other = TextFieldState::new();
    other.set_text(&LINE.repeat(2304));
    let saved = 1200 * LINE.len() + 25;
    other.select(saved, saved);
    let (mut script, resume) = hold(Some(other));
    let id = script.windows()[0];
    assert!(script.frame_now(id)); // focus
    assert!(!script.frame_now(id));
    assert!(!script.wake_pending());
    let app = script.handler().app();
    assert!(app.state.layout.batch.is_some());
    assert!(app.other.as_ref().unwrap().layout.batch.is_some());
    assert_eq!(app.viewport.w, 142.0);
    let previous = script.window(id).unwrap().text_input().unwrap();
    let end = previous.selection.1;
    assert_eq!(&previous.text[end - 1..end], "y");

    // wait until a result is ready, then change the viewport and the
    // focused draft before the UI gets a chance to adopt the old wrap.
    resume.send(()).unwrap();
    let deadline = Instant::now() + TIMEOUT;
    while !script.wake_pending() {
        assert!(Instant::now() < deadline, "old result never arrived");
        thread::yield_now();
    }
    script.send(
        id,
        Event::Resized {
            size: (104.0, 400.0),
            scale: 1.0,
        },
    );
    script.send(
        id,
        Event::Text(
            TextEvent::CommitReplacing {
                text: "Y!".into(),
                range: (end - 1, end),
            },
            Time::default(),
        ),
    );
    script.send(id, wheel_step(-14.0));
    assert!(script.frame_now(id));
    let app = script.handler().app();
    let other = app.other.as_ref().unwrap();
    assert_eq!(app.viewport.w, 96.0);
    assert_eq!(&app.state.text()[MIDDLE + 24..MIDDLE + 26], "Y!");
    assert_eq!(app.state.selection(), (MIDDLE + 26, MIDDLE + 26));
    assert_eq!(other.selection(), (saved, saved));
    for state in [&app.state, other] {
        assert!(state.layout.pending());
        assert!(
            state.layout.paras.get(0).is_none(),
            "adopted a stale result"
        );
    }
    compare(&script);
    settle_both(&mut script);
    compare(&script);
}

fn settle_both(script: &mut Window) {
    let id = script.windows()[0];
    let input = script.window(id).unwrap().text_input().unwrap().clone();
    let app = script.handler().app();
    let other = app.other.as_ref().unwrap();
    let top = |state: &TextFieldState| state.layout.index_at(Point::new(0.0, state.scroll));
    let anchors = [top(&app.state), top(other)];
    let offsets = [app.state.scroll, other.scroll];
    let caret = app.state.multiline_caret().unwrap();
    let sibling = other.multiline_caret().unwrap();
    assert_eq!((caret.x, caret.y), (60.0, 28.0));
    assert_eq!((sibling.x, sibling.y), (54.0, 42.0));

    // no more input, resize, clock ticks or explicit frame requests.
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let app = script.handler().app();
        let other = app.other.as_ref().unwrap();
        assert_eq!(app.state.multiline_caret(), Some(caret));
        assert_eq!(other.multiline_caret(), Some(sibling));
        assert_eq!([top(&app.state), top(other)], anchors);
        assert_eq!(script.window(id).unwrap().text_input(), Some(&input));
        if !app.state.layout.pending() && !other.layout.pending() {
            assert!(app.state.scroll > offsets[0]);
            assert!(other.scroll > offsets[1]);
            for state in [&app.state, other] {
                for k in 0..state.layout.len() {
                    assert_eq!(state.layout.para(k).wrapped_to, Some(96.0));
                }
            }
            break;
        }
        assert!(Instant::now() < deadline, "a draft stopped making progress");
        script.wake_pending();
        if !script.frame_now(id) {
            thread::yield_now();
        }
    }
    script.wake_pending();
    assert!(!script.frame_now(id));
}

#[test]
fn a_worker_unwind_falls_back_to_finite_foreground_passes() {
    let mut script = restore(None, || panic!("injected worker failure"));
    settle(&mut script);
    assert!(script.handler().app().state.layout.failed);
}
