//! a retained sublayer can span several blocks without changing paint order.

use std::sync::Arc;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::chunk::ChunkBuilder;
use ev_draw::color::{Paint, Palette, Rgba};
use ev_draw::frame::{Frame, Slot};
use ev_draw::geom::{Point, Rect, Scale, Size};
use ev_draw::image::{ImageDraw, ImageKey, ImageStore};
use ev_draw::instance::Instance;
use ev_draw::render::{Drawn, NullRenderer, Renderer};
use ev_gauge::alloc::{Counting, thread_counts};

#[global_allocator]
static ALLOC: Counting = Counting;

const SIZE: Size = Size::new(24.0, 24.0);

fn quad(i: u8) -> Instance {
    Instance::quad(
        Rect::new(0.0, f32::from(i % 12), 16.0, 3.0),
        Paint::indexed(i),
    )
}

fn scene(capacity: u32, back: u8, fore: u8) -> Vec<Drawn> {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), capacity);
    let store = ImageStore::new();
    let image = ImageKey(8);
    store.insert_rgba(image, 1, 1, vec![255; 4]).unwrap();
    let mut renderer = NullRenderer::new(arena.clone(), heap, Atlas::default()).with_images(store);

    let mut builder = ChunkBuilder::new();
    for i in 0..back {
        builder.back(quad(i));
    }
    builder.image(ImageDraw::new(Rect::new(1.0, 2.0, 9.0, 9.0), image));
    for i in 0..fore {
        builder.fore(quad(32 + i));
    }
    let chunk = builder.finish(SIZE, &arena);
    assert_eq!(chunk.instance_count(), u32::from(back + fore));
    let runs = |n: u8| u32::from(n).div_ceil(capacity) as usize;
    assert_eq!(chunk.back_ranges().len(), runs(back));
    assert_eq!(chunk.fore_ranges().len(), runs(fore));
    assert_eq!(
        chunk.back_ranges().map(|r| r.len).sum::<u32>(),
        u32::from(back)
    );
    assert_eq!(
        chunk.fore_ranges().map(|r| r.len).sum::<u32>(),
        u32::from(fore)
    );
    builder.back(quad(80));
    builder.fore(quad(81));
    let small = builder.finish(SIZE, &arena);

    let mut frame = Frame::new();
    frame.begin(SIZE, Scale(1.0), Rgba::TRANSPARENT);
    let full = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
    let clip = Rect::new(1.0, 2.0, 12.0, 7.0);
    let slot = frame.slot(Slot::new(Point::default(), clip, 0.75));
    frame.draw(&chunk, slot);
    frame.draw(&small, full);
    frame.mid(quad(82), slot);
    frame.over(quad(83), slot);
    frame.layer();
    frame.draw_spans(&chunk, full);
    let stats = renderer.render(&frame, &Palette::default());
    assert_eq!(stats.images, 1);
    assert_eq!(stats.instances, 2 * chunk.instance_count() + 4);
    assert!(!stats.index_list_reused);

    frame.slot_mut(slot).offset = [0.0, -3.0];
    let moved = renderer.render(&frame, &Palette::default());
    assert!(moved.index_list_reused);
    assert_eq!(moved.index_bytes, 2 * 8);
    renderer.resolved_all()
}

#[test]
fn split_sublayers_match_contiguous_draws() {
    for (back, fore) in [
        (3, 3),
        (4, 4),
        (5, 5),
        (11, 13),
        (1, 25),
        (25, 1),
        (0, 9),
        (9, 0),
    ] {
        assert_eq!(
            scene(4, back, fore),
            scene(64, back, fore),
            "{back} back, {fore} fore"
        );
    }
}

#[test]
fn recycled_split_boxes_keep_old_draws_intact_and_get_fresh_leases() {
    for same_arena in [true, false] {
        let heap = Arc::new(HeapBlocks::new());
        let arena = Arena::new(heap.clone(), 4);
        let mut renderer = NullRenderer::new(arena.clone(), heap, Atlas::default());
        let next_heap = Arc::new(HeapBlocks::new());
        let next = if same_arena {
            arena.clone()
        } else {
            Arena::new(next_heap.clone(), 4)
        };
        let mut next_renderer =
            (!same_arena).then(|| NullRenderer::new(next.clone(), next_heap, Atlas::default()));
        let palette = Palette::default();
        // reserve blocks, owners and the release queue for both generations.
        let mut warm = ChunkBuilder::new();
        for _ in 0..32 {
            warm.back(quad(99));
        }
        drop(warm.finish(SIZE, &next));
        for _ in 0..2 {
            next_renderer
                .as_mut()
                .unwrap_or(&mut renderer)
                .render(&Frame::new(), &palette);
        }
        let mut builder = ChunkBuilder::new();
        let place = |b: &mut ChunkBuilder, start: u8| {
            for i in 0..8 {
                b.back(quad(start + i));
                b.fore(quad(start + 8 + i));
            }
        };
        place(&mut builder, 0);
        let old = builder.finish(SIZE, &arena);
        let mut first = Frame::new();
        let slot = first.slot(Slot::default());
        first.draw(&old, slot);
        place(&mut builder, 16);
        let before = thread_counts();
        let new = builder.finish_reusing(SIZE, &next, Some(old));
        assert_eq!(thread_counts(), before, "same arena = {same_arena}");
        assert_eq!(arena.stats().pending, 16);
        assert!(!renderer.render(&first, &palette).skipped);
        assert!(renderer.resolved().map(|(i, _)| i).eq((0..16).map(quad)));

        let mut second = Frame::new();
        let slot = second.slot(Slot::default());
        second.draw(&new, slot);
        // changing the number of runs also retires the old owner normally.
        builder.fore(quad(32));
        let small = builder.finish_reusing(SIZE, &next, Some(new));
        assert_eq!(small.instance_count(), 1);
        assert_eq!(small.back_ranges().len(), 0);
        let renderer = next_renderer.as_mut().unwrap_or(&mut renderer);
        assert!(!renderer.render(&second, &palette).skipped);
        assert!(renderer.resolved().map(|(i, _)| i).eq((16..32).map(quad)));
    }
}

