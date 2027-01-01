//! Scheduling: what the pool prepares and in which order, stale and
//! superseded work, the inline budget, placeholders, revisions and resizes.

use crate::surface_support as common;

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::*;
use ev_draw::geom::{Rect, Scale};
use ev_ui::surface::{Anchor, Prepare, PrepareCx, Prepared, Surface};

const MID: u64 = 200;

fn at_middle(rig: &mut Rig, list: &TestList) -> (ev_ui::surface::Pool, TestSurface) {
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    surface.set_rows(list.clone(), &everything(list));
    surface.scroll_to(Anchor::Row {
        id: MID,
        offset: 0.0,
    });
    (pool, surface)
}

#[test]
fn a_panicking_prepare_finishes_once_and_the_worker_can_run_the_next_revision() {
    use std::sync::mpsc::{Sender, channel};

    const TIMEOUT: Duration = Duration::from_secs(5);
    struct FailsOnce(Sender<Sender<()>>);
    impl Prepare for FailsOnce {
        type Row = R;

        fn estimate(&self, _: &R, _: f32) -> f32 {
            30.0
        }

        fn allow_inline(&self, _: &R) -> bool {
            false
        }

        fn prepare(&self, row: &R, cx: &mut PrepareCx<'_>) -> Prepared {
            if row.rev == 0 {
                cx.builder.hit(VIEW, 42);
                let (release, held) = channel();
                self.0.send(release).unwrap();
                held.recv_timeout(TIMEOUT).unwrap();
                panic!("worker failed after writing part of a chunk");
            }
            Prepared {
                height: 30.0,
                chunk: cx
                    .builder
                    .finish(ev_draw::geom::Size::new(cx.width, 30.0), cx.arena),
            }
        }
    }

    let rig = Rig::new();
    let (started, gate) = channel();
    let (wake, wakes) = channel();
    let pool = rig.thread_pool(1, Arc::new(move || wake.send(()).unwrap()));
    let mut surface = Surface::new(Arc::new(FailsOnce(started)), &pool);
    let list = rows(1);
    surface.set_rows(list.clone(), &everything(&list));
    assert_eq!(surface.layout(VIEW, Scale(1.0), BIG).placeholders, 1);
    gate.recv_timeout(TIMEOUT).unwrap().send(()).unwrap();
    wakes.recv_timeout(TIMEOUT).expect("terminal worker wake");
    for _ in 0..12 {
        let failed = surface.layout(VIEW, Scale(1.0), BIG);
        assert_eq!(failed.placeholders, 1);
        assert!(!failed.needs_frame && !failed.awaiting_worker);
    }
    assert!(wakes.try_recv().is_err());
    assert_eq!(surface.stats().failed_prepares, 1);
    assert_eq!(pool.queued(), 0);
    let (next, changes) = grow(&list, 0, 1);
    surface.set_rows(next, &changes);
    surface.layout(VIEW, Scale(1.0), BIG);
    wakes.recv_timeout(TIMEOUT).expect("new revision wake");
    let ready = surface.layout(VIEW, Scale(1.0), BIG);
    assert_eq!(ready.placeholders, 0);
    assert_eq!(surface.stats().prepares_pool, 1);
    let chunk = surface.shown_rows().next().unwrap().chunk.unwrap();
    assert!(chunk.hit_rect(42).is_none(), "partial builder leaked");
}

#[test]
fn a_row_revised_before_every_frame_shows_each_finished_revision() {
    let rig = Rig::new();
    let mut list = rows(4);
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    surface.set_rows(list.clone(), &everything(&list));
    surface.scroll_to(Anchor::Tail);
    surface.layout(VIEW, Scale(1.0), BIG);
    let glyphs = |s: &TestSurface| {
        let row = s.shown_rows().last().unwrap();
        row.chunk.unwrap().instance_count()
    };
    let mut shown = glyphs(&surface);
    // an answer that streams: a new revision arrives before each frame,
    // and the worker finishes the one before it between the frames.
    for frame in 0..6 {
        let (next, changes) = grow(&list, 3, 1);
        list = next;
        surface.set_rows(list.clone(), &changes);
        surface.layout(VIEW, Scale(1.0), BIG);
        let now = glyphs(&surface);
        assert_eq!(now > shown, frame > 0, "frame {frame}: {shown} then {now}");
        shown = now;
        pool.run_pending(usize::MAX);
    }
    assert_eq!(surface.stats().stale_results, 0);
    surface.layout(VIEW, Scale(1.0), BIG);
    assert!(glyphs(&surface) > shown, "the last revision is shown");
}

#[test]
fn a_panicking_inline_prepare_keeps_one_placeholder_and_a_clean_builder() {
    check_failed_first(BIG);
}

#[test]
fn a_failed_key_does_not_consume_the_next_rows_inline_budget() {
    check_failed_first(Duration::from_nanos(1));
}

