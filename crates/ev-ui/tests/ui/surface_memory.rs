//! Retention, arena release, and hit testing.

use crate::surface_support as common;

use std::time::Duration;

use common::*;
use ev_draw::geom::{Point, Rect};
use ev_ui::surface::Anchor;

fn jump(rig: &mut Rig, surface: &mut TestSurface, pool: &ev_ui::surface::Pool, id: u64) {
    surface.scroll_to(Anchor::Row { id, offset: 0.0 });
    settle(rig, surface, pool, VIEW);
}

#[test]
fn chunks_beyond_the_retention_window_are_dropped_and_rebuilt() {
    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    let list = rows(30_000);
    surface.set_rows(list.clone(), &everything(&list));
    // walk down the list a screen of reach at a time
    for id in (1..=6000u64).step_by(100) {
        jump(&mut rig, &mut surface, &pool, id);
    }
    let retained = surface.stats().chunks_retained;
    assert!(retained > 100, "{retained} chunks retained while walking");
    for _ in 0..200 {
        rig.frame(&mut surface, VIEW, Duration::ZERO);
    }
    let walked = surface.stats().chunks_retained;
    // ten view heights each side of 600 px rows of about 40 px, and the reach
    assert!(walked < 1300, "retained {walked} of 6000 prepared rows");
    assert!(walked > 100);

    // a far jump: the old chunks go in small steps, not at once
    surface.scroll_to(Anchor::Row {
        id: 25_000,
        offset: 0.0,
    });
    rig.frame(&mut surface, VIEW, Duration::ZERO);
    let mut previous = surface.stats().chunks_retained;
    let mut biggest_drop = 0;
    for _ in 0..300 {
        pool.run_pending(usize::MAX);
        rig.frame(&mut surface, VIEW, Duration::ZERO);
        let now = surface.stats().chunks_retained;
        biggest_drop = biggest_drop.max(previous.saturating_sub(now));
        previous = now;
    }
    // each frame visits 16 index chunks of at most 256 rows
    assert!(
        biggest_drop <= 16 * 256,
        "dropped {biggest_drop} in one frame"
    );
    let after = surface.stats().chunks_retained;
    assert!(after < 1300, "retained {after} after the jump");
    assert!(
        surface.stats().bytes_retained > 0 && after > 50,
        "the new neighborhood is prepared"
    );

    // going back rebuilds what was dropped
    let before = rig.prepare.prepared().len();
    jump(&mut rig, &mut surface, &pool, 100);
    assert!(rig.prepare.prepared().len() > before + 20);
    assert_eq!(surface.row_top(100), Some(0.0));
}

#[test]
fn quiet_eviction_reopens_overscan_without_an_index_edit() {
    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    let view = Rect::new(0.0, 0.0, 2000.0, LINE + 2.0 * PAD);
    surface.fill(rows(8192), [], view.w);
    surface.scroll_to(Anchor::Row {
        id: 5000,
        offset: 0.0,
    });
    surface.set_reach(120.0, 120.0, 120.0);
    settle(&mut rig, &mut surface, &pool, view);
    let warm = surface.stats().chunks_retained;

    // keep the same visible row. the sweep reaches its neighbors only
    // after the layout that shrinks retention has gone quiet.
    surface.set_reach(0.0, 0.0, 0.0);
    rig.frame(&mut surface, view, Duration::ZERO);
    let before = surface.stats().chunks_retained;
    for _ in 0..16 {
        rig.frame(&mut surface, view, Duration::ZERO);
    }
    let remaining = surface.stats().chunks_retained;
    assert!(remaining < before);
    assert_eq!(pool.queued(), 0);

    surface.set_reach(120.0, 120.0, 120.0);
    rig.frame(&mut surface, view, Duration::ZERO);
    assert_eq!(pool.queued() as u64, warm - remaining);
}

/// The sweep's released chunks are handed to the pool on the frame that
/// released them, scrolled or still: in the scheduler's batch on a frame
/// that lays out, on their own on a quiet one. (The pool's worker frees
/// them later; this checks the handoff.)
#[test]
fn chunks_the_sweep_releases_reach_the_pool_on_the_same_frame() {
    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    let list = rows(30_000);
    surface.set_rows(list.clone(), &everything(&list));
    for id in (1..=6000u64).step_by(100) {
        jump(&mut rig, &mut surface, &pool, id);
    }
    // a far jump: the sweep releases the old neighborhood over many frames
    surface.scroll_to(Anchor::Row {
        id: 25_000,
        offset: 0.0,
    });
    let mut released = 0;
    let mut previous = surface.stats().chunks_retained;
    for _ in 0..300 {
        pool.run_pending(usize::MAX);
        rig.frame(&mut surface, VIEW, Duration::ZERO);
        let now = surface.stats().chunks_retained;
        released += previous.saturating_sub(now);
        previous = now;
        assert_eq!(surface.spent_waiting(), 0, "released chunks were held back");
    }
    assert!(released > 0, "the sweep released the old chunks");
}

