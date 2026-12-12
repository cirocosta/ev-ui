//! Images on Metal: pixels at the right place and scale, corner radius and
//! opacity, paint order, frames in flight, eviction, and shared keys.
//! Skipped, with a message, without a Metal device.
#![cfg(target_os = "macos")]

mod support;

use std::time::Duration;

use ev_draw::chunk::{Chunk, ChunkBuilder};
use ev_draw::color::{Paint, Palette, PaletteIndex, Rgba};
use ev_draw::frame::{Slot, SlotId};
use ev_draw::geom::{Point, Rect, Size};
use ev_draw::image::{Budgets, ImageDraw, ImageKey, ImageStore, Pixels};
use ev_draw::instance::Instance;
use support::{BLUE, GREEN, RED, WHITE, env, quad};

const WAIT: Duration = Duration::from_secs(10);

fn palette() -> Palette {
    let mut p = Palette::default();
    p.set(PaletteIndex(1), BLUE);
    p.set(PaletteIndex(2), GREEN);
    p
}

fn store_for(env: &mut support::Env, budgets: Budgets) -> ImageStore {
    let store = ImageStore::with_budgets(budgets);
    env.renderer.set_images(&store);
    store
}

/// Quadrants of `half` pixels: red, green / blue, white.
fn quadrants(half: u32) -> Vec<u8> {
    let side = half * 2;
    let mut data = Vec::new();
    for y in 0..side {
        for x in 0..side {
            let color: [u8; 4] = match (x >= half, y >= half) {
                (false, false) => [255, 0, 0, 255],
                (true, false) => [0, 255, 0, 255],
                (false, true) => [0, 0, 255, 255],
                (true, true) => [255, 255, 255, 255],
            };
            data.extend(color);
        }
    }
    data
}

fn image_chunk(env: &support::Env, draw: ImageDraw) -> Chunk {
    let mut b = ChunkBuilder::new();
    b.image(draw);
    b.finish(Size::new(100.0, 100.0), &env.arena)
}

fn close(a: Rgba, b: Rgba, tolerance: u8) -> bool {
    a.r.abs_diff(b.r) <= tolerance
        && a.g.abs_diff(b.g) <= tolerance
        && a.b.abs_diff(b.b) <= tolerance
}

#[test]
fn an_image_draws_its_pixels_one_to_one_at_the_right_place() {
    let Some(mut env) = env(1 << 10, 64) else {
        return;
    };
    let store = store_for(&mut env, Budgets::default());
    let key = ImageKey::of(b"quadrants");
    store.insert_rgba(key, 8, 8, quadrants(4)).unwrap();
    let chunk = image_chunk(&env, ImageDraw::new(Rect::new(10.0, 6.0, 8.0, 8.0), key));
    env.begin(40.0, 30.0, 1.0, WHITE);
    let slot = env.slot(5.0, 4.0);
    env.frame.draw(&chunk, slot);
    let (pixels, stats) = env.render(&Palette::default());
    assert_eq!(
        (stats.images, stats.images_missing, stats.draw_calls),
        (1, 0, 1)
    );
    // the image's top left pixel sits at (15, 10)
    for (dx, dy, color) in [
        (0, 0, RED),
        (3, 3, RED),
        (4, 0, GREEN),
        (7, 3, GREEN),
        (0, 4, BLUE),
        (3, 7, BLUE),
        (4, 4, WHITE),
    ] {
        assert_eq!(
            pixels.at(15 + dx, 10 + dy),
            if dx == 4 && dy == 4 { WHITE } else { color }
        );
    }
    // outside it, the clear color, one pixel on every side
    for (x, y) in [(14, 10), (23, 10), (15, 9), (15, 18)] {
        assert_eq!(pixels.at(x, y), WHITE, "({x}, {y})");
    }
}

