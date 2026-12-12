//! Anchoring: the anchored row stays where it is on screen while heights
//! above it change, rows come and go, folds toggle, and the width changes.

use crate::surface_support as common;

use common::*;
use ev_draw::geom::Rect;
use ev_ui::surface::Anchor;

const ANCHOR: u64 = 200;
const OFFSET: f32 = 50.0;

fn assert_at(surface: &TestSurface, id: u64, expected: f32, what: &str) {
    let top = surface.row_top(id).unwrap_or(f32::NAN);
    assert!(
        (top - expected).abs() < 0.01,
        "{what}: row {id} is at {top}, expected {expected}"
    );
}

/// A surface anchored at row 200, 50 px below the top, fully prepared.
fn anchored(n: usize) -> (Rig, ev_ui::surface::Pool, TestSurface, TestList) {
    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    let list = rows(n);
    surface.set_rows(list.clone(), &everything(&list));
    surface.scroll_to(Anchor::Row {
        id: ANCHOR,
        offset: OFFSET,
    });
    settle(&mut rig, &mut surface, &pool, VIEW);
    assert_at(&surface, ANCHOR, OFFSET, "after the first layout");
    (rig, pool, surface, list)
}

#[test]
fn estimates_replaced_above_the_view_do_not_move_the_anchor() {
    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    let list = rows(400);
    surface.set_rows(list.clone(), &everything(&list));
    // a far jump: the rows above the anchor are still estimates
    surface.scroll_to(Anchor::Row {
        id: ANCHOR,
        offset: OFFSET,
    });
    let first = rig.frame(&mut surface, VIEW, std::time::Duration::ZERO);
    assert_at(&surface, ANCHOR, OFFSET, "with estimates");
    let before = first.content_height;
    pool.run_pending(usize::MAX);
    let settled = settle(&mut rig, &mut surface, &pool, VIEW);
    assert!(
        (settled.content_height - before).abs() > 1.0,
        "the real heights differ from the estimates"
    );
    assert_at(&surface, ANCHOR, OFFSET, "with real heights");
    assert!(
        (settled.scroll - first.scroll).abs() > 1.0,
        "scroll adapted"
    );
}

#[test]
fn rows_inserted_or_removed_above_do_not_move_the_anchor() {
    let (mut rig, pool, mut surface, list) = anchored(400);
    let extra: Vec<R> = (1000..1015).map(|id| row(id, 0)).collect();
    let (list, changes) = insert(&list, 20, extra);
    surface.set_rows(list.clone(), &changes);
    settle(&mut rig, &mut surface, &pool, VIEW);
    assert_at(&surface, ANCHOR, OFFSET, "after inserting above");

    let (list, changes) = remove(&list, 5..60);
    surface.set_rows(list, &changes);
    settle(&mut rig, &mut surface, &pool, VIEW);
    assert_at(&surface, ANCHOR, OFFSET, "after removing above");
}

#[test]
fn a_removed_anchor_row_hands_over_to_the_following_row() {
    let (mut rig, pool, mut surface, list) = anchored(400);
    let (list, changes) = remove(&list, 195..205); // ids 196..=205, the anchor is 200
    surface.set_rows(list, &changes);
    assert_eq!(
        surface.anchor(),
        Anchor::Row {
            id: 206,
            offset: OFFSET
        }
    );
    settle(&mut rig, &mut surface, &pool, VIEW);
    assert_at(&surface, 206, OFFSET, "the following row");
}

#[test]
fn a_removed_anchor_row_without_followers_hands_over_to_the_preceding_row() {
    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    let list = rows(100);
    // a short view, so a row near the end can hold the anchor
    let view = Rect { h: 100.0, ..VIEW };
    surface.set_rows(list.clone(), &everything(&list));
    settle(&mut rig, &mut surface, &pool, view);
    surface.scroll_by(-1.0);
    let Anchor::Row { id: anchored, .. } = surface.anchor() else {
        panic!("scrolling up leaves the tail");
    };
    assert!(anchored > 90, "the view shows the last rows: {anchored}");
    let first = usize::try_from(anchored).unwrap() - 1;
    let (list, changes) = remove(&list, first..100);
    surface.set_rows(list, &changes);
    let Anchor::Row { id, .. } = surface.anchor() else {
        panic!("the anchor stays a row: {:?}", surface.anchor());
    };
    assert_eq!(id, anchored - 1, "the preceding row");
    settle(&mut rig, &mut surface, &pool, view);
}

#[test]
fn a_resize_does_not_move_the_anchor() {
    let (mut rig, pool, mut surface, _list) = anchored(400);
    for width in [300.0, 520.0, 260.0] {
        let view = Rect { w: width, ..VIEW };
        settle(&mut rig, &mut surface, &pool, view);
        assert_at(&surface, ANCHOR, OFFSET, "after a resize");
    }
}

/// Rows where every tenth row is a parent with nine children.
fn nested(n: u64) -> TestList {
    TestList(std::sync::Arc::new(
        (1..=n).map(|id| row(id, u8::from(id % 10 != 1))).collect(),
    ))
}

