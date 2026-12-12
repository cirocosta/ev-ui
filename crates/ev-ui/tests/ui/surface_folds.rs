//! Folds: nesting, snapshots, the anchor, and skipping hidden rows.

use crate::surface_support as common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use ev_draw::geom::{Point, Rect, Scale};
use ev_ui::surface::Anchor;

/// Rows with ids from 1 whose depths are `depths`, and short text.
fn nest(depths: &[u8]) -> TestList {
    TestList(Arc::new(
        depths
            .iter()
            .enumerate()
            .map(|(i, &d)| {
                R(Arc::new(TestRow {
                    id: i as u64 + 1,
                    rev: 0,
                    depth: d,
                    words: 2,
                }))
            })
            .collect(),
    ))
}

/// The ids on screen, top to bottom.
fn visible(surface: &TestSurface, view: Rect) -> Vec<u64> {
    let mut ids = Vec::new();
    let mut y = view.y;
    while y < view.y + view.h {
        if let Some(hit) = surface.hit(Point::new(view.x + 1.0, y))
            && ids.last() != Some(&hit.id)
        {
            ids.push(hit.id);
        }
        y += 1.0;
    }
    ids
}

fn setup(list: &TestList) -> (Rig, ev_ui::surface::Pool, TestSurface) {
    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    surface.set_rows(list.clone(), &everything(list));
    settle(&mut rig, &mut surface, &pool, VIEW);
    (rig, pool, surface)
}

#[test]
fn a_fold_hides_the_deeper_rows_that_follow() {
    // 1 a, 2 b, 3 c, 4 c, 5 b, 6 a, 7 b
    let list = nest(&[0, 1, 2, 2, 1, 0, 1]);
    let (mut rig, pool, mut surface) = setup(&list);
    assert_eq!(visible(&surface, VIEW), [1, 2, 3, 4, 5, 6, 7]);
    surface.set_folded(2, true);
    assert!(surface.is_folded(2));
    settle(&mut rig, &mut surface, &pool, VIEW);
    assert_eq!(visible(&surface, VIEW), [1, 2, 5, 6, 7]);
    surface.set_folded(6, true);
    settle(&mut rig, &mut surface, &pool, VIEW);
    assert_eq!(visible(&surface, VIEW), [1, 2, 5, 6]);
    surface.set_folded(2, false);
    surface.set_folded(6, false);
    settle(&mut rig, &mut surface, &pool, VIEW);
    assert_eq!(visible(&surface, VIEW), [1, 2, 3, 4, 5, 6, 7]);
}

#[test]
fn folds_nest() {
    let list = nest(&[0, 1, 2, 2, 1, 0]);
    let (mut rig, pool, mut surface) = setup(&list);
    surface.set_folded(2, true);
    surface.set_folded(1, true);
    settle(&mut rig, &mut surface, &pool, VIEW);
    assert_eq!(visible(&surface, VIEW), [1, 6]);
    // unfolding the outer fold leaves the inner one closed
    surface.set_folded(1, false);
    settle(&mut rig, &mut surface, &pool, VIEW);
    assert_eq!(visible(&surface, VIEW), [1, 2, 5, 6]);
    surface.set_folded(2, false);
    settle(&mut rig, &mut surface, &pool, VIEW);
    assert_eq!(visible(&surface, VIEW), [1, 2, 3, 4, 5, 6]);
}

