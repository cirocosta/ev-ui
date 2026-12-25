//! A reveal under a floating bar: with a top inset set, the row a reveal
//! shows lands below the part of the viewport the bar covers.

use crate::surface_support as common;

use std::sync::Arc;

use common::*;

const INSET: f32 = 52.0;

fn rows(n: u64) -> TestList {
    TestList(Arc::new(
        (1..=n)
            .map(|id| {
                R(Arc::new(TestRow {
                    id,
                    rev: 0,
                    depth: 0,
                    words: 2,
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