fn check_failed_first(budget: Duration) {
    struct FailsFirst;
    impl Prepare for FailsFirst {
        type Row = R;

        fn estimate(&self, _: &R, _: f32) -> f32 {
            30.0
        }

        fn prepare(&self, row: &R, cx: &mut PrepareCx<'_>) -> Prepared {
            if row.id == 1 && row.rev == 0 {
                cx.builder.hit(VIEW, 42);
                panic!("inline prepare failed after writing part of a chunk");
            }
            Prepared {
                height: 30.0,
                chunk: cx
                    .builder
                    .finish(ev_draw::geom::Size::new(cx.width, 30.0), cx.arena),
            }
        }
    }
    let rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = Surface::new(Arc::new(FailsFirst), &pool);
    let list = rows(2);
    surface.set_rows(list.clone(), &everything(&list));
    let tick = AtomicU64::new(0);
    surface.set_clock(Arc::new(move || {
        Duration::from_nanos(tick.fetch_add(1, Ordering::Relaxed))
    }));
    if budget < BIG {
        // the first attempt used this frame's budget. the failed key must
        // leave the next frame's budget free for the second row.
        let first = surface.layout(VIEW, Scale(1.0), budget);
        assert_eq!(first.placeholders, 2);
        assert!(first.needs_frame && !first.awaiting_worker);
    }
    for _ in 0..12 {
        let failed = surface.layout(VIEW, Scale(1.0), budget);
        assert_eq!(failed.placeholders, 1);
        assert!(!failed.needs_frame && !failed.awaiting_worker);
    }
    assert_eq!(surface.stats().failed_prepares, 1);
    assert_eq!(pool.queued(), 0);
    let chunk = surface.shown_rows().nth(1).unwrap().chunk.unwrap();
    assert!(chunk.hit_rect(42).is_none(), "partial builder leaked");
    let (next, changes) = grow(&list, 0, 1);
    surface.set_rows(next, &changes);
    assert_eq!(surface.layout(VIEW, Scale(1.0), BIG).placeholders, 0);
    assert_eq!(surface.stats().prepares_inline, 2);
    assert_eq!(surface.stats().failed_prepares, 1);
}

#[test]
fn rows_are_prepared_nearest_first_alternating_outward() {
    let mut rig = Rig::new();
    let list = rows(400);
    let (pool, mut surface) = at_middle(&mut rig, &list);
    let layout = rig.frame(&mut surface, VIEW, Duration::ZERO);
    let in_view = layout.rows_in_view.len();
    assert!(in_view > 10 && layout.placeholders as usize == in_view);
    pool.run_pending(usize::MAX);
    let order = rig.prepare.prepared();

    // rows in view first, top to bottom
    let first: Vec<u64> = (MID..MID + in_view as u64).collect();
    assert_eq!(order[..in_view], first[..]);
    // then alternating, the direction of travel (down) first
    let bottom = MID + in_view as u64 - 1;
    let rest = &order[in_view..in_view + 8];
    assert_eq!(
        rest,
        [
            bottom + 1,
            MID - 1,
            bottom + 2,
            MID - 2,
            bottom + 3,
            MID - 3,
            bottom + 4,
            MID - 4
        ]
    );
    // the reach is several view heights, not the whole list
    assert!(order.len() < 400, "{} rows prepared", order.len());
    assert!(order.len() > 3 * in_view);
}

#[test]
fn ready_rows_spend_the_shared_overscan_budget() {
    // one 28 px row per view, including the unprepared estimates.
    let view = Rect::new(0.0, 0.0, 2000.0, LINE + 2.0 * PAD);
    for down in [true, false] {
        let mut rig = Rig::new();
        let pool = rig.inline_pool();
        let mut surface = rig.surface(&pool);
        surface.fill(rows(2048), [], view.w);
        surface.scroll_to(Anchor::Row {
            id: 1024,
            offset: 0.0,
        });
        surface.set_reach(254.0, 254.0, 254.0);
        settle(&mut rig, &mut surface, &pool, view);
        rig.prepare.log.lock().unwrap().clear();

        // move one row into the warm interval. the favored side now has
        // 253 ready neighbors and the other has 255. both spend 256 slots.
        surface.scroll_by(if down { view.h } else { -view.h });
        surface.set_reach(512.0, 512.0, 512.0);
        rig.frame(&mut surface, view, Duration::ZERO);
        assert_eq!(pool.queued(), 4);
        pool.run_pending(usize::MAX);
        let expected = if down {
            [1279, 1280, 1281, 769]
        } else {
            [769, 768, 767, 1279]
        };
        assert_eq!(rig.prepare.prepared(), expected);
    }
}

#[test]
fn a_short_upper_reach_leaves_the_rest_of_the_budget_for_lower_rows() {
    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    let view = Rect::new(0.0, 0.0, 2000.0, LINE + 2.0 * PAD);
    surface.fill(rows(2048), [], view.w);
    surface.scroll_to(Anchor::Row {
        id: 1024,
        offset: 0.0,
    });
    // three rows above and 505 + two bonus rows below.
    surface.set_reach(3.0, 505.0, 512.0);
    settle(&mut rig, &mut surface, &pool, view);
    rig.prepare.log.lock().unwrap().clear();

    surface.set_reach(3.0, 512.0, 512.0);
    rig.frame(&mut surface, view, Duration::ZERO);
    pool.run_pending(usize::MAX);
    assert_eq!(rig.prepare.prepared(), [1024 + 508, 1024 + 509]);
}

