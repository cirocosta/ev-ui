//! `SurfaceView` through `Script`, `Driver` and `NullPresenter`: scroll,
//! keys, clicks, hover, the cursor, frame requests and the pool's wake.

// scroll positions here are small whole numbers
#![allow(
    clippy::float_cmp,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation
)]

use crate::common;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use common::Rig;
use common::events::{key_down, pointer_down, pointer_move, pointer_up, scroll, scroll_lines};
use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::color::Paint;
use ev_draw::geom::{Rect, Size};
use ev_draw::instance::Instance;
use ev_draw::text::FixedShaper;
use ev_host::{Cursor, Event, Host, Key, Scroll, ScrollPhase, ScrollUnit, Waker};
use ev_ui::surface::Anchor;
use ev_ui::surface::{
    Change, Pool, Prepare, PrepareCx, Prepared, Row, RowList, Surface, SurfaceHit,
};
use ev_ui::{FrameRequest, Id, LINK, Sizing, Style, SurfaceView, Ui, ViewResponse};

mod waits;

const ROW: f32 = 40.0;
const VIEW: Id = Id::new("feed");

#[derive(Clone)]
struct R(u64, u32);

/// The one row that is deeper than the others.
const CHILD: u64 = u64::MAX;

impl Row for R {
    fn id(&self) -> u64 {
        self.0
    }

    fn rev(&self) -> u32 {
        self.1
    }

    fn depth(&self) -> u8 {
        u8::from(self.0 == CHILD)
    }
}

#[derive(Clone)]
struct List(Arc<Vec<R>>);

impl RowList for List {
    type Row = R;

    fn len(&self) -> usize {
        self.0.len()
    }

    fn get(&self, index: usize) -> Option<R> {
        self.0.get(index).cloned()
    }
}

/// A row of 40 px with a plain hit on its left half and a link on the
/// right half.
struct Lines;

impl Prepare for Lines {
    type Row = R;

    fn estimate(&self, _: &R, _: f32) -> f32 {
        ROW
    }

    fn prepare(&self, row: &R, cx: &mut PrepareCx<'_>) -> Prepared {
        let half = cx.width / 2.0;
        cx.builder.back(Instance::quad(
            Rect::new(0.0, 0.0, cx.width, ROW),
            Paint::indexed(1),
        ));
        cx.builder.hit(Rect::new(0.0, 0.0, half, ROW), row.0);
        cx.builder
            .hit(Rect::new(half, 0.0, half, ROW), row.0 | LINK);
        let chunk = cx.builder.finish(Size::new(cx.width, ROW), cx.arena);
        Prepared { height: ROW, chunk }
    }
}

type View = SurfaceView<List, Lines>;

struct Env {
    rig: Rig,
    view: Rc<RefCell<View>>,
    seen: Rc<RefCell<Vec<ViewResponse>>>,
    pool: Rc<Pool>,
}

/// A 400 x 300 window with a view over `n` rows, drawn until idle.
fn env(n: u64, pool_of: impl FnOnce(&Atlas, &Arena) -> Pool) -> Env {
    env_with_clip(n, pool_of, None)
}

fn env_with_clip(
    n: u64,
    pool_of: impl FnOnce(&Atlas, &Arena) -> Pool,
    clip: Option<Rc<Cell<f32>>>,
) -> Env {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 14);
    let atlas = Atlas::default();
    let pool = Rc::new(pool_of(&atlas, &arena));
    let mut surface = Surface::new(Arc::new(Lines), &pool);
    let rows = List(Arc::new((1..=n).map(|id| R(id, 0)).collect()));
    surface.set_rows(
        rows,
        &[Change {
            old: 0..0,
            new: 0..n as usize,
        }],
    );
    // a surface starts at the tail; these tests start at the top
    surface.scroll_to_top();
    let view = Rc::new(RefCell::new(SurfaceView::new(VIEW, surface)));
    let seen = Rc::new(RefCell::new(Vec::new()));
    let (v, s) = (view.clone(), seen.clone());
    let mut rig = Rig::with_parts(
        400.0,
        300.0,
        1.0,
        (atlas, arena, heap),
        move |ui: &mut Ui| {
            let (v, s) = (v.clone(), s.clone());
            let declare = move |ui: &mut Ui| {
                let response = v.borrow_mut().declare(ui);
                s.borrow_mut().push(response);
            };
            if let Some(width) = &clip {
                ui.container(
                    Id::new("viewport"),
                    &Style::column()
                        .size(Sizing::Fixed(width.get()), Sizing::GROW)
                        .clip(),
                    |ui| {
                        ui.container(
                            Id::new("root"),
                            &Style::row().size(Sizing::Fixed(400.0), Sizing::GROW),
                            declare,
                        );
                    },
                );
            } else {
                ui.container(Id::new("root"), &Style::row().grow(), declare);
            }
        },
    );
    let painted = view.clone();
    rig.app().paint = Some(Box::new(move |cx| painted.borrow_mut().paint(cx)));
    rig.send(Event::Visibility(true));
    Env {
        rig,
        view,
        seen,
        pool,
    }
}

fn inline_env(n: u64) -> Env {
    let mut env = env(n, |atlas, arena| {
        Pool::inline(Arc::new(FixedShaper), atlas.clone(), arena.clone())
    });
    settle(&mut env);
    env
}

/// Draws until idle, running the inline pool between frames.
fn settle(env: &mut Env) {
    for _ in 0..200 {
        env.pool.run_pending(usize::MAX);
        if !env.rig.frame() {
            return;
        }
    }
    panic!("the view never went idle");
}

impl Env {
    fn scroll(&self) -> f32 {
        self.view.borrow().layout().map_or(0.0, |l| l.scroll)
    }
}

