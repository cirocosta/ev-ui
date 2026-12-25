//! A steady frame allocates nothing, and neither does a scroll frame over
//! prepared rows. `set_rows` with a small change allocates a constant, not
//! something proportional to the list. The counting allocator counts per
//! thread, so each test sees only its own allocations.
//!
//! This is its own test target, not a module of the combined binary: it
//! installs a global allocator that counts allocations, which no other
//! test may share.

#[path = "ui/surface_support/mod.rs"]
mod common;

use std::time::Duration;

use common::*;
use ev_gauge::alloc::{Counting, thread_counts};
use ev_ui::surface::{Anchor, Change};

#[global_allocator]
static ALLOC: Counting = Counting;

fn counted<R>(work: impl FnOnce() -> R) -> (u64, u64, R) {
    let (allocs, bytes) = thread_counts();
    let value = work();
    let (after, bytes_after) = thread_counts();
    (after - allocs, bytes_after - bytes, value)
}

#[test]
fn painting_prepared_rows_reserves_frame_tables_as_one_batch() {
    use ev_draw::color::Rgba;
    use ev_draw::frame::Frame;
    use ev_draw::geom::{Rect, Scale, Size};

    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    let list = rows(80);
    surface.set_rows(list.clone(), &everything(&list));
    surface.scroll_to(Anchor::Row { id: 1, offset: 0.0 });
    let view = Rect::new(0.0, 0.0, 400.0, 1250.0);
    let layout = settle(&mut rig, &mut surface, &pool, view);
    assert_eq!(layout.placeholders, 0);
    let mut frame = Frame::new();
    frame.begin(Size::new(view.w, view.h), Scale(2.0), Rgba::TRANSPARENT);
    let (allocs, bytes, ()) = counted(|| surface.paint(&mut frame));
    assert!(
        frame.slots().len() >= 24,
        "only {} slots",
        frame.slots().len()
    );
    assert!(
        allocs <= 4 && bytes <= 5 * 1024,
        "painting allocated {allocs} times, {bytes} bytes"
    );

    // A narrow clip must not reserve for the other 33 rows, nor do
    // unnecessary work when the same small frame is drawn again.
    let mut clipped = Frame::new();
    let clip = Rect::new(view.x, view.y, view.w, 1.0);
    let mut paint_clipped = || {
        clipped.begin(Size::new(view.w, view.h), Scale(2.0), Rgba::TRANSPARENT);
        counted(|| surface.paint_clipped(&mut clipped, clip))
    };
    let (allocs, bytes, ()) = paint_clipped();
    assert!(
        allocs <= 4 && bytes <= 1024,
        "{allocs} allocations, {bytes} bytes"
    );
    let (allocs, bytes, ()) = paint_clipped();
    assert_eq!((allocs, bytes), (0, 0));
    assert_eq!(clipped.slots().len(), 1);
}

#[test]
fn a_steady_frame_allocates_nothing() {
    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    let list = rows(5000);
    surface.set_rows(list.clone(), &everything(&list));
    surface.scroll_to(Anchor::Row {
        id: 2500,
        offset: 10.0,
    });
    let layout = settle(&mut rig, &mut surface, &pool, VIEW);
    assert!(layout.rows_in_view.len() > 10);
    // warm every buffer, the sweep's visit of the chunks included
    for _ in 0..400 {
        rig.frame(&mut surface, VIEW, Duration::ZERO);
    }
    let (count, bytes, ()) = counted(|| {
        for _ in 0..200 {
            let layout = rig.frame(&mut surface, VIEW, Duration::ZERO);
            assert!(!layout.needs_frame);
        }
    });
    assert_eq!((count, bytes), (0, 0), "steady frames");
    assert!(rig.renderer.resolved().count() > 100);
}

#[test]
fn a_scroll_frame_over_prepared_rows_allocates_nothing() {
    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    // a list that fits its reach: every row gets prepared
    surface.set_reach(1000.0, 1000.0, 1000.0);
    let list = rows(400);
    surface.set_rows(list.clone(), &everything(&list));
    surface.scroll_to(Anchor::Row { id: 1, offset: 0.0 });
    settle(&mut rig, &mut surface, &pool, VIEW);
    assert_eq!(surface.stats().chunks_retained, 400);
    // warm the buffers for a frame that scrolls both ways
    for _ in 0..30 {
        surface.scroll_by(40.0);
        rig.frame(&mut surface, VIEW, Duration::ZERO);
    }
    for _ in 0..30 {
        surface.scroll_by(-40.0);
        rig.frame(&mut surface, VIEW, Duration::ZERO);
    }
    let (count, bytes, ()) = counted(|| {
        for step in 0..300 {
            surface.scroll_by(if step < 150 { 40.0 } else { -40.0 });
            let layout = rig.frame(&mut surface, VIEW, Duration::ZERO);
            assert_eq!(layout.placeholders, 0);
        }
    });
    assert_eq!((count, bytes), (0, 0), "scroll frames");
}

