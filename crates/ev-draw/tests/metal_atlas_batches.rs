//! The Metal renderer and the atlas's upload batches: a frame uploads the
//! batches its glyphs live in before it draws them, whatever the quota, and
//! at most the quota beyond that. Skipped, with a message, without a Metal
//! device.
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

/// With no quota at all a frame still uploads everything its glyphs need,
/// and the batches before theirs.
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
    // the 20 backlog glyphs and the text's came; the 5 made after did not
    assert!(uploaded >= 20 * 1600, "{uploaded}");
    assert!(uploaded < 25 * 1600, "{uploaded}");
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