#[test]
fn folding_and_unfolding_above_do_not_move_the_anchor() {
    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    let list = nested(400);
    surface.set_rows(list.clone(), &everything(&list));
    // row 205 is a child of 201, which none of the folds below hide
    let anchor = 205;
    surface.scroll_to(Anchor::Row {
        id: anchor,
        offset: OFFSET,
    });
    let start = settle(&mut rig, &mut surface, &pool, VIEW);
    for parent in [191, 181, 171, 161] {
        surface.set_folded(parent, true);
        settle(&mut rig, &mut surface, &pool, VIEW);
        assert_at(&surface, anchor, OFFSET, "after a fold above");
    }
    let folded = surface.layout(VIEW, ev_draw::geom::Scale(2.0), std::time::Duration::ZERO);
    assert!(folded.content_height < start.content_height);
    for parent in [161, 171, 181, 191] {
        surface.set_folded(parent, false);
        settle(&mut rig, &mut surface, &pool, VIEW);
        assert_at(&surface, anchor, OFFSET, "after an unfold above");
    }
}

#[test]
fn tail_follows_appends_and_growth() {
    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    let mut list = rows(300);
    surface.set_rows(list.clone(), &everything(&list));
    assert_eq!(surface.anchor(), Anchor::Tail);
    let at_end = |layout: &ev_ui::surface::SurfaceLayout| {
        (layout.content_height - layout.scroll - VIEW.h).abs() < 0.5
    };
    assert!(at_end(&settle(&mut rig, &mut surface, &pool, VIEW)));
    for step in 0..40u64 {
        let (next, changes) = insert(&list, list.len(), vec![row(1000 + step, 0)]);
        surface.set_rows(next.clone(), &changes);
        list = next;
        let (next, changes) = grow(&list, list.len() - 1, 12);
        surface.set_rows(next.clone(), &changes);
        list = next;
        let layout = settle(&mut rig, &mut surface, &pool, VIEW);
        assert!(at_end(&layout), "step {step}: {layout:?}");
        assert_eq!(surface.anchor(), Anchor::Tail);
    }
}

#[test]
fn scrolling_up_leaves_the_tail_and_reaching_the_end_returns_to_it() {
    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    let list = rows(300);
    surface.set_rows(list.clone(), &everything(&list));
    settle(&mut rig, &mut surface, &pool, VIEW);
    surface.scroll_by(-100.0);
    assert!(matches!(surface.anchor(), Anchor::Row { .. }));
    let up = settle(&mut rig, &mut surface, &pool, VIEW);
    // new rows no longer move the view
    let (next, changes) = insert(&list, list.len(), vec![row(9000, 0)]);
    surface.set_rows(next, &changes);
    let still = settle(&mut rig, &mut surface, &pool, VIEW);
    assert!((still.scroll - up.scroll).abs() < 0.01);
    surface.scroll_by(1.0e6);
    assert_eq!(surface.anchor(), Anchor::Tail);
}

#[test]
fn content_shorter_than_the_view_sits_at_the_top() {
    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    let mut list = rows(2);
    surface.set_rows(list.clone(), &everything(&list));
    let layout = settle(&mut rig, &mut surface, &pool, VIEW);
    assert!(layout.content_height < VIEW.h);
    assert_eq!(layout.scroll, 0.0);
    assert_at(&surface, 1, 0.0, "the first row");
    surface.scroll_by(-50.0);
    surface.scroll_by(50.0);
    assert_eq!(surface.anchor(), Anchor::Tail);
    // growing past the view sticks to the bottom
    let extra: Vec<R> = (100..140).map(|id| row(id, 0)).collect();
    let (next, changes) = insert(&list, 2, extra);
    list = next;
    surface.set_rows(list, &changes);
    let layout = settle(&mut rig, &mut surface, &pool, VIEW);
    assert!(layout.content_height > VIEW.h);
    assert!((layout.content_height - layout.scroll - VIEW.h).abs() < 0.5);
}

#[test]
fn scrolling_is_clamped_to_the_content() {
    let (mut rig, pool, mut surface, _list) = anchored(400);
    surface.scroll_by(-1.0e7);
    let top = settle(&mut rig, &mut surface, &pool, VIEW);
    assert_eq!(top.scroll, 0.0);
    assert_at(&surface, 1, 0.0, "the first row");
    surface.scroll_by(1.0e9);
    let end = settle(&mut rig, &mut surface, &pool, VIEW);
    assert!((end.content_height - end.scroll - VIEW.h).abs() < 0.5);
}

#[test]
fn an_unknown_anchor_shows_the_top() {
    let (mut rig, pool, mut surface, _list) = anchored(400);
    surface.scroll_to(Anchor::Row {
        id: 77_777,
        offset: 0.0,
    });
    let layout = settle(&mut rig, &mut surface, &pool, VIEW);
    assert_eq!(layout.scroll, 0.0);
}
