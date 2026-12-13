//! bounded Metal atlas uploads. a frame may wait, but it never draws
//! incomplete glyphs. skipped with a message without a Metal device.
#![cfg(target_os = "macos")]
// pixel arithmetic on small, known values
#![allow(clippy::cast_possible_truncation)]

mod support;

use std::sync::atomic::{AtomicBool, Ordering};

use ev_draw::atlas::{Bitmap, GlyphKey, GlyphSlot};
use ev_draw::chunk::ChunkBuilder;
use ev_draw::color::{Paint, Palette, PaletteIndex};
use ev_draw::geom::{Point, Rect, Scale, Size};
use ev_draw::instance::Instance;
use ev_draw::text::FontId;
use support::{BLACK, BLUE, GREEN, RED, env_with_page_limit, null_scene, oracle, text_chunk};

/// The text of round `round`: ten characters nobody drew before.
fn fresh_text(round: u32) -> String {
    (0..10)
        .filter_map(|k| char::from_u32(0x100 + round * 10 + k))
        .collect()
}

fn green_palette() -> Palette {
    let mut palette = Palette::default();
    palette.set(PaletteIndex(7), GREEN);
    palette
}

#[test]
fn tight_and_shared_mask_and_color_runs_draw_correctly_on_first_use() {
    let Some(mut env) = env_with_page_limit(1 << 12, 512, 16) else {
        return;
    };
    env.renderer.set_atlas_quota(0);
    for count in [1_u8, 2] {
        let mut builder = ChunkBuilder::new();
        for column in 0..count {
            let mask = env.atlas.glyph(
                GlyphKey {
                    font: FontId(1),
                    glyph: u32::from(count * 2 + column),
                    size_q: 40,
                    subpixel: 0,
                },
                &mut |b| {
                    b.width = 4;
                    b.height = 3;
                    b.data.extend_from_slice(&[255; 12]);
                    b.data[4..8].fill(0);
                },
            );
            let color = env.atlas.image(4, 3, &[0, 0, 255, 255].repeat(12));
            let x = 2.0 + 6.0 * f32::from(column);
            builder.fore(Instance::glyph(
                Rect::new(x, 2.0, 4.0, 3.0),
                mask,
                GREEN.into(),
            ));
            builder.fore(
                Instance::glyph(Rect::new(x, 6.0, 4.0, 3.0), color, RED.into()).color_bitmap(),
            );
        }
        let chunk = builder.finish(Size::new(16.0, 10.0), &env.arena);
        env.begin(16.0, 10.0, 1.0, BLACK);
        let slot = env.slot(0.0, 0.0);
        env.frame.draw(&chunk, slot);

        let (pixels, _) = env.render(&Palette::default());
        for y in 0..10 {
            for x in 0..16 {
                let in_glyph = (0..usize::from(count)).any(|column| {
                    let start = 2 + 6 * column;
                    (start..start + 4).contains(&x)
                });
                let expected = match (in_glyph, y) {
                    (true, 2 | 4) => GREEN,
                    (true, 6..=8) => BLUE,
                    _ => BLACK,
                };
                assert_eq!(pixels.at(x, y), expected, "{count} per run at ({x}, {y})");
            }
        }
        let (warm, _) = env.render(&Palette::default());
        warm.assert_same(&pixels, "unchanged frame");
        assert_eq!(env.renderer.last_atlas_cost().uploaded_bytes, 0);
    }
}

/// Rasterizes distinct 10 by 12 glyphs of its own font until told to stop,
/// as a prepare thread does while a window scrolls.
fn rasterize_until(stop: &AtomicBool, atlas: &ev_draw::atlas::Atlas, thread: u32) {
    let mut glyph = 0;
    while !stop.load(Ordering::Relaxed) && glyph < 3000 {
        let key = GlyphKey {
            font: FontId(7 + thread as u16),
            glyph,
            size_q: 48,
            subpixel: 0,
        };
        atlas.glyph(key, &mut |b: &mut Bitmap| {
            b.width = 10;
            b.height = 12;
            b.top = 10;
            b.data.resize(120, 0xC0);
        });
        glyph += 1;
    }
}

