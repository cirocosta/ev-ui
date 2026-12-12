//! Chunks, frames, and the null renderer together.

use std::sync::Arc;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::chunk::{Chunk, ChunkBuilder};
use ev_draw::color::{Paint, Palette, Rgba};
use ev_draw::frame::{Frame, Slot, SlotId};
use ev_draw::geom::{Point, Rect, Scale, Size};
use ev_draw::instance::Instance;
use ev_draw::render::{NullRenderer, Renderer};
use ev_draw::text::{FixedShaper, Lines, Shaped, StyleRun, TextStyle, shape};

struct Env {
    arena: Arena,
    atlas: Atlas,
    renderer: NullRenderer,
}

fn env() -> Env {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 256);
    let atlas = Atlas::new(256);
    let renderer = NullRenderer::new(arena.clone(), heap, atlas.clone());
    Env {
        arena,
        atlas,
        renderer,
    }
}

/// A quad whose x tells it apart in the resolved list.
fn tag(id: f32) -> Instance {
    Instance::quad(Rect::new(id, 0.0, 1.0, 1.0), Paint::indexed(1))
}

fn chunk(env: &Env, back: &[f32], fore: &[f32]) -> Chunk {
    let mut builder = ChunkBuilder::new();
    for id in back {
        builder.back(tag(*id));
    }
    for id in fore {
        builder.fore(tag(*id));
    }
    builder.finish(Size::new(10.0, 10.0), &env.arena)
}

fn slot_at(frame: &mut Frame, x: f32) -> SlotId {
    frame.slot(Slot::new(
        Point::new(x, 0.0),
        Rect::new(0.0, 0.0, 100.0, 100.0),
        1.0,
    ))
}

fn begin(frame: &mut Frame) {
    frame.begin(Size::new(100.0, 100.0), Scale(1.0), Rgba::hex(0xffff_ffff));
}

fn text_chunk(env: &Env, text: &str, origin: Point, scale: Scale) -> Chunk {
    let style = TextStyle {
        font: ev_draw::text::FontId(0),
        size: 10.0,
        line_height: 12.0,
        paint: Paint::indexed(2),
        underline: false,
        strike: false,
        background: None,
    };
    let runs = [StyleRun {
        len: u32::try_from(text.len()).unwrap(),
        style,
    }];
    let shaped: Arc<Shaped> = Arc::new(shape(&FixedShaper, text, &runs));
    let mut lines = Lines::default();
    shaped.wrap(None, &mut lines);
    let mut builder = ChunkBuilder::new();
    builder.text(
        origin,
        &shaped,
        &Arc::new(lines),
        &FixedShaper,
        &env.atlas,
        scale,
    );
    builder.finish(Size::new(100.0, 20.0), &env.arena)
}

#[test]
fn draw_order_is_backs_then_mid_then_fores_then_over() {
    let mut env = env();
    let a = chunk(&env, &[1.0, 2.0], &[3.0]);
    let b = chunk(&env, &[4.0], &[5.0, 6.0]);
    let mut frame = Frame::new();
    begin(&mut frame);
    let (s0, s1) = (slot_at(&mut frame, 0.0), slot_at(&mut frame, 100.0));
    frame.draw(&a, s0);
    frame.draw(&b, s1);
    frame.over(tag(9.0), s0);
    frame.mid(tag(7.0), s1);
    frame.mid(tag(8.0), s0);
    frame.over(tag(10.0), s1);
    let stats = env.renderer.render(&frame, &Palette::default());

    let drawn: Vec<(f32, f32)> = env
        .renderer
        .resolved()
        .map(|(i, slot)| (i.rect[0], slot.offset[0]))
        .collect();
    assert_eq!(
        drawn,
        vec![
            (1.0, 0.0),
            (2.0, 0.0),
            (4.0, 100.0),
            (7.0, 100.0),
            (8.0, 0.0),
            (3.0, 0.0),
            (5.0, 100.0),
            (6.0, 100.0),
            (9.0, 0.0),
            (10.0, 100.0),
        ]
    );
    assert_eq!(stats.instances, 10);
    assert_eq!(stats.slot_bytes, 64);
    assert_eq!(stats.index_bytes, 80);
    assert_eq!(stats.draw_calls, 4, "back, mid, fore, over");
    assert!(!stats.index_list_reused);
}

