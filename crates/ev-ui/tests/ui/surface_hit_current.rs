//! only the revision the reader saw may authorize a revision-sensitive action.

use std::time::Duration;

use crate::surface_support::*;
use ev_draw::geom::{Point, Scale, Size};
use ev_ui::surface::{Pool, SurfaceHit};

fn prepared() -> (Rig, Pool, TestSurface, TestList, SurfaceHit) {
    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    let list = rows(256);
    surface.set_rows(list.clone(), &everything(&list));
    surface.scroll_to_top();
    rig.frame(&mut surface, VIEW, Duration::ZERO);
    pool.run_pending(usize::MAX);
    rig.frame(&mut surface, VIEW, Duration::ZERO);
    let hit = surface.hit(Point::new(5.0, 5.0)).expect("first row");
    assert_eq!((hit.id, hit.hit), (1, Some(1)));
    assert!(surface.hit_is_current(&hit));
    (rig, pool, surface, list, hit)
}

#[test]
fn retained_and_absorbed_but_unpresented_revisions_cannot_authorize_a_hit() {
    let (mut rig, pool, mut surface, list, hit) = prepared();
    let (next, changes) = grow(&list, 0, 1);
    surface.set_rows(next, &changes);
    assert!(
        hit.present,
        "id membership does not promise revision freshness"
    );
    assert!(!surface.hit_is_current(&hit));

    // hold the inline pool: the zero-budget frame still draws revision A.
    rig.frame(&mut surface, VIEW, Duration::ZERO);
    let old = surface.hit(Point::new(5.0, 5.0)).expect("retained hit");
    assert!(old.present && old.hit == Some(1));
    assert!(!surface.hit_is_current(&old));

    pool.run_pending(usize::MAX);
    surface.warm(Size::new(VIEW.w, VIEW.h), Scale(2.0));
    // Entry.held is now B; the presented Held is still A.
    assert!(!surface.hit_is_current(&old));
    rig.frame(&mut surface, VIEW, Duration::ZERO);
    let fresh = surface.hit(Point::new(5.0, 5.0)).expect("new revision");
    assert!(surface.hit_is_current(&fresh));
}

#[test]
fn unchanged_moved_and_removed_rows_use_the_presented_index_and_current_id() {
    let (mut rig, _, mut surface, list, hit) = prepared();
    let (offscreen, changes) = grow(&list, 99, 1);
    surface.set_rows(offscreen.clone(), &changes);
    assert!(surface.hit_is_current(&hit), "another row changed");
    let (moved, changes) = insert(&offscreen, 0, vec![row(1001, 0)]);
    surface.set_rows(moved.clone(), &changes);
    surface.reset_index_steps();
    assert_eq!(surface.row_index(hit.id), Some(1));
    let seek_steps = surface.index_steps();
    assert!(
        seek_steps > 0,
        "the lookup must visit a tree with multiple leaves"
    );
    surface.reset_index_steps();
    assert!(surface.hit_is_current(&hit), "the shown row moved by id");
    let hit_steps = surface.index_steps();
    println!("current hit: {hit_steps} index steps, ID lookup: {seek_steps}");
    assert!(
        hit_steps <= seek_steps,
        "validating the hit must reuse the ID lookup"
    );

    let mut wrong = hit.clone();
    wrong.id = 1001;
    assert!(!surface.hit_is_current(&wrong));
    wrong = hit.clone();
    wrong.index = usize::MAX;
    assert!(!surface.hit_is_current(&wrong));
    let (removed, changes) = remove(&moved, 1..2);
    surface.set_rows(removed, &changes);
    assert!(!surface.hit_is_current(&hit));
    rig.frame(&mut surface, VIEW, Duration::ZERO);
}

#[test]
fn a_new_row_at_the_same_index_uses_its_own_chunk() {
    let (mut rig, _pool, mut surface, list, first) = prepared();
    // both rows have revision zero. removing the first shifts a prepared
    // row into the slot its predecessor occupied in the previous frame.
    let (next, changes) = remove(&list, 0..1);
    surface.set_rows(next, &changes);
    surface.scroll_to_top();
    rig.frame(&mut surface, VIEW, Duration::ZERO);
    let hit = surface.hit(Point::new(5.0, 5.0)).expect("new first row");
    assert_eq!(hit.index, first.index);
    assert_eq!((hit.id, hit.hit), (2, Some(2)));
    assert!(surface.hit_is_current(&hit));
}

#[test]
fn a_placeholder_has_no_current_prepared_hit() {
    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    let list = rows(1);
    surface.set_rows(list.clone(), &everything(&list));
    rig.frame(&mut surface, VIEW, Duration::ZERO);
    let hit = surface.hit(Point::new(5.0, 5.0)).expect("placeholder row");
    assert!(hit.present && hit.hit.is_none());
    assert!(!surface.hit_is_current(&hit));
}