/// A chunk prepared while four threads rasterize draws every glyph in the
/// first frame that references it: the invariant that a drawn chunk's
/// batches are uploaded before it, whatever else is waiting.
#[test]
fn a_chunk_prepared_under_heavy_rasterization_draws_whole_in_its_first_frame() {
    let Some(mut env) = env_with_page_limit(1 << 12, 512, 16) else {
        return;
    };
    let palette = green_palette();
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        for thread in 0..4 {
            let (stop, atlas) = (&stop, env.atlas.clone());
            scope.spawn(move || rasterize_until(stop, &atlas, thread));
        }
        for round in 0..30 {
            let text = fresh_text(round);
            let chunk = text_chunk(
                &env.arena,
                &env.atlas,
                &text,
                Point::new(3.0, 2.0),
                Scale(1.0),
                None,
                Paint::indexed(7),
            );
            env.begin(120.0, 20.0, 1.0, BLACK);
            let slot = env.slot(0.0, 0.0);
            env.frame.draw(&chunk, slot);
            let (pixels, _) = env.render(&palette);
            let expected = oracle(
                null_scene(1.0, &text, None).into_iter(),
                120,
                20,
                1.0,
                BLACK,
                &palette,
            );
            pixels.assert_same(&expected, &format!("round {round}: {text:?}"));
        }
        stop.store(true, Ordering::Relaxed);
    });
}

/// 40 by 40 masks of the fixture's own font: each is a batch of its own on
/// a 4096 pixel page (see `tests/atlas_batches.rs`).
fn backlog(atlas: &ev_draw::atlas::Atlas, n: u32) -> Vec<GlyphSlot> {
    (0..n)
        .map(|glyph| {
            let key = GlyphKey {
                font: FontId(3),
                glyph,
                size_q: 160,
                subpixel: 0,
            };
            atlas.glyph(key, &mut |b: &mut Bitmap| {
                b.width = 40;
                b.height = 40;
                b.top = 40;
                b.data.resize(1600, 0xFF);
            })
        })
        .collect()
}

/// A frame that draws no glyphs uploads at most the quota's worth of the
/// backlog, and the backlog drains over the next frames: the render thread's
/// atlas work is not bounded by what workers made, but by what the frame
/// draws plus the quota.
#[test]
fn frames_without_glyphs_upload_the_backlog_a_quota_at_a_time() {
    let Some(mut env) = env_with_page_limit(1 << 12, 4096, 16) else {
        return;
    };
    backlog(&env.atlas, 30);
    let chunk = env.quads(&[(Rect::new(0.0, 0.0, 8.0, 8.0), support::RED)]);
    let mut uploaded = Vec::new();
    for _ in 0..40 {
        env.begin(16.0, 16.0, 1.0, support::WHITE);
        let slot = env.slot(0.0, 0.0);
        env.frame.draw(&chunk, slot);
        env.render(&Palette::default());
        uploaded.push(env.renderer.last_atlas_cost().uploaded_bytes);
    }
    // 88 KB charged per glyph: a 256 KiB quota takes three, or 4800 pixel bytes
    assert!(
        uploaded.iter().all(|&bytes| bytes <= 3 * 1600),
        "{uploaded:?}"
    );
    assert_eq!(uploaded.iter().sum::<usize>(), 30 * 1600, "{uploaded:?}");
    assert!(
        uploaded.iter().filter(|&&b| b > 0).count() >= 10,
        "{uploaded:?}"
    );
    assert_eq!(env.renderer.last_atlas_cost().copied_bytes, 0);
}

