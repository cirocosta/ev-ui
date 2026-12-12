//! A range is reused only after a renderer attests that every frame that
//! could read it has completed. Outside the crate the arena has no
//! `collect` and no way to name a completion, so these tests drive frames
//! through the renderers.

use std::sync::Arc;

use ev_draw::arena::{Arena, COLLECT_BATCH, HeapBlocks};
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

fn await_idle(arena: &Arena) {
    use std::time::{Duration, Instant};

    let start = Instant::now();
    while arena.reclaim_stats().eligible > 0 {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "idle drain stalled"
        );
        std::thread::sleep(Duration::from_micros(100));
    }
}

#[test]
#[should_panic(expected = "arena already has a renderer")]
fn a_cloned_arena_cannot_open_a_second_headless_timeline() {
    let blocks = Arc::new(HeapBlocks::new());
    let arena = Arena::new(blocks.clone(), 1);
    let _first = NullRenderer::new(arena.clone(), blocks.clone(), Atlas::default());
    NullRenderer::new(arena, blocks, Atlas::default());
}

#[test]
#[should_panic(expected = "renderer blocks do not belong to this arena")]
fn a_headless_timeline_requires_the_arenas_own_provider() {
    let arena = Arena::new(Arc::new(HeapBlocks::new()), 1);
    NullRenderer::new(arena, Arc::new(HeapBlocks::new()), Atlas::default());
}

#[test]
fn a_headless_timeline_can_resume_after_its_renderer_drops() {
    let blocks = Arc::new(HeapBlocks::new());
    let arena = Arena::new(blocks.clone(), 1);
    let open = || NullRenderer::new(arena.clone(), blocks.clone(), Atlas::default());
    let mut first = open();
    let frame = Frame::new();
    let palette = Palette::default();
    drop(chunk(&arena, 1));
    first.render(&frame, &palette);
    assert_eq!(arena.stats().pending, 1);
    drop(first);
    open().render(&frame, &palette);
    assert_eq!(arena.stats().pending, 0);
}