#[test]
fn all_runs_survive_until_their_last_frame_completes() {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 4);
    let mut renderer = NullRenderer::new(arena.clone(), heap, Atlas::default());
    let mut builder = ChunkBuilder::new();
    for i in 0..11 {
        builder.back(quad(i));
        builder.fore(quad(i + 11));
    }
    let chunk = builder.finish(SIZE, &arena);
    let mut frame = Frame::new();
    frame.begin(SIZE, Scale(1.0), Rgba::TRANSPARENT);
    let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
    frame.draw(&chunk, slot);
    drop(chunk);
    assert_eq!(arena.stats().pending, 22);
    let _other = arena.upload(&[quad(99); 4]);
    renderer.render(&frame, &Palette::default());
    assert_eq!(arena.stats().pending, 22);
    assert!(renderer.resolved().map(|(i, _)| i).eq((0..22).map(quad)));

    frame.begin(SIZE, Scale(1.0), Rgba::TRANSPARENT);
    renderer.render(&frame, &Palette::default());
    assert_eq!(arena.stats().pending, 0);
    assert_eq!(arena.stats().live, 4);
    let blocks = arena.stats().blocks;
    let _reused: Vec<_> = (0..6).map(|_| arena.upload(&[quad(99); 4])).collect();
    assert_eq!(arena.stats().blocks, blocks);
}

#[test]
fn row_batch_preserves_split_ranges_images_and_placeholders() {
    let arena = Arena::new(Arc::new(HeapBlocks::new()), 4);
    let mut builder = ChunkBuilder::new();
    for i in 0..9 {
        builder.back(quad(i));
    }
    for i in 0..13 {
        builder.fore(quad(i));
    }
    builder.image(ImageDraw::new(Rect::new(1.0, 2.0, 9.0, 9.0), ImageKey(8)));
    let chunk = builder.finish(SIZE, &arena);
    assert!(chunk.back_ranges().len() > 1 && chunk.fore_ranges().len() > 1);
    let mut rows = [Some(&chunk); 34];
    rows[1] = None;
    rows[17] = None;
    let paint = |frame: &mut Frame| {
        for (i, row) in rows.into_iter().enumerate() {
            let offset = u16::try_from(i).unwrap();
            let slot = frame.slot(Slot::new(
                Point::new(0.0, f32::from(offset)),
                Rect::default(),
                1.0,
            ));
            if let Some(chunk) = row {
                frame.draw(chunk, slot);
            } else {
                frame.mid(quad(0), slot);
            }
        }
    };
    let mut baseline = Frame::new();
    baseline.begin(SIZE, Scale(1.0), Rgba::TRANSPARENT);
    paint(&mut baseline);

    let mut batch = Frame::new();
    batch.begin(SIZE, Scale(1.0), Rgba::TRANSPARENT);
    let before = thread_counts().0;
    batch.reserve_row_batch(rows.len(), rows.into_iter());
    paint(&mut batch);
    let allocations = thread_counts().0 - before;
    assert!(allocations <= 6, "{allocations} allocations");
    assert!(batch.same_draws(&baseline));

    batch.begin(SIZE, Scale(1.0), Rgba::TRANSPARENT);
    let before = thread_counts().0;
    batch.reserve_row_batch(
        rows.len(),
        std::iter::from_fn(|| -> Option<Option<&ev_draw::chunk::Chunk>> {
            panic!("the warm slot table should not visit the rows")
        }),
    );
    paint(&mut batch);
    assert_eq!(thread_counts().0, before);
    assert!(batch.same_draws(&baseline));
}

#[test]
fn batches_of_one_placeholder_leave_unused_tables_empty() {
    let paint = |reserve: bool| {
        let mut frame = Frame::new();
        frame.begin(SIZE, Scale(1.0), Rgba::TRANSPARENT);
        let before = thread_counts();
        for _ in 0..128 {
            if reserve {
                frame.reserve_row_batch(1, std::iter::once(None));
            }
            let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
            frame.mid(quad(0), slot);
        }
        let after = thread_counts();
        ((after.0 - before.0, after.1 - before.1), frame)
    };
    let (baseline, old) = paint(false);
    let (batched, new) = paint(true);
    assert_eq!(
        batched, baseline,
        "small placeholder batches must not reserve unused tables"
    );
    assert!(new.same_draws(&old));
}

#[test]
fn row_batch_keeps_bulk_image_reservation_at_its_existing_size() {
    let arena = Arena::new(Arc::new(HeapBlocks::new()), 4);
    let mut builder = ChunkBuilder::new();
    for _ in 0..33 {
        builder.image(ImageDraw::new(Rect::new(1.0, 2.0, 9.0, 9.0), ImageKey(8)));
    }
    let chunk = builder.finish(SIZE, &arena);
    let draw = |reserve: bool| {
        let mut frame = Frame::new();
        frame.begin(SIZE, Scale(1.0), Rgba::TRANSPARENT);
        let before = thread_counts();
        if reserve {
            frame.reserve_row_batch(1, std::iter::once(Some(&chunk)));
        }
        let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
        frame.draw(&chunk, slot);
        let after = thread_counts();
        ((after.0 - before.0, after.1 - before.1), frame)
    };
    let (baseline, old) = draw(false);
    let (batched, new) = draw(true);
    assert_eq!(
        batched, baseline,
        "a bulk image append already reserves once"
    );
    assert!(new.same_draws(&old));
}
