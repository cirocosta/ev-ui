//! Frame layers on Metal: overlapping content paints in layer order, the
//! pixels match the headless renderer's draw list, and the index list is
//! reused exactly when spans and layer boundaries repeat. Skipped, with a
//! message, without a Metal device.
#![cfg(target_os = "macos")]
// pixel arithmetic on small, known values
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::many_single_char_names
)]

mod support;

use std::sync::Arc;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::chunk::{Chunk, ChunkBuilder};
use ev_draw::color::{Palette, Rgba};
use ev_draw::frame::{Frame, Slot, SlotId};
use ev_draw::geom::{Point, Rect, Scale, Size};
use ev_draw::render::{NullRenderer, Renderer};
use support::{BLACK, BLUE, GREEN, RED, WHITE, env, oracle, quad};

const YELLOW: Rgba = Rgba::new(255, 255, 0, 255);
const CYAN: Rgba = Rgba::new(0, 255, 255, 255);
const MAGENTA: Rgba = Rgba::new(255, 0, 255, 255);
const GRAY: Rgba = Rgba::new(128, 128, 128, 255);

fn chunk(arena: &Arena, back: (Rect, Rgba), fore: (Rect, Rgba)) -> Chunk {
    let mut builder = ChunkBuilder::new();
    builder.back(quad(back.0.x, back.0.y, back.0.w, back.0.h, back.1));
    builder.fore(quad(fore.0.x, fore.0.y, fore.0.w, fore.0.h, fore.1));
    builder.finish(Size::new(100.0, 60.0), arena)
}

/// Three overlapping layers, each with its own back, mid, fore and over.
fn scene(arena: &Arena) -> [Chunk; 3] {
    [
        chunk(
            arena,
            (Rect::new(0.0, 0.0, 60.0, 40.0), RED),
            (Rect::new(20.0, 20.0, 20.0, 20.0), BLUE),
        ),
        chunk(
            arena,
            (Rect::new(15.0, 15.0, 40.0, 40.0), YELLOW),
            (Rect::new(35.0, 35.0, 10.0, 10.0), MAGENTA),
        ),
        chunk(
            arena,
            (Rect::new(40.0, 0.0, 20.0, 30.0), GRAY),
            (Rect::new(45.0, 5.0, 5.0, 5.0), GREEN),
        ),
    ]
}

fn fill(frame: &mut Frame, chunks: &[Chunk; 3], offset: f32) {
    frame.begin(Size::new(100.0, 60.0), Scale(1.0), WHITE);
    let slot = frame.slot(Slot::new(Point::new(offset, 0.0), Rect::default(), 1.0));
    frame.draw(&chunks[0], slot);
    frame.mid(quad(10.0, 10.0, 20.0, 20.0, GREEN), slot);
    frame.over(quad(25.0, 25.0, 10.0, 10.0, BLACK), slot);
    frame.layer();
    frame.draw(&chunks[1], slot);
    frame.mid(quad(30.0, 30.0, 20.0, 20.0, CYAN), slot);
    frame.layer();
    frame.draw(&chunks[2], slot);
}

#[test]
fn a_higher_layer_paints_over_everything_of_a_lower_one() {
    let Some(mut env) = env(1 << 12, 64) else {
        return;
    };
    let chunks = scene(&env.arena);
    fill(&mut env.frame, &chunks, 0.0);
    let (pixels, stats) = env.render(&Palette::default());

    // layer 0 alone
    assert_eq!(pixels.at(5, 5), RED);
    assert_eq!(pixels.at(12, 12), GREEN, "layer 0 mid over its back");
    // layer 1 covers layer 0's fore (blue) and over (black) ...
    assert_eq!(pixels.at(22, 22), YELLOW, "layer 1 back over layer 0 fore");
    assert_eq!(pixels.at(28, 28), YELLOW, "layer 1 back over layer 0 over");
    // ... and has its own order inside
    assert_eq!(pixels.at(32, 32), CYAN, "layer 1 mid over its back");
    assert_eq!(pixels.at(36, 36), MAGENTA, "layer 1 fore over its mid");
    // layer 2 covers layer 1
    assert_eq!(pixels.at(52, 20), GRAY, "layer 2 back over layer 1 back");
    assert_eq!(pixels.at(47, 7), GREEN, "layer 2 fore");
    assert_eq!(pixels.at(90, 50), WHITE);
    // 4 + 3 + 2 segments and an opaque draw for each layer's back
    assert_eq!(stats.draw_calls, 12);
}