#[test]
fn a_frame_reclaims_at_most_one_batch_and_idle_finishes_without_another_frame() {
    for count in [0, 255, 256, 257, 100_000] {
        let heap = Arc::new(HeapBlocks::new());
        let arena = Arena::new(heap.clone(), u32::try_from(count.max(1)).unwrap());
        let mut renderer = NullRenderer::new(arena.clone(), heap, Atlas::default());
        let mut frame = Frame::new();
        let palette = Palette::default();
        let leases: Vec<_> = (0..count)
            .map(|_| arena.upload(&[Instance::default()]))
            .collect();
        drop(leases);
        renderer.render(&frame, &palette);
        assert_eq!(arena.stats().pending, count as u64);
        assert_eq!(arena.reclaim_stats().eligible, 0);
        let data = vec![Instance::default(); count];
        let pressure = arena.upload(&data);
        if count != 0 {
            assert_eq!(pressure.range().block, 1, "reader still in flight");
        }
        frame.begin(Size::new(1.0, 1.0), Scale(1.0), Rgba::TRANSPARENT);
        renderer.render(&frame, &palette);
        let foreground = count.min(COLLECT_BATCH);
        assert_eq!(arena.reclaim_stats().frame_reclaims, foreground);
        await_idle(&arena);
        let counts = arena.reclaim_stats();
        assert_eq!(counts.worker_reclaims, (count - foreground) as u64);
        assert_eq!(arena.stats().pending, 0);
        let reused = arena.upload(&data);
        assert_eq!(reused.range().block, 0);
        assert_eq!(arena.stats().blocks, counts.blocks_opened);
    }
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
    fn captures_keep_the_original_pixels_and_a_stale_replay_never_commits() {
        use ev_draw::metal::{Present, Target};
        use support::{GREEN, RED, WHITE};

        for drop_before_screen in [true, false] {
            let Some(mut env) = support::env(1, 64) else {
                return;
            };
            let palette = Palette::default();
            let rect = Rect::new(0.0, 0.0, 8.0, 8.0);
            let mut original = Some(env.quads(&[(rect, RED)]));
            env.begin(8.0, 8.0, 1.0, WHITE);
            let slot = env.slot(0.0, 0.0);
            env.frame.draw(original.as_ref().unwrap(), slot);
            let range = env.frame.back()[0].range;
            if drop_before_screen {
                drop(original.take());
            }
            assert_eq!(env.render(&palette).0.at(2, 2), RED);
            drop(original);
            for _ in 0..2 {
                assert_eq!(env.render(&palette).0.at(2, 2), RED);
            }
            let pressure = env.quads(&[(rect, GREEN)]);
            assert_ne!(pressure.back_ranges().next(), Some(range));
            assert_eq!(env.render(&palette).0.at(2, 2), RED);

            let stale = std::mem::take(&mut env.frame);
            env.begin(8.0, 8.0, 1.0, WHITE);
            let mut target = env.target(8, 8);
            env.render_into(&mut target, &palette);
            env.wait();
            let replacement = env.quads(&[(rect, GREEN)]);
            assert_eq!(replacement.back_ranges().next(), Some(range));
            env.renderer.render_to(
                &stale,
                &palette,
                Target::Offscreen(&mut target),
                Present::Now,
            );
            assert!(env.renderer.take_error().is_some());
            assert_eq!(env.renderer.submitted_serial(), env.frames);
            assert_eq!(env.read(&mut target).at(2, 2), WHITE);
            let slot = env.slot(0.0, 0.0);
            env.frame.draw(&replacement, slot);
            assert_eq!(env.render(&palette).0.at(2, 2), GREEN);
        }
    }

    #[test]
    fn a_scene_swap_capture_and_discard_share_one_batch() {
        const COUNT: usize = 100_000;
        let Some(mut env) = support::env(ev_draw::arena::DEFAULT_BLOCK_CAPACITY, 64) else {
            return;
        };
        let mut target = env.target(64, 64);
        let palette = Palette::default();
        let (even, odd): (Vec<_>, Vec<_>) = (0..COUNT)
            .map(|i| (i, chunk(&env.arena, 1)))
            .partition(|(i, _)| i % 2 == 0);
        let replacement = chunk(&env.arena, 1);
        // move the visible part of a large retained scene, then replace it.
        for x in 0..8u8 {
            env.begin(64.0, 64.0, 1.0, Rgba::TRANSPARENT);
            let slot = env.slot(f32::from(x), 0.0);
            for (_, item) in even.iter().take(256) {
                env.frame.draw(item, slot);
            }
            env.render_into(&mut target, &palette);
        }
        drop(even);
        drop(odd);
        env.begin(64.0, 64.0, 1.0, Rgba::TRANSPARENT);
        let slot = env.slot(8.0, 0.0);
        env.frame.draw(&replacement, slot);
        env.render_into(&mut target, &palette);
        env.wait();
        assert_eq!(env.arena.stats().pending, COUNT as u64);
        env.begin(64.0, 64.0, 1.0, Rgba::TRANSPARENT);
        let slot = env.slot(9.0, 0.0);
        env.frame.draw(&replacement, slot);
        #[cfg(feature = "perf")]
        let before = env.arena.reclaim_stats();
        env.render_into(&mut target, &palette);
        let after = env.arena.reclaim_stats();
        assert_eq!(after.frame_reclaims, COLLECT_BATCH);
        assert_eq!(after.peak_eligible, COUNT - COLLECT_BATCH);
        #[cfg(feature = "perf")]
        eprintln!(
            "offscreen ranges={COUNT} collect={:?} wait={:?} peak_blocks={} foreground={} peak_eligible={}",
            after.collect_time.checked_sub(before.collect_time).unwrap(),
            after.lock_wait.checked_sub(before.lock_wait).unwrap(),
            after.blocks_opened,
            after.frame_reclaims,
            after.peak_eligible
        );
        // a capture can encode again. discard may then prove a new CPU release.
        env.render_into(&mut target, &palette);
        env.wait();
        drop(replacement);
        env.renderer.discard_frame(&mut env.frame);
        await_idle(&env.arena);
        let counts = env.arena.reclaim_stats();
        assert_eq!(counts.frame_reclaims, COLLECT_BATCH);
        assert_eq!(counts.worker_reclaims, (COUNT + 1 - COLLECT_BATCH) as u64);
        assert_eq!(counts.blocks_opened, 2);
        assert_eq!(env.arena.stats().pending, 0);
        assert_eq!(env.arena.stats().free_ranges, 2);
    }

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
