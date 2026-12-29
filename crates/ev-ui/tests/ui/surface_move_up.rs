//! A row that moves up comes as two changes, its insert before the
//! removal of its old place: for a moment the index holds its id twice.
//! The surface still finds the row by id afterwards, and installs what
//! the pool prepares for its next revisions.

use crate::surface_support as common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use ev_ui::surface::Change;

/// Rows `1..=6` with row 4 moved to the top, and the changes a diff
/// of the two lists gives.
fn moved_up(list: &TestList) -> (TestList, Vec<Change>) {
    let mut rows = (*list.0).clone();
    let row = rows.remove(3);
    rows.insert(0, row);
    let changes = vec![
        Change {
            old: 0..0,
            new: 0..1,
        },
        Change {
            old: 3..4,
            new: 4..4,
        },
    ];
    (TestList(Arc::new(rows)), changes)
}

#[test]
fn a_row_moved_up_is_found_and_its_next_revision_is_installed() {
    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    let list = rows(6);
    surface.set_rows(list.clone(), &everything(&list));
    settle(&mut rig, &mut surface, &pool, VIEW);

    let (moved, changes) = moved_up(&list);
    surface.set_rows(moved.clone(), &changes);
    settle(&mut rig, &mut surface, &pool, VIEW);

    // its content changes where it is now: the pool prepares the new
    // revision, and the layout installs it and asks for no more frames
    let (grown, changes) = grow(&moved, 0, 40);
    surface.set_rows(grown, &changes);
    let mut frames = 0;
    loop {
        let layout = rig.frame(&mut surface, VIEW, Duration::ZERO);
        pool.run_pending(usize::MAX);
        if !layout.needs_frame {
            break;
        }
        frames += 1;
        assert!(frames < 10, "the moved row never became ready");
    }
    assert_eq!(surface.row_index(4), Some(0), "found by its id");
    let prepared = rig.prepare.log.lock().unwrap().clone();
    assert!(
        prepared.iter().any(|&(id, rev, _)| id == 4 && rev == 1),
        "{prepared:?}"
    );
}

#[test]
fn a_mixed_batch_reclaims_moved_ids_then_revision_only_edits_keep_anchor_and_hits() {
    use ev_draw::geom::Point;
    use ev_ui::surface::Anchor;

    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    let list = rows(256);
    surface.set_rows(list.clone(), &everything(&list));
    surface.scroll_to(Anchor::Row {
        id: 40,
        offset: 0.0,
    });
    settle(&mut rig, &mut surface, &pool, VIEW);
    let before = surface.hit(Point::new(5.0, 5.0)).expect("anchored hit");
    assert_eq!(before.id, 40);

    let (revised, _) = grow(&list, 0, 4);
    let mut moved = (*revised.0).clone();
    let row = moved.remove(59);
    moved.insert(30, row);
    let (mixed, _) = grow(&TestList(Arc::new(moved)), 100, 5);
    let changes = [
        Change {
            old: 0..1,
            new: 0..1,
        },
        Change {
            old: 30..30,
            new: 30..31,
        },
        Change {
            old: 59..60,
            new: 60..60,
        },
        Change {
            old: 100..101,
            new: 100..101,
        },
    ];
    surface.set_rows(mixed.clone(), &changes);
    assert_eq!(
        surface.anchor(),
        Anchor::Row {
            id: 40,
            offset: 0.0
        }
    );
    assert!(surface.hit_is_current(&before));
    for (at, row) in mixed.0.iter().enumerate() {
        assert_eq!(surface.row_index(row.id), Some(at));
    }
    settle(&mut rig, &mut surface, &pool, VIEW);
    let old = surface.hit(Point::new(5.0, 5.0)).expect("anchored hit");
    assert_eq!(old.id, 40);

    // The moved row and the anchor now receive only revisions in one batch.
    // Every ID remains indexed, while the previously shown revision is stale.
    let (revised, _) = grow(&mixed, 30, 7);
    let (next, _) = grow(&revised, 40, 9);
    let changes = [
        Change {
            old: 30..31,
            new: 30..31,
        },
        Change {
            old: 40..41,
            new: 40..41,
        },
    ];
    surface.set_rows(next.clone(), &changes);
    assert!(!surface.hit_is_current(&old));
    for (at, row) in next.0.iter().enumerate() {
        assert_eq!(surface.row_index(row.id), Some(at));
    }
    settle(&mut rig, &mut surface, &pool, VIEW);
    assert_eq!(
        surface.anchor(),
        Anchor::Row {
            id: 40,
            offset: 0.0
        }
    );
    let fresh = surface.hit(Point::new(5.0, 5.0)).expect("new hit");
    assert_eq!((fresh.id, fresh.hit), (40, Some(40)));
    assert!(surface.hit_is_current(&fresh));
    assert_eq!(surface.row_index(60), Some(30));
}

#[test]
fn equal_length_changes_with_matching_prefixes_reclaim_swapped_ids() {
    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    let list = rows(256);
    surface.set_rows(list.clone(), &everything(&list));
    surface.scroll_to(ev_ui::surface::Anchor::Row { id: 1, offset: 0.0 });
    settle(&mut rig, &mut surface, &pool, VIEW);

    // Each equal-length change has an in-place revision followed by a
    // different ID. Both suffixes splice: the move up temporarily
    // duplicates an ID which the later splice removes from the map.
    let (revised, _) = grow(&list, 0, 4);
    let (revised, _) = grow(&revised, 200, 5);
    let mut swapped = (*revised.0).clone();
    swapped.swap(1, 201);
    let swapped = TestList(Arc::new(swapped));
    let changes = [
        Change {
            old: 0..2,
            new: 0..2,
        },
        Change {
            old: 200..202,
            new: 200..202,
        },
    ];
    surface.set_rows(swapped.clone(), &changes);
    assert_eq!(surface.row_index(202), Some(1));
    assert_eq!(surface.row_index(2), Some(201));
    for (at, row) in swapped.0.iter().enumerate() {
        assert_eq!(surface.row_index(row.id), Some(at));
    }
    settle(&mut rig, &mut surface, &pool, VIEW);
    assert!(
        rig.prepare
            .log
            .lock()
            .unwrap()
            .iter()
            .any(|&(id, rev, _)| id == 1 && rev == 1),
        "the in-place prefix revision must still be installed"
    );
}