/// A snapshot arrives every frame, as a stream gives them (the last row
/// gets a new revision, and rows are appended): the retention sweep must
/// still get through the whole list, because a layout visits only a few
/// chunks and a snapshot must not send it back to the start.
#[test]
fn the_retention_sweep_keeps_its_place_when_a_snapshot_arrives_every_frame() {
    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    let mut list = rows(30_000);
    surface.set_rows(list.clone(), &everything(&list));
    // prepare rows deep in the list, then walk to the end
    for id in (1..=6000u64).step_by(100) {
        jump(&mut rig, &mut surface, &pool, id);
    }
    let walked = surface.stats().chunks_retained;
    let walked_live = rig.arena.stats().live;
    assert!(walked > 800, "{walked} chunks retained in the walk");
    surface.scroll_to(Anchor::Tail);
    for n in 0..600u64 {
        let len = list.len();
        let (grown, mut changes) = grow(&list, len - 1, 1);
        let next = if n % 5 == 0 {
            let (next, more) = insert(&grown, len, vec![row(100_000 + n, 0)]);
            changes.extend(more);
            next
        } else {
            grown
        };
        list = next.clone();
        surface.set_rows(next, &changes);
        pool.run_pending(usize::MAX);
        rig.frame(&mut surface, VIEW, Duration::ZERO);
    }
    // the rows far from the tail are gone, as they are with no snapshots
    let retained = surface.stats().chunks_retained;
    assert!(retained < 400, "retained {retained} of {walked} chunks");
    // no more snapshots: the sweep finishes its lap, the workers free what
    // it retired, and the renderer lets go of what frames used
    for _ in 0..100 {
        rig.frame(&mut surface, VIEW, Duration::ZERO);
        pool.run_pending(usize::MAX);
    }
    for _ in 0..3 {
        rig.frame(&mut surface, VIEW, Duration::ZERO);
    }
    let arena = rig.arena.stats();
    assert_eq!(arena.live * 32, surface.stats().bytes_retained);
    assert!(
        arena.live < walked_live / 2,
        "{} of {walked_live} instances still live",
        arena.live
    );
}

/// The sweep's position is a chunk and the rows before it. Rows inserted
/// or deleted before it move that prefix by far more than the retention
/// window; if the prefix were not repaired the sweep would judge chunks
/// against a window in the wrong place, letting go of the rows in view
/// and keeping the distant ones.
#[test]
fn the_retention_sweep_survives_insertions_and_deletions_before_its_cursor() {
    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    let mut list = rows(30_000);
    surface.set_rows(list.clone(), &everything(&list));
    // distant rows are prepared, then the reader goes to the tail
    for id in (1..=6000u64).step_by(100) {
        jump(&mut rig, &mut surface, &pool, id);
    }
    let walked = surface.stats().chunks_retained;
    assert!(walked > 800, "{walked} chunks retained in the walk");
    surface.scroll_to(Anchor::Tail);
    settle(&mut rig, &mut surface, &pool, VIEW);
    // the sweep runs on, and gets past the 16th index chunk
    for _ in 0..6 {
        pool.run_pending(usize::MAX);
        rig.frame(&mut surface, VIEW, Duration::ZERO);
    }
    for n in 0..240u64 {
        // rows come and go far above the reader, then the tail updates:
        // two snapshots a frame
        let (next, changes) = match n % 3 {
            0 => insert(
                &list,
                100,
                (0..1500).map(|k| row(200_000 + n * 2000 + k, 0)).collect(),
            ),
            1 => remove(&list, 40..1040),
            _ => grow(&list, list.len() - 1, 1),
        };
        list = next.clone();
        surface.set_rows(next, &changes);
        let (next, changes) = grow(&list, list.len() - 1, 1);
        list = next.clone();
        surface.set_rows(next, &changes);
        pool.run_pending(usize::MAX);
        rig.frame(&mut surface, VIEW, Duration::ZERO);
    }
    settle(&mut rig, &mut surface, &pool, VIEW);
    let retained = surface.stats().chunks_retained;
    assert!(retained < 400, "retained {retained} of {walked} chunks");
    // the viewport was warmed once and kept: no row in view was built
    // twice for one revision
    let layout = rig.frame(&mut surface, VIEW, Duration::ZERO);
    assert_eq!((layout.placeholders, layout.needs_frame), (0, false));
    let in_view: Vec<(u64, u32)> = layout
        .rows_in_view
        .clone()
        .filter_map(|i| list.0.get(i).map(|r| (r.id, r.rev)))
        .collect();
    assert!(in_view.len() >= 3, "{} rows in view", in_view.len());
    let log = rig.prepare.log.lock().unwrap();
    for (id, rev) in in_view {
        let built = log.iter().filter(|e| e.0 == id && e.1 == rev).count();
        assert!(
            built <= 1,
            "row {id} revision {rev} was built {built} times"
        );
    }
}