#[test]
fn a_wheel_step_scrolls_in_the_frame_it_arrives_in_by_exactly_its_delta() {
    let mut env = inline_env(1000);
    assert_eq!(env.scroll(), 0.0);
    let frames = env.rig.frames();
    env.rig.send(scroll(100.0, 100.0, 0.0, -30.0));
    assert!(env.rig.frame(), "the scroll asked for a frame");
    assert_eq!(env.scroll(), 30.0, "no smoothing: the delta, in that frame");
    assert_eq!(env.rig.frames(), frames + 1);
    // content moving down is the view moving up
    env.rig.send(scroll(100.0, 100.0, 0.0, 12.5));
    env.rig.frame();
    assert_eq!(env.scroll(), 17.5);
}

#[test]
fn a_notched_wheel_counts_lines_of_the_configured_height() {
    let mut env = inline_env(1000);
    env.view.borrow_mut().set_line_height(25.0);
    env.rig.send(scroll_lines(100.0, 100.0, -3.0));
    env.rig.frame();
    assert_eq!(env.scroll(), 75.0);
}

fn phased(dy: f32, phase: ScrollPhase) -> Event {
    Event::Scroll(
        Scroll::new((0.0, dy), ScrollUnit::Pixels)
            .with_phase(phase)
            .with_position((100.0, 100.0)),
    )
}

#[test]
fn phases_may_begin_is_ignored_and_momentum_after_a_cancel_is_dropped() {
    let mut env = inline_env(1000);
    env.rig.send(phased(-10.0, ScrollPhase::MayBegin));
    env.rig.settle();
    assert_eq!(env.scroll(), 0.0);
    env.rig.send(phased(-10.0, ScrollPhase::Began));
    env.rig.send(phased(-10.0, ScrollPhase::Changed));
    env.rig.send(phased(-10.0, ScrollPhase::Ended));
    env.rig.send(phased(-10.0, ScrollPhase::MomentumBegan));
    env.rig.settle();
    assert_eq!(env.scroll(), 40.0);
    env.rig.send(phased(-10.0, ScrollPhase::Cancelled));
    env.rig.send(phased(-10.0, ScrollPhase::Momentum));
    env.rig.settle();
    assert_eq!(env.scroll(), 40.0, "momentum of a cancelled gesture");
    env.rig.send(phased(-10.0, ScrollPhase::Began));
    env.rig.settle();
    assert_eq!(env.scroll(), 50.0, "a new gesture works again");
}

#[test]
fn keys_scroll_a_focused_view_by_pages_lines_and_to_the_ends() {
    let mut env = inline_env(1000);
    // Tab focuses the only focusable node, the view
    env.rig.send(key_down(Key::Tab));
    env.rig.settle();
    env.rig.send(key_down(Key::PageDown));
    env.rig.settle();
    assert_eq!(env.scroll(), 270.0, "90% of 300");
    env.rig.send(key_down(Key::Down));
    env.rig.settle();
    assert_eq!(env.scroll(), 310.0);
    env.rig.send(key_down(Key::PageUp));
    env.rig.settle();
    assert_eq!(env.scroll(), 40.0);
    env.rig.send(key_down(Key::Home));
    env.rig.settle();
    assert_eq!(env.scroll(), 0.0);
    env.rig.send(key_down(Key::End));
    env.rig.settle();
    assert_eq!(env.scroll(), 1000.0 * ROW - 300.0);
}

#[test]
fn modified_keys_pass_a_focused_view_to_the_application() {
    use common::events::key_down_with;
    use ev_host::Modifiers;

    let mut env = inline_env(1000);
    env.rig.send(key_down(Key::Tab));
    env.rig.settle();
    env.rig.send(key_down(Key::PageDown));
    env.rig.settle();
    assert_eq!(env.scroll(), 270.0);
    env.rig.app().events.clear();
    for (key, modifiers) in [
        (Key::PageDown, Modifiers::CTRL),
        (Key::Up, Modifiers::ALT),
        (Key::Down, Modifiers::META),
        (Key::Home, Modifiers::ALT),
        (Key::End, Modifiers::ALT),
    ] {
        env.rig.send(key_down_with(key, modifiers));
        env.rig.settle();
        assert_eq!(env.scroll(), 270.0, "{key:?} scrolled the view");
        let seen = std::mem::take(&mut env.rig.app().events);
        assert!(
            matches!(&seen[..], [(_, Event::Key(k))] if (k.key, k.modifiers) == (key, modifiers)),
            "the application gets the chord, not {seen:?}"
        );
    }
    // the ends are where these lead in lists and documents alike
    for modifiers in [Modifiers::CTRL, Modifiers::META] {
        env.rig.send(key_down_with(Key::End, modifiers));
        env.rig.settle();
        assert_eq!(env.scroll(), 1000.0 * ROW - 300.0, "{modifiers:?}");
        env.rig.send(key_down_with(Key::Home, modifiers));
        env.rig.settle();
        assert_eq!(env.scroll(), 0.0, "{modifiers:?}");
    }
    env.rig.send(key_down_with(Key::Down, Modifiers::SHIFT));
    env.rig.settle();
    assert_eq!(env.scroll(), 40.0, "shift alone changes nothing");
}

#[test]
fn keys_do_nothing_without_focus() {
    let mut env = inline_env(1000);
    env.rig.send(key_down(Key::PageDown));
    env.rig.settle();
    assert_eq!(env.scroll(), 0.0);
}

