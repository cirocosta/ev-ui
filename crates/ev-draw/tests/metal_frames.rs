//! The Metal renderer across frames: index list reuse, arena lifetime, atlas
//! pages, several blocks, and resident memory. Skipped, with a message,
//! without a Metal device.
#![cfg(target_os = "macos")]
// pixel arithmetic on small, known values
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::many_single_char_names,
    clippy::too_many_lines
)]

mod support;

use ev_draw::chunk::ChunkBuilder;
use ev_draw::color::{Paint, Palette, PaletteIndex, Rgba};
use ev_draw::geom::{Point, Rect, Size};
use ev_draw::instance::Instance;
use support::{BLACK, BLUE, GREEN, RED, WHITE, env, null_scene, oracle, text_chunk};

fn rgba(p: Rgba) -> [u8; 4] {
    [p.r, p.g, p.b, p.a]
}

#[test]
fn a_changed_slot_id_alone_rewrites_the_index_list() {
    let Some(mut env) = env(1 << 12, 256) else {
        return;
    };
    let a = env.quads(&[(Rect::new(0.0, 0.0, 5.0, 5.0), RED)]);
    let mut seen = Vec::new();
    for use_slot in [0usize, 1, 0] {
        env.begin(40.0, 10.0, 1.0, WHITE);
        let slots = [env.slot(2.0, 0.0), env.slot(20.0, 0.0)];
        env.frame.draw(&a, slots[use_slot]);
        let (pixels, stats) = env.render(&Palette::default());
        assert!(!stats.index_list_reused, "slot {use_slot}");
        let column = (0..40).find(|&x| pixels.at(x, 2) == RED);
        seen.push(column);
    }
    assert_eq!(seen, vec![Some(2), Some(20), Some(2)]);
}

#[test]
fn a_dropped_chunk_keeps_its_range_until_its_frame_completes() {
    let Some(mut env) = env(64, 256) else { return };
    let mut texture = env.target(16, 16);
    let a = env.quads(&[(Rect::new(0.0, 0.0, 16.0, 16.0), RED)]);
    let a_range = a.back_ranges().next().unwrap();
    env.begin(16.0, 16.0, 1.0, WHITE);
    let slot = env.slot(0.0, 0.0);
    env.frame.draw(&a, slot);
    env.render_into(&mut texture, &Palette::default());
    // drop it while that frame may still be on the GPU, and write something else
    drop(a);
    let b = env.quads(&[(Rect::new(0.0, 0.0, 16.0, 16.0), BLUE)]);
    assert!(
        b.back_ranges().all(|r| r != a_range),
        "pending ranges are not reused"
    );
    env.wait();
    // the earlier frame's pixels are the chunk it drew, not the new one
    let earlier = env.read(&mut texture);
    assert_eq!(rgba(earlier.at(8, 8)), rgba(RED));
    assert!(env.renderer.completed_serial() >= 1);

    // the next frame collects what completed: frame 1 is done, but the drop
    // came after frame 1 began, so frame 2 might have read it
    env.begin(16.0, 16.0, 1.0, WHITE);
    let slot = env.slot(0.0, 0.0);
    env.frame.draw(&b, slot);
    env.render_into(&mut texture, &Palette::default());
    env.wait();
    assert_eq!(env.arena.stats().pending, 1);
    env.render_into(&mut texture, &Palette::default());
    env.wait();
    assert_eq!(env.arena.stats().pending, 0);
    let c = env.quads(&[(Rect::new(0.0, 0.0, 16.0, 16.0), GREEN)]);
    assert!(
        c.back_ranges().eq([a_range]),
        "reused only after completion"
    );
}

