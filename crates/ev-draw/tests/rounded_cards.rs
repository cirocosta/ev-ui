//! large card fills keep their original geometry for marks, hits and other scales.

use std::sync::Arc;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::GlyphSlot;
use ev_draw::chunk::{ChunkBuilder, Mark, MarkKind, set_trace};
use ev_draw::color::{Paint, Rgba};
use ev_draw::frame::{Frame, Slot, SlotId};
use ev_draw::geom::{Point, Rect, Scale, Size};
use ev_draw::instance::Instance;

const SIZE: Size = Size::new(1512.0, 982.0);

fn card() -> Instance {
    Instance::quad(Rect::new(4.25, 2.5, 1200.0, 110.0), Paint::indexed(7)).radius(6.0)
}

#[test]
fn a_split_preserves_the_box_and_draws_three_pieces_in_place() {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 32);
    set_trace(true);
    let mut builder = ChunkBuilder::new();
    set_trace(false);
    let original = card();
    let plain = original.radius(0.0);
    builder.back(plain);
    let mark = builder.back_len();
    builder.back(plain);
    builder.shift(1.5);
    builder.back_at(mark, [original]);
    builder.hit(original.rect(), 42);
    assert_eq!(builder.back_len(), 3);
    let chunk = builder.finish_at_scale(SIZE, &arena, Scale(1.5));
    let rect = original.rect().translate(0.0, 1.5);
    assert_eq!(chunk.marks().len(), 3);
    assert_eq!(
        chunk.marks()[2],
        Mark {
            kind: MarkKind::Box,
            rect
        }
    );
    assert_eq!(chunk.hit_rect(42), Some(rect));
    assert_eq!(chunk.hit(Point::new(10.0, 60.0)), Some(42));
    assert_eq!(chunk.instance_count(), 5);
    let back = heap.read(chunk.back());
    assert_eq!(back[0], plain);
    assert_eq!(back[4], plain);
    let (top, middle, bottom) = (back[1], back[2], back[3]);
    assert_eq!((top.end_radius(true), top.end_radius(false)), (6.0, 0.0));
    assert_eq!(middle.corner_radius(), 0.0);
    assert_eq!(
        (bottom.end_radius(true), bottom.end_radius(false)),
        (0.0, 6.0)
    );
    assert_eq!(top.rect().y, rect.y);
    assert_eq!(top.rect().max().y, middle.rect().y);
    assert_eq!(middle.rect().max().y, bottom.rect().y);
    assert_eq!(bottom.rect().max().y, rect.max().y);
    for piece in [top, middle, bottom] {
        assert_eq!(piece.fill_paint(), original.fill_paint());
        assert_eq!(piece.rect().x, rect.x);
        assert_eq!(piece.rect().w, rect.w);
    }
    assert_eq!(chunk.instance_bytes(), arena.stats().live * 32);
    builder.back(original);
    let next = builder.finish(SIZE, &arena);
    assert_eq!(heap.read(next.back()), [original]);
}

#[test]
fn other_scales_and_off_grid_clips_select_the_original_background() {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 4);
    let mut builder = ChunkBuilder::new();
    builder.back(card());
    let chunk = builder.finish_at_scale(SIZE, &arena, Scale(2.0));
    let mut frame = Frame::new();
    let mut original_signature = None;
    for (scale, clip, count) in [
        (2.0, Rect::default(), 3),
        (1.5, Rect::default(), 1),
        (1.3, Rect::default(), 1),
        (2.0, Rect::new(0.0, 3.1, 500.0, 120.0), 1),
        (2.0, Rect::default(), 3),
    ] {
        frame.begin(SIZE, Scale(scale), Rgba::TRANSPARENT);
        let slot = frame.slot(Slot::new(Point::default(), clip, 1.0));
        frame.draw(&chunk, slot);
        let range = frame.back()[0].range;
        assert_eq!(range.len, count);
        if count == 1 {
            assert_eq!(heap.read(range), [card()]);
            let signature = frame.spans_signature();
            assert_eq!(*original_signature.get_or_insert(signature), signature);
        }
    }
}