#[test]
fn a_clipped_source_mapping_reads_back_exact_crop_pixels() {
    let Some(mut env) = env(1 << 10, 64) else {
        return;
    };
    let store = store_for(&mut env, Budgets::default());
    let key = ImageKey::of(b"clipped-source-mapping");
    let pattern = |x: u8, y: u8| [x, y, if (x ^ y) & 1 == 0 { 0 } else { 255 }, 255];
    let crop = (0..8)
        .flat_map(|y| (0..8).flat_map(move |x| pattern(x, y)))
        .collect();
    store.insert_rgba(key, 8, 8, crop).unwrap();
    for pan in [0.0, 2.0] {
        env.begin(8.0, 8.0, 1.0, WHITE);
        let clip = Rect::new(2.0, 2.0, 3.0, 3.0);
        let slot = env.frame.slot(Slot::new(Point::default(), clip, 1.0));
        // the texture represents only [8, 16) in the 32-pixel-wide image
        env.frame.image(
            ImageDraw::new(Rect::new(-8.0 - pan, -8.0, 32.0, 32.0), key)
                .source(Rect::new(-1.0, -1.0, 4.0, 4.0)),
            slot,
        );
        let (pixels, stats) = env.render(&Palette::default());
        assert_eq!(stats.images, 1);
        let shift = if pan > 0.0 { 2 } else { 0 };
        for y in 0..8u8 {
            for x in 0..8u8 {
                let expected = if (2..5).contains(&x) && (2..5).contains(&y) {
                    let [r, g, b, a] = pattern(x + shift, y);
                    Rgba::new(r, g, b, a)
                } else {
                    WHITE
                };
                assert_eq!(pixels.at(usize::from(x), usize::from(y)), expected);
            }
        }
    }
}

#[test]
fn colors_pass_through_unchanged_and_alpha_is_premultiplied() {
    let Some(mut env) = env(1 << 10, 64) else {
        return;
    };
    let store = store_for(&mut env, Budgets::default());
    let (opaque, glass) = (ImageKey::of(b"opaque"), ImageKey::of(b"glass"));
    store
        .insert_rgba(opaque, 2, 2, [200, 100, 50, 255].repeat(4))
        .unwrap();
    // straight red at half alpha
    store
        .insert_rgba(glass, 2, 2, [255, 0, 0, 128].repeat(4))
        .unwrap();
    let a = image_chunk(&env, ImageDraw::new(Rect::new(0.0, 0.0, 2.0, 2.0), opaque));
    let b = image_chunk(&env, ImageDraw::new(Rect::new(4.0, 0.0, 2.0, 2.0), glass));
    env.begin(8.0, 2.0, 1.0, WHITE);
    let slot = env.slot(0.0, 0.0);
    env.frame.draw(&a, slot);
    env.frame.draw(&b, slot);
    let (pixels, _) = env.render(&Palette::default());
    // an sRGB 8-bit value is what the target holds: no conversion
    assert_eq!(pixels.at(0, 0), Rgba::new(200, 100, 50, 255));
    // 128/255 red over white
    assert!(
        close(pixels.at(4, 0), Rgba::new(255, 127, 127, 255), 2),
        "{:?}",
        pixels.at(4, 0)
    );
}

#[test]
fn scaling_up_samples_with_a_linear_filter() {
    let Some(mut env) = env(1 << 10, 64) else {
        return;
    };
    let store = store_for(&mut env, Budgets::default());
    let key = ImageKey::of(b"2x2");
    store.insert_rgba(key, 2, 2, quadrants(1)).unwrap();
    // 40x40 logical at scale 2 is 80x80 device pixels, 40 per texel
    let chunk = image_chunk(&env, ImageDraw::new(Rect::new(0.0, 0.0, 40.0, 40.0), key));
    env.begin(40.0, 40.0, 2.0, WHITE);
    let slot = env.slot(0.0, 0.0);
    env.frame.draw(&chunk, slot);
    let (pixels, _) = env.render(&Palette::default());
    // texel centers are pure; the middle blends all four
    // (half a texel off the center is a few percent of the neighbor)
    assert!(close(pixels.at(20, 20), RED, 12), "{:?}", pixels.at(20, 20));
    assert!(close(pixels.at(60, 20), GREEN, 12));
    assert!(close(pixels.at(20, 60), BLUE, 12));
    let middle = pixels.at(40, 40);
    assert!(
        middle.r > 100 && middle.g > 100 && middle.b > 100 && middle != WHITE,
        "{middle:?}"
    );
    assert_eq!(pixels.at(79, 79), WHITE);
}

#[test]
fn a_source_rectangle_crops_the_image() {
    let Some(mut env) = env(1 << 10, 64) else {
        return;
    };
    let store = store_for(&mut env, Budgets::default());
    let key = ImageKey::of(b"crop");
    store.insert_rgba(key, 8, 8, quadrants(4)).unwrap();
    // the right half: green over white
    let draw =
        ImageDraw::new(Rect::new(0.0, 0.0, 4.0, 8.0), key).source(Rect::new(0.5, 0.0, 0.5, 1.0));
    let chunk = image_chunk(&env, draw);
    env.begin(4.0, 8.0, 1.0, RED);
    let slot = env.slot(0.0, 0.0);
    env.frame.draw(&chunk, slot);
    let (pixels, _) = env.render(&Palette::default());
    assert_eq!(pixels.at(1, 1), GREEN);
    assert_eq!(pixels.at(1, 6), WHITE);
}