#[test]
fn glyphs_on_several_pages_of_each_kind_draw_where_they_belong() {
    let Some(mut env) = env(1 << 12, 64) else {
        return;
    };
    // 40 distinct letters and 40 distinct emoji, interleaved: 6x10 masks
    // fill 64 px pages at 45 each, 12x10 color bitmaps at 20 each
    let text: String = (0..40u32)
        .flat_map(|i| {
            [
                char::from_u32(0x21 + i).unwrap(),
                char::from_u32(0x1F600 + i).unwrap(),
            ]
        })
        .collect();
    let scale = 1.0;
    let chunk = text_chunk(
        &env.arena,
        &env.atlas,
        &text,
        Point::new(3.0, 2.0),
        ev_draw::geom::Scale(scale),
        Some(180.0),
        Paint::indexed(7),
    );
    let mut palette = Palette::default();
    palette.set(PaletteIndex(7), GREEN);
    env.begin(200.0, 100.0, scale, BLACK);
    let slot = env.slot(0.0, 0.0);
    env.frame.draw(&chunk, slot);
    let (pixels, stats) = env.render(&palette);
    assert!(env.atlas.stats().pages >= 4, "{:?}", env.atlas.stats());
    assert_eq!(stats.draw_calls, 1, "pages never split a draw");
    assert!(stats.atlas_bytes > 0);
    let expected = oracle(
        null_scene(scale, &text, Some(180.0)).into_iter(),
        200,
        100,
        scale,
        BLACK,
        &palette,
    );
    pixels.assert_same(&expected, "glyphs across pages");
    // both kinds drew
    let green = (0..200).any(|x| (0..100).any(|y| pixels.at(x, y) == GREEN));
    let white = (0..200).any(|x| (0..100).any(|y| pixels.at(x, y) == WHITE));
    assert!(green && white);
}

#[test]
fn paint_order_holds_when_mask_and_color_glyphs_interleave() {
    use ev_draw::atlas::{Bitmap, GlyphKey};
    use ev_draw::text::FontId;
    let Some(mut env) = env(1 << 12, 64) else {
        return;
    };
    let solid = |c: Rgba| -> Vec<u8> { (0..16).flat_map(|_| rgba(c)).collect() };
    let mask = |glyph: u32| {
        let key = GlyphKey {
            font: FontId(0),
            glyph,
            size_q: 40,
            subpixel: 0,
        };
        env.atlas.glyph(key, &mut |b: &mut Bitmap| {
            b.width = 4;
            b.height = 4;
            b.data.resize(16, 255);
        })
    };
    let (red, green) = (
        env.atlas.image(4, 4, &solid(RED)),
        env.atlas.image(4, 4, &solid(GREEN)),
    );
    let (blue, black) = (mask(1), mask(2));
    let mut b = ChunkBuilder::new();
    // each overlaps the one before by 2 px: color, mask, color, mask
    let at = |x: f32| Rect::new(x, 4.0, 4.0, 4.0);
    b.fore(Instance::glyph(at(4.0), red, BLUE.into()).color_bitmap());
    b.fore(Instance::glyph(at(6.0), blue, BLUE.into()));
    b.fore(Instance::glyph(at(8.0), green, BLUE.into()).color_bitmap());
    b.fore(Instance::glyph(at(10.0), black, BLACK.into()));
    let chunk = b.finish(Size::new(20.0, 10.0), &env.arena);
    env.begin(20.0, 10.0, 1.0, WHITE);
    let slot = env.slot(0.0, 0.0);
    env.frame.draw(&chunk, slot);
    let (pixels, stats) = env.render(&Palette::default());
    assert_eq!(stats.draw_calls, 1);
    for (x, want) in [
        (4, RED),
        (5, RED),
        (6, BLUE),
        (7, BLUE),
        (8, GREEN),
        (9, GREEN),
        (10, BLACK),
        (13, BLACK),
    ] {
        assert_eq!(rgba(pixels.at(x, 5)), rgba(want), "x = {x}");
    }
    assert_eq!(rgba(pixels.at(14, 5)), rgba(WHITE));
}

