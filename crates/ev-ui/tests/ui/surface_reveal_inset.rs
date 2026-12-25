//! A reveal under a floating bar: with a top inset set, the row a reveal
//! shows lands below the part of the viewport the bar covers.

use crate::surface_support as common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use ev_draw::geom::Scale;
use ev_ui::surface::Anchor;

const INSET: f32 = 52.0;

fn rows(n: u64) -> TestList {
    rows_of(n, 2)
}

fn rows_of(n: u64, words: u32) -> TestList {
    TestList(Arc::new(
        (1..=n)
            .map(|id| {
                R(Arc::new(TestRow {
                    id,
                    rev: 0,
                    depth: 0,
                    words,
                }))
            })
            .collect(),
    ))
}

#[test]
fn a_revealed_row_lands_below_the_inset_and_not_under_it() {
    let list = rows(300);
    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    surface.set_rows(list.clone(), &everything(&list));
    settle(&mut rig, &mut surface, &pool, VIEW);
    surface.set_reveal_inset(INSET);
    // a row above the view lands at the inset, not at the top edge
    surface.scroll_to_top();
    surface.scroll_by(4000.0);
    settle(&mut rig, &mut surface, &pool, VIEW);
    surface.reveal(20);
    settle(&mut rig, &mut surface, &pool, VIEW);
    assert_eq!(surface.row_top(20), Some(VIEW.y + INSET));
    // a row in view but under the bar moves down to the inset
    let under = surface.row_top(19).expect("row 19");
    assert!(under < VIEW.y + INSET, "row 19 at {under}");
    surface.reveal(19);
    settle(&mut rig, &mut surface, &pool, VIEW);
    assert_eq!(surface.row_top(19), Some(VIEW.y + INSET));
    // a row below the inset and in view does not move the view
    surface.scroll_by(2000.0);
    settle(&mut rig, &mut surface, &pool, VIEW);
    let id = (1..=300)
        .find(|&id| {
            surface
                .row_top(id)
                .is_some_and(|top| top > VIEW.y + INSET + 10.0 && top < VIEW.y + VIEW.h / 2.0)
        })
        .expect("a row in the middle of the view");
    let before = surface.row_top(id);
    surface.reveal(id);
    settle(&mut rig, &mut surface, &pool, VIEW);
    assert_eq!(surface.row_top(id), before);
    // with no inset a row above lands at the top edge again
    surface.set_reveal_inset(0.0);
    surface.reveal(3);
    settle(&mut rig, &mut surface, &pool, VIEW);
    assert_eq!(surface.row_top(3), Some(VIEW.y));
}

#[test]
fn measuring_the_rows_around_a_revealed_row_does_not_move_it() {
    // estimates that are all too tall, and all too short
    for extra in [60.0, -20.0] {
        let list = rows(300);
        let mut prepare = TextPrepare::new();
        prepare.estimate_extra = extra;
        let mut rig = Rig::with(prepare);
        let pool = rig.inline_pool();
        let mut surface = rig.surface(&pool);
        surface.set_rows(list.clone(), &everything(&list));
        surface.set_reveal_inset(INSET);
        surface.scroll_to_top();
        settle(&mut rig, &mut surface, &pool, VIEW);
        // the first is below the view, the second far above it
        for id in [150, 40] {
            surface.reveal(id);
            let at = surface.row_top(id).expect("the row");
            assert!((INSET..VIEW.h).contains(&at), "row {id} at {at}");
            settle(&mut rig, &mut surface, &pool, VIEW);
            assert_eq!(surface.row_top(id), Some(at), "row {id}, {extra}");
        }
    }
}

#[test]
fn a_revealed_row_that_measures_taller_or_shorter_still_shows_whole() {
    // some lines of text, estimated as twice that, a little less and one
    for extra in [60.0, -10.0, -40.0] {
        let list = rows_of(300, 50);
        let mut prepare = TextPrepare::new();
        prepare.estimate_extra = extra;
        let mut rig = Rig::with(prepare);
        let pool = rig.inline_pool();
        let mut surface = rig.surface(&pool);
        surface.set_rows(list.clone(), &everything(&list));
        surface.set_reveal_inset(INSET);
        surface.scroll_to_top();
        settle(&mut rig, &mut surface, &pool, VIEW);
        // below the view, above it, at the end and just before it
        for id in [150, 40, 300, 20, 299] {
            surface.reveal(id);
            settle(&mut rig, &mut surface, &pool, VIEW);
            let row = surface.row_rect(id).expect("the row");
            assert_eq!(row.h, 64.0);
            assert!(
                row.y >= INSET - 0.01 && row.y + row.h <= VIEW.h + 0.01,
                "row {id}, {extra}: {row:?}"
            );
        }
    }
}

#[test]
fn a_revealed_row_stays_in_view_when_a_short_list_grows_past_it() {
    // the estimates fit in the view, so the list is at its tail
    let list = rows_of(20, 50);
    let mut prepare = TextPrepare::new();
    prepare.estimate_extra = -40.0;
    let mut rig = Rig::with(prepare);
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    surface.set_rows(list.clone(), &everything(&list));
    surface.layout(VIEW, Scale(1.0), Duration::ZERO);
    assert_eq!(surface.anchor(), Anchor::Tail);
    surface.reveal(3);
    settle(&mut rig, &mut surface, &pool, VIEW);
    let row = surface.row_rect(3).expect("row 3");
    assert!(row.y >= VIEW.y && row.y + row.h <= VIEW.h, "{row:?}");
}

#[test]
fn a_reveal_does_not_come_back_after_the_reader_moves_the_view() {
    let list = rows_of(300, 50);
    let mut prepare = TextPrepare::new();
    prepare.estimate_extra = -40.0;
    let mut rig = Rig::with(prepare);
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    surface.set_rows(list.clone(), &everything(&list));
    surface.scroll_to_top();
    settle(&mut rig, &mut surface, &pool, VIEW);
    surface.reveal(150);
    surface.scroll_by(-30.0);
    let before = surface.anchor();
    settle(&mut rig, &mut surface, &pool, VIEW);
    assert_eq!(surface.anchor(), before);
}

#[test]
fn a_reveal_does_not_come_back_after_a_scroll_to_the_same_place() {
    // the estimates fit in the view, so all of these leave it where it is
    let list = rows_of(20, 50);
    for later in [
        |surface: &mut TestSurface| surface.scroll_to(Anchor::Tail),
        |surface: &mut TestSurface| surface.scroll_to(surface.anchor()),
        |surface: &mut TestSurface| surface.reveal(999),
    ] {
        let mut prepare = TextPrepare::new();
        prepare.estimate_extra = -40.0;
        let mut rig = Rig::with(prepare);
        let pool = rig.inline_pool();
        let mut surface = rig.surface(&pool);
        surface.set_rows(list.clone(), &everything(&list));
        surface.layout(VIEW, Scale(1.0), Duration::ZERO);
        surface.reveal(3);
        later(&mut surface);
        assert_eq!(surface.anchor(), Anchor::Tail);
        settle(&mut rig, &mut surface, &pool, VIEW);
        assert_eq!(surface.anchor(), Anchor::Tail);
    }
}