#[test]
fn a_chunk_dropped_after_it_was_drawn_keeps_its_range_until_its_frame_is_done() {
    let mut env = env();
    let a = chunk(&env, &[1.0], &[]);
    let a_range = a.back_ranges().next().unwrap();
    let mut frame = Frame::new();
    begin(&mut frame);
    let s = slot_at(&mut frame, 0.0);
    frame.draw(&a, s);
    // the owner drops the chunk after the frame was assembled, before it renders
    drop(a);
    env.renderer.render(&frame, &Palette::default());
    // that frame may still read the range, so a new chunk must go elsewhere
    let b = chunk(&env, &[2.0], &[]);
    assert!(b.back_ranges().all(|r| r != a_range));
    // the next frame treats the previous as complete, and frees the range
    begin(&mut frame);
    env.renderer.render(&frame, &Palette::default());
    let c = chunk(&env, &[3.0], &[]);
    assert!(c.back_ranges().eq([a_range]));
}

#[test]
fn the_index_list_is_reused_while_the_spans_do_not_change() {
    let mut env = env();
    let a = chunk(&env, &[1.0], &[2.0]);
    let b = chunk(&env, &[3.0], &[]);
    let mut frame = Frame::new();
    let palette = Palette::default();

    begin(&mut frame);
    let s = slot_at(&mut frame, 0.0);
    frame.draw(&a, s);
    assert!(!env.renderer.render(&frame, &palette).index_list_reused);

    // only the slot moves: the index list stays, the new offset shows
    begin(&mut frame);
    let s = slot_at(&mut frame, 40.0);
    frame.draw(&a, s);
    frame.mid(tag(7.0), s);
    let stats = env.renderer.render(&frame, &palette);
    assert!(stats.index_list_reused);
    assert_eq!(stats.index_bytes, 8, "only the transient is written");
    let offsets: Vec<f32> = env.renderer.resolved().map(|(_, s)| s.offset[0]).collect();
    assert_eq!(offsets, vec![40.0; 3]);

    // another chunk in view: rebuilt
    begin(&mut frame);
    let s = slot_at(&mut frame, 40.0);
    frame.draw(&a, s);
    frame.draw(&b, s);
    assert!(!env.renderer.render(&frame, &palette).index_list_reused);
    assert_eq!(env.renderer.resolved().count(), 3);
}

#[test]
fn draw_calls_count_layers_and_block_switches() {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 4);
    let mut renderer = NullRenderer::new(arena.clone(), heap, Atlas::new(64));
    let mut chunks = Vec::new();
    for _ in 0..3 {
        // three instances fill most of a block of four, so each chunk opens one
        let mut b = ChunkBuilder::new();
        for id in 0..3u8 {
            b.back(tag(f32::from(id)));
        }
        chunks.push(b.finish(Size::new(10.0, 10.0), &arena));
    }
    let mut frame = Frame::new();
    begin(&mut frame);
    let s = slot_at(&mut frame, 0.0);
    for c in &chunks {
        frame.draw(c, s);
    }
    assert_eq!(renderer.render(&frame, &Palette::default()).draw_calls, 3);
    frame.over(tag(1.0), s);
    assert_eq!(renderer.render(&frame, &Palette::default()).draw_calls, 4);
}

#[test]
fn a_changed_slot_id_alone_rewrites_the_index_list() {
    let mut env = env();
    let a = chunk(&env, &[1.0], &[2.0]);
    let mut frame = Frame::new();
    let palette = Palette::default();
    for (n, use_slot) in [0usize, 1, 0].into_iter().enumerate() {
        begin(&mut frame);
        let slots = [slot_at(&mut frame, 10.0), slot_at(&mut frame, 20.0)];
        frame.draw(&a, slots[use_slot]);
        let stats = env.renderer.render(&frame, &palette);
        assert!(
            !stats.index_list_reused,
            "frame {n} draws with slot {use_slot}"
        );
        let offsets: Vec<f32> = env.renderer.resolved().map(|(_, s)| s.offset[0]).collect();
        assert_eq!(
            offsets,
            vec![10.0 * f32::from(u8::try_from(use_slot + 1).unwrap()); 2]
        );
    }
}

#[test]
fn a_late_latched_slot_changes_where_everything_draws() {
    let mut env = env();
    let a = chunk(&env, &[1.0], &[]);
    let mut frame = Frame::new();
    begin(&mut frame);
    let s = slot_at(&mut frame, 0.0);
    frame.draw(&a, s);
    frame.slot_mut(s).offset[1] = -30.0;
    env.renderer.render(&frame, &Palette::default());
    let (_, slot) = env.renderer.resolved().next().unwrap();
    assert_eq!(slot.offset, [0.0, -30.0]);
}