#[test]
fn only_frames_with_a_possible_opaque_back_need_depth() {
    let Some(mut env) = env(64, 256) else { return };
    let size = Size::new(16.0, 16.0);
    let rect = Rect::new(0.0, 0.0, size.w, size.h);
    let mut builder = ChunkBuilder::new();
    builder.back(Instance::quad(rect, Paint::indexed(7)));
    let indexed = builder.finish(size, &env.arena);
    let mut palette = Palette::default();
    env.begin(size.w, size.h, 1.0, WHITE);
    let slot = env.slot(0.0, 0.0);
    env.frame.draw_spans(&indexed, slot);
    // a changed palette must not require a chunk or index list rebuild
    for color in [Rgba::TRANSPARENT, GREEN] {
        palette.set(PaletteIndex(7), color);
        let (pixels, stats) = env.render(&palette);
        assert_eq!(stats.draw_calls, 2);
        assert_eq!(stats.index_list_reused, color == GREEN);
        assert_eq!(pixels.at(8, 8), if color == GREEN { GREEN } else { WHITE });
    }

    for back in [
        Instance::quad(rect, RED.into()).radius(2.0),
        Instance::quad(rect, RED.with_alpha(254).into()),
        Instance::quad(
            rect,
            Paint::Indexed {
                index: PaletteIndex(7),
                alpha: 254,
            },
        ),
        Instance::quad(rect, RED.into()).border(1.0, BLUE.into()),
        Instance::shadow(rect, RED.into(), 0.0, 2.0),
        Instance::segment(Point::default(), Point::new(12.0, 12.0), 2.0, RED.into()),
    ] {
        builder.back(back);
        builder.fore(Instance::quad(Rect::new(0.0, 0.0, 2.0, 2.0), BLACK.into()));
        let blended = builder.finish(size, &env.arena);
        env.begin(size.w, size.h, 1.0, WHITE);
        let slot = env.slot(0.0, 0.0);
        env.frame.draw(&blended, slot);
        for x in [0.0, 1.0] {
            env.frame.slot_mut(slot).offset[0] = x;
            let (pixels, stats) = env.render(&palette);
            assert_eq!(stats.draw_calls, 2, "only back and fore for {back:?}");
            assert_eq!(stats.instances, 2);
            assert_eq!(pixels.at(x as usize, 0), BLACK);
            assert_ne!(pixels.at(8, 8), WHITE);
        }
    }
}

#[test]
fn chunks_in_several_blocks_draw_correctly() {
    let Some(mut env) = env(64, 256) else { return };
    // 50 instances do not share a 64-instance block with another chunk
    let chunks: Vec<_> = (0..4u8)
        .map(|i| {
            let quads: Vec<(Rect, Rgba)> = (0..50u8)
                .map(|j| {
                    (
                        Rect::new(f32::from(j), f32::from(i) * 2.0, 1.0, 1.0),
                        Rgba::new(40 * (i + 1), j, 7, 255),
                    )
                })
                .collect();
            env.quads(&quads)
        })
        .collect();
    assert_eq!(env.arena.stats().blocks, 4);
    env.begin(64.0, 16.0, 1.0, WHITE);
    let slot = env.slot(0.0, 0.0);
    for c in &chunks {
        env.frame.draw(c, slot);
    }
    let (pixels, stats) = env.render(&Palette::default());
    assert_eq!(stats.draw_calls, 8, "opaque and blended draws per back run");
    assert_eq!(stats.instances, 200);
    for i in 0..4u8 {
        for j in 0..50u8 {
            let want = Rgba::new(40 * (i + 1), j, 7, 255);
            assert_eq!(
                rgba(pixels.at(usize::from(j), usize::from(i) * 2)),
                rgba(want),
                "chunk {i} instance {j}"
            );
        }
    }
    // spans that revisit a block switch back to it
    env.begin(64.0, 16.0, 1.0, WHITE);
    let slot = env.slot(0.0, 0.0);
    for i in [0, 1, 0, 3] {
        env.frame.draw(&chunks[i], slot);
    }
    let (_, stats) = env.render(&Palette::default());
    assert_eq!(stats.draw_calls, 8);
    assert_eq!(stats.instances, 200);
}