#[test]
fn final_clips_select_all_matching_spans_across_layers_and_update_the_cache_key() {
    let arena = Arena::new(Arc::new(HeapBlocks::new()), 32);
    let mut builder = ChunkBuilder::new();
    builder.back(card());
    let chunk = builder.finish_at_scale(SIZE, &arena, Scale(2.0));
    let mut frame = Frame::new();
    frame.begin(SIZE, Scale(2.0), Rgba::TRANSPARENT);
    let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
    frame.draw(&chunk, slot);
    frame.layer();
    frame.draw(&chunk, SlotId(1));
    frame.draw_spans(&chunk, slot);
    let lengths = |frame: &Frame| {
        let flat: Vec<_> = frame.layers().flat_map(|l| l.back).copied().collect();
        assert_eq!(flat, frame.back());
        flat.iter().map(|span| span.range.len).collect::<Vec<_>>()
    };
    let off_grid = Rect::new(0.0, 8.104, 330.0, 129.0);
    assert_eq!(lengths(&frame), [3, 3, 3]);
    let other = frame.slot(Slot::new(Point::default(), off_grid, 1.0));
    assert_eq!(lengths(&frame), [3, 1, 3]);
    let first = frame.spans_signature();
    frame.slot_mut(slot).offset = [3.25, 1.5];
    assert_eq!(lengths(&frame), [3, 1, 3]);
    assert_eq!(frame.spans_signature(), first);
    frame.slot_mut(slot).clip = frame.slots()[1].clip;
    assert_eq!(lengths(&frame), [1, 1, 1]);
    let clipped = frame.spans_signature();
    assert_ne!(clipped, first);
    frame.slot_mut(other).clip = [0.0; 4];
    assert_eq!(lengths(&frame), [1, 3, 1]);
    assert_ne!(frame.spans_signature(), clipped);
    frame.slot_mut(slot).clip = [0.0; 4];
    frame.slot_mut(other).clip = [0.0, 8.104, 330.0, 129.0];
    assert_eq!(frame.spans_signature(), first);
    assert_eq!(lengths(&frame), [3, 1, 3]);
}

#[test]
fn eight_cards_draw_as_twenty_five_instances_with_their_background() {
    let arena = Arena::new(Arc::new(HeapBlocks::new()), 64);
    let mut builder = ChunkBuilder::new();
    builder.back(card().radius(0.0));
    for i in 0..8u8 {
        builder.shift(120.0 * f32::from(i));
        builder.back(card());
    }
    let chunk = builder.finish_at_scale(SIZE, &arena, Scale(2.0));
    assert_eq!(chunk.instance_count(), 25);
    assert_eq!(chunk.instance_bytes(), (9 + 25) * 32);

    // swapping the ratio would copy eight unrelated backgrounds for one card.
    for _ in 0..8 {
        builder.back(card().radius(0.0));
    }
    builder.back(card());
    let sparse = builder.finish_at_scale(SIZE, &arena, Scale(2.0));
    assert_eq!(sparse.instance_count(), 9);
    assert_eq!(sparse.instance_bytes(), 9 * 32);
}

#[test]
fn only_large_unadorned_rounded_backgrounds_split() {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 64);
    let mut builder = ChunkBuilder::new();
    let paint = Paint::indexed(3);
    let rect = card().rect();
    let no_split = [
        card().radius(0.0),
        card().border(1.0, paint),
        card().round_ends(6.0, false, true),
        Instance::shadow(rect, paint, 6.0, 0.0),
        Instance::segment(rect.min(), rect.max(), 12.0, paint),
        Instance::glyph(rect, GlyphSlot(1), paint).radius(6.0),
        Instance::quad(Rect::new(0.0, 0.0, 1200.0, 24.0), paint).radius(6.0),
        Instance::quad(Rect::new(0.0, 0.0, 1200.0, 30.0), paint).radius(6.0),
        Instance::quad(Rect::new(0.0, 0.0, 32.0, 56.0), paint).radius(6.0),
        Instance::quad(Rect::new(0.0, 0.0, 1200.0, 110.17), paint).radius(6.0),
        Instance::quad(Rect::new(4.0, 1_048_576.0, 320.0, 110.0625), paint).radius(6.0),
        Instance::quad(Rect::new(4.0, 16_777_216.0, 320.0, 111.0), paint).radius(6.0),
    ];
    for instance in no_split {
        builder.back(instance);
        let chunk = builder.finish_at_scale(SIZE, &arena, Scale(1.0));
        assert_eq!(heap.read(chunk.back()), [instance]);
        assert_eq!(chunk.instance_bytes(), 32);
    }
    builder.fore(card());
    let chunk = builder.finish_at_scale(SIZE, &arena, Scale(1.0));
    assert_eq!(heap.read(chunk.fore()), [card()]);
    let small = Arena::new(Arc::new(HeapBlocks::new()), 1);
    builder.back(card());
    assert_eq!(
        builder.finish_at_scale(SIZE, &small, Scale(1.0)).back().len,
        1
    );
}