#[test]
fn the_reach_is_larger_in_the_direction_of_travel() {
    let mut rig = Rig::new();
    let list = rows(2000);
    let (pool, mut surface) = at_middle(&mut rig, &list);
    surface.scroll_to(Anchor::Row {
        id: 1000,
        offset: 0.0,
    });
    rig.frame(&mut surface, VIEW, Duration::ZERO);
    pool.run_pending(usize::MAX);
    let ids = rig.prepare.prepared();
    let (above, below) = (
        ids.iter().filter(|&&i| i < 1000).count(),
        ids.iter().filter(|&&i| i >= 1000).count(),
    );
    // moving down from the first position: more rows below than above
    assert!(below > above, "above {above}, below {below}");
}

#[test]
fn unfolding_and_splicing_inside_warm_overscan_admit_the_new_neighbors() {
    let mut rig = Rig::new();
    let (list, _) = insert(&rows(500), 201, vec![row(501, 1)]);
    let (pool, mut surface) = at_middle(&mut rig, &list);
    let view = Rect::new(0.0, 0.0, 2000.0, LINE + 2.0 * PAD);
    surface.set_folded(MID + 1, true);
    surface.set_reach(3., 3., 3.);
    settle(&mut rig, &mut surface, &pool, view);
    assert!(!rig.prepare.prepared().contains(&501));
    rig.prepare.log.lock().unwrap().clear();

    surface.set_folded(MID + 1, false);
    settle(&mut rig, &mut surface, &pool, view);
    assert_eq!(rig.prepare.prepared(), [501]);
    rig.prepare.log.lock().unwrap().clear();

    let (updated, changes) = insert(&list, 201, vec![row(502, 1)]);
    surface.set_rows(updated, &changes);
    rig.frame(&mut surface, view, Duration::ZERO);
    assert_eq!(pool.queued(), 1);

    // the ready row after 502 must not extend the span across that miss.
    surface.scroll_to(Anchor::Row {
        id: 502,
        offset: 0.0,
    });
    surface.set_reach(0., 0., 0.);
    let parked = rig.frame(&mut surface, view, Duration::ZERO);
    assert_eq!(parked.placeholders, 1);
    assert!(parked.awaiting_worker);
    pool.run_pending(usize::MAX);
    assert_eq!(rig.prepare.prepared(), [502]);
}

#[test]
fn a_changed_row_in_warm_overscan_is_scheduled_again() {
    let mut rig = Rig::new();
    let list = rows(500);
    let (pool, mut surface) = at_middle(&mut rig, &list);
    settle(&mut rig, &mut surface, &pool, VIEW);
    rig.prepare.log.lock().unwrap().clear();

    // invalidate a chunk above the view without moving a single row.
    let id = MID - 4;
    let (updated, changes) = grow(&list, usize::try_from(id - 1).unwrap(), 1);
    surface.set_rows(updated, &changes);
    let layout = rig.frame(&mut surface, VIEW, Duration::ZERO);
    assert_eq!(layout.placeholders, 0);
    pool.run_pending(usize::MAX);
    assert_eq!(rig.prepare.prepared(), [id]);
}

#[test]
fn a_result_for_an_older_revision_is_discarded_and_counted() {
    let mut rig = Rig::new();
    let list = rows(400);
    let (pool, mut surface) = at_middle(&mut rig, &list);
    rig.frame(&mut surface, VIEW, Duration::ZERO);
    let (next, changes) = grow(&list, usize::try_from(MID).unwrap() - 1, 5);
    surface.set_rows(next, &changes);
    pool.run_pending(usize::MAX); // the old revision finishes too late
    rig.frame(&mut surface, VIEW, Duration::ZERO);
    assert_eq!(surface.stats().stale_results, 1);
    assert_eq!(
        surface.stats().prepares_pool,
        rig.prepare.prepared().len() as u64 - 1
    );
    // the new revision is prepared and shown
    settle(&mut rig, &mut surface, &pool, VIEW);
    let log = rig.prepare.log.lock().unwrap().clone();
    assert!(log.iter().any(|&(id, rev, _)| id == MID && rev == 1));
}

#[test]
fn queued_jobs_for_superseded_revisions_and_for_rows_that_left_the_reach_are_dropped() {
    let mut rig = Rig::new();
    let list = rows(2000);
    let (pool, mut surface) = at_middle(&mut rig, &list);
    rig.frame(&mut surface, VIEW, Duration::ZERO);
    let queued = pool.queued();
    assert!(queued > 50);
    // a new revision of a row in view supersedes its job
    let (next, changes) = grow(&list, usize::try_from(MID).unwrap() - 1, 5);
    surface.set_rows(next, &changes);
    rig.frame(&mut surface, VIEW, Duration::ZERO);
    assert_eq!(surface.stats().jobs_dropped, 1);
    assert_eq!(pool.queued(), queued, "replaced by the new revision's job");
    // a far jump drops the jobs of the old reach
    surface.scroll_to(Anchor::Row {
        id: 1500,
        offset: 0.0,
    });
    rig.frame(&mut surface, VIEW, Duration::ZERO);
    assert!(
        surface.stats().jobs_dropped > queued as u64 - 5,
        "{:?}",
        surface.stats()
    );
    pool.run_pending(usize::MAX);
    let log = rig.prepare.log.lock().unwrap().clone();
    assert!(
        log.iter().all(|&(id, rev, _)| !(rev == 0 && id == MID)),
        "the superseded job never ran"
    );
    assert!(
        log.iter().all(|&(id, _, _)| id > 1000),
        "the old reach never ran"
    );
}