#[test]
fn a_big_block_commits_memory_only_for_what_is_written() {
    use ev_draw::arena::Arena;
    use ev_draw::metal::MetalBlocks;
    let Some(device) = ev_draw::metal::MetalRenderer::system_device() else {
        eprintln!("skipped: no Metal device on this machine");
        return;
    };
    let resident = || -> u64 {
        let out = std::process::Command::new("ps")
            .args(["-o", "rss=", "-p", &std::process::id().to_string()])
            .output()
            .expect("ps");
        String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse::<u64>()
            .expect("rss")
            * 1024
    };
    let before = resident();
    let blocks = std::sync::Arc::new(MetalBlocks::new(device));
    let arena = Arena::new(blocks, 1 << 22);
    let one = vec![Instance::default(); 1000];
    arena.upload(&one);
    let after_small = resident();
    let big = vec![Instance::default(); 100_000];
    arena.upload(&big);
    let after_big = resident();
    let mib = |b: u64| b as f64 / (1024.0 * 1024.0);
    println!(
        "128 MiB block: resident +{:.2} MiB after 1000 instances, +{:.2} MiB after 101,000 (3.2 MiB written)",
        mib(after_small.saturating_sub(before)),
        mib(after_big.saturating_sub(before)),
    );
    assert!(
        after_small.saturating_sub(before) < 16 << 20,
        "the block was committed up front"
    );
    assert!(after_big.saturating_sub(before) < 32 << 20);
}

/// A range cannot be forged into a frame (`Frame::draw` takes a `Chunk`),
/// but a chunk of another arena can be: its ranges name blocks the renderer
/// knows, at offsets past their end, and `SlotId` has a public field. The
/// renderer must draw nothing for them (wrong pixels at worst, never a read
/// outside a block or the slot table).
#[test]
fn spans_outside_their_block_or_slot_table_are_not_drawn() {
    use ev_draw::arena::{Arena, HeapBlocks};
    use ev_draw::frame::SlotId;
    let Some(mut env) = env(64, 256) else { return };
    let valid = env.quads(&[(Rect::new(0.0, 0.0, 5.0, 5.0), RED)]);

    // blocks of 4096 here, 64 in the renderer's arena
    let other = Arena::new(std::sync::Arc::new(HeapBlocks::new()), 1 << 12);
    let quad = Instance::quad(Rect::new(10.0, 0.0, 5.0, 5.0), BLUE.into());
    let build = |count: usize| {
        let mut builder = ChunkBuilder::new();
        (0..count).for_each(|_| builder.back(quad));
        builder.finish(Size::new(100.0, 100.0), &other)
    };
    let too_long = build(200);
    let filler = build(100);
    let past_the_end = build(10);
    let range = past_the_end.back_ranges().next().unwrap();
    assert_eq!(range.start, 300);
    assert_eq!(range.block, 0);

    env.begin(40.0, 10.0, 1.0, WHITE);
    let slot = env.slot(0.0, 0.0);
    env.frame.draw(&valid, slot);
    env.frame.draw(&too_long, slot);
    env.frame.draw(&past_the_end, slot);
    env.frame.draw(&valid, SlotId(1000));
    let (pixels, stats) = env.render(&Palette::default());
    drop(filler);
    assert_eq!(stats.instances, 1, "only the valid span is drawn");
    assert_eq!(rgba(pixels.at(2, 2)), rgba(RED));
    assert_eq!(rgba(pixels.at(12, 2)), rgba(WHITE));

    // a transient with a forged slot draws somewhere, never outside the table
    env.begin(40.0, 10.0, 1.0, WHITE);
    let slot = env.slot(0.0, 0.0);
    env.frame.draw(&valid, slot);
    env.frame.mid(quad, SlotId(u32::MAX));
    let (_, stats) = env.render(&Palette::default());
    assert_eq!(stats.instances, 2);
}