#[test]
fn radius_and_opacity_apply() {
    let Some(mut env) = env(1 << 10, 64) else {
        return;
    };
    let store = store_for(&mut env, Budgets::default());
    let key = ImageKey::of(b"red");
    store
        .insert_rgba(key, 16, 16, [255, 0, 0, 255].repeat(256))
        .unwrap();
    let round = image_chunk(
        &env,
        ImageDraw::new(Rect::new(0.0, 0.0, 32.0, 32.0), key).radius(16.0),
    );
    let faint = image_chunk(
        &env,
        ImageDraw::new(Rect::new(40.0, 0.0, 32.0, 32.0), key).opacity(0.5),
    );
    env.begin(80.0, 32.0, 1.0, WHITE);
    let slot = env.slot(0.0, 0.0);
    env.frame.draw(&round, slot);
    env.frame.draw(&faint, slot);
    let (pixels, _) = env.render(&Palette::default());
    // a circle: its corner is the ground, its center and edge midpoints are not
    assert_eq!(pixels.at(0, 0), WHITE);
    assert_eq!(pixels.at(31, 31), WHITE);
    assert_eq!(pixels.at(16, 16), RED);
    assert_eq!(pixels.at(16, 1), RED);
    assert!(close(
        pixels.at(40 + 16, 16),
        Rgba::new(255, 127, 127, 255),
        2
    ));
    // the corner of the faint one is square
    assert!(close(pixels.at(40, 0), Rgba::new(255, 127, 127, 255), 2));
}

#[test]
fn paint_order_is_back_image_mid_fore_over_and_layers_stack() {
    let Some(mut env) = env(1 << 10, 64) else {
        return;
    };
    let store = store_for(&mut env, Budgets::default());
    let key = ImageKey::of(b"red-order");
    store
        .insert_rgba(key, 4, 4, [255, 0, 0, 255].repeat(16))
        .unwrap();
    let mut b = ChunkBuilder::new();
    // a blue background under, the image, a green foreground over its right half
    b.back(quad(0.0, 0.0, 30.0, 30.0, BLUE));
    b.image(ImageDraw::new(Rect::new(5.0, 5.0, 20.0, 20.0), key));
    b.fore(Instance::quad(
        Rect::new(15.0, 0.0, 15.0, 30.0),
        ev_draw::color::Paint::indexed(2),
    ));
    let chunk = b.finish(Size::new(30.0, 30.0), &env.arena);
    env.begin(70.0, 30.0, 1.0, WHITE);
    let slot = env.slot(0.0, 0.0);
    env.frame.draw(&chunk, slot);
    // a mid transient above the image, a higher layer above everything
    let mid = Instance::quad(Rect::new(8.0, 8.0, 4.0, 4.0), RED.into());
    env.frame.mid(mid, slot);
    env.frame.layer();
    let covered = env.quads(&[(Rect::new(0.0, 0.0, 70.0, 3.0), Rgba::new(10, 20, 30, 255))]);
    env.frame.draw(&covered, slot);
    let (pixels, _) = env.render(&palette());
    assert_eq!(pixels.at(2, 15), BLUE, "the background is under the image");
    assert_eq!(pixels.at(7, 20), RED, "the image covers it");
    assert_eq!(pixels.at(20, 15), GREEN, "the foreground is over the image");
    assert_eq!(
        pixels.at(10, 10),
        RED,
        "a mid instance over a red image is red"
    );
    assert_eq!(
        pixels.at(5, 1),
        Rgba::new(10, 20, 30, 255),
        "a higher layer is above"
    );
}