#[test]
fn arena_ranges_are_released_with_the_chunks() {
    let settled = |rig: &Rig| {
        let start = std::time::Instant::now();
        while rig.arena.reclaim_stats().eligible != 0 {
            assert!(
                start.elapsed() < BIG,
                "eligible ranges stalled without another frame"
            );
            std::thread::sleep(Duration::from_micros(100));
        }
        rig.arena.stats()
    };
    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    let list = rows(20_000);
    surface.set_rows(list.clone(), &everything(&list));
    for id in (1..=4000u64).step_by(200) {
        jump(&mut rig, &mut surface, &pool, id);
    }
    surface.scroll_to(Anchor::Row {
        id: 18_000,
        offset: 0.0,
    });
    for _ in 0..400 {
        pool.run_pending(usize::MAX);
        rig.frame(&mut surface, VIEW, Duration::ZERO);
    }
    // frames complete through the renderer: no range waits for the GPU
    for _ in 0..3 {
        rig.frame(&mut surface, VIEW, Duration::ZERO);
    }
    let arena = settled(&rig);
    assert_eq!(arena.pending, 0);
    assert_eq!(arena.live * 32, surface.stats().bytes_retained);
    // dropping the surface releases everything
    drop(surface);
    let mut blank = ev_draw::frame::Frame::new();
    blank.begin(
        ev_draw::geom::Size::new(1.0, 1.0),
        ev_draw::geom::Scale(1.0),
        ev_draw::color::Rgba::TRANSPARENT,
    );
    for _ in 0..3 {
        ev_draw::render::Renderer::render(
            &mut rig.renderer,
            &blank,
            &ev_draw::color::Palette::default(),
        );
    }
    let arena = settled(&rig);
    assert_eq!((arena.live, arena.pending), (0, 0));
}

#[test]
fn hits_resolve_through_rows_scrolling_and_folds() {
    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    let list = TestList(std::sync::Arc::new(
        (1..=200u64)
            .map(|id| row(id, u8::from(id % 10 != 1)))
            .collect(),
    ));
    surface.set_rows(list.clone(), &everything(&list));
    surface.scroll_to(Anchor::Row { id: 1, offset: 0.0 });
    settle(&mut rig, &mut surface, &pool, VIEW);

    let top = surface.row_top(3).unwrap();
    let hit = surface.hit(Point::new(30.0, top + 4.0)).unwrap();
    assert_eq!((hit.index, hit.id, hit.hit), (2, 3, Some(3)));
    assert!((hit.local.y - 4.0).abs() < 0.01 && (hit.local.x - 30.0).abs() < 0.01);
    assert!(surface.hit(Point::new(30.0, -1.0)).is_none());
    assert!(surface.hit(Point::new(401.0, 10.0)).is_none());

    // scrolling moves what is under the point
    surface.scroll_by(300.0);
    settle(&mut rig, &mut surface, &pool, VIEW);
    let under = surface.hit(Point::new(5.0, 5.0)).unwrap();
    let top = surface.row_top(under.id).unwrap();
    assert!(top <= 5.0 && 5.0 < top + 100.0);
    assert!((under.local.y - (5.0 - top)).abs() < 0.01);
    assert_eq!(under.hit, Some(under.id));

    // folding hides the rows: the point lands on the next visible row
    surface.scroll_to(Anchor::Row { id: 1, offset: 0.0 });
    surface.set_folded(1, true);
    settle(&mut rig, &mut surface, &pool, VIEW);
    let first = surface.hit(Point::new(5.0, 5.0)).unwrap();
    assert_eq!(first.id, 1);
    let below = surface
        .hit(Point::new(5.0, surface.row_top(11).unwrap() + 1.0))
        .unwrap();
    assert_eq!((below.id, below.index), (11, 10));
    assert_eq!(
        surface.row_top(2),
        surface.row_top(11),
        "hidden rows take no room"
    );

    // a placeholder answers with its row and no hit id
    surface.scroll_to(Anchor::Row {
        id: 150,
        offset: 0.0,
    });
    rig.frame(&mut surface, VIEW, Duration::ZERO);
    let blank = surface.hit(Point::new(5.0, 5.0)).unwrap();
    assert_eq!((blank.id, blank.hit), (150, None));
}