/// Records which keys run at once and fails when one runs twice.
struct Probe {
    inner: TextPrepare,
    running: Mutex<HashSet<(u64, u32, u32)>>,
    duplicate: AtomicBool,
    runs: AtomicUsize,
}

impl Prepare for Probe {
    type Row = R;

    fn estimate(&self, row: &R, width: f32) -> f32 {
        self.inner.estimate(row, width)
    }

    fn prepare(&self, row: &R, cx: &mut PrepareCx<'_>) -> Prepared {
        let key = (row.id, row.rev, cx.width.to_bits());
        if !self.running.lock().unwrap().insert(key) {
            self.duplicate.store(true, Ordering::SeqCst);
        }
        std::thread::sleep(Duration::from_micros(150));
        let prepared = self.inner.prepare(row, cx);
        self.running.lock().unwrap().remove(&key);
        self.runs.fetch_add(1, Ordering::SeqCst);
        prepared
    }
}

#[test]
fn no_key_runs_twice_at_once_under_rapid_revision_bumps() {
    let rig = Rig::new();
    let woken = Arc::new(AtomicUsize::new(0));
    let wake = {
        let woken = Arc::clone(&woken);
        Arc::new(move || {
            woken.fetch_add(1, Ordering::SeqCst);
        })
    };
    let pool = rig.thread_pool(4, wake);
    let probe = Arc::new(Probe {
        inner: TextPrepare::new(),
        running: Mutex::new(HashSet::new()),
        duplicate: AtomicBool::new(false),
        runs: AtomicUsize::new(0),
    });
    let mut surface: Surface<TestList, Probe> = Surface::new(Arc::clone(&probe), &pool);
    let mut list = rows(300);
    surface.set_rows(list.clone(), &everything(&list));
    surface.scroll_to(Anchor::Row {
        id: 100,
        offset: 0.0,
    });
    let started = Instant::now();
    let mut frames = 0u64;
    while started.elapsed() < Duration::from_millis(1200) {
        // bump a few rows in view and around it, every frame
        let mut changes = Vec::new();
        let mut rows_vec = (*list.0).clone();
        for k in 0..6usize {
            let at = 95 + (usize::try_from(frames).unwrap() * 7 + k * 5) % 30;
            let old = &rows_vec[at];
            rows_vec[at] = R(Arc::new(TestRow {
                id: old.id,
                rev: old.rev + 1,
                depth: old.depth,
                words: old.words,
            }));
            changes.push(ev_ui::surface::Change {
                old: at..at + 1,
                new: at..at + 1,
            });
        }
        changes.sort_by_key(|c| c.old.start);
        changes.dedup();
        list = TestList(Arc::new(rows_vec));
        surface.set_rows(list.clone(), &changes);
        surface.layout(VIEW, Scale(2.0), Duration::from_micros(300));
        frames += 1;
        std::thread::sleep(Duration::from_micros(200));
    }
    assert!(
        !probe.duplicate.load(Ordering::SeqCst),
        "a key ran twice at once"
    );
    assert!(probe.runs.load(Ordering::SeqCst) > 50, "work ran");
    // quiet down: everything in view ends up ready, with no more frames asked
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let layout = surface.layout(VIEW, Scale(2.0), Duration::from_millis(1));
        if !layout.needs_frame {
            break;
        }
        assert!(Instant::now() < deadline, "the surface never settled");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!probe.duplicate.load(Ordering::SeqCst));
    assert!(
        woken.load(Ordering::SeqCst) > 0,
        "results woke the UI thread"
    );
    drop(surface);
    drop(pool);
}