/// a zero background quota still permits the visible batches.
#[test]
fn a_glyph_in_view_is_uploaded_even_with_no_quota() {
    let Some(mut env) = env_with_page_limit(1 << 12, 4096, 16) else {
        return;
    };
    env.renderer.set_atlas_quota(0);
    backlog(&env.atlas, 20);
    let palette = green_palette();
    let text = fresh_text(0);
    let chunk = text_chunk(
        &env.arena,
        &env.atlas,
        &text,
        Point::new(3.0, 2.0),
        Scale(1.0),
        None,
        Paint::indexed(7),
    );
    // one more backlog after the chunk's glyphs: it must wait
    backlog_after(&env.atlas);
    env.begin(120.0, 20.0, 1.0, BLACK);
    let slot = env.slot(0.0, 0.0);
    env.frame.draw(&chunk, slot);
    let (pixels, _) = env.render(&palette);
    let expected = oracle(
        null_scene(1.0, &text, None).into_iter(),
        120,
        20,
        1.0,
        BLACK,
        &palette,
    );
    pixels.assert_same(&expected, "glyphs under a zero quota");
    let uploaded = env.renderer.last_atlas_cost().uploaded_bytes;
    assert_eq!(uploaded, 10 * 6 * 10);
    // all 25 earlier and later background glyphs are still queued.
    env.renderer.set_atlas_quota(usize::MAX);
    let (warm, stats) = env.render(&palette);
    warm.assert_same(&expected, "filling gaps preserves existing entries");
    assert_eq!(stats.atlas_bytes, 25 * 1600);
}

fn backlog_after(atlas: &ev_draw::atlas::Atlas) {
    for glyph in 100..105 {
        let key = GlyphKey {
            font: FontId(3),
            glyph,
            size_q: 160,
            subpixel: 0,
        };
        atlas.glyph(key, &mut |b: &mut Bitmap| {
            b.width = 40;
            b.height = 40;
            b.top = 40;
            b.data.resize(1600, 0xFF);
        });
    }
}

/// A slot no batch holds yet is beyond the renderer's slot table, which
/// covers only ids it applied: the instance draws nothing, never another
/// glyph, and the glyphs beside it draw.
#[test]
fn a_slot_nothing_uploaded_draws_nothing() {
    let Some(mut env) = env_with_page_limit(1 << 12, 256, 16) else {
        return;
    };
    let palette = green_palette();
    let text = fresh_text(1);
    let good = text_chunk(
        &env.arena,
        &env.atlas,
        &text,
        Point::new(3.0, 2.0),
        Scale(1.0),
        None,
        Paint::indexed(7),
    );
    let mut builder = ChunkBuilder::new();
    let rect = Rect::new(100.0, 4.0, 10.0, 10.0);
    builder.fore(Instance::glyph(rect, GlyphSlot(90_000), Paint::indexed(7)));
    let phantom = builder.finish(Size::new(120.0, 20.0), &env.arena);
    env.begin(120.0, 20.0, 1.0, BLACK);
    let slot = env.slot(0.0, 0.0);
    env.frame.draw(&good, slot);
    env.frame.draw(&phantom, slot);
    assert_eq!(env.frame.atlas_slot_limit(), 90_001);
    let (pixels, _) = env.render(&palette);
    let expected = oracle(
        null_scene(1.0, &text, None).into_iter(),
        120,
        20,
        1.0,
        BLACK,
        &palette,
    );
    pixels.assert_same(&expected, "the phantom slot drew nothing");
}

