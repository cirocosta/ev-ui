//! A fold or unfold keeps the row the reader acted on where it is on
//! screen, also when the view sits at the end of the list, where the
//! content would otherwise grow upward.

use crate::surface_support as common;

use common::*;
use ev_ui::surface::Anchor;

/// Rows where every tenth row is a parent with nine children.
fn nested(n: u64) -> TestList {
    TestList(std::sync::Arc::new(
        (1..=n).map(|id| row(id, u8::from(id % 10 != 1))).collect(),
    ))
}

fn top(surface: &TestSurface, id: u64) -> f32 {
    surface.row_top(id).expect("the row exists")
}

#[test]
fn unfolding_at_the_end_keeps_the_row_under_the_pointer() {
    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    let list = nested(400);
    surface.set_rows(list.clone(), &everything(&list));
    // the last parent is folded; the view is at the end, on the tail
    surface.set_folded(391, true);
    surface.scroll_to(Anchor::Tail);
    settle(&mut rig, &mut surface, &pool, VIEW);
    assert_eq!(surface.anchor(), Anchor::Tail);
    let before = top(&surface, 391);
    assert!((0.0..VIEW.h).contains(&before), "the header is in view");
    surface.toggle_folded(391, false);
    settle(&mut rig, &mut surface, &pool, VIEW);
    assert!(
        (top(&surface, 391) - before).abs() < 0.01,
        "the header was at {before} and is at {}",
        top(&surface, 391)
    );
}

#[test]
fn folding_and_unfolding_in_the_middle_keep_the_row_in_place() {
    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    let list = nested(400);
    surface.set_rows(list.clone(), &everything(&list));
    surface.scroll_to(Anchor::Row {
        id: 201,
        offset: 0.0,
    });
    settle(&mut rig, &mut surface, &pool, VIEW);
    // a parent below the top of the view: its own rows come and go under it
    let before = top(&surface, 211);
    for folded in [true, false, true, false] {
        surface.toggle_folded(211, folded);
        settle(&mut rig, &mut surface, &pool, VIEW);
        assert!(
            (top(&surface, 211) - before).abs() < 0.01,
            "folded {folded}"
        );
    }
}