/// Scheduling jobs, absorbing their results and retiring chunks happen on
/// the UI thread's side of the pool: none of it may allocate once the
/// queue and the maps have grown to the working size.
#[test]
fn scrolling_over_unprepared_rows_allocates_nothing_while_the_pool_prepares() {
    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    let list = rows(20_000);
    surface.set_rows(list.clone(), &everything(&list));
    surface.scroll_to(Anchor::Row { id: 1, offset: 0.0 });
    settle(&mut rig, &mut surface, &pool, VIEW);
    let step = |rig: &mut Rig, surface: &mut TestSurface| {
        surface.scroll_by(35.0);
        let (count, _, _) = counted(|| rig.frame(surface, VIEW, Duration::ZERO));
        // the workers' side, outside the count
        pool.run_pending(usize::MAX);
        count
    };
    // far enough that the retention sweep frees chunks, which warms the
    // buffers of the spent chunks
    for _ in 0..900 {
        step(&mut rig, &mut surface);
    }
    let mut allocating = Vec::new();
    for n in 0..900 {
        if step(&mut rig, &mut surface) > 0 {
            allocating.push(n);
        }
    }
    assert!(surface.stats().prepares_pool > 500, "the pool did the work");
    assert!(
        allocating.is_empty(),
        "frames that allocated: {allocating:?}"
    );
}

#[test]
fn set_rows_with_a_small_change_allocates_nothing_proportional_to_the_list() {
    let measure = |n: usize| {
        let mut rig = Rig::new();
        let pool = rig.inline_pool();
        let mut surface = rig.surface(&pool);
        let list = rows(n);
        surface.set_rows(list.clone(), &everything(&list));
        surface.scroll_to(Anchor::Row {
            id: 500,
            offset: 0.0,
        });
        settle(&mut rig, &mut surface, &pool, VIEW);
        // a revision bump and one insertion, built outside the count
        let (grown, _) = grow(&list, 700, 3);
        let (next, _) = insert(&grown, 100, vec![row(1_000_000, 0)]);
        let changes = [
            Change {
                old: 100..100,
                new: 100..101,
            },
            Change {
                old: 700..701,
                new: 701..702,
            },
        ];
        let (count, bytes, ()) = counted(|| surface.set_rows(next, &changes));
        (count, bytes)
    };
    // an insertion grows the buffers of one index chunk: a few KiB, whatever n is
    let sizes = [1_000, 30_000, 300_000].map(measure);
    for (n, (count, bytes)) in [1_000, 30_000, 300_000].iter().zip(sizes) {
        assert!(
            bytes <= 32 * 1024,
            "{bytes} bytes in {count} allocations for {n} rows"
        );
        assert!(count <= 40, "{count} allocations for {n} rows");
    }
}

/// A stream tick: the row at the tail gets a new revision, and every few
/// ticks a row is appended. The index grows by a chunk every so many
/// rows; nothing else may allocate.
#[test]
fn a_stream_tick_allocates_only_when_the_index_splits_a_chunk() {
    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    let mut list = rows(2_000);
    surface.set_rows(list.clone(), &everything(&list));
    surface.scroll_to(Anchor::Tail);
    settle(&mut rig, &mut surface, &pool, VIEW);
    let tick = |list: &mut TestList, surface: &mut TestSurface, n: u64| {
        let len = list.len();
        let (grown, mut changes) = grow(list, len - 1, 2);
        let next = if n.is_multiple_of(4) {
            let (next, more) = insert(&grown, len, vec![row(10_000 + n, 0)]);
            changes.extend(more);
            next
        } else {
            grown
        };
        *list = next.clone();
        let (count, _, ()) = counted(|| surface.set_rows(next, &changes));
        count
    };
    for n in 1..400 {
        tick(&mut list, &mut surface, n);
        rig.frame(&mut surface, VIEW, Duration::ZERO);
        pool.run_pending(usize::MAX);
    }
    let mut counts = Vec::new();
    for n in 400..1_400 {
        counts.push(tick(&mut list, &mut surface, n));
        rig.frame(&mut surface, VIEW, Duration::ZERO);
        pool.run_pending(usize::MAX);
    }
    let busy = counts.iter().filter(|&&c| c > 0).count();
    // a chunk grows its buffers or splits once per few dozen appended
    // rows, and 250 rows were appended: about one tick in 64
    assert!(busy <= 16, "{busy} of 1000 ticks allocated");
    let most = counts.iter().max();
    assert!(most <= Some(&8), "{most:?} allocations in one tick");
}