/// An application builds its surfaces from a context that goes out of
/// scope; the workers must outlive that handle, because the surfaces
/// still queue jobs on them.
#[test]
fn a_surface_keeps_the_workers_running_after_the_pool_handle_is_dropped() {
    let mut rig = Rig::new();
    let list = rows(400);
    let pool = rig.thread_pool(2, Arc::new(|| {}));
    let mut surface = rig.surface(&pool);
    drop(pool);
    surface.set_rows(list.clone(), &everything(&list));
    surface.scroll_to(Anchor::Row {
        id: MID,
        offset: 0.0,
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let layout = rig.frame(&mut surface, VIEW, Duration::ZERO);
        if !layout.needs_frame {
            break;
        }
        assert!(Instant::now() < deadline, "no worker prepared the rows");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(surface.stats().prepares_pool > 0);
    assert_eq!(surface.stats().prepares_inline, 0);
}

#[test]
fn a_warmed_surface_shows_its_rows_prepared_on_the_first_layout() {
    let mut rig = Rig::new();
    let list = rows(400);
    let (pool, mut surface) = at_middle(&mut rig, &list);
    let size = ev_draw::geom::Size::new(VIEW.w, VIEW.h);
    surface.warm(size, Scale(2.0));
    // nothing is drawn or prepared inline; the pool has the jobs
    assert_eq!(surface.stats().prepares_inline, 0);
    let queued = pool.queued();
    assert!(queued > 20, "{queued} jobs");
    // asking again changes nothing: no second walk, no duplicate jobs
    surface.warm(size, Scale(2.0));
    assert_eq!(pool.queued(), queued);
    pool.run_pending(usize::MAX);
    surface.warm(size, Scale(2.0));
    assert!(surface.stats().prepares_pool > 20);
    // the surface comes to the front: no placeholder, no inline prepare
    let layout = rig.frame(&mut surface, VIEW, Duration::from_secs(10));
    assert_eq!(layout.placeholders, 0);
    assert!(layout.rows_in_view.len() > 10);
    assert_eq!(surface.stats().prepares_inline, 0);
    assert!(!layout.needs_frame);
}

#[test]
fn warm_jobs_run_after_the_jobs_of_a_surface_that_is_shown() {
    check_warm_priority(false);
    check_warm_priority(true);
}

fn check_warm_priority(was_shown: bool) {
    let mut rig = Rig::new();
    let list = rows(400);
    let (pool, mut hidden) = at_middle(&mut rig, &list);
    if was_shown {
        rig.frame(&mut hidden, VIEW, Duration::ZERO);
    }
    let size = ev_draw::geom::Size::new(VIEW.w, VIEW.h);
    hidden.warm(size, Scale(2.0));
    assert!(!hidden.needs_warm_pass());
    hidden.reset_index_steps();
    hidden.warm(size, Scale(2.0));
    assert_eq!(hidden.index_steps(), 0);
    let mut shown = rig.surface(&pool);
    shown.set_rows(list.clone(), &everything(&list));
    shown.scroll_to(Anchor::Row {
        id: 20,
        offset: 0.0,
    });
    let layout = rig.frame(&mut shown, VIEW, Duration::ZERO);
    let in_view = layout.rows_in_view.len();
    // the shown surface was queued second, and its rows in view still
    // run first
    pool.run_pending(in_view);
    assert_eq!(
        rig.prepare.prepared(),
        (20..20 + in_view as u64).collect::<Vec<_>>()
    );
}

#[test]
fn showing_a_warm_surface_moves_its_queued_rows_to_the_front() {
    check_foreground_priority(false);
    check_foreground_priority(true);
}

fn check_foreground_priority(was_shown: bool) {
    let mut rig = Rig::new();
    let list = rows(400);
    let (pool, mut surface) = at_middle(&mut rig, &list);
    if was_shown {
        rig.frame(&mut surface, VIEW, Duration::ZERO);
    }
    surface.warm(ev_draw::geom::Size::new(VIEW.w, VIEW.h), Scale(2.0));
    let mut other = rig.surface(&pool);
    other.set_rows(list.clone(), &everything(&list));
    other.scroll_to(Anchor::Row {
        id: 20,
        offset: 0.0,
    });
    let queued_before = pool.queued();
    // shown: the rows in view are queued again at the front, the rest of
    // the reach follows the other surface's
    let layout = rig.frame(&mut surface, VIEW, Duration::ZERO);
    let in_view = layout.rows_in_view.len();
    rig.frame(&mut other, VIEW, Duration::ZERO);
    assert!(pool.queued() > queued_before);
    pool.run_pending(2 * in_view);
    let ran = rig.prepare.prepared();
    // every row of both views ran before any row outside a view
    for id in MID..MID + in_view as u64 {
        assert!(ran.contains(&id), "row {id} of the shown surface");
    }
    for id in 20..20 + in_view as u64 {
        assert!(ran.contains(&id), "row {id} of the other surface");
    }
}

/// A pane squeezed to nothing shows nothing: a slot with an empty clip
/// means "unclipped" to the renderer, which would paint the retained rows
/// outside the pane.
#[test]
fn a_viewport_with_no_area_draws_nothing_and_queues_nothing() {
    let mut rig = Rig::new();
    let list = rows(400);
    let (pool, mut surface) = at_middle(&mut rig, &list);
    // the rows around the anchor are prepared and retained
    settle(&mut rig, &mut surface, &pool, VIEW);
    assert!(surface.stats().chunks_retained > 20);
    let drawn = rig.renderer.resolved().count();
    assert!(drawn > 0);
    for (name, view) in [
        ("no height", Rect { h: 0.0, ..VIEW }),
        ("no width", Rect { w: 0.0, ..VIEW }),
        (
            "neither",
            Rect {
                w: 0.0,
                h: 0.0,
                ..VIEW
            },
        ),
    ] {
        let layout = rig.frame(&mut surface, view, BIG);
        assert!(layout.rows_in_view.is_empty(), "{name}");
        assert_eq!(
            (layout.placeholders, layout.needs_frame),
            (0, false),
            "{name}"
        );
        assert_eq!(rig.frame.slots().len(), 0, "{name}: no slot for a row");
        assert_eq!(rig.renderer.resolved().count(), 0, "{name}: nothing drawn");
        assert_eq!(pool.queued(), 0, "{name}: no job planned");
    }
    // a pane that never had an area plans nothing either
    let mut fresh = rig.surface(&pool);
    fresh.set_rows(list.clone(), &everything(&list));
    rig.frame(&mut fresh, Rect { h: 0.0, ..VIEW }, BIG);
    assert_eq!(pool.queued(), 0);
    assert_eq!(fresh.stats().prepares_inline, 0);
    // and when the pane has its area again, the rows come back
    let layout = settle(&mut rig, &mut surface, &pool, VIEW);
    assert!(layout.rows_in_view.len() > 10);
    assert_eq!(rig.renderer.resolved().count(), drawn);
}

#[test]
fn the_inline_budget_is_respected_with_an_injected_clock() {
    let prepare = TextPrepare {
        step: Duration::from_millis(1),
        ..TextPrepare::new()
    };
    let mut rig = Rig::with(prepare);
    let list = rows(400);
    let (pool, mut surface) = at_middle(&mut rig, &list);
    let layout = rig.frame(&mut surface, VIEW, Duration::from_micros(2500));
    // checked before each prepare: at 0, 1 and 2 ms it runs, at 3 ms it stops
    assert_eq!(surface.stats().prepares_inline, 3);
    assert_eq!(layout.placeholders as usize, layout.rows_in_view.len() - 3);
    assert!(layout.needs_frame && !layout.awaiting_worker);
    // a zero budget prepares nothing inline; a large one prepares the view
    let list2 = rows(400);
    let mut other = rig.surface(&pool);
    other.set_rows(list2.clone(), &everything(&list2));
    other.scroll_to(Anchor::Row {
        id: MID,
        offset: 0.0,
    });
    let layout = rig.frame(&mut other, VIEW, Duration::ZERO);
    assert_eq!(other.stats().prepares_inline, 0);
    assert_eq!(layout.placeholders as usize, layout.rows_in_view.len());
    let layout = rig.frame(&mut other, VIEW, Duration::from_secs(10));
    assert_eq!(layout.placeholders, 0);
    assert!(!layout.needs_frame);
}

#[test]
fn placeholders_appear_exactly_for_unprepared_rows() {
    let mut rig = Rig::new();
    let list = rows(400);
    let (pool, mut surface) = at_middle(&mut rig, &list);
    let layout = rig.frame(&mut surface, VIEW, Duration::ZERO);
    assert_eq!(layout.placeholders as usize, layout.rows_in_view.len());
    assert_eq!(
        rig.frame.mid_instances().len(),
        layout.placeholders as usize
    );
    assert_eq!(rig.frame.slots().len(), layout.rows_in_view.len());
    assert_eq!(rig.frame.back().len(), 0);
    // the pool prepares them; the next frame draws chunks and no placeholder
    pool.run_pending(usize::MAX);
    let layout = rig.frame(&mut surface, VIEW, Duration::ZERO);
    assert_eq!((layout.placeholders, layout.needs_frame), (0, false));
    assert_eq!(rig.frame.mid_instances().len(), 0);
    assert_eq!(rig.frame.back().len(), layout.rows_in_view.len());
}

#[test]
fn a_new_revision_keeps_the_old_chunk_and_height_until_it_arrives() {
    let mut rig = Rig::new();
    let list = rows(60);
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    surface.set_rows(list.clone(), &everything(&list));
    surface.scroll_to(Anchor::Row { id: 1, offset: 0.0 });
    settle(&mut rig, &mut surface, &pool, VIEW);
    let next_top = surface.row_top(6).unwrap();
    let (grown, changes) = grow(&list, 4, 40);
    surface.set_rows(grown.clone(), &changes);
    let layout = rig.frame(&mut surface, VIEW, Duration::ZERO);
    assert_eq!(layout.placeholders, 0, "the old chunk is still drawn");
    assert!(layout.needs_frame && layout.awaiting_worker);
    assert_eq!(surface.row_top(6).unwrap(), next_top, "at the old height");
    pool.run_pending(usize::MAX);
    rig.frame(&mut surface, VIEW, Duration::ZERO);
    let grown_top = surface.row_top(6).unwrap();
    assert!(grown_top > next_top + 20.0, "the new height");
    // even with all the time there is, a row that has a chunk is not
    // prepared on the UI thread: the pool does it
    let inline = surface.stats().prepares_inline;
    let (again, changes) = grow(&grown, 4, 40);
    surface.set_rows(again, &changes);
    let layout = rig.frame(&mut surface, VIEW, BIG);
    assert_eq!(layout.placeholders, 0);
    assert!(layout.needs_frame && layout.awaiting_worker);
    assert_eq!(surface.stats().prepares_inline, inline);
    assert_eq!(surface.row_top(6).unwrap(), grown_top, "at the old height");
    pool.run_pending(usize::MAX);
    let layout = rig.frame(&mut surface, VIEW, BIG);
    assert!(!layout.needs_frame);
    assert!(surface.row_top(6).unwrap() > grown_top + 20.0);
}

#[test]
fn a_row_without_a_chunk_is_prepared_inline_but_a_new_revision_of_one_with_a_chunk_is_not() {
    let mut rig = Rig::new();
    let list = rows(60);
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    surface.set_rows(list.clone(), &everything(&list));
    surface.scroll_to(Anchor::Tail);
    settle(&mut rig, &mut surface, &pool, VIEW);
    let inline = surface.stats().prepares_inline;
    // a stream tick: the tail grows and a row is appended
    let (grown, mut changes) = grow(&list, 59, 10);
    let (next, more) = insert(&grown, 60, vec![row(61, 0)]);
    changes.extend(more);
    surface.set_rows(next, &changes);
    let layout = rig.frame(&mut surface, VIEW, BIG);
    // only the new row, which has nothing to draw, was prepared inline
    assert_eq!(surface.stats().prepares_inline, inline + 1);
    assert_eq!(rig.prepare.prepared().last(), Some(&61));
    assert_eq!(layout.placeholders, 0);
    assert!(layout.needs_frame && layout.awaiting_worker);
}

#[test]
fn a_late_install_during_collapse_expires_the_old_width() {
    use std::sync::mpsc::{Sender, channel};

    const TIMEOUT: Duration = Duration::from_secs(5);
    struct Gated(Sender<Sender<()>>);
    impl Prepare for Gated {
        type Row = R;

        fn estimate(&self, _: &R, _: f32) -> f32 {
            28.0
        }

        fn prepare(&self, _: &R, cx: &mut PrepareCx<'_>) -> Prepared {
            if cx.width > VIEW.w {
                let (release, wait) = channel();
                self.0.send(release).unwrap();
                wait.recv_timeout(TIMEOUT).unwrap();
            }
            Prepared {
                height: 28.0,
                chunk: cx
                    .builder
                    .finish(ev_draw::geom::Size::new(cx.width, 28.0), cx.arena),
            }
        }
    }

    let pool = Rig::new().inline_pool();
    let (started, gate) = channel();
    let mut surface = Surface::new(Arc::new(Gated(started)), &pool);
    surface.fill(rows(1), [], VIEW.w);
    let scale = Scale(2.0);
    let wide = Rect {
        w: VIEW.w + 10.,
        ..VIEW
    };
    surface.layout(VIEW, scale, BIG);
    surface.layout(wide, scale, Duration::ZERO);
    // return to the ready width while the other width is in flight.
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| pool.run_pending(1));
        let resume = gate.recv_timeout(TIMEOUT).unwrap();
        let back = surface.layout(VIEW, scale, Duration::ZERO);
        resume.send(()).unwrap();
        assert_eq!(worker.join().unwrap(), 1);
        assert_eq!(back.placeholders, 0);
    });
    // collapse absorbs the wide chunk but runs no scheduling pass.
    surface.layout(Rect { h: 0., ..wide }, scale, Duration::ZERO);
    assert_eq!(surface.stats().prepares_pool, 1);
    surface.layout(VIEW, scale, Duration::ZERO);
    assert_eq!(pool.queued(), 1);
}