#[test]
fn metal_paints_what_the_headless_draw_list_says() {
    let Some(mut env) = env(1 << 12, 64) else {
        return;
    };
    let chunks = scene(&env.arena);
    fill(&mut env.frame, &chunks, 0.0);
    let (pixels, metal) = env.render(&Palette::default());

    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 12);
    let mut null = NullRenderer::new(arena.clone(), heap, Atlas::new(64));
    let null_chunks = scene(&arena);
    let mut frame = Frame::new();
    fill(&mut frame, &null_chunks, 0.0);
    let counted = null.render(&frame, &Palette::default());
    let expected = oracle(null.resolved(), 100, 60, 1.0, WHITE, &Palette::default());
    pixels.assert_same(&expected, "layers");
    assert_eq!(metal.draw_calls, counted.draw_calls + 3);
    assert_eq!(metal.instances, counted.instances);
}

#[test]
fn the_index_list_is_reused_for_slot_changes_only() {
    let Some(mut env) = env(1 << 12, 64) else {
        return;
    };
    let chunks = scene(&env.arena);
    fill(&mut env.frame, &chunks, 0.0);
    assert!(!env.render(&Palette::default()).1.index_list_reused);

    // the same spans and layers with another slot offset: reused, and the
    // picture moved
    fill(&mut env.frame, &chunks, 10.0);
    let (moved, stats) = env.render(&Palette::default());
    assert!(stats.index_list_reused);
    assert_eq!(moved.at(15, 5), RED);
    assert_eq!(moved.at(5, 5), WHITE);
    // only the slot table and the transients' entries were written
    assert_eq!(stats.index_bytes, 3 * 8);

    // the same flat span lists with a layer boundary elsewhere: rewritten
    let slot = |env: &mut support::Env| -> SlotId { env.slot(0.0, 0.0) };
    env.begin(100.0, 60.0, 1.0, WHITE);
    let s = slot(&mut env);
    env.frame.draw(&chunks[0], s);
    env.frame.draw(&chunks[1], s);
    env.frame.layer();
    env.frame.draw(&chunks[2], s);
    let (before, stats) = env.render(&Palette::default());
    assert!(!stats.index_list_reused);
    // chunk 1 is in layer 0 now: its back is under chunk 0's fore (blue)
    assert_eq!(before.at(22, 22), BLUE);

    env.begin(100.0, 60.0, 1.0, WHITE);
    let s = slot(&mut env);
    env.frame.draw(&chunks[0], s);
    env.frame.layer();
    env.frame.draw(&chunks[1], s);
    env.frame.draw(&chunks[2], s);
    let (after, stats) = env.render(&Palette::default());
    assert!(
        !stats.index_list_reused,
        "identical span lists, other layers"
    );
    assert_eq!(
        after.at(22, 22),
        YELLOW,
        "and the picture follows the layers"
    );
}

#[test]
fn transient_slots_follow_their_instances_across_layers_and_buffer_growth() {
    let Some(mut env) = env(64, 64) else {
        return;
    };
    let panel = env.quads(&[(Rect::new(10.0, 0.0, 12.0, 2.0), YELLOW)]);
    // 32 pairs fill one aligned region. 1601 instances grow the frame buffer.
    for (tick, count) in [31, 32, 33, 1601, 31].into_iter().enumerate() {
        env.begin(count as f32, 2.0, 1.0, WHITE);
        let top = env.slot(0.0, 0.0);
        let bottom = env.slot(0.0, 1.0);
        let mut expected = vec![[WHITE; 2]; count];
        for x in 0..count {
            if x == count / 2 {
                env.frame.layer();
                env.frame.layer();
                env.frame.draw(&panel, top);
                expected[10..22].fill([YELLOW; 2]);
            }
            let slot = [top, bottom, SlotId(u32::MAX)][x % 3];
            let color = [RED, GREEN, BLUE, BLACK][x % 4];
            let marker = quad(x as f32, 0.0, 1.0, 1.0, color);
            if x % 2 == 0 {
                env.frame.mid(marker, slot);
            } else {
                env.frame.over(marker, slot);
            }
            expected[x][usize::from(slot == bottom)] = color;
        }
        let (pixels, stats) = env.render(&Palette::default());
        assert_eq!(stats.index_list_reused, tick != 0);
        assert_eq!(stats.index_bytes, 8 * (count as u32 + u32::from(tick == 0)));
        for (x, column) in expected.into_iter().enumerate() {
            assert_eq!(
                [pixels.at(x, 0), pixels.at(x, 1)],
                column,
                "n={count} x={x}"
            );
        }
    }
}