#[test]
fn rows_inserted_in_a_folded_region_are_hidden() {
    let list = nest(&[0, 1, 1, 0]);
    let (mut rig, pool, mut surface) = setup(&list);
    surface.set_folded(1, true);
    settle(&mut rig, &mut surface, &pool, VIEW);
    assert_eq!(visible(&surface, VIEW), [1, 4]);
    let extra = vec![row(10, 1), row(11, 2)];
    let (list, changes) = insert(&list, 2, extra);
    surface.set_rows(list.clone(), &changes);
    settle(&mut rig, &mut surface, &pool, VIEW);
    assert_eq!(visible(&surface, VIEW), [1, 4]);
    surface.set_folded(1, false);
    settle(&mut rig, &mut surface, &pool, VIEW);
    assert_eq!(visible(&surface, VIEW), [1, 2, 10, 11, 3, 4]);
    // a row that is already folded hides its children when it arrives
    surface.set_folded(20, true);
    let (list, changes) = insert(&list, 1, vec![row(20, 1), row(21, 2)]);
    surface.set_rows(list, &changes);
    settle(&mut rig, &mut surface, &pool, VIEW);
    assert_eq!(visible(&surface, VIEW), [1, 20, 2, 10, 11, 3, 4]);
}

#[test]
fn a_removed_fold_row_shows_its_children() {
    let list = nest(&[0, 1, 1, 0]);
    let (mut rig, pool, mut surface) = setup(&list);
    surface.set_folded(1, true);
    let (list, changes) = remove(&list, 0..1);
    surface.set_rows(list, &changes);
    settle(&mut rig, &mut surface, &pool, VIEW);
    assert_eq!(visible(&surface, VIEW), [2, 3, 4]);
}

#[test]
fn fold_state_survives_snapshots_by_id() {
    let list = nest(&[0, 1, 1, 0]);
    let (mut rig, pool, mut surface) = setup(&list);
    surface.set_folded(1, true);
    let (list, changes) = grow(&list, 0, 4);
    surface.set_rows(list, &changes);
    settle(&mut rig, &mut surface, &pool, VIEW);
    assert!(surface.is_folded(1));
    assert_eq!(visible(&surface, VIEW), [1, 4]);
}

#[test]
fn folding_an_ancestor_of_the_anchor_makes_it_the_anchor() {
    let depths: Vec<u8> = (0..300).map(|i| u8::from(i % 10 != 0)).collect();
    let list = nest(&depths);
    let (mut rig, pool, mut surface) = setup(&list);
    // row 205 is a child of row 201
    surface.scroll_to(Anchor::Row {
        id: 205,
        offset: 100.0,
    });
    settle(&mut rig, &mut surface, &pool, VIEW);
    let parent_top = surface.row_top(201).unwrap();
    surface.set_folded(201, true);
    let Anchor::Row { id, offset } = surface.anchor() else {
        panic!("a row anchor");
    };
    assert_eq!(id, 201);
    assert!(
        (offset - parent_top).abs() < 0.01,
        "{offset} vs {parent_top}"
    );
    settle(&mut rig, &mut surface, &pool, VIEW);
    assert!((surface.row_top(201).unwrap() - parent_top).abs() < 0.01);
    // folding something that does not hide the anchor leaves it alone
    let before = surface.anchor();
    surface.set_folded(221, true);
    assert_eq!(surface.anchor(), before);
}

#[test]
fn reveal_unfolds_ancestors_and_scrolls_the_minimum() {
    let depths: Vec<u8> = (0..300).map(|i| u8::from(i % 10 != 0)).collect();
    let list = nest(&depths);
    let (mut rig, pool, mut surface) = setup(&list);
    surface.set_folded(101, true);
    surface.set_folded(51, true);
    settle(&mut rig, &mut surface, &pool, VIEW);
    // reveal a row below the view: it ends at the view's bottom edge
    surface.reveal(105);
    assert!(!surface.is_folded(101));
    assert!(surface.is_folded(51), "other folds stay");
    let layout = settle(&mut rig, &mut surface, &pool, VIEW);
    let top = surface.row_top(105).unwrap();
    assert!(
        (0.0..VIEW.h).contains(&top),
        "row 105 at {top} in {layout:?}"
    );
    // a row already in view does not move the view
    let before = surface.row_top(105).unwrap();
    surface.reveal(105);
    settle(&mut rig, &mut surface, &pool, VIEW);
    assert_eq!(surface.row_top(105).unwrap(), before);
    // reveal a row above the view: it lands at the top edge
    surface.reveal(2);
    settle(&mut rig, &mut surface, &pool, VIEW);
    assert_eq!(surface.row_top(2), Some(0.0));
}