#[test]
fn a_click_reports_the_row_the_hit_and_the_local_point() {
    let mut env = inline_env(1000);
    env.seen.borrow_mut().clear();
    // row 3 spans y 80..120; the left half holds a plain hit
    env.rig.send(pointer_move(50.0, 100.0));
    env.rig.send(pointer_down(50.0, 100.0));
    env.rig.send(pointer_up(50.0, 100.0));
    env.rig.settle();
    let click = env
        .seen
        .borrow()
        .iter()
        .find_map(|r| r.click.clone())
        .expect("a click was reported");
    assert_eq!((click.hit.id, click.hit.hit), (3, Some(3)));
    assert_eq!((click.hit.local.x, click.hit.local.y), (50.0, 20.0));
    assert!(!click.double);
}

/// A list of rows with ids from `first`.
fn list(first: u64, n: u64) -> List {
    List(Arc::new((first..first + n).map(|id| R(id, 0)).collect()))
}

#[test]
fn removing_the_hovered_rows_between_frames_leaves_no_stale_hit() {
    let mut env = inline_env(1000);
    env.rig.send(pointer_move(50.0, 100.0));
    env.rig.settle();
    assert_eq!(env.view.borrow().hover().map(|h| h.id), Some(3));
    // the snapshot loses every row before the next frame
    env.view.borrow_mut().surface_mut().set_rows(
        list(1, 0),
        &[Change {
            old: 0..1000,
            new: 0..0,
        }],
    );
    // until a layout, a point is over the row the reader saw there, and
    // the hit says the snapshot removed it
    let hit = env
        .view
        .borrow()
        .surface()
        .hit(ev_draw::geom::Point::new(50.0, 100.0))
        .expect("the row that was on screen");
    assert_eq!((hit.id, hit.present), (3, false));
    env.seen.borrow_mut().clear();
    // a hover and a click arrive in the frame that follows
    env.rig.send(pointer_move(55.0, 100.0));
    env.rig.send(pointer_down(55.0, 100.0));
    env.rig.send(pointer_up(55.0, 100.0));
    env.rig.settle();
    let click = click_seen(&env).expect("the click lands on the row that was seen");
    assert_eq!((click.hit.id, click.hit.present), (3, false));
    assert!(env.view.borrow().hover().is_none());
    assert!(
        env.view
            .borrow()
            .layout()
            .is_some_and(|l| l.rows_in_view.is_empty())
    );
}

#[test]
fn replacing_the_hovered_rows_between_frames_hovers_the_new_ones_after_layout() {
    let mut env = inline_env(1000);
    env.rig.send(pointer_move(50.0, 100.0));
    env.rig.settle();
    assert_eq!(env.view.borrow().hover().map(|h| h.id), Some(3));
    // every row is replaced by another before the next frame
    env.view.borrow_mut().surface_mut().set_rows(
        list(5001, 1000),
        &[Change {
            old: 0..1000,
            new: 0..1000,
        }],
    );
    // the anchor row is gone too: the app puts the view back at the top
    env.view.borrow_mut().surface_mut().scroll_to_top();
    let old = env
        .view
        .borrow()
        .surface()
        .hit(ev_draw::geom::Point::new(50.0, 100.0))
        .expect("the row that was on screen");
    assert_eq!((old.id, old.present), (3, false), "the old row 3, gone");
    env.rig.send(pointer_move(55.0, 100.0));
    env.rig.settle();
    // the view re-resolved the hover against the new rows, after layout
    let hover = env.view.borrow().hover().cloned();
    assert_eq!(hover.map(|h| h.id), Some(5003));
    env.seen.borrow_mut().clear();
    env.rig.send(pointer_down(55.0, 100.0));
    env.rig.send(pointer_up(55.0, 100.0));
    env.rig.settle();
    let click = env
        .seen
        .borrow()
        .iter()
        .find_map(|r| r.click.clone())
        .expect("a click on the new row");
    assert_eq!(click.hit.id, 5003);
}

/// The click the frames since the last `seen.clear()` reported.
fn click_seen(env: &Env) -> Option<ev_ui::Click> {
    env.seen.borrow().iter().find_map(|r| r.click.clone())
}

/// Rows 1..=n where the rows of `bumped` are at revision 1.
fn revised(n: u64, bumped: u64) -> List {
    List(Arc::new(
        (1..=n).map(|id| R(id, u32::from(id == bumped))).collect(),
    ))
}

#[test]
fn a_click_in_the_frame_of_a_revision_only_snapshot_is_delivered() {
    let mut env = inline_env(1000);
    env.seen.borrow_mut().clear();
    // the snapshot of this frame only revises the offscreen tail row; the
    // pointer goes down and up on row 3 in the same frame, with no
    // settling between the snapshot and the click
    env.view.borrow_mut().surface_mut().set_rows(
        revised(1000, 1000),
        &[Change {
            old: 999..1000,
            new: 999..1000,
        }],
    );
    env.rig.send(pointer_move(50.0, 100.0));
    env.rig.send(pointer_down(50.0, 100.0));
    env.rig.send(pointer_up(50.0, 100.0));
    env.rig.settle();
    let click = click_seen(&env).expect("the click on the unchanged row");
    assert_eq!((click.hit.id, click.hit.hit), (3, Some(3)));
}

#[test]
fn a_click_in_the_frame_of_a_splice_above_reports_the_row_the_reader_saw() {
    let mut env = inline_env(1000);
    env.seen.borrow_mut().clear();
    // five rows come in above the view: every index shifts, the anchored
    // row stays where it is on screen
    let rows: Vec<R> = (2001..=2005).chain(1..=1000).map(|id| R(id, 0)).collect();
    env.view.borrow_mut().surface_mut().set_rows(
        List(Arc::new(rows)),
        &[Change {
            old: 0..0,
            new: 0..5,
        }],
    );
    env.rig.send(pointer_move(50.0, 100.0));
    env.rig.send(pointer_down(50.0, 100.0));
    env.rig.send(pointer_up(50.0, 100.0));
    env.rig.settle();
    let click = click_seen(&env).expect("a click");
    assert_eq!((click.hit.id, click.hit.hit), (3, Some(3)));
}