#[test]
fn clipped_back_fills_match_blended_paint_order_at_every_scale() {
    let Some(mut env) = env(1 << 10, 64) else {
        return;
    };
    let store = store_for(&mut env, Budgets::default());
    let key = ImageKey::of(b"depth order");
    store.insert_rgba(key, 8, 8, quadrants(4)).unwrap();
    let glyph = env.atlas.image(4, 4, &quadrants(2));
    let ground = quad(0.0, 0.0, 48.0, 32.0, BLUE);
    let fills = [
        quad(0.0, 0.0, 30.0, 32.0, WHITE.with_alpha(120)),
        Instance::quad(Rect::new(2.0, 2.0, 22.0, 24.0), Paint::indexed(7)),
        quad(2.25, 14.0, 30.5, 8.0, GREEN),
        quad(6.0, 6.0, 14.0, 10.0, RED).radius(3.0),
        quad(12.0, 2.0, 16.0, 6.0, BLUE).border(1.0, GREEN.into()),
        quad(14.0, 12.0, 18.0, 8.0, WHITE.with_alpha(128)),
        Instance::shadow(Rect::new(24.0, 20.0, 8.0, 6.0), RED.into(), 0.0, 6.0),
        Instance::glyph(Rect::new(26.0, 8.0, 4.0, 4.0), glyph, BLUE.into()).color_bitmap(),
    ];
    let mut builder = ChunkBuilder::new();
    builder.back(ground);
    let base = builder.finish(Size::new(48.0, 32.0), &env.arena);
    for fill in fills {
        builder.back(fill);
    }
    let panel = builder.finish(Size::new(48.0, 32.0), &env.arena);
    let mut palette = palette();
    for scale in [1.0, 1.5, 2.0] {
        let mut expected = Vec::new();
        for retained in [false, true] {
            env.begin(48.0, 32.0, scale, Rgba::TRANSPARENT);
            let slot = env.slot(0.0, 0.0);
            // transients alone give the same paint order with no back runs
            if retained {
                env.frame.draw(&base, slot);
            } else {
                env.frame.mid(ground, slot);
            }
            env.frame.layer();
            env.frame
                .image(ImageDraw::new(Rect::new(0.0, 0.0, 40.0, 32.0), key), slot);
            env.frame.mid(quad(0.0, 9.0, 48.0, 4.0, RED), slot);
            env.frame.over(
                Instance::segment(
                    Point::new(0.0, 23.0),
                    Point::new(42.0, 23.0),
                    2.0,
                    BLUE.into(),
                ),
                slot,
            );
            env.frame.layer();
            let clipped = env.frame.slot(Slot::new(
                Point::new(2.5, 0.25),
                Rect::new(8.5, 4.25, 28.0, 25.25),
                1.0,
            ));
            if retained {
                env.frame.draw(&panel, clipped);
            } else {
                for fill in fills {
                    env.frame.mid(fill, clipped);
                }
            }
            env.frame.over(quad(8.0, 8.0, 4.0, 6.0, WHITE), slot);
            for (i, (alpha, opacity)) in [(255, 1.0), (128, 1.0), (255, 0.9995), (255, 0.5)]
                .into_iter()
                .enumerate()
            {
                palette.set(PaletteIndex(7), Rgba::new(42, 87, 190, alpha));
                env.frame.slot_mut(clipped).opacity = opacity;
                let (pixels, stats) = env.render(&palette);
                assert_eq!(stats.images, 1);
                if retained {
                    assert_eq!(stats.index_list_reused, i != 0);
                    pixels.assert_same(
                        &expected[i],
                        &format!("scale {scale}, alpha {alpha}, opacity {opacity}"),
                    );
                } else {
                    expected.push(pixels);
                }
            }
        }
    }
}

#[test]
fn a_clip_cuts_the_image() {
    let Some(mut env) = env(1 << 10, 64) else {
        return;
    };
    let store = store_for(&mut env, Budgets::default());
    let key = ImageKey::of(b"red-clip");
    store.insert_rgba(key, 4, 4, quadrants(2)).unwrap();
    let chunk = image_chunk(&env, ImageDraw::new(Rect::new(0.0, 0.0, 40.0, 40.0), key));
    env.begin(40.0, 40.0, 1.0, WHITE);
    let slot = env.frame.slot(Slot::new(
        Point::new(0.0, 0.0),
        Rect::new(0.0, 0.0, 40.0, 10.0),
        1.0,
    ));
    env.frame.draw(&chunk, slot);
    let (pixels, _) = env.render(&Palette::default());
    assert_eq!(pixels.at(5, 5), RED);
    assert_eq!(pixels.at(5, 12), WHITE, "below the clip");
}

#[test]
fn an_image_dropped_mid_flight_does_not_corrupt_its_frame() {
    let Some(mut env) = env(1 << 10, 64) else {
        return;
    };
    let store = store_for(&mut env, Budgets::default());
    let mut target = env.target(64, 64);
    for round in 0..40u8 {
        let key = ImageKey::of(&[round, 1]);
        let image = store
            .insert_rgba(key, 8, 8, [round * 6, 40, 200, 255].repeat(64))
            .unwrap();
        let chunk = image_chunk(&env, ImageDraw::new(Rect::new(0.0, 0.0, 64.0, 64.0), key));
        env.begin(64.0, 64.0, 1.0, WHITE);
        let slot = env.slot(0.0, 0.0);
        env.frame.draw(&chunk, slot);
        env.render_into(&mut target, &Palette::default());
        // the frame may still be on the GPU: forget the image at once
        store.remove(key);
        drop(image);
        drop(chunk);
        assert!(
            store.stats().live_images >= 1,
            "the frame holds the texture"
        );
        let pixels = env.read(&mut target);
        assert_eq!(
            pixels.at(32, 32),
            Rgba::new(round * 6, 40, 200, 255),
            "round {round}"
        );
    }
    // a frame with no image lets the last one go
    env.begin(64.0, 64.0, 1.0, WHITE);
    env.render_into(&mut target, &Palette::default());
    env.wait();
    env.render_into(&mut target, &Palette::default());
    assert_eq!(store.stats().live_images, 0);
}