#[test]
fn one_visible_icon_does_not_drain_held_background() {
    let mut uploads = Vec::new();
    for count in [0, 32, 256, 1024] {
        let Some(mut env) = env_with_page_limit(1 << 12, 2048, 16) else {
            return;
        };
        env.renderer.set_atlas_quota(0);
        let red = [255, 0, 0, 255].repeat(128 * 128);
        for _ in 0..count {
            env.atlas.image(128, 128, &red);
        }
        let visible = env.atlas.image(16, 16, &[0, 0, 255, 255].repeat(16 * 16));
        assert_eq!(env.atlas.epoch(), 0);
        env.begin(16.0, 16.0, 1.0, BLACK);
        let slot = env.slot(0.0, 0.0);
        env.frame.over(
            Instance::glyph(Rect::new(0.0, 0.0, 16.0, 16.0), visible, RED.into()).color_bitmap(),
            slot,
        );
        let (pixels, stats) = env.render(&Palette::default());
        let cost = env.renderer.last_atlas_cost();
        eprintln!("held={count} bytes={} cost={cost:?}", stats.atlas_bytes);
        #[cfg(feature = "perf")]
        {
            assert_eq!(cost.prefix_bytes, count * 128 * 128 * 4 + 1024);
            assert_eq!(cost.visible_bytes, 1024);
            assert_eq!((cost.batches, cost.uploaded_regions), (1, 1));

            // a warm sparse frame skips lookup even with a large backlog.
            let (_, repeat) = env.render(&Palette::default());
            assert!(!repeat.skipped);
            let warm = env.renderer.last_atlas_cost();
            assert_eq!((warm.prefix_bytes, warm.visible_bytes), (0, 0));
            assert_eq!(warm.uploaded_bytes, 0);
        }
        uploads.push(cost.uploaded_bytes);
        assert!(!stats.skipped);
        for y in 0..16 {
            for x in 0..16 {
                assert_eq!(pixels.at(x, y), BLUE, "held={count} at ({x}, {y})");
            }
        }
    }
    assert_eq!(uploads, [1024; 4]);
}

#[test]
fn an_oversized_icon_advances_without_publishing_partial_pixels() {
    use ev_draw::metal::DEFAULT_ATLAS_QUOTA;

    let Some(mut env) = env_with_page_limit(1 << 12, 512, 1) else {
        return;
    };
    env.renderer.set_atlas_quota(0);
    env.begin(512.0, 512.0, 1.0, RED);
    let mut target = env.target(512, 512);
    env.render_into(&mut target, &Palette::default());

    let data: Vec<_> = (0u16..512)
        .flat_map(|row| [0, (row / 2) as u8, 255, 255].repeat(512))
        .collect();
    let large = env.atlas.image(512, 512, &data);
    env.begin(512.0, 512.0, 1.0, BLACK);
    let slot = env.slot(0.0, 0.0);
    env.frame.mid(
        Instance::glyph(Rect::new(0.0, 0.0, 512.0, 512.0), large, RED.into()).color_bitmap(),
        slot,
    );
    for step in 1..=4 {
        let stats = env.render_into(&mut target, &Palette::default());
        assert_eq!(
            env.renderer.last_atlas_cost().uploaded_bytes,
            DEFAULT_ATLAS_QUOTA
        );
        assert_eq!(stats.skipped, step != 4);
        assert_eq!(stats.atlas_pending, stats.skipped);
        assert_eq!(stats.atlas_bytes as usize, DEFAULT_ATLAS_QUOTA);
        assert_eq!(
            env.renderer.submitted_serial(),
            if step == 4 { 2 } else { 1 }
        );
        let pixels = env.read(&mut target);
        for y in 0..512 {
            let want = if step == 4 {
                ev_draw::color::Rgba::new(0, (y / 2) as u8, 255, 255)
            } else {
                RED
            };
            for x in 0..512 {
                assert_eq!(pixels.at(x, y), want, "step={step} at ({x}, {y})");
            }
        }
    }
}