#[test]
fn a_click_on_a_row_the_snapshot_removed_says_it_is_gone() {
    let mut env = inline_env(1000);
    env.seen.borrow_mut().clear();
    // the snapshot of this frame removes rows 1..=5, which holds row 3
    let rest: Vec<R> = (6..=1000).map(|id| R(id, 0)).collect();
    env.view.borrow_mut().surface_mut().set_rows(
        List(Arc::new(rest)),
        &[Change {
            old: 0..5,
            new: 0..0,
        }],
    );
    env.rig.send(pointer_move(300.0, 100.0));
    env.rig.send(pointer_down(300.0, 100.0));
    env.rig.send(pointer_up(300.0, 100.0));
    env.rig.settle();
    let click = click_seen(&env).expect("the click is reported, not lost");
    assert_eq!((click.hit.id, click.hit.present), (3, false));
    // the link under the pointer was the removed row's
    assert_eq!(click.hit.hit, Some(3 | LINK));
    // a click on a row that survived says it is there
    env.seen.borrow_mut().clear();
    env.rig.send(pointer_down(50.0, 100.0));
    env.rig.send(pointer_up(50.0, 100.0));
    env.rig.settle();
    let click = click_seen(&env).expect("a click");
    assert!(click.hit.present);
}

#[test]
fn the_cursor_follows_the_row_that_is_on_screen_across_a_snapshot() {
    let mut env = inline_env(1000);
    env.rig.send(pointer_move(300.0, 100.0));
    env.rig.settle();
    assert_eq!(cursor(&env), Cursor::PointingHand);
    // the snapshot of the next frame splices rows above: row 3 is still
    // what is under the pointer on screen, and the pointer's hand stays
    let rows: Vec<R> = (2001..=2005).chain(1..=1000).map(|id| R(id, 0)).collect();
    env.view.borrow_mut().surface_mut().set_rows(
        List(Arc::new(rows)),
        &[Change {
            old: 0..0,
            new: 0..5,
        }],
    );
    env.rig.send(pointer_move(301.0, 100.0));
    env.rig.frame();
    assert_eq!(cursor(&env), Cursor::PointingHand);
    assert_eq!(env.view.borrow().hover().map(|h| h.id), Some(3));
}

fn cursor(env: &Env) -> Cursor {
    let script = &env.rig.script;
    script.window(env.rig.window).expect("window").cursor()
}

#[test]
fn the_cursor_is_the_pointing_hand_over_a_link_hit_and_only_there() {
    let mut env = inline_env(1000);
    env.rig.send(pointer_move(300.0, 100.0));
    env.rig.settle();
    assert_eq!(cursor(&env), Cursor::PointingHand, "right half is a link");
    let hover: Option<SurfaceHit> = env.view.borrow().hover().cloned();
    assert_eq!(hover.map(|h| h.id), Some(3));
    // moving inside the same node changes no hover state, yet it counts
    env.rig.send(pointer_move(50.0, 100.0));
    env.rig.settle();
    assert_eq!(cursor(&env), Cursor::Arrow);
}

#[test]
fn a_zero_budget_view_parks_until_the_inline_pool_delivers() {
    let mut env = env(1, |atlas, arena| {
        Pool::inline(Arc::new(FixedShaper), atlas.clone(), arena.clone())
    });
    env.view
        .borrow_mut()
        .set_budget(Duration::ZERO, Duration::ZERO);
    assert!(env.rig.frame());
    assert_eq!(env.view.borrow().layout().unwrap().placeholders, 1);
    let frames = env.rig.frames();
    for _ in 0..120 {
        env.rig.script.advance(Duration::from_nanos(8_333_333));
        env.rig.frame();
    }
    assert_eq!(env.rig.frames() - frames, 0, "unchanged placeholder frames");
    assert_eq!(env.pool.run_pending(1), 1);
    assert!(env.rig.script.wake_pending());
    assert!(env.rig.frame());
    assert_eq!(env.view.borrow().layout().unwrap().placeholders, 0);
    assert!(!env.rig.wants_frame());
}

