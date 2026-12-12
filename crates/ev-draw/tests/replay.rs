//! a retained frame keeps descriptions of chunk ranges. only real
//! submissions keep those ranges intact until the renderer is done.

use std::sync::Arc;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::chunk::{Chunk, ChunkBuilder};
use ev_draw::color::{Paint, Palette};
use ev_draw::frame::{Frame, Slot};
use ev_draw::geom::{Rect, Size};
use ev_draw::instance::Instance;
use ev_draw::render::{NullRenderer, Renderer};

fn env() -> (Arena, NullRenderer) {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1);
    let renderer = NullRenderer::new(arena.clone(), heap, Atlas::new(64));
    (arena, renderer)
}

fn marker(arena: &Arena, x: f32) -> Chunk {
    let mut builder = ChunkBuilder::new();
    builder.back(Instance::quad(
        Rect::new(x, 0.0, 1.0, 1.0),
        Paint::indexed(1),
    ));
    builder.finish(Size::new(1.0, 1.0), arena)
}

fn draw(chunk: &Chunk) -> Frame {
    let mut frame = Frame::new();
    let slot = frame.slot(Slot::default());
    frame.draw(chunk, slot);
    frame
}

fn assert_original(renderer: &NullRenderer) {
    let x = renderer.resolved().next().unwrap().0.rect[0];
    assert_eq!(x.to_bits(), 3.0_f32.to_bits(), "resolved marker {x}");
}

#[test]
fn capture_keeps_its_owner_on_either_side_of_the_first_submission() {
    for drop_before_screen in [true, false] {
        let (arena, mut renderer) = env();
        let mut chunk = Some(marker(&arena, 3.0));
        let frame = draw(chunk.as_ref().unwrap());
        let palette = Palette::default();
        if drop_before_screen {
            drop(chunk.take());
        }
        assert!(!renderer.render(&frame, &palette).skipped);
        drop(chunk);
        for _ in 0..2 {
            assert!(!renderer.render(&frame, &palette).skipped);
            let _pressure = marker(&arena, 9.0);
            assert_original(&renderer);
        }
    }
}

#[test]
fn a_delayed_first_submission_can_still_reserve_a_queued_release() {
    let (arena, mut renderer) = env();
    let frame = draw(&marker(&arena, 3.0));
    let palette = Palette::default();
    renderer.render(&Frame::new(), &palette);
    assert!(!renderer.render(&frame, &palette).skipped);
    let _pressure = marker(&arena, 9.0);
    assert_original(&renderer);
}

#[test]
fn a_delayed_first_submission_cannot_read_a_recycled_slot() {
    let (arena, mut renderer) = env();
    let old = draw(&marker(&arena, 3.0));
    let palette = Palette::default();
    for _ in 0..3 {
        renderer.render(&Frame::new(), &palette);
    }
    let replacement = marker(&arena, 9.0);
    assert_eq!(
        old.back()[0].range,
        replacement.back_ranges().next().unwrap()
    );
    assert!(renderer.render(&old, &palette).skipped);
    assert!(!renderer.render(&draw(&replacement), &palette).skipped);
}

#[test]
fn an_old_live_frame_still_draws_after_unrelated_releases() {
    let (arena, mut renderer) = env();
    let original = marker(&arena, 3.0);
    let frame = draw(&original);
    let palette = Palette::default();
    for _ in 0..2048 {
        renderer.render(&draw(&marker(&arena, 9.0)), &palette);
    }
    assert!(!renderer.render(&frame, &palette).skipped);
    assert_original(&renderer);
    assert!(arena.stats().blocks <= 4);
}

#[test]
fn unrelated_traffic_drains_while_a_temporary_frame_replays() {
    let (arena, mut renderer) = env();
    let frame = draw(&marker(&arena, 3.0));
    let palette = Palette::default();
    for _ in 0..64 {
        let _pressure = marker(&arena, 9.0);
        assert!(!renderer.render(&frame, &palette).skipped);
        assert_original(&renderer);
    }
    assert!(arena.stats().blocks <= 4);
}

#[test]
fn in_bounds_foreign_and_mixed_spans_reject_the_whole_submission() {
    let (arena, mut renderer) = env();
    let (other, _) = env();
    let original = marker(&arena, 3.0);
    let foreign = marker(&other, 9.0);
    let mut frame = draw(&original);
    let palette = Palette::default();
    assert!(!renderer.render(&frame, &palette).skipped);
    assert!(renderer.render(&draw(&foreign), &palette).skipped);
    let slot = frame.slot(Slot::default());
    frame.draw(&foreign, slot);
    assert!(renderer.render(&frame, &palette).skipped);
    assert_eq!(renderer.resolved().count(), 1);
    assert_original(&renderer);
}