#[test]
fn first_dense_view_does_not_grow_the_presented_table_repeatedly() {
    use ev_draw::geom::{Rect, Scale};
    use std::sync::Arc;
    let mut rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    surface.set_reach(1000.0, 1000.0, 1000.0);
    let list = TestList(Arc::new(
        (1..=80)
            .map(|id| {
                R(Arc::new(TestRow {
                    id,
                    rev: 0,
                    depth: 0,
                    words: if id <= 4 { 800 } else { 1 },
                }))
            })
            .collect(),
    ));
    let viewport = Rect { h: 1250.0, ..VIEW };
    surface.set_rows(list.clone(), &everything(&list));
    surface.scroll_to(Anchor::Row { id: 1, offset: 0.0 });
    let first = settle(&mut rig, &mut surface, &pool, viewport);
    assert!(first.visible_rows < 8, "{first:?}");
    assert_eq!(surface.stats().chunks_retained, 80);
    for _ in 0..4 {
        rig.frame(&mut surface, viewport, Duration::ZERO);
    }
    let go = |surface: &mut TestSurface, id| {
        surface.scroll_to(Anchor::Row { id, offset: 0.0 });
        counted(|| surface.layout(viewport, Scale(2.0), Duration::ZERO))
    };
    let (allocs, bytes, dense) = go(&mut surface, 5);
    assert!(dense.visible_rows >= 40, "{dense:?}");
    assert_eq!(dense.placeholders, 0);
    // The pick table can still grow, but the presented table knows the
    // complete selection before it starts pushing. The old implementation
    // grew it four times (8 allocations, 10,560 bytes total here).
    assert!(
        allocs <= 5 && bytes <= 7 * 1024,
        "first dense view: {allocs} allocations, {bytes} bytes"
    );
    let (allocs2, bytes2, _) = go(&mut surface, 1);
    assert!(
        allocs2 <= 1 && bytes2 <= 3 * 1024,
        "spare presentation: {allocs2} allocations, {bytes2} bytes"
    );
    let (allocs3, bytes3, _) = go(&mut surface, 5);
    assert_eq!((allocs3, bytes3), (0, 0), "already warmed dense view");
}

mod alternating_density {
    use super::*;
    use ev_draw::chunk::{Chunk, ChunkBuilder};
    use ev_draw::color::{Paint, Palette, Rgba};
    use ev_draw::frame::{Frame, Slot};
    use ev_draw::geom::{Point, Rect, Scale, Size};
    use ev_draw::instance::Instance;
    use ev_draw::render::{Drawn, Renderer};
    use ev_ui::surface::{Prepare, PrepareCx, Prepared, Surface};
    use std::sync::Arc;

    struct Density;
    impl Prepare for Density {
        type Row = R;
        fn estimate(&self, _: &R, _: f32) -> f32 {
            32.0
        }
        fn prepare(&self, row: &R, cx: &mut PrepareCx<'_>) -> Prepared {
            let height = if row.id == 17 && row.rev == 1 {
                16.0
            } else {
                32.0
            };
            cx.builder.back(Instance::quad(
                Rect::new(0.0, 0.0, cx.width, height),
                Paint::indexed(1),
            ));
            cx.builder.fore(Instance::quad(
                Rect::new(1.0, 1.0, 2.0, height - 2.0),
                Paint::indexed(2),
            ));
            Prepared {
                height,
                chunk: cx.builder.finish(Size::new(cx.width, height), cx.arena),
            }
        }
    }
    const VIEWPORT: Rect = Rect::new(0.0, 0.0, 400.0, 512.0);
    type DensitySurface = Surface<TestList, Density>;