#[test]
fn a_pool_wake_reaches_the_application_which_asks_for_a_frame() {
    // the pool's wake closure is the host's waker in `ev_ui::run`; the
    // script's waker exists only once the rig does, so it is filled in then
    let waker: Arc<OnceLock<Waker>> = Arc::new(OnceLock::new());
    let mut env = env(1000, |atlas, arena| {
        let waker = waker.clone();
        let wake = Arc::new(move || {
            if let Some(waker) = waker.get() {
                waker.wake();
            }
        });
        Pool::new(2, Arc::new(FixedShaper), atlas.clone(), arena.clone(), wake)
    });
    assert!(waker.set(env.rig.script.host().waker()).is_ok());
    env.rig.app().wake_result = true;
    // the first frame schedules the rows around the view on the workers
    env.rig.frame();
    let started = Instant::now();
    while !env.rig.script.wake_pending() {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "no wake arrived"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(env.rig.app().wakes >= 1, "the application heard the wake");
    assert!(env.rig.wants_frame(), "and said a frame is needed");
}

#[derive(Default)]
struct Counting(u32);

impl FrameRequest for Counting {
    fn request_frame(&mut self) {
        self.0 += 1;
    }
}

#[test]
fn every_programmatic_move_of_the_view_asks_for_one_frame() {
    let env = inline_env(1000);
    let mut view = env.view.borrow_mut();
    let mut cx = Counting::default();
    view.jump_to_latest(&mut cx);
    view.scroll_by(&mut cx, 10.0);
    view.reveal(&mut cx, 500);
    view.scroll_to_top(&mut cx);
    view.scroll_to(&mut cx, Anchor::Tail);
    assert_eq!(cx.0, 5);
}

#[test]
fn a_jump_to_latest_from_a_command_draws_exactly_one_frame() {
    let mut env = inline_env(1000);
    assert_eq!(env.scroll(), 0.0);
    // the budget is real time: give a preempted test so much that it does
    // not defer rows to a second frame
    let ample = Duration::from_mins(1);
    env.rig.script.set_refresh_interval(ample);
    env.view.borrow_mut().set_budget(ample, Duration::ZERO);
    let view = env.view.clone();
    env.rig.app().on_command = Some(Box::new(move |cx, _| view.borrow_mut().jump_to_latest(cx)));
    let frames = env.rig.frames();
    env.rig.script.command(ev_host::Command::Menu(1));
    settle(&mut env);
    assert_eq!(env.rig.frames(), frames + 1);
    assert_eq!(env.scroll(), 1000.0 * ROW - 300.0);
    let view = env.view.borrow();
    let last = view.surface().shown_rows().last().unwrap();
    assert_eq!((last.id, last.rect.y + last.rect.h), (1000, 300.0));
}

#[test]
fn inherited_clip_surface_slots_preserve_full_rows_and_reject_hidden_hits() {
    let width = Rc::new(Cell::new(80.0));
    let mut env = env_with_clip(
        10,
        |atlas, arena| Pool::inline(Arc::new(FixedShaper), atlas.clone(), arena.clone()),
        Some(width.clone()),
    );
    env.view.borrow_mut().set_highlight(Some(Paint::indexed(7)));
    settle(&mut env);
    let row_width = env
        .view
        .borrow()
        .surface()
        .shown_rows()
        .next()
        .unwrap()
        .rect
        .w;
    assert_eq!(row_width, 400.0);
    let slots = |rig: &Rig| {
        rig.driver().presenter().0.resolved()
        .filter(|(i, _)| matches!(i.fill_paint(), Paint::Indexed { index, .. } if index.0 == 1 || index.0 == 7))
        .map(|(_, s)| s.clip).collect::<Vec<_>>()
    };
    assert_ne!(slots(&env.rig), [] as [[f32; 4]; 0]);
    assert!(
        slots(&env.rig)
            .iter()
            .all(|clip| clip[0] == 0.0 && clip[2] == 80.0)
    );
    let idle = env.rig.stats().render;
    env.rig.send(pointer_move(70.0, 20.0));
    settle(&mut env);
    assert!(env.view.borrow().hover().is_some());
    assert!(slots(&env.rig).iter().all(|clip| clip[2] == 80.0));
    let highlighted = env.rig.stats().render;
    assert_eq!(highlighted.instances, idle.instances + 1);
    assert_eq!(highlighted.slot_bytes, idle.slot_bytes);
    env.rig.send(pointer_move(150.0, 20.0));
    env.rig.send(pointer_down(150.0, 20.0));
    env.rig.send(pointer_up(150.0, 20.0));
    settle(&mut env);
    assert!(env.seen.borrow().last().unwrap().click.is_none());
    assert!(env.view.borrow().hover().is_none());
    assert_eq!(env.rig.stats().render.slot_bytes, idle.slot_bytes);
    let (anchor, retained) = {
        let view = env.view.borrow();
        let surface = view.surface();
        let chunk = surface.shown_rows().next().unwrap().chunk.unwrap();
        (surface.anchor(), chunk.back_ranges().collect::<Vec<_>>())
    };
    width.set(0.0);
    env.rig.send(Event::Visibility(true));
    settle(&mut env);
    assert!(
        slots(&env.rig).is_empty(),
        "empty must never become an unclipped slot"
    );
    assert!(env.view.borrow().surface().shown_viewport().is_empty());
    assert_eq!(env.view.borrow().surface().shown_rows().count(), 0);
    assert_eq!(env.view.borrow().layout().unwrap().rows_in_view, 0..0);
    assert!(!env.view.borrow().layout().unwrap().needs_frame);
    assert_eq!(env.pool.queued(), 0);
    width.set(80.0);
    env.rig.send(Event::Visibility(true));
    settle(&mut env);
    assert_eq!(
        env.view
            .borrow()
            .surface()
            .shown_rows()
            .next()
            .unwrap()
            .rect
            .w,
        row_width
    );
    assert!(slots(&env.rig).iter().all(|clip| clip[2] == 80.0));
    let view = env.view.borrow();
    assert_eq!(view.surface().anchor(), anchor);
    let chunk = view.surface().shown_rows().next().unwrap().chunk.unwrap();
    assert!(chunk.back_ranges().eq(retained));
}

const SELECTABLE_TEXT: &str = "alpha beta";

struct SelectableText(ev_draw::text::ShapeCache);
impl Prepare for SelectableText {
    type Row = R;

    fn estimate(&self, _: &R, _: f32) -> f32 {
        ROW
    }

    fn prepare(&self, row: &R, cx: &mut PrepareCx<'_>) -> Prepared {
        use ev_draw::{
            geom::Point,
            text::{FontId, Lines as TextLines, StyleRun, TextStyle},
        };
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
            SELECTABLE_TEXT,
            &[StyleRun {
                len: SELECTABLE_TEXT.len() as u32,
                style,
            }],
        );
        let mut lines = TextLines::default();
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
        cx.builder.hit(Rect::new(0.0, 0.0, cx.width, ROW), row.0);
        Prepared {
            height: ROW,
            chunk: cx.builder.finish(Size::new(cx.width, ROW), cx.arena),
        }
    }
}

fn copy_text(
    _: &R,
    _: Option<&R>,
    bytes: std::ops::Range<u32>,
    _: u8,
    _: bool,
    out: &mut String,
) -> bool {
    let end = (bytes.end as usize).min(SELECTABLE_TEXT.len());
    out.push_str(&SELECTABLE_TEXT[bytes.start as usize..end]);
    true
}