#[test]
fn scroll_and_resize_can_replace_a_pending_scene_then_resume_it() {
    let Some(mut env) = env_with_page_limit(1 << 12, 512, 2) else {
        return;
    };
    env.renderer.set_atlas_quota(0);
    let red = env
        .atlas
        .image(512, 512, &[255, 0, 0, 255].repeat(512 * 512));
    let icon = |glyph| {
        Instance::image_glyph(Rect::new(0.0, 0.0, 16.0, 16.0), glyph, RED.into()).color_bitmap()
    };
    let palette = Palette::default();
    let mut small = env.target(16, 16);
    let mut large = env.target(32, 18);
    env.begin(16.0, 16.0, 1.0, BLACK);
    let slot = env.slot(0.0, 0.0);
    env.frame.mid(icon(red), slot);
    assert!(env.render_into(&mut small, &palette).atlas_pending);

    // scroll to a new retained chunk while the old page is incomplete.
    let blue = env.atlas.image(16, 16, &[0, 0, 255, 255].repeat(16 * 16));
    let mut builder = ChunkBuilder::new();
    builder.back(icon(blue));
    let chunk = builder.finish(Size::new(16.0, 16.0), &env.arena);
    env.begin(32.0, 18.0, 1.0, BLACK);
    let slot = env.slot(12.0, 1.0);
    env.frame.draw_spans(&chunk, slot);
    let stats = env.render_into(&mut large, &palette);
    assert!(!stats.skipped);
    assert_eq!(stats.atlas_bytes, 1024);

    // leave that target in flight while filling a lower slot in the table.
    env.begin(16.0, 16.0, 1.0, BLACK);
    let slot = env.slot(0.0, 0.0);
    env.frame.over(icon(red), slot);
    for remaining in (0..3).rev() {
        let stats = env.render_into(&mut small, &palette);
        assert_eq!(stats.skipped, remaining != 0);
        assert_eq!(stats.atlas_bytes, 256 * 1024);
    }
    assert_eq!(env.renderer.submitted_serial(), 2);
    let red_pixels = env.read(&mut small);
    let blue_pixels = env.read(&mut large);
    for y in 0..18 {
        for x in 0..32 {
            let inside = (12..28).contains(&x) && (1..17).contains(&y);
            assert_eq!(blue_pixels.at(x, y), if inside { BLUE } else { BLACK });
            if y < 16 && x < 16 {
                assert_eq!(red_pixels.at(x, y), RED);
            }
        }
    }
}

#[test]
fn epoch_change_discards_a_partial_page_before_its_slot_is_published() {
    let Some(mut env) = env_with_page_limit(1 << 12, 512, 1) else {
        return;
    };
    env.renderer.set_atlas_quota(0);
    let old = env
        .atlas
        .image(512, 512, &[255, 0, 0, 255].repeat(512 * 512));
    env.begin(32.0, 16.0, 1.0, BLACK);
    let slot = env.slot(0.0, 0.0);
    let icon = |x, glyph| {
        Instance::image_glyph(Rect::new(x, 0.0, 16.0, 16.0), glyph, RED.into()).color_bitmap()
    };
    env.frame.mid(icon(0.0, old), slot);
    let palette = Palette::default();
    let mut target = env.target(32, 16);
    assert!(env.render_into(&mut target, &palette).atlas_pending);
    let fresh = env.atlas.image(16, 16, &[0, 0, 255, 255].repeat(16 * 16));
    assert_eq!(env.atlas.epoch(), 1);
    env.frame.over(icon(16.0, fresh), slot);
    let stats = env.render_into(&mut target, &palette);
    assert!(!stats.skipped);
    assert_eq!(stats.atlas_bytes, 1024);
    let pixels = env.read(&mut target);
    for y in 0..16 {
        for x in 0..32 {
            assert_eq!(pixels.at(x, y), if x < 16 { BLACK } else { BLUE });
        }
    }
}

#[test]
fn an_epoch_reset_without_a_retry_honors_zero_background_quota() {
    let Some(mut env) = env_with_page_limit(1 << 12, 256, 1) else {
        return;
    };
    env.renderer.set_atlas_quota(0);
    let old = env
        .atlas
        .image(256, 256, &[255, 0, 0, 255].repeat(256 * 256));
    env.begin(16.0, 16.0, 1.0, BLACK);
    let slot = env.slot(0.0, 0.0);
    let icon = |glyph| {
        Instance::image_glyph(Rect::new(0.0, 0.0, 16.0, 16.0), glyph, RED.into()).color_bitmap()
    };
    env.frame.mid(icon(old), slot);
    let palette = Palette::default();
    assert_eq!(env.render(&palette).0.at(5, 5), RED);
    let fresh = env
        .atlas
        .image(256, 256, &[0, 0, 255, 255].repeat(256 * 256));
    assert_eq!(env.atlas.epoch(), 1);
    let (stale, stats) = env.render(&palette);
    assert_eq!(stale.at(5, 5), BLACK);
    assert_eq!(stats.atlas_bytes, 0);
    env.frame.over(icon(fresh), slot);
    assert_eq!(env.render(&palette).0.at(5, 5), BLUE);
}