    fn paint(frame: &mut Frame, surface: &DensitySurface, filler: &Chunk) {
        // Fixed other-pane drawing workload uses equally many retained
        // back/fore spans/owners, not merely extra empty table entries.
        frame.begin(
            Size::new(VIEWPORT.w, VIEWPORT.h),
            Scale(2.0),
            Rgba::TRANSPARENT,
        );
        for at in 0u16..16 {
            let slot = frame.slot(Slot::new(Point::new(f32::from(at), 0.0), VIEWPORT, 1.0));
            frame.draw(filler, slot);
        }
        surface.paint(frame);
    }

    type Presentation = (Vec<(u64, Rect)>, Vec<Drawn>);
    fn arm(delay: bool) -> Vec<Presentation> {
        let mut rig = Rig::new();
        let pool = rig.inline_pool();
        let mut surface = Surface::new(Arc::new(Density), &pool);
        surface.set_reach(1000.0, 1000.0, 1000.0);
        let list = rows(64);
        surface.set_rows(list.clone(), &everything(&list));
        let mut builder = ChunkBuilder::new();
        builder.back(Instance::quad(
            Rect::new(0.0, 0.0, 1.0, 1.0),
            Paint::indexed(1),
        ));
        builder.fore(Instance::quad(
            Rect::new(0.0, 0.0, 1.0, 1.0),
            Paint::indexed(2),
        ));
        let filler = builder.finish(Size::new(1.0, 1.0), &rig.arena);
        surface.scroll_to(Anchor::Row { id: 1, offset: 0.0 });
        for _ in 0..16 {
            surface.layout(VIEWPORT, Scale(2.0), Duration::ZERO);
            pool.run_pending(usize::MAX);
        }
        assert_eq!(surface.stats().chunks_retained, 64);
        assert_eq!(pool.queued(), 0);
        let mut frames = [Frame::new(), Frame::new()];
        // Warm both real presentation tables and both accepted-frame buffers.
        for (n, id) in [1, 17, 17, 1, 1, 17, 17, 1].into_iter().enumerate() {
            surface.scroll_to(Anchor::Row { id, offset: 0.0 });
            let layout = surface.layout(VIEWPORT, Scale(2.0), Duration::ZERO);
            assert_eq!((layout.visible_rows, layout.placeholders), (16, 0));
            let frame = &mut frames[n % 2];
            paint(frame, &surface, &filler);
            assert_eq!(
                (frame.slots().len(), frame.back().len(), frame.fore().len()),
                (32, 32, 32)
            );
            assert!(!rig.renderer.render(frame, &Palette::default()).skipped);
        }
        // Update just one row, keeping its old prepared height/chunk until
        // the actual revise job arrives from the inline pool.
        let (next, changes) = grow(&list, 16, 1);
        surface.set_rows(next, &changes);
        let mut result = Vec::new();
        for (n, id) in [17, 1, 17, 1, 17, 17, 1, 1, 1, 17, 17, 1, 1, 17, 17, 1]
            .into_iter()
            .enumerate()
        {
            if !delay || n >= 4 {
                pool.run_pending(usize::MAX);
            }
            surface.scroll_to(Anchor::Row { id, offset: 0.0 });
            let (la, lb, layout) = counted(|| surface.layout(VIEWPORT, Scale(2.0), Duration::ZERO));
            let frame = &mut frames[n % 2];
            let (pa, pb, ()) = counted(|| paint(frame, &surface, &filler));
            assert_eq!(layout.placeholders, 0);
            let first_dense = if delay { 4 } else { 2 };
            let rows = if id == 17 && n >= first_dense { 17 } else { 16 };
            assert_eq!(layout.visible_rows, rows, "delay={delay} step={n}");
            let slots = 16 + usize::try_from(rows).unwrap();
            assert_eq!(
                (frame.slots().len(), frame.back().len(), frame.fore().len()),
                (slots, slots, slots)
            );
            // Steps 4/5 have submitted the denser view to both frame
            // builders; subsequent replay must not lose that capacity.
            if n >= 8 {
                assert_eq!((la, lb, pa, pb), (0, 0, 0, 0), "delay={delay} step={n}");
            }
            assert!(!rig.renderer.render(frame, &Palette::default()).skipped);
            if n >= 8 {
                result.push((
                    surface.shown_rows().map(|row| (row.id, row.rect)).collect(),
                    rig.renderer.resolved_all(),
                ));
            }
        }
        result
    }
    #[test]
    fn alternating_frames_keep_capacity_after_delayed_density_growth() {
        assert_eq!(arm(false), arm(true));
    }
}