#[test]
#[allow(clippy::too_many_lines)] // full driver fixture and presented-input assertions
fn a_logical_span_keeps_single_scroll_owner_and_masks_selection_and_hits() {
    use ev_draw::{render::NullRenderer, text::ShapeCache};
    use ev_host::{Modifiers, Script, WindowOptions};
    use ev_ui::{App, Driver, LogicalFlow, LogicalLayoutCx, NullPresenter, PaintCx, Theme};

    const PAGE: Id = Id::new("review-page");
    const INTRO: Id = Id::new("review-intro");
    const INTRO_HEIGHT: f32 = 24.0;
    const MASK: f32 = 16.0;
    struct Embed {
        flow: LogicalFlow,
        view: SurfaceView<List, SelectableText>,
        clicked: bool,
        skip_placement: bool,
    }
    impl App for Embed {
        fn build(&mut self, ui: &mut Ui) {
            ui.logical_flow(PAGE, &mut self.flow, &Style::column().grow(), |ui| {
                ui.flow_block(
                    INTRO,
                    &Style::column().size(Sizing::GROW, Sizing::Fixed(INTRO_HEIGHT)),
                    |_| {},
                );
                let response = self.view.declare_in_flow(ui);
                self.clicked = response.click.is_some();
                if let Some((_, text)) = response.selection_copy {
                    ui.clipboard_set(&text);
                }
            });
        }

        fn logical_layout(&mut self, cx: &mut LogicalLayoutCx) {
            let anchor = self.flow.take_navigation();
            let area = cx.work_area(&self.flow, VIEW, anchor).unwrap();
            let work = (!self.skip_placement).then(|| {
                self.view
                    .surface_mut()
                    .work_external(&area, Duration::from_secs(1))
            });
            cx.set_span_extent(VIEW, self.view.surface().content_extent());
            cx.resolve(&mut self.flow, anchor);
            if let Some(work) = work {
                assert!(self.view.place_in_flow(cx, work));
            }
        }

        fn paint(&mut self, cx: &mut PaintCx) {
            let rect = self.view.surface().shown_viewport();
            let clip = Rect::new(rect.x, rect.y + MASK, rect.w, (rect.h - MASK).max(0.0));
            self.view.paint_in_flow(cx, clip);
        }
    }

    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 14);
    let atlas = Atlas::default();
    let renderer = NullRenderer::new(arena.clone(), heap, atlas.clone());
    let shaper = Arc::new(FixedShaper);
    let pool = Pool::inline(shaper.clone(), atlas.clone(), arena.clone());
    let mut surface = Surface::new(Arc::new(SelectableText(ShapeCache::default())), &pool);
    surface.set_rows(
        List(Arc::new((1..=20).map(|id| R(id, 0)).collect())),
        &[Change {
            old: 0..0,
            new: 0..20,
        }],
    );
    let mut view = SurfaceView::new(VIEW, surface);
    assert!(!view.has_selection());
    view.enable_selection(Paint::indexed(4), copy_text);
    let app = Embed {
        flow: LogicalFlow::new(&[INTRO, VIEW]),
        view,
        clicked: false,
        skip_placement: false,
    };
    let mut script = Script::new(Driver::new(
        app,
        NullPresenter(renderer),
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
    script.send(window, common::events::resized(320.0, 200.0, 2.0));
    assert!(script.frame(window));

    // Both points hit the same virtual node. Its row-level hover still updates.
    let y = INTRO_HEIGHT + ROW + 10.0;
    for (y, id) in [(y, 2), (y + ROW, 3)] {
        script.send(window, pointer_move(18.0, y));
        assert!(script.frame(window));
        assert_eq!(
            script.handler().app().view.hover().map(|hit| hit.id),
            Some(id)
        );
    }

    let click = |script: &mut Script<Driver<Embed, NullPresenter>>, y, count| {
        script.send(window, common::events::pointer_down_n(18.0, y, count));
        script.send(window, common::events::pointer_up_n(18.0, y, count));
        assert!(script.frame(window));
    };
    let copy_key = |script: &mut Script<Driver<Embed, NullPresenter>>| {
        script.send(
            window,
            common::events::key_down_with(Key::char('c'), Modifiers::META),
        );
        assert!(script.frame(window));
    };

    assert!(!script.handler().app().view.has_selection());
    click(&mut script, INTRO_HEIGHT + 10.0, 2);
    assert!(!script.handler().app().view.has_selection());
    assert!(!script.handler().app().clicked);
    copy_key(&mut script);
    assert_eq!(script.host().clipboard, None);

    click(&mut script, INTRO_HEIGHT + ROW + 10.0, 2);
    assert!(script.handler().app().view.has_selection());
    copy_key(&mut script);
    assert_eq!(script.host().clipboard.as_deref(), Some("alpha"));
    assert!(script.handler().app().view.has_selection());
    click(&mut script, INTRO_HEIGHT + ROW + 10.0, 1);
    assert!(!script.handler().app().view.has_selection());
    click(&mut script, INTRO_HEIGHT + ROW + 10.0, 2);
    assert!(script.handler().app().view.has_selection());

    script.send(window, scroll(18.0, 80.0, 0.0, -60.0));
    assert!(script.frame(window));
    let app = script.handler().app();
    assert_eq!(app.flow.offset(), 60.0);
    assert_eq!(app.view.layout().unwrap().scroll, 60.0 - INTRO_HEIGHT);

    script.handler_mut().app_mut().skip_placement = true;
    script.send(window, Event::Visibility(true));
    assert!(script.frame(window));
    click(&mut script, 82.0, 1);
    let app = script.handler().app();
    assert!(!app.clicked);
    assert!(app.view.layout().is_none());
    assert_eq!(app.view.surface().shown_rows().count(), 0);
}

#[test]
fn alternate_copy_candidates_follow_selection_and_field_shortcut_order() {
    use common::{events, field};
    use ev_draw::text::ShapeCache;
    use ev_host::{Modifiers, code};
    use ev_ui::{TextFieldHook, TextFieldState};

    struct Hook<'a>(&'a mut Vec<(usize, String)>);
    impl TextFieldHook for Hook<'_> {
        fn event(&mut self, _: usize, _: &Event, _: &mut TextFieldState) -> bool {
            false
        }
        fn copy_when_empty(&mut self, order: usize) -> Option<String> {
            let index = self.0.iter().position(|(at, _)| *at == order)?;
            Some(self.0.swap_remove(index).1)
        }
    }

    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 14);
    let atlas = Atlas::default();
    let pool = Pool::inline(Arc::new(FixedShaper), atlas.clone(), arena.clone());
    let mut surface = Surface::new(Arc::new(SelectableText(ShapeCache::default())), &pool);
    surface.set_rows(
        List(Arc::new(vec![R(1, 0)])),
        &[Change {
            old: 0..0,
            new: 0..1,
        }],
    );
    let mut view = SurfaceView::new(VIEW, surface);
    view.enable_selection(Paint::indexed(4), copy_text);
    let view = Rc::new(RefCell::new(view));
    let copies = Rc::new(RefCell::new(Vec::new()));
    let mut field_state = TextFieldState::new();
    let (v, c) = (view.clone(), copies.clone());
    let mut rig = Rig::with_parts(320.0, 180.0, 1.0, (atlas, arena, heap), move |ui| {
        let mut candidates = c.borrow_mut();
        let target = ui.scoped(field::FIELD);
        v.borrow_mut().declare_with_copy_candidates(
            ui,
            Sizing::GROW,
            Sizing::Fixed(80.0),
            target,
            &mut candidates,
        );
        // Preserve field focus, isolating selection order from the separate
        // focus-loss replay behavior.
        assert!(ui.pointer_focus(VIEW, target));
        ui.text_field_with_hook(
            field::FIELD,
            &mut field_state,
            "",
            &field::style(),
            &mut Hook(&mut candidates),
        );
    });
    let painted = view.clone();
    rig.app().paint = Some(Box::new(move |cx| painted.borrow_mut().paint(cx)));
    rig.send(Event::Visibility(true));
    rig.settle();
    let click = |rig: &mut Rig, count| {
        rig.send(events::pointer_down_n(18.0, 16.0, count));
        rig.send(events::pointer_up_n(18.0, 16.0, count));
    };
    click(&mut rig, 2);
    rig.settle();
    assert!(view.borrow().has_selection());

    // A shortcut the field rejects must not materialize a candidate.
    rig.send(events::key_char('c', Modifiers::META | Modifiers::SHIFT));
    assert!(rig.frame());
    assert!(copies.borrow().is_empty());
    assert_eq!(rig.script.host().clipboard, None);
    rig.settle();

    // Physical-position Copy on a non-Latin layout precedes a later click
    // which collapses the selection, and uses the earlier range.
    rig.send(events::key_coded('с', code::C, Modifiers::META));
    click(&mut rig, 1);
    rig.settle();
    assert_eq!(rig.script.host().clipboard.as_deref(), Some("alpha"));
    assert!(!view.borrow().has_selection());

    // Reusing a caller-owned buffer cannot return an old order-zero entry.
    copies.borrow_mut().push((0, "stale".into()));
    rig.send(events::key_char('c', Modifiers::META));
    rig.settle();
    assert!(copies.borrow().is_empty());
    assert_eq!(rig.script.host().clipboard.as_deref(), Some("alpha"));

    #[cfg(all(target_os = "linux", feature = "linux-preview"))]
    {
        click(&mut rig, 2);
        rig.settle();
        rig.script.host_mut().clipboard = None;
        rig.send(events::key_char('c', Modifiers::CTRL));
        rig.settle();
        assert_eq!(rig.script.host().clipboard.as_deref(), Some("alpha"));
    }
}