#[test]
fn eviction_under_a_tiny_budget_then_redraw_loads_it_again() {
    let Some(mut env) = env(1 << 10, 64) else {
        return;
    };
    // 16x16 is 1024 bytes: room for one
    let store = store_for(
        &mut env,
        Budgets {
            decoded: 1024,
            textures: 1024,
        },
    );
    let keys: Vec<ImageKey> = (0..3u8).map(|n| ImageKey::of(&[n, 9])).collect();
    for (n, &key) in keys.iter().enumerate() {
        let shade = u8::try_from(n * 100).unwrap();
        store.request(key, move |_| {
            Pixels::from_straight(16, 16, [shade, 90, 90, 255].repeat(256))
        });
    }
    assert!(store.wait_idle(WAIT));
    let chunks: Vec<Chunk> = keys
        .iter()
        .map(|&k| image_chunk(&env, ImageDraw::new(Rect::new(0.0, 0.0, 16.0, 16.0), k)))
        .collect();
    let mut target = env.target(16, 16);
    // three frames, one image each, then empty frames to age them out
    for chunk in &chunks {
        env.begin(16.0, 16.0, 1.0, WHITE);
        let slot = env.slot(0.0, 0.0);
        env.frame.draw(chunk, slot);
        env.render_into(&mut target, &Palette::default());
        assert!(store.wait_idle(WAIT));
    }
    for _ in 0..3 {
        env.begin(16.0, 16.0, 1.0, WHITE);
        env.render_into(&mut target, &Palette::default());
    }
    assert!(store.wait_idle(WAIT));
    let s = store.stats();
    assert!(s.texture_bytes <= 1024 && s.evictions >= 2, "{s:?}");
    let loads = s.loads;

    // back in view: this frame has no pixels for it, a worker loads it,
    // the next frame draws it
    env.begin(16.0, 16.0, 1.0, WHITE);
    let slot = env.slot(0.0, 0.0);
    env.frame.draw(&chunks[0], slot);
    let stats = env.render_into(&mut target, &Palette::default());
    assert_eq!((stats.images, stats.images_missing), (0, 1));
    assert_eq!(env.read(&mut target).at(8, 8), WHITE);
    assert!(store.wait_idle(WAIT));
    env.begin(16.0, 16.0, 1.0, WHITE);
    let slot = env.slot(0.0, 0.0);
    env.frame.draw(&chunks[0], slot);
    let stats = env.render_into(&mut target, &Palette::default());
    assert_eq!(stats.images, 1);
    assert_eq!(env.read(&mut target).at(8, 8), Rgba::new(0, 90, 90, 255));
    assert!(store.stats().loads > loads, "decoded again");
}

#[test]
fn the_same_key_in_two_chunks_is_one_texture() {
    let Some(mut env) = env(1 << 10, 64) else {
        return;
    };
    let store = store_for(&mut env, Budgets::default());
    let key = ImageKey::of(b"shared-gpu");
    store.request(key, |_| {
        Pixels::from_straight(4, 4, [0, 0, 255, 255].repeat(16))
    });
    assert!(store.wait_idle(WAIT));
    let a = image_chunk(&env, ImageDraw::new(Rect::new(0.0, 0.0, 10.0, 10.0), key));
    let b = image_chunk(&env, ImageDraw::new(Rect::new(0.0, 0.0, 10.0, 10.0), key));
    env.begin(30.0, 10.0, 1.0, WHITE);
    let (sa, sb): (SlotId, SlotId) = (env.slot(0.0, 0.0), env.slot(20.0, 0.0));
    env.frame.draw(&a, sa);
    env.frame.draw(&b, sb);
    let (pixels, stats) = env.render(&Palette::default());
    assert_eq!(stats.images, 2);
    assert_eq!(pixels.at(5, 5), BLUE);
    assert_eq!(pixels.at(25, 5), BLUE);
    let s = store.stats();
    assert_eq!((s.entries, s.live_images, s.loads), (1, 1, 1));
}