#[test]
fn a_hundred_thousand_hidden_rows_cost_a_bounded_number_of_steps() {
    // one parent, 100,000 children, then 2,000 more rows
    let mut depths = vec![0u8];
    depths.extend(std::iter::repeat_n(1u8, 100_000));
    depths.extend(std::iter::repeat_n(0u8, 2_000));
    let list = nest(&depths);
    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    surface.set_rows(list.clone(), &everything(&list));
    surface.scroll_to(Anchor::Row { id: 1, offset: 0.0 });
    settle(&mut rig, &mut surface, &pool, VIEW);

    let (layout, steps) = count_index_steps(&mut surface, |surface| {
        surface.set_folded(1, true);
        surface.layout(VIEW, Scale(2.0), Duration::ZERO)
    });
    if let Some(steps) = steps {
        assert!(steps < 1_000, "fold and layout took {steps} index steps");
    }
    assert_eq!(layout.rows_in_view.start, 0);
    let on_screen = visible(&surface, VIEW);
    assert_eq!(on_screen[..3], [1, 100_002, 100_003]);

    // the schedule window walks past the folded rows in a few steps too
    surface.scroll_by(500.0);
    let (_, steps) = count_index_steps(&mut surface, |surface| {
        surface.layout(VIEW, Scale(2.0), Duration::ZERO)
    });
    if let Some(steps) = steps {
        assert!(steps < 3_000, "{steps}");
    }

    surface.set_folded(1, false);
    surface.scroll_to(Anchor::Row { id: 1, offset: 0.0 });
    let layout = surface.layout(VIEW, Scale(2.0), Duration::ZERO);
    assert!(layout.content_height > 100_000.0 * 20.0);
}

#[test]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // a few dozen rows
fn unfolding_a_large_group_touches_only_the_rows_in_view() {
    // 400 rows, a group of 3,000 children, then 400 more rows
    let mut depths = vec![0u8; 400];
    depths.push(0);
    depths.extend(std::iter::repeat_n(1u8, 3_000));
    depths.extend(std::iter::repeat_n(0u8, 400));
    let list = nest(&depths);
    let group = 401;
    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    surface.set_rows(list.clone(), &everything(&list));
    surface.set_folded(group, true);
    surface.scroll_to(Anchor::Row {
        id: group,
        offset: 40.0,
    });
    let folded = settle(&mut rig, &mut surface, &pool, VIEW);
    // the range spans the hidden rows; the rows drawn are a screenful
    assert!(folded.rows_in_view.len() > 3_000);
    assert!(folded.visible_rows < 40, "{}", folded.visible_rows);

    let inline_before = surface.stats().prepares_inline;
    let (layout, steps) = count_index_steps(&mut surface, |surface| {
        surface.set_folded(group, false);
        // a budget that fits the rows in view, and no worker has run yet
        rig.frame(surface, VIEW, Duration::from_secs(10))
    });
    // a row is at least one line and its padding tall
    let most = (VIEW.h / (LINE + 2.0 * PAD)).ceil() as u32 + 1;
    assert!(layout.visible_rows <= most, "{} rows", layout.visible_rows);
    assert!(layout.visible_rows > 10);
    assert_eq!(layout.rows_in_view.len(), layout.visible_rows as usize);
    if let Some(steps) = steps {
        assert!(steps < 2_000, "{steps} index steps for 3,000 rows");
    }
    let inline = surface.stats().prepares_inline - inline_before;
    assert!(inline <= u64::from(most), "{inline} prepares inline");
    assert_eq!(layout.placeholders, 0, "the rows in view fit the budget");
}
