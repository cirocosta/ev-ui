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
        if !layout.needs_frame && !layout.awaiting_worker {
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