#[test]
fn a_focused_view_copies_with_the_shortcuts_a_field_accepts() {
    use common::events;
    use ev_draw::text::ShapeCache;
    use ev_host::{Modifiers, code};

    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 14);
    let atlas = Atlas::default();
    let pool = Pool::inline(Arc::new(FixedShaper), atlas.clone(), arena.clone());
    let mut surface = Surface::new(Arc::new(SelectableText(ShapeCache::default())), &pool);
    surface.set_rows(
        List(Arc::new(vec![R(1, 0)])),
        &[Change {
            old: 0..0,
            new: 0..1,
        }],
    );
    let mut view = SurfaceView::new(VIEW, surface);
    view.enable_selection(Paint::indexed(4), copy_text);
    let view = Rc::new(RefCell::new(view));
    let copied = Rc::new(RefCell::new(None));
    let (v, c) = (view.clone(), copied.clone());
    let mut rig = Rig::with_parts(320.0, 180.0, 1.0, (atlas, arena, heap), move |ui| {
        let response = v.borrow_mut().declare(ui);
        if let Some((_, text)) = response.selection_copy {
            *c.borrow_mut() = Some(text);
        }
    });
    let painted = view.clone();
    rig.app().paint = Some(Box::new(move |cx| painted.borrow_mut().paint(cx)));
    rig.send(Event::Visibility(true));
    rig.settle();
    rig.send(events::pointer_down_n(18.0, 16.0, 2));
    rig.send(events::pointer_up_n(18.0, 16.0, 2));
    rig.settle();
    assert!(view.borrow().has_selection());

    let mut press = |event| {
        rig.send(event);
        rig.settle();
        copied.borrow_mut().take()
    };
    let alpha = Some("alpha".to_owned());
    assert_eq!(press(events::key_char('c', Modifiers::META)), alpha);
    // a Cyrillic layout types 'с' at the place of the Latin C
    assert_eq!(
        press(events::key_coded('с', code::C, Modifiers::META)),
        alpha
    );
    let control = press(events::key_char('c', Modifiers::CTRL));
    if cfg!(all(target_os = "linux", feature = "linux-preview")) {
        assert_eq!(control, alpha);
    } else {
        assert_eq!(control, None);
    }
    assert_eq!(press(events::key_char('c', Modifiers::NONE)), None);

    // other chords of the key belong to the application, and so does the
    // place of the C on a layout that has another Latin letter there
    let meta = Modifiers::META;
    for event in [
        events::key_char('c', meta | Modifiers::SHIFT),
        events::key_char('c', meta | Modifiers::ALT),
        events::key_char('c', meta | Modifiers::CTRL),
        events::key_coded('j', code::C, meta),
    ] {
        rig.app().events.clear();
        rig.send(event.clone());
        rig.settle();
        assert_eq!(copied.borrow_mut().take(), None, "{event:?}");
        let seen = &rig.app().events[..];
        assert!(
            matches!((seen, &event), ([(_, Event::Key(got))], Event::Key(sent))
                if (got.key, got.modifiers) == (sent.key, sent.modifiers)),
            "{event:?} arrived as {seen:?}"
        );
    }
}