#[test]
fn dropping_a_chunk_frees_its_ranges_after_a_later_frame_completes() {
    let mut env = env();
    let a = chunk(&env, &[1.0, 2.0], &[3.0]);
    let a_range = a.back_ranges().next().unwrap();
    let mut frame = Frame::new();
    begin(&mut frame);
    let s = slot_at(&mut frame, 0.0);
    frame.draw(&a, s);
    env.renderer.render(&frame, &Palette::default()); // frame 1 reads a

    drop(a);
    let stats = env.arena.stats();
    assert_eq!((stats.live, stats.pending), (0, 3));

    // frame 1 has not completed as far as the arena knows: no reuse yet
    let c = chunk(&env, &[4.0, 5.0], &[]);
    assert!(c.back_ranges().all(|r| r.start != a_range.start));

    begin(&mut frame);
    let s = slot_at(&mut frame, 0.0);
    frame.draw(&c, s);
    env.renderer.render(&frame, &Palette::default()); // frame 2: frame 1 is done
    // the drop came after frame 1 began, so frame 2 might have drawn it
    assert_eq!(env.arena.stats().pending, 3);
    env.renderer.render(&frame, &Palette::default()); // frame 3: frame 2 is done
    assert_eq!(env.arena.stats().pending, 0);
    let d = chunk(&env, &[6.0, 7.0], &[]);
    assert!(d.back_ranges().eq([a_range]), "the freed range is reused");
}

#[test]
fn text_is_placed_on_the_device_grid() {
    let mut env = env();
    // size 10: boxes are 6 x 10 with their top 8 above the baseline; the
    // line is 12 high, so the baseline is at 1 + 8 = 9 below the origin
    let c = text_chunk(&env, "ab", Point::new(3.5, 2.0), Scale(1.0));
    assert_eq!(c.back_ranges().len(), 0);
    assert_eq!(c.fore_ranges().map(|r| r.len).sum::<u32>(), 2);
    let mut frame = Frame::new();
    begin(&mut frame);
    let s = slot_at(&mut frame, 0.0);
    frame.draw(&c, s);
    env.renderer.render(&frame, &Palette::default());
    let glyphs: Vec<Instance> = env.renderer.resolved().map(|(i, _)| i).collect();
    // pen x 3.5 -> pixel 3 (quarter 2); pen y 2 + 9 = 11, bitmap top 8
    assert_eq!(glyphs[0].rect, [3.0, 3.0, 6.0, 10.0]);
    assert_eq!(glyphs[1].rect, [9.0, 3.0, 6.0, 10.0]);
    assert!(glyphs[0].glyph_slot().is_some());
    assert_eq!(
        glyphs[0].fill_paint(),
        Paint::indexed(2),
        "text takes its style's paint"
    );
    assert_ne!(glyphs[0].glyph, glyphs[1].glyph, "a and b have slots");
}

#[test]
fn text_at_a_scale_of_two_keeps_logical_coordinates() {
    let mut env = env();
    // device: pen x 7, pen y round((2 + 9) * 2) = 22, 12 x 20 box, top 16
    let c = text_chunk(&env, "a", Point::new(3.5, 2.0), Scale(2.0));
    let mut frame = Frame::new();
    begin(&mut frame);
    let s = slot_at(&mut frame, 0.0);
    frame.draw(&c, s);
    env.renderer.render(&frame, &Palette::default());
    let glyph = env.renderer.resolved().next().unwrap().0;
    assert_eq!(glyph.rect, [3.5, 3.0, 6.0, 10.0]);
}

#[test]
fn quarter_pixel_positions_pick_separate_atlas_slots() {
    let mut env = env();
    let mut slots = Vec::new();
    for x in [0.0, 0.25, 0.5, 0.75, 1.0] {
        let c = text_chunk(&env, "a", Point::new(x, 0.0), Scale(1.0));
        let mut frame = Frame::new();
        begin(&mut frame);
        let s = slot_at(&mut frame, 0.0);
        frame.draw(&c, s);
        env.renderer.render(&frame, &Palette::default());
        slots.push(env.renderer.resolved().next().unwrap().0.glyph);
    }
    slots.sort_unstable();
    slots.dedup();
    assert_eq!(slots.len(), 4, "x = 0 and x = 1 share a variant");
}