#[test]
fn a_resize_flood_leaves_at_most_one_generation_of_jobs() {
    let mut rig = Rig::new();
    let list = rows(2000);
    let (pool, mut surface) = at_middle(&mut rig, &list);
    rig.frame(&mut surface, VIEW, Duration::ZERO);
    let generation = pool.queued();
    assert!(generation > 100);
    for i in 1..=120u8 {
        let view = Rect {
            w: 400.0 + f32::from(i),
            ..VIEW
        };
        rig.frame(&mut surface, view, Duration::ZERO);
        assert!(
            pool.queued() <= generation + 2,
            "frame {i}: {} queued, one generation is {generation}",
            pool.queued()
        );
    }
    assert!(surface.stats().jobs_dropped >= 119 * (generation as u64 - 5));
    // only the newest width ever runs
    pool.run_pending(usize::MAX);
    let widths: HashSet<u32> = rig
        .prepare
        .log
        .lock()
        .unwrap()
        .iter()
        .map(|e| e.2)
        .collect();
    assert_eq!(widths, HashSet::from([520.0f32.to_bits()]));
}

#[test]
fn a_resize_shows_old_chunks_and_prepares_the_view_first() {
    let mut rig = Rig::new();
    let list = rows(2000);
    let (pool, mut surface) = at_middle(&mut rig, &list);
    let first = settle(&mut rig, &mut surface, &pool, VIEW);
    let prepared_before = rig.prepare.prepared().len();
    let view = Rect { w: 300.0, ..VIEW };
    // no budget: nothing is ready at the new width, yet nothing is blank
    let layout = rig.frame(&mut surface, view, Duration::ZERO);
    assert_eq!(layout.placeholders, 0);
    assert!(layout.needs_frame && layout.awaiting_worker);
    assert_ne!(rig.frame.back().len(), 0);
    assert!(layout.content_height > 0.0 && first.content_height > 0.0);
    // inline within budget re-prepares the rows in view
    let layout = rig.frame(&mut surface, view, Duration::from_secs(10));
    assert!(!layout.needs_frame);
    assert!(surface.stats().prepares_inline >= layout.rows_in_view.len() as u64);
    for row in surface.shown_rows() {
        assert_eq!(row.prepared_width, Some(view.w));
    }
    // rows far from the view were not touched
    pool.run_pending(usize::MAX);
    let log = rig.prepare.log.lock().unwrap().clone();
    let at_new_width: Vec<u64> = log[prepared_before..].iter().map(|e| e.0).collect();
    assert!(
        at_new_width
            .iter()
            .all(|&id| (MID - 60..MID + 160).contains(&id))
    );
    assert!(at_new_width.len() < 400);
}

