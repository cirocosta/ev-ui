//! A range is reused only after a renderer attests that every frame that
//! could read it has completed. Outside the crate the arena has no
//! `collect` and no way to name a completion, so these tests drive frames
//! through the renderers.

use std::sync::Arc;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::chunk::{Chunk, ChunkBuilder};
use ev_draw::color::{Paint, Palette, Rgba};
use ev_draw::frame::{Frame, Slot};
use ev_draw::geom::{Point, Rect, Scale, Size};
use ev_draw::instance::Instance;
use ev_draw::render::{NullRenderer, Renderer};

fn chunk(arena: &Arena, instances: usize) -> Chunk {
    let mut b = ChunkBuilder::new();
    for _ in 0..instances {
        b.back(Instance::quad(
            Rect::new(0.0, 0.0, 1.0, 1.0),
            Paint::indexed(1),
        ));
    }
    b.finish(Size::new(1.0, 1.0), arena)
}

#[test]
fn a_chunk_dropped_while_a_frame_is_pending_is_not_reusable_until_it_completes() {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 100);
    let mut renderer = NullRenderer::new(arena.clone(), heap, Atlas::default());
    let mut frame = Frame::new();

    // frame 1 draws a chunk of 60 instances
    let first = chunk(&arena, 60);
    let range = first.back_ranges().next().unwrap();
    frame.begin(Size::new(10.0, 10.0), Scale(1.0), Rgba::TRANSPARENT);
    let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
    frame.draw(&first, slot);
    renderer.render(&frame, &Palette::default());
    drop(first);

    // the frame may still be reading the range: a new chunk goes elsewhere
    let second = chunk(&arena, 60);
    assert!(
        second.back_ranges().all(|r| r != range),
        "the range was reused while its frame was in flight"
    );
    assert_eq!(arena.stats().pending, 60);

    // frame 2 begins: frame 1 is complete, but the release was tagged for
    // the frame that could have named it after frame 1, which is frame 2
    frame.begin(Size::new(10.0, 10.0), Scale(1.0), Rgba::TRANSPARENT);
    renderer.render(&frame, &Palette::default());
    assert_eq!(arena.stats().pending, 60);
    // frame 3 begins: frame 2 is complete too
    renderer.render(&frame, &Palette::default());
    assert_eq!(arena.stats().pending, 0);
    drop(second);
    assert!(chunk(&arena, 60).back_ranges().eq([range]));
}

#[cfg(target_os = "macos")]
mod support;

#[cfg(target_os = "macos")]
mod metal {
    use super::*;

    #[test]
    fn metal_frees_a_range_only_after_its_command_buffer_completes() {
        let Some(mut env) = support::env(100, 64) else {
            return;
        };
        let mut target = env.target(8, 8);
        let first = chunk(&env.arena, 60);
        let range = first.back_ranges().next().unwrap();
        env.begin(8.0, 8.0, 1.0, Rgba::TRANSPARENT);
        let slot = env.slot(0.0, 0.0);
        env.frame.draw(&first, slot);
        env.render_into(&mut target, &Palette::default());
        drop(first);
        // dropped with its frame submitted and not known complete: not reusable
        let second = chunk(&env.arena, 60);
        assert!(second.back_ranges().all(|r| r != range));
        // an idle frame, after the GPU finished the first, collects it
        env.wait();
        env.begin(8.0, 8.0, 1.0, Rgba::TRANSPARENT);
        env.render_into(&mut target, &Palette::default());
        env.wait();
        env.begin(8.0, 8.0, 1.0, Rgba::TRANSPARENT);
        env.render_into(&mut target, &Palette::default());
        assert_eq!(env.arena.stats().pending, 0);
    }
}