#[test]
fn contiguous_back_entries_share_one_opaque_draw_across_layers() {
    let Some(mut env) = env(64, 64) else {
        return;
    };
    let base = env.quads(&[(Rect::new(0.0, 0.0, 30.0, 8.0), RED)]);
    let panel = env.quads(&[(Rect::new(10.0, 0.0, 10.0, 8.0), GREEN)]);
    env.begin(30.0, 8.0, 1.0, WHITE);
    let slot = env.slot(0.0, 0.0);
    env.frame.draw(&base, slot);
    env.frame.over(quad(5.0, 0.0, 20.0, 8.0, BLUE), slot);
    env.frame.layer();
    env.frame.draw(&panel, slot);
    let (pixels, stats) = env.render(&Palette::default());
    for (x, color) in [(2, RED), (7, BLUE), (12, GREEN), (22, BLUE), (27, RED)] {
        assert_eq!(pixels.at(x, 4), color);
    }
    assert_eq!(stats.instances, 3);
    assert_eq!(
        stats.draw_calls, 4,
        "one opaque run and three blended draws"
    );
}

#[test]
fn a_clipped_scroll_across_blocks_matches_the_unsplit_scene() {
    use ev_draw::image::{ImageDraw, ImageKey, ImageStore};

    let Some(mut env) = env(4, 64) else {
        return;
    };
    let store = ImageStore::new();
    env.renderer.set_images(&store);
    let key = ImageKey(1);
    store.insert_rgba(key, 1, 1, vec![0, 255, 0, 255]).unwrap();
    let image = quad(4.0, 0.0, 12.0, 36.0, GREEN);
    let mid = quad(6.0, 0.0, 10.0, 36.0, YELLOW);
    let over = quad(10.0, 0.0, 2.0, 36.0, BLACK);

    // adjacent rows overlap by a pixel so reversing runs changes the image.
    let back = (0..12u8).map(|i| {
        quad(
            0.0,
            f32::from(i) * 3.0,
            18.0,
            4.0,
            if i % 2 == 0 { RED } else { BLUE },
        )
    });
    let fore = (0..12u8).map(|i| {
        quad(
            8.0,
            f32::from(i) * 3.0,
            6.0,
            4.0,
            if i % 2 == 0 { CYAN } else { MAGENTA },
        )
    });
    let mut builder = ChunkBuilder::new();
    back.clone().for_each(|row| builder.back(row));
    builder.image(ImageDraw::new(image.rect(), key));
    fore.clone().for_each(|row| builder.fore(row));
    let chunk = builder.finish(Size::new(18.0, 36.0), &env.arena);
    let scene = back.chain([image, mid]).chain(fore).chain([over]);
    let palette = Palette::default();
    for step in 0..=8u8 {
        env.begin(18.0, 14.0, 1.0, WHITE);
        let offset = Point::new(0.0, -f32::from(step) * 3.0);
        let slot = Slot::new(offset, Rect::new(1.0, 1.0, 16.0, 12.0), 1.0);
        let s = env.frame.slot(slot);
        env.frame.draw(&chunk, s);
        env.frame.mid(mid, s);
        env.frame.over(over, s);
        let (pixels, stats) = env.render(&palette);
        assert_eq!(stats.index_list_reused, step > 0);
        let expected = oracle(
            scene.clone().map(|i| (i, slot)),
            18,
            14,
            1.0,
            WHITE,
            &palette,
        );
        pixels.assert_same(&expected, "scroll through split sublayers");
    }
}

#[test]
fn an_empty_layer_draws_nothing_and_changes_nothing() {
    let Some(mut env) = env(1 << 12, 64) else {
        return;
    };
    let chunks = scene(&env.arena);
    env.begin(100.0, 60.0, 1.0, WHITE);
    let s = env.slot(0.0, 0.0);
    env.frame.draw(&chunks[0], s);
    env.frame.layer();
    env.frame.layer();
    env.frame.draw(&chunks[2], s);
    let (pixels, stats) = env.render(&Palette::default());
    assert_eq!(stats.draw_calls, 6);
    assert_eq!(pixels.at(5, 5), RED);
    assert_eq!(pixels.at(52, 20), GRAY);
}