#[test]
fn shift_click_starts_over_when_a_row_of_the_selection_changed() {
    use common::events::{key_char, pointer_with};
    use ev_host::{Modifiers, PointerKind};
    use std::ops::Range;

    type Rows = Surface<List, SelectableText>;
    fn set(surface: &mut Rows, rows: Vec<R>, old: Range<usize>, new: Range<usize>) {
        surface.set_rows(List(Arc::new(rows)), &[Change { old, new }]);
    }
    type Case = (u8, bool, fn(&mut Rows), u8, u64);
    // click the row at `from`, and in one case select to the third row.
    // then a row changes, and the row at `at`, `id`, gets a shift-click.
    let cases: [Case; 4] = [
        // the row of the anchor has another revision
        (
            0,
            false,
            |s| set(s, vec![R(1, 1), R(CHILD, 0), R(3, 0)], 0..1, 0..1),
            2,
            3,
        ),
        // it is gone
        (
            0,
            false,
            |s| set(s, vec![R(CHILD, 0), R(3, 0)], 0..1, 0..0),
            1,
            3,
        ),
        // it is folded away
        (1, false, |s| s.set_folded(1, true), 1, 3),
        // a row between the ends of the selection has another revision
        (
            0,
            true,
            |s| set(s, vec![R(1, 0), R(CHILD, 1), R(3, 0)], 1..2, 1..2),
            2,
            3,
        ),
    ];
    for (from, select, change, at, id) in cases {
        let heap = Arc::new(HeapBlocks::new());
        let arena = Arena::new(heap.clone(), 1 << 14);
        let atlas = Atlas::default();
        let pool = Pool::inline(Arc::new(FixedShaper), atlas.clone(), arena.clone());
        let prepare = SelectableText(ev_draw::text::ShapeCache::default());
        let mut surface = Surface::new(Arc::new(prepare), &pool);
        let first = Change {
            old: 0..0,
            new: 0..3,
        };
        let rows = [R(1, 0), R(CHILD, 0), R(3, 0)];
        surface.set_rows(List(Arc::new(rows.to_vec())), &[first]);
        surface.scroll_to_top();
        let mut view = SurfaceView::new(VIEW, surface);
        view.enable_selection(Paint::indexed(4), copy_text);
        let view = Rc::new(RefCell::new(view));
        let copied = Rc::new(RefCell::new(None));
        let clicked = Rc::new(RefCell::new(Vec::new()));
        let (v, c, k) = (view.clone(), copied.clone(), clicked.clone());
        let mut rig = Rig::with_parts(320.0, 180.0, 1.0, (atlas, arena, heap), move |ui| {
            let response = v.borrow_mut().declare(ui);
            if let Some((_, text)) = response.selection_copy {
                *c.borrow_mut() = Some(text);
            }
            k.borrow_mut().extend(response.click.map(|c| c.hit.id));
        });
        let painted = view.clone();
        rig.app().paint = Some(Box::new(move |cx| painted.borrow_mut().paint(cx)));
        rig.send(Event::Visibility(true));
        rig.settle();
        // each letter is 6 px wide and the text starts at 8
        let click = |rig: &mut Rig, x, row: u8, modifiers| {
            let y = f32::from(row) * ROW + 14.0;
            rig.send(pointer_with(PointerKind::Down, x, y, 1, modifiers));
            rig.send(pointer_with(PointerKind::Up, x, y, 1, modifiers));
            rig.settle();
        };

        click(&mut rig, 8.0, from, Modifiers::NONE);
        if select {
            click(&mut rig, 38.0, 2, Modifiers::SHIFT);
        }
        assert_eq!(view.borrow().has_selection(), select);
        assert_eq!(clicked.take(), [rows[usize::from(from)].0]);
        change(view.borrow_mut().surface_mut());
        rig.send(Event::Visibility(true));
        rig.settle();
        click(&mut rig, 8.0, at, Modifiers::SHIFT);
        assert!(!view.borrow().has_selection());
        assert_eq!(clicked.take(), [id], "the row gets the click");
        click(&mut rig, 38.0, at, Modifiers::SHIFT);
        rig.send(key_char('c', Modifiers::META));
        rig.settle();
        assert_eq!(copied.borrow().as_deref(), Some("alpha"));
    }
}