#[test]
fn real_threads_prepare_a_cold_scroll_without_blocking_the_ui_thread() {
    let mut rig = Rig::new();
    let woken = Arc::new(AtomicUsize::new(0));
    let wake = {
        let woken = Arc::clone(&woken);
        Arc::new(move || {
            woken.fetch_add(1, Ordering::SeqCst);
        })
    };
    let pool = rig.thread_pool(4, wake);
    let mut surface = rig.surface(&pool);
    let list = rows(5000);
    surface.set_rows(list.clone(), &everything(&list));
    surface.scroll_to(Anchor::Row { id: 1, offset: 0.0 });
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut cold_frames = 0;
    for _ in 0..40 {
        surface.scroll_by(1500.0);
        let layout = rig.frame(&mut surface, VIEW, Duration::ZERO);
        cold_frames += u32::from(layout.placeholders > 0);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(cold_frames > 0, "a zero budget shows placeholders at first");
    loop {
        let layout = rig.frame(&mut surface, VIEW, Duration::ZERO);
        if layout.placeholders == 0 && !layout.needs_frame {
            break;
        }
        assert!(Instant::now() < deadline, "workers never finished");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(surface.stats().prepares_pool > 0);
    assert_eq!(surface.stats().prepares_inline, 0);
    assert!(woken.load(Ordering::SeqCst) > 0);
}

#[test]
fn width_scale_and_atlas_changes_requeue_ready_neighbors() {
    let view = Rect::new(0.0, 0.0, 2000.0, LINE + 2.0 * PAD);
    for (width, scale, reset) in [
        (1900.0, 2.0, false),
        (view.w, 1.5, false),
        (view.w, 2.0, true),
    ] {
        let atlas = ev_draw::atlas::Atlas::with_page_limit(512, 1);
        let mut rig = Rig::with_atlas(TextPrepare::new(), atlas.clone());
        let (pool, mut surface) = at_middle(&mut rig, &rows(500));
        surface.set_reach(2., 2., 2.);
        settle(&mut rig, &mut surface, &pool, view);
        rig.prepare.log.lock().unwrap().clear();

        // zero budget keeps inline installs from invalidating the ready span.
        if reset {
            bump_epoch(&atlas);
        }
        surface.layout(Rect { w: width, ..view }, Scale(scale), Duration::ZERO);
        pool.run_pending(usize::MAX);
        assert_eq!(
            rig.prepare.prepared(),
            [MID, MID + 1, MID - 1, MID + 2, MID - 2],
            "width {width}, scale {scale}, atlas reset {reset}"
        );
    }
}

#[test]
fn rows_with_chunks_from_an_old_atlas_epoch_are_prepared_again_in_view_first() {
    let atlas = ev_draw::atlas::Atlas::with_page_limit(512, 1);
    let mut rig = Rig::with_atlas(TextPrepare::new(), atlas.clone());
    let list = rows(60);
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    surface.set_rows(list.clone(), &everything(&list));
    let steady = settle(&mut rig, &mut surface, &pool, VIEW);
    assert!(!steady.needs_frame);
    let before = rig.prepare.prepared().len();
    let inline = surface.stats().prepares_inline;
    // nothing changed, so a layout does nothing
    rig.frame(&mut surface, VIEW, BIG);
    assert_eq!(rig.prepare.prepared().len(), before);

    bump_epoch(&atlas);
    let layout = rig.frame(&mut surface, VIEW, BIG);
    let after = rig.prepare.prepared();
    // the rows in view were built again on this thread, before anything
    // was left to the pool
    let in_view = layout.rows_in_view.len();
    assert_eq!(after.len() - before, in_view, "exactly the rows in view");
    let view_ids: Vec<u64> = layout.rows_in_view.clone().map(|i| i as u64 + 1).collect();
    assert_eq!(after[before..], view_ids[..]);
    assert_eq!(surface.stats().prepares_inline - inline, in_view as u64);
    // and the rest follows through the pool until nothing is stale
    let done = settle(&mut rig, &mut surface, &pool, VIEW);
    assert!(!done.needs_frame);
    assert!(
        rig.prepare.prepared().len() > after.len(),
        "rows near the view too"
    );
}