#[test]
fn spaces_emit_nothing_and_texts_are_kept() {
    let env = env();
    let c = text_chunk(&env, "a b", Point::default(), Scale(1.0));
    assert_eq!(c.fore_ranges().map(|r| r.len).sum::<u32>(), 2);
    assert_eq!(c.texts().len(), 1);
    assert_eq!(c.texts()[0].lines.lines.len(), 1);
    assert_eq!(c.instance_count(), 2);
}

#[test]
fn emoji_use_color_bitmaps_and_the_atlas_uploads_once() {
    let mut env = env();
    let c = text_chunk(&env, "a\u{1F600}", Point::default(), Scale(1.0));
    let mut frame = Frame::new();
    begin(&mut frame);
    let s = slot_at(&mut frame, 0.0);
    frame.draw(&c, s);
    let first = env.renderer.render(&frame, &Palette::default());
    assert!(first.atlas_bytes > 0);
    assert_eq!(
        first.draw_calls, 1,
        "one fore draw: pages never split a layer"
    );
    let flags: Vec<bool> = env
        .renderer
        .resolved()
        .map(|(i, _)| i.is_color_bitmap())
        .collect();
    assert_eq!(flags, vec![false, true]);
    let second = env.renderer.render(&frame, &Palette::default());
    assert_eq!(second.atlas_bytes, 0);
    assert!(env.atlas.stats().misses >= 2);
}

#[test]
fn hits_resolve_to_the_last_region_added() {
    let env = env();
    let mut builder = ChunkBuilder::new();
    builder.hit(Rect::new(0.0, 0.0, 50.0, 50.0), 1);
    builder.hit(Rect::new(10.0, 10.0, 10.0, 10.0), 2);
    let c = builder.finish(Size::new(50.0, 50.0), &env.arena);
    assert_eq!(c.hit(Point::new(15.0, 15.0)), Some(2));
    assert_eq!(c.hit(Point::new(5.0, 5.0)), Some(1));
    assert_eq!(c.hit(Point::new(60.0, 5.0)), None);
    assert_eq!(c.size(), Size::new(50.0, 50.0));
}

#[test]
fn a_builder_is_clean_after_finish() {
    let env = env();
    let mut builder = ChunkBuilder::new();
    builder.back(tag(1.0));
    builder.hit(Rect::new(0.0, 0.0, 1.0, 1.0), 1);
    let first = builder.finish(Size::default(), &env.arena);
    let second = builder.finish(Size::default(), &env.arena);
    assert_eq!(first.instance_count(), 1);
    assert_eq!(second.instance_count(), 0);
    assert_eq!(second.hit(Point::new(0.5, 0.5)), None);
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "lies outside the arena")]
fn a_span_outside_the_arena_panics_in_debug() {
    let mut env = env();
    // a chunk from another arena names a block this renderer's arena lacks
    let other = Arena::new(Arc::new(HeapBlocks::new()), 256);
    let mut builder = ChunkBuilder::new();
    builder.back(tag(1.0));
    let stray = builder.finish(Size::default(), &other);
    let mut frame = Frame::new();
    begin(&mut frame);
    let s = slot_at(&mut frame, 0.0);
    frame.draw(&stray, s);
    env.renderer.render(&frame, &Palette::default());
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "lies outside the arena")]
fn a_span_past_the_end_of_an_open_block_panics_in_debug() {
    let mut env = env();
    let _local = chunk(&env, &[1.0], &[]);
    let capacity = env.arena.block_capacity();
    let other = Arena::new(Arc::new(HeapBlocks::new()), capacity + 1);
    let _prefix = other.upload(&vec![tag(2.0); capacity as usize]);
    let mut builder = ChunkBuilder::new();
    builder.fore(tag(3.0));
    let stray = builder.finish(Size::default(), &other);
    let mut frame = Frame::new();
    let slot = frame.slot(Slot::default());
    frame.draw(&stray, slot);
    env.renderer.render(&frame, &Palette::default());
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "uses slot 3")]
fn a_slot_out_of_range_panics_in_debug() {
    let mut env = env();
    let a = chunk(&env, &[1.0], &[]);
    let mut frame = Frame::new();
    begin(&mut frame);
    slot_at(&mut frame, 0.0);
    frame.draw(&a, SlotId(3));
    env.renderer.render(&frame, &Palette::default());
}
