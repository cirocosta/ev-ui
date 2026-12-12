//! The Metal renderer against exact pixels: frames render into offscreen
//! BGRA8 textures and read back. Skipped, with a message, without a Metal
//! device.
#![cfg(target_os = "macos")]
// pixel arithmetic on small, known values
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::many_single_char_names,
    clippy::similar_names,
    clippy::too_many_lines
)]

mod support;

use ev_draw::chunk::ChunkBuilder;
use ev_draw::color::{Paint, Palette, PaletteIndex, Rgba};
use ev_draw::frame::Slot;
use ev_draw::geom::{Point, Rect, Size};
use ev_draw::instance::Instance;
use support::{BLACK, BLUE, GREEN, RED, WHITE, env, null_scene, oracle, quad, text_chunk};

fn rgba(p: Rgba) -> [u8; 4] {
    [p.r, p.g, p.b, p.a]
}

#[test]
fn oversized_backs_keep_the_blended_coverage_inside_a_small_clip() {
    let Some(mut env) = env(64, 64) else { return };
    let wide = Rect::new(0.0, 0.0, 67_108_864.0, 8.0);
    let tall = Rect::new(0.0, 0.0, 16.0, 67_108_864.0);
    for (rect, clip) in [
        (wide, Rect::new(0.0, 0.0, 1.0, 8.0)),
        (tall, Rect::new(0.0, 0.0, 16.0, 1.0)),
        (wide, Rect::new(0.375, 0.125, 1.25, 4.5)),
    ] {
        let chunk = env.quads(&[(rect, RED)]);
        for scale in [1.0, 1.5, 2.0] {
            let mut draw = |back| {
                env.begin(16.0, 8.0, scale, Rgba::TRANSPARENT);
                let slot = env.frame.slot(Slot::new(Point::default(), clip, 1.0));
                if back {
                    env.frame.draw(&chunk, slot);
                } else {
                    env.frame.mid(Instance::quad(rect, RED.into()), slot);
                }
                env.render(&Palette::default()).0
            };
            let blended = draw(false);
            draw(true).assert_same(&blended, &format!("{rect:?} clip {clip:?} at {scale}"));
        }
    }
}

#[test]
fn rounded_backs_over_a_page_match_blending_through_the_rim_and_clip() {
    let Some(mut env) = env(64, 64) else { return };
    let size = Size::new(112.0, 96.0);
    // keep depth active even when the only card is translucent or off grid.
    let page = env.quads(&[(Rect::new(0.0, 0.0, size.w, size.h), RED)]);
    let mut builder = ChunkBuilder::new();
    let mut palette = Palette::default();
    let card = |rect| Instance::quad(rect, Paint::indexed(7)).radius(7.25);
    let whole = card(Rect::new(8.0, 8.0, 96.0, 80.0));
    let clip = Rect::new(3.25, 5.5, 86.375, 61.75);
    for quad in [
        whole,
        whole.radius(0.25),
        whole.border(12.0, BLUE.into()),
        whole.round_ends(7.25, true, false),
        card(Rect::new(8.25, 8.0, 96.5, 80.0)),
        // expose opposite edges on either side of the precision limit.
        card(Rect::new(-8_388_507.0, 8.0, 8_388_607.0, 80.0)),
        card(Rect::new(8.0, 8.0, 96.0, 67_108_864.0)),
    ] {
        builder.back(quad);
        let chunk = builder.finish(size, &env.arena);
        for scale in [1.0, 1.5, 2.0] {
            for (alpha, opacity, bounds) in [
                (255, 1.0, Rect::default()),
                (255, 1.0, clip),
                (254, 1.0, clip),
                (255, 0.9995, clip),
                (255, 0.5, clip),
            ] {
                palette.set(PaletteIndex(7), GREEN.with_alpha(alpha));
                let mut draw = |back| {
                    env.begin(size.w, size.h, scale, Rgba::TRANSPARENT);
                    let base = env.slot(0.0, 0.0);
                    env.frame.draw(&page, base);
                    let slot = env.slot(0.0, 0.0);
                    if back {
                        env.frame.draw(&chunk, slot);
                    } else {
                        env.frame.mid(quad, slot);
                    }
                    *env.frame.slot_mut(slot) = Slot::new(Point::new(0.375, -1.5), bounds, opacity);
                    let (pixels, stats) = env.render(&palette);
                    assert_eq!(stats.instances, 2);
                    assert_eq!(stats.draw_calls, if back { 2 } else { 3 });
                    pixels
                };
                let blended = draw(false);
                draw(true).assert_same(
                    &blended,
                    &format!("{quad:?} scale {scale} alpha {alpha} opacity {opacity} {bounds:?}"),
                );
            }
        }
    }
}

#[test]
fn a_plain_middle_between_two_rounded_caps_can_enable_depth_on_its_own() {
    let Some(mut env) = env(64, 64) else { return };
    let mut builder = ChunkBuilder::new();
    let piece = |y, h| quad(0.0, y, 128.0, h, RED);
    builder.back_at(
        0,
        [
            piece(0.0, 12.0).round_ends(6.0, true, false),
            piece(12.0, 40.0),
            piece(52.0, 12.0).round_ends(6.0, false, true),
        ],
    );
    let card = builder.finish(Size::new(128.0, 64.0), &env.arena);
    env.begin(128.0, 64.0, 1.0, Rgba::TRANSPARENT);
    let slot = env.slot(0.0, 0.0);
    env.frame.draw(&card, slot);
    let (pixels, stats) = env.render(&Palette::default());
    assert_eq!((stats.instances, stats.draw_calls), (3, 2));
    env.begin(128.0, 64.0, 1.0, Rgba::TRANSPARENT);
    let slot = env.slot(0.0, 0.0);
    env.frame.mid(piece(0.0, 64.0).radius(6.0), slot);
    pixels.assert_same(&env.render(&Palette::default()).0, "a split card");
}

#[test]
fn a_solid_quad_has_exact_edges_at_scale_1_and_2() {
    let Some(mut env) = env(1 << 12, 256) else {
        return;
    };
    let chunk = env.quads(&[(Rect::new(10.0, 10.0, 20.0, 15.0), RED)]);
    for scale in [1.0_f32, 2.0] {
        env.begin(64.0, 48.0, scale, WHITE);
        let slot = env.slot(0.0, 0.0);
        env.frame.draw(&chunk, slot);
        let (pixels, stats) = env.render(&Palette::default());
        let s = scale as usize;
        for (x, y, inside) in [
            (10 * s, 10 * s, true),
            (30 * s - 1, 25 * s - 1, true),
            (10 * s - 1, 10 * s, false),
            (10 * s, 10 * s - 1, false),
            (30 * s, 20 * s, false),
            (20 * s, 25 * s, false),
            (0, 0, false),
        ] {
            let want = if inside { RED } else { WHITE };
            assert_eq!(
                rgba(pixels.at(x, y)),
                rgba(want),
                "({x},{y}) at scale {scale}"
            );
        }
        let expected = oracle(
            [(chunk_instance(10.0, 10.0, 20.0, 15.0, RED), Slot::default())].into_iter(),
            64 * s,
            48 * s,
            scale,
            WHITE,
            &Palette::default(),
        );
        pixels.assert_same(&expected, "solid quad");
        assert_eq!(stats.draw_calls, 2);
        assert_eq!(stats.instances, 1);
    }
}

fn chunk_instance(x: f32, y: f32, w: f32, h: f32, c: Rgba) -> Instance {
    quad(x, y, w, h, c)
}

#[test]
fn a_diagonal_segment_has_round_caps_and_clips_at_both_scales() {
    let Some(mut env) = env(1 << 12, 256) else {
        return;
    };
    let first = Point::new(8.0, 8.0);
    let last = Point::new(28.0, 28.0);
    for (from, to) in [(first, last), (last, first)] {
        let segment = Instance::segment(from, to, 4.0, RED.into());
        assert_eq!(segment.rect(), Rect::new(6.0, 6.0, 24.0, 24.0));
        for scale in [1.0_f32, 2.0] {
            let s = scale as usize;
            for (clip, before_clip) in [
                (Rect::default(), RED),
                (Rect::new(16.0, 0.0, 40.0, 64.0), WHITE),
            ] {
                env.begin(64.0, 64.0, scale, WHITE);
                let slot = env.frame.slot(Slot::new(Point::new(2.0, 3.0), clip, 1.0));
                env.frame.mid(segment, slot);
                let (pixels, stats) = env.render(&Palette::default());
                let at = |x, y| pixels.at(x * s, y * s);
                assert_eq!(at(20, 21), RED, "shaft");
                assert_eq!(at(9, 10), before_clip, "cap extends beyond its endpoint");
                assert_eq!(at(7, 11), WHITE, "outside the round cap");
                assert_eq!(at(15, 16), before_clip, "left of the clip boundary");
                assert_eq!(at(16, 17), RED, "inside the clip boundary");
                assert_eq!(at(11, 28), WHITE, "outside the strip");
                let edge = at(18, 22).g;
                assert!(edge > RED.g && edge < WHITE.g, "antialiased edge");
                assert_eq!(stats.instances, 1);
            }
        }
    }
}

#[test]
fn a_rounded_quad_covers_its_corner_partially() {
    let Some(mut env) = env(1 << 12, 256) else {
        return;
    };
    let mut b = ChunkBuilder::new();
    b.back(Instance::quad(Rect::new(4.0, 4.0, 24.0, 24.0), WHITE.into()).radius(8.0));
    // zero-size instances draw nothing
    b.back(Instance::quad(
        Rect::new(40.0, 4.0, 0.0, 10.0),
        WHITE.into(),
    ));
    b.back(Instance::quad(Rect::new(40.0, 4.0, 10.0, 0.0), WHITE.into()).radius(3.0));
    let chunk = b.finish(Size::new(64.0, 32.0), &env.arena);
    env.begin(64.0, 32.0, 1.0, BLACK);
    let slot = env.slot(0.0, 0.0);
    env.frame.draw(&chunk, slot);
    let (pixels, _) = env.render(&Palette::default());

    assert_eq!(rgba(pixels.at(16, 16)), rgba(WHITE), "center");
    assert_eq!(
        rgba(pixels.at(4, 4)),
        rgba(BLACK),
        "the corner pixel is outside the arc"
    );
    // pixel (6,6): its center is 7.78 from the arc's center, 0.22 inside
    let distance = (5.5_f32 * 5.5 * 2.0).sqrt() - 8.0;
    let expected = (0.5 - distance).clamp(0.0, 1.0) * 255.0;
    let got = f32::from(pixels.at(6, 6).r);
    assert!(
        (got - expected).abs() <= 2.0,
        "partial coverage {got}, expected {expected}"
    );
    assert!(got > 0.0 && got < 255.0);
    // the straight edge between the arcs is exact
    assert_eq!(rgba(pixels.at(16, 4)), rgba(WHITE));
    assert_eq!(rgba(pixels.at(16, 3)), rgba(BLACK));
    // nothing drew at the zero-size instances
    for x in 38..52 {
        for y in 2..16 {
            assert_eq!(rgba(pixels.at(x, y)), rgba(BLACK), "({x},{y})");
        }
    }
}

#[test]
fn translucent_quads_can_round_just_one_end_without_a_dark_band() {
    let Some(mut env) = env(1 << 12, 256) else {
        return;
    };
    // desk gives each row a local origin and the frame snaps its slot.
    for (scale, origin) in [(1.0_f32, 0.0), (1.0, 0.5), (1.5, 0.5), (2.0, 0.5)] {
        let px = |x: f32| (x * scale).round() as usize;
        let py = |y: f32| (y * scale + origin).round() as usize;
        env.begin(32.0, 32.0, scale, WHITE);
        for (y, top, bottom) in [
            (4.0, true, false),
            (12.0, false, false),
            (20.0, false, true),
        ] {
            let slot = env.slot(0.0, y + origin / scale);
            let rect = Rect::new(4.0, 0.0, 24.0, 8.0);
            env.frame.mid(
                Instance::quad(rect, Rgba::hex(0x0000_0080).into()).round_ends(4.0, top, bottom),
                slot,
            );
        }
        let (pixels, _) = env.render(&Palette::default());
        let gray = pixels.at(px(16.0), py(16.0));
        assert_eq!(gray.r, 127, "the fill blends exactly once");
        for y in py(4.0)..py(28.0) {
            assert_eq!(pixels.at(px(16.0), y), gray, "the fill is even at y={y}");
        }
        for x in [px(4.0), px(28.0) - 1] {
            assert_eq!(pixels.at(x, py(4.0)), WHITE, "outer top corners round");
            assert_eq!(
                pixels.at(x, py(28.0) - 1),
                WHITE,
                "outer bottom corners round"
            );
            for y in [py(12.0) - 1, py(12.0), py(20.0) - 1, py(20.0)] {
                assert_eq!(pixels.at(x, y), gray, "inner corners are square");
            }
        }
    }
}

#[test]
fn a_border_is_inside_the_rectangle() {
    let Some(mut env) = env(1 << 12, 256) else {
        return;
    };
    let mut b = ChunkBuilder::new();
    b.back(Instance::quad(Rect::new(4.0, 4.0, 20.0, 20.0), GREEN.into()).border(2.0, RED.into()));
    b.back(
        Instance::quad(Rect::new(32.0, 4.0, 24.0, 24.0), GREEN.into())
            .radius(8.0)
            .border(3.0, RED.into()),
    );
    let chunk = b.finish(Size::new(64.0, 32.0), &env.arena);
    env.begin(64.0, 32.0, 1.0, WHITE);
    let slot = env.slot(0.0, 0.0);
    env.frame.draw(&chunk, slot);
    let (pixels, _) = env.render(&Palette::default());

    // square: a 2 px rim, drawn inside the 4..24 rectangle
    for (x, y, want) in [
        (4, 4, RED),
        (5, 14, RED),
        (6, 14, GREEN),
        (21, 14, GREEN),
        (22, 14, RED),
        (23, 14, RED),
        (14, 23, RED),
        (14, 22, RED),
        (14, 21, GREEN),
        (3, 14, WHITE),
        (24, 14, WHITE),
    ] {
        assert_eq!(rgba(pixels.at(x, y)), rgba(want), "square ({x},{y})");
    }
    // rounded: rim at the middle of each edge, fill inside, center exact
    for (x, y, want) in [
        (44, 4, RED),
        (44, 6, RED),
        (44, 7, GREEN),
        (44, 16, GREEN),
        (32, 16, RED),
        (34, 16, RED),
        (35, 16, GREEN),
        (44, 27, RED),
    ] {
        assert_eq!(rgba(pixels.at(x, y)), rgba(want), "rounded ({x},{y})");
    }
}

#[test]
fn a_radius_larger_than_half_the_side_clamps() {
    let Some(mut env) = env(1 << 12, 256) else {
        return;
    };
    let mut b = ChunkBuilder::new();
    b.back(Instance::quad(Rect::new(2.0, 2.0, 16.0, 10.0), WHITE.into()).radius(5.0));
    b.back(Instance::quad(Rect::new(22.0, 2.0, 16.0, 10.0), WHITE.into()).radius(500.0));
    let chunk = b.finish(Size::new(64.0, 16.0), &env.arena);
    env.begin(64.0, 16.0, 1.0, BLACK);
    let slot = env.slot(0.0, 0.0);
    env.frame.draw(&chunk, slot);
    let (pixels, _) = env.render(&Palette::default());
    // 5 is half the smaller side, so both quads are the same stadium
    for y in 0..16 {
        for x in 0..20 {
            assert_eq!(
                rgba(pixels.at(x, y)),
                rgba(pixels.at(x + 20, y)),
                "({x},{y}) differs between radius 5 and 500"
            );
        }
    }
    assert_eq!(rgba(pixels.at(10, 7)), rgba(WHITE));
    assert_eq!(rgba(pixels.at(2, 2)), rgba(BLACK));
}

#[test]
fn palette_colors_change_without_uploading_instances_or_indices() {
    let Some(mut env) = env(1 << 12, 256) else {
        return;
    };
    let mut b = ChunkBuilder::new();
    b.back(Instance::quad(
        Rect::new(2.0, 2.0, 10.0, 10.0),
        Paint::indexed(1),
    ));
    b.back(
        Instance::quad(Rect::new(14.0, 2.0, 10.0, 10.0), Paint::indexed(2))
            .border(2.0, Paint::indexed(3)),
    );
    // indexed alpha scales the palette's alpha
    b.back(Instance::quad(
        Rect::new(26.0, 2.0, 10.0, 10.0),
        Paint::Indexed {
            index: PaletteIndex(1),
            alpha: 0,
        },
    ));
    let chunk = b.finish(Size::new(40.0, 16.0), &env.arena);

    let mut one = Palette::default();
    one.set(PaletteIndex(1), RED);
    one.set(PaletteIndex(2), GREEN);
    one.set(PaletteIndex(3), BLUE);
    let mut two = one.clone();
    two.set(PaletteIndex(1), BLUE);
    two.set(PaletteIndex(2), RED);
    two.set(PaletteIndex(3), GREEN);

    env.begin(40.0, 16.0, 1.0, WHITE);
    let slot = env.slot(0.0, 0.0);
    env.frame.draw(&chunk, slot);
    let (first, s1) = env.render(&one);
    assert!(!s1.index_list_reused && s1.index_bytes > 0);
    assert_eq!(rgba(first.at(5, 5)), rgba(RED));
    assert_eq!(rgba(first.at(20, 8)), rgba(GREEN));
    assert_eq!(rgba(first.at(14, 8)), rgba(BLUE));
    assert_eq!(rgba(first.at(30, 5)), rgba(WHITE), "alpha 0 draws nothing");

    let (second, s2) = env.render(&two);
    assert!(s2.index_list_reused);
    assert_eq!(s2.index_bytes, 0);
    assert_eq!(rgba(second.at(5, 5)), rgba(BLUE));
    assert_eq!(rgba(second.at(20, 8)), rgba(RED));
    assert_eq!(rgba(second.at(14, 8)), rgba(GREEN));
}

fn blend(src: Rgba, alpha: f32, dst: Rgba) -> [f32; 3] {
    let mix = |s: u8, d: u8| f32::from(s) * alpha + f32::from(d) * (1.0 - alpha);
    [mix(src.r, dst.r), mix(src.g, dst.g), mix(src.b, dst.b)]
}

#[test]
fn alpha_blends_over_what_is_below_and_slot_opacity_multiplies() {
    let Some(mut env) = env(1 << 12, 256) else {
        return;
    };
    let mut b = ChunkBuilder::new();
    b.back(quad(2.0, 2.0, 20.0, 20.0, RED));
    b.back(quad(12.0, 12.0, 20.0, 20.0, BLUE.with_alpha(128)));
    b.back(quad(40.0, 2.0, 10.0, 10.0, GREEN));
    b.back(quad(40.0, 20.0, 10.0, 10.0, GREEN.with_alpha(128)));
    let chunk = b.finish(Size::new(64.0, 40.0), &env.arena);
    env.begin(64.0, 40.0, 1.0, WHITE);
    let plain = env.slot(0.0, 0.0);
    env.frame.draw(&chunk, plain);
    let (pixels, _) = env.render(&Palette::default());

    let check = |x: usize, y: usize, want: [f32; 3]| {
        let got = pixels.at(x, y);
        for (g, w) in [got.r, got.g, got.b].into_iter().zip(want) {
            assert!(
                (f32::from(g) - w).abs() <= 1.0,
                "({x},{y}) got {got:?}, expected {want:?}"
            );
        }
        assert_eq!(got.a, 255);
    };
    check(5, 5, [255.0, 0.0, 0.0]);
    // 50% blue over opaque red
    check(15, 15, blend(BLUE, 128.0 / 255.0, RED));
    // 50% blue over the white clear
    check(28, 28, blend(BLUE, 128.0 / 255.0, WHITE));
    check(44, 25, blend(GREEN, 128.0 / 255.0, WHITE));

    // opacity from the slot multiplies the instance's own alpha
    env.begin(64.0, 40.0, 1.0, WHITE);
    let slot = env
        .frame
        .slot(Slot::new(Point::default(), Rect::default(), 0.5));
    env.frame.draw(&chunk, slot);
    let (faded, _) = env.render(&Palette::default());
    let got = faded.at(44, 6);
    assert!(
        (f32::from(got.g) - 255.0).abs() <= 1.0 && (f32::from(got.r) - 127.5).abs() <= 1.0,
        "{got:?}"
    );
    let got = faded.at(44, 25);
    let quarter = blend(GREEN, 0.5 * 128.0 / 255.0, WHITE);
    assert!(
        (f32::from(got.r) - quarter[0]).abs() <= 1.5,
        "{got:?} vs {quarter:?}"
    );
}

#[test]
fn glyph_boxes_land_where_the_instances_say_in_the_paint_color() {
    let Some(mut env) = env(1 << 12, 256) else {
        return;
    };
    for scale in [1.0_f32, 2.0] {
        let chunk = text_chunk(
            &env.arena,
            &env.atlas,
            "Hello, Metal 42",
            Point::new(3.0, 2.0),
            ev_draw::geom::Scale(scale),
            None,
            Paint::indexed(7),
        );
        let mut palette = Palette::default();
        palette.set(PaletteIndex(7), Rgba::new(10, 200, 90, 255));
        env.begin(120.0, 20.0, scale, WHITE);
        let slot = env.slot(0.0, 0.0);
        env.frame.draw(&chunk, slot);
        let (pixels, stats) = env.render(&palette);
        assert!(stats.instances >= 10);

        // the same text, resolved by the headless backend
        let resolved = null_scene(scale, "Hello, Metal 42", None);
        let expected = oracle(
            resolved.into_iter(),
            (120.0 * scale) as usize,
            (20.0 * scale) as usize,
            scale,
            WHITE,
            &palette,
        );
        pixels.assert_same(&expected, "text");
        // the glyphs drew something
        assert!(
            pixels
                .diff(
                    &oracle(
                        std::iter::empty(),
                        pixels.w,
                        pixels.h,
                        scale,
                        WHITE,
                        &palette
                    ),
                    0
                )
                .len()
                > 100
        );
    }
}

#[test]
fn a_color_bitmap_draws_its_own_pixels() {
    let Some(mut env) = env(1 << 12, 256) else {
        return;
    };
    // 3x2, each pixel a different opaque color
    let colors = [RED, GREEN, BLUE, BLACK, WHITE, Rgba::new(10, 20, 30, 255)];
    let rgba_bytes: Vec<u8> = colors.iter().flat_map(|c| rgba(*c)).collect();
    let slot_id = env.atlas.image(3, 2, &rgba_bytes);
    let mut b = ChunkBuilder::new();
    // the paint is a bright color that must not show
    b.fore(
        Instance::glyph(
            Rect::new(5.0, 6.0, 3.0, 2.0),
            slot_id,
            Rgba::new(1, 2, 3, 255).into(),
        )
        .color_bitmap(),
    );
    let chunk = b.finish(Size::new(16.0, 16.0), &env.arena);
    env.begin(16.0, 16.0, 1.0, Rgba::new(200, 100, 50, 255));
    let slot = env.slot(0.0, 0.0);
    env.frame.draw(&chunk, slot);
    let (pixels, _) = env.render(&Palette::default());
    for (i, want) in colors.iter().enumerate() {
        let (x, y) = (5 + i % 3, 6 + i / 3);
        assert_eq!(rgba(pixels.at(x, y)), rgba(*want), "pixel {i}");
    }
    assert_eq!(rgba(pixels.at(8, 6)), [200, 100, 50, 255]);
    assert_eq!(rgba(pixels.at(4, 6)), [200, 100, 50, 255]);
    assert_eq!(rgba(pixels.at(5, 8)), [200, 100, 50, 255]);
}

#[test]
fn image_glyphs_filter_inside_their_bitmap_with_raw_coverage() {
    use ev_draw::atlas::GlyphKey;
    use ev_draw::text::FontId;

    let Some(mut env) = env(1 << 12, 64) else {
        return;
    };
    env.renderer.set_text_contrast(1.0);
    let mut b = ChunkBuilder::new();
    b.use_atlas(&env.atlas);
    let mask = env.atlas.glyph(
        GlyphKey {
            font: FontId(0),
            glyph: 1,
            size_q: 40,
            subpixel: 0,
        },
        &mut |bitmap| {
            bitmap.width = 2;
            bitmap.height = 1;
            bitmap.data.extend_from_slice(&[64, 192]);
        },
    );
    let color = env.atlas.image(2, 1, &[255, 0, 0, 255, 0, 0, 255, 255]);
    b.fore(Instance::image_glyph(
        Rect::new(1.0, 1.0, 4.0, 1.0),
        mask,
        WHITE.into(),
    ));
    b.fore(Instance::glyph(
        Rect::new(1.0, 2.0, 2.0, 1.0),
        mask,
        WHITE.into(),
    ));
    b.fore(
        Instance::image_glyph(Rect::new(1.0, 3.0, 4.0, 1.0), color, GREEN.into()).color_bitmap(),
    );
    let chunk = b.finish(Size::new(8.0, 8.0), &env.arena);
    env.begin(8.0, 8.0, 1.0, BLACK);
    let slot = env.slot(0.0, 0.0);
    env.frame.draw(&chunk, slot);
    let (pixels, _) = env.render(&Palette::default());

    for (x, coverage) in [64, 96, 160, 192].into_iter().enumerate() {
        let actual = rgba(pixels.at(x + 1, 1));
        assert!(actual[..3].iter().all(|&c| c.abs_diff(coverage) <= 1));
        assert_eq!(actual[3], 255);
    }
    assert!(pixels.at(1, 2).r > 64, "ordinary text keeps contrast");
    for (x, red) in [255, 191, 64, 0].into_iter().enumerate() {
        let actual = pixels.at(x + 1, 3);
        assert!(actual.r.abs_diff(red) <= 1);
        assert_eq!(actual.g, 0);
        assert!(actual.b.abs_diff(255 - red) <= 1);
        assert_eq!(actual.a, 255);
    }
}

#[test]
fn layers_draw_back_mid_fore_over() {
    let Some(mut env) = env(1 << 12, 256) else {
        return;
    };
    // each layer's rectangle overlaps the next one's by 10 px
    let mut b = ChunkBuilder::new();
    b.back(quad(0.0, 0.0, 30.0, 30.0, RED));
    b.fore(quad(20.0, 20.0, 30.0, 30.0, BLUE));
    let chunk = b.finish(Size::new(60.0, 60.0), &env.arena);
    let mut b = ChunkBuilder::new();
    b.back(quad(10.0, 10.0, 30.0, 30.0, Rgba::new(255, 255, 0, 255)));
    let second = b.finish(Size::new(60.0, 60.0), &env.arena);

    let build = |env: &mut support::Env| {
        env.begin(64.0, 64.0, 1.0, WHITE);
        let s = env.slot(0.0, 0.0);
        // submitted out of order on purpose
        env.frame.over(quad(25.0, 25.0, 30.0, 30.0, BLACK), s);
        env.frame.draw(&chunk, s);
        env.frame.mid(quad(15.0, 15.0, 30.0, 30.0, GREEN), s);
        env.frame.draw(&second, s);
    };
    build(&mut env);
    let (pixels, _) = env.render(&Palette::default());
    // red < yellow (second back span) < green (mid) < blue (fore) < black (over)
    for (x, y, want) in [
        (5, 5, RED),
        (12, 12, Rgba::new(255, 255, 0, 255)),
        (17, 17, GREEN),
        (22, 22, BLUE),
        (27, 27, BLACK),
        (42, 42, BLACK),
        (55, 10, WHITE),
    ] {
        assert_eq!(rgba(pixels.at(x, y)), rgba(want), "({x},{y})");
    }

    // and the headless renderer resolves the same order to the same picture
    let heap = std::sync::Arc::new(ev_draw::arena::HeapBlocks::new());
    let arena = ev_draw::arena::Arena::new(heap.clone(), 1 << 12);
    let mut b = ChunkBuilder::new();
    b.back(quad(0.0, 0.0, 30.0, 30.0, RED));
    b.fore(quad(20.0, 20.0, 30.0, 30.0, BLUE));
    let c1 = b.finish(Size::new(60.0, 60.0), &arena);
    let mut b = ChunkBuilder::new();
    b.back(quad(10.0, 10.0, 30.0, 30.0, Rgba::new(255, 255, 0, 255)));
    let c2 = b.finish(Size::new(60.0, 60.0), &arena);
    let mut null = ev_draw::render::NullRenderer::new(arena, heap, ev_draw::atlas::Atlas::new(64));
    let mut frame = ev_draw::frame::Frame::new();
    frame.begin(Size::new(64.0, 64.0), ev_draw::geom::Scale(1.0), WHITE);
    let s = frame.slot(Slot::default());
    frame.over(quad(25.0, 25.0, 30.0, 30.0, BLACK), s);
    frame.draw(&c1, s);
    frame.mid(quad(15.0, 15.0, 30.0, 30.0, GREEN), s);
    frame.draw(&c2, s);
    ev_draw::render::Renderer::render(&mut null, &frame, &Palette::default());
    let expected = oracle(null.resolved(), 64, 64, 1.0, WHITE, &Palette::default());
    pixels.assert_same(&expected, "metal against the null renderer's order");
}

#[test]
fn a_slot_clip_cuts_exactly_and_a_zero_clip_means_no_clip() {
    let Some(mut env) = env(1 << 12, 256) else {
        return;
    };
    let chunk = env.quads(&[(Rect::new(0.0, 0.0, 50.0, 50.0), RED)]);
    let at = |env: &mut support::Env, clip: Rect, scale: f32| {
        env.begin(64.0, 64.0, scale, WHITE);
        let slot = env.frame.slot(Slot::new(Point::new(10.0, 10.0), clip, 1.0));
        env.frame.draw(&chunk, slot);
        env.render(&Palette::default()).0
    };
    for scale in [1.0_f32, 2.0] {
        let s = scale as usize;
        let pixels = at(&mut env, Rect::new(20.0, 22.0, 15.0, 10.0), scale);
        let (x0, y0, x1, y1) = (20 * s, 22 * s, 35 * s, 32 * s);
        for (x, y, inside) in [
            (x0, y0, true),
            (x1 - 1, y1 - 1, true),
            (x0 - 1, y0, false),
            (x0, y0 - 1, false),
            (x1, y0, false),
            (x0, y1, false),
            (12 * s, 12 * s, false),
        ] {
            let want = if inside { RED } else { WHITE };
            assert_eq!(
                rgba(pixels.at(x, y)),
                rgba(want),
                "({x},{y}) at scale {scale}"
            );
        }
        let expected = oracle(
            [(
                quad(0.0, 0.0, 50.0, 50.0, RED),
                Slot::new(
                    Point::new(10.0, 10.0),
                    Rect::new(20.0, 22.0, 15.0, 10.0),
                    1.0,
                ),
            )]
            .into_iter(),
            64 * s,
            64 * s,
            scale,
            WHITE,
            &Palette::default(),
        );
        pixels.assert_same(&expected, "clip");
    }
    // zero width or zero height: no clip, the whole chunk shows
    for clip in [
        Rect::new(0.0, 0.0, 0.0, 0.0),
        Rect::new(20.0, 20.0, 0.0, 10.0),
        Rect::new(20.0, 20.0, 10.0, 0.0),
    ] {
        let pixels = at(&mut env, clip, 1.0);
        assert_eq!(rgba(pixels.at(10, 10)), rgba(RED), "{clip:?}");
        assert_eq!(rgba(pixels.at(59, 59)), rgba(RED), "{clip:?}");
        assert_eq!(rgba(pixels.at(60, 60)), rgba(WHITE), "{clip:?}");
    }
    // a clip entirely outside the chunk draws nothing
    let pixels = at(&mut env, Rect::new(0.0, 0.0, 5.0, 5.0), 1.0);
    assert_eq!(rgba(pixels.at(2, 2)), rgba(WHITE));
}

#[test]
fn slot_offsets_round_to_whole_device_pixels() {
    let Some(mut env) = env(1 << 12, 256) else {
        return;
    };
    let mut b = ChunkBuilder::new();
    b.back(quad(0.0, 0.0, 10.0, 10.0, RED));
    let chunk = b.finish(Size::new(10.0, 10.0), &env.arena);
    let first_red = |p: &support::Pixels, y: usize| (0..p.w).find(|&x| p.at(x, y) == RED);
    // logical offsets with their device offset at each scale: halves round up
    let cases: [(f32, [(f32, usize); 6]); 2] = [
        (
            1.5,
            [(0.0, 0), (1.0, 2), (2.0, 3), (3.0, 5), (0.2, 0), (0.4, 1)],
        ),
        (
            2.0,
            [
                (0.0, 0),
                (3.0, 6),
                (3.25, 7),
                (3.2, 6),
                (0.25, 1),
                (1.75, 4),
            ],
        ),
    ];
    for (scale, offsets) in cases {
        let glyphs = text_chunk(
            &env.arena,
            &env.atlas,
            "M",
            Point::new(0.0, 0.0),
            ev_draw::geom::Scale(scale),
            None,
            Paint::Literal(BLUE),
        );
        for (offset, device) in offsets {
            env.begin(40.0, 40.0, scale, WHITE);
            let slot = env.slot(offset, 0.0);
            env.frame.draw(&chunk, slot);
            // the glyph sits below the rectangle, in a slot of its own
            let lower = env.slot(offset, 20.0);
            env.frame.draw(&glyphs, lower);
            let (pixels, _) = env.render(&Palette::default());
            let width = (10.0 * scale).round() as usize;
            let row = 2;
            assert_eq!(
                first_red(&pixels, row),
                Some(device),
                "rect, offset {offset} at {scale}"
            );
            assert_eq!(rgba(pixels.at(device + width - 1, row)), rgba(RED));
            assert_eq!(
                rgba(pixels.at(device + width, row)),
                rgba(WHITE),
                "no antialiased edge"
            );
            // glyph boxes have whole-pixel edges, moved by the same amount
            assert_eq!(
                first_blue_column(&pixels),
                device,
                "glyph, offset {offset} at {scale}"
            );
        }
    }
}

fn first_blue_column(p: &support::Pixels) -> usize {
    (0..p.w)
        .find(|&x| (0..p.h).any(|y| p.at(x, y) == BLUE))
        .expect("blue glyph pixels")
}

#[test]
fn a_scroll_step_reuses_the_index_list_and_moves_the_pixels() {
    let Some(mut env) = env(1 << 12, 256) else {
        return;
    };
    let a = env.quads(&[(Rect::new(0.0, 0.0, 10.0, 10.0), RED)]);
    let b = env.quads(&[(Rect::new(0.0, 0.0, 10.0, 10.0), BLUE)]);
    let mut frames = Vec::new();
    for offset in [0.0_f32, 7.0] {
        env.begin(40.0, 40.0, 1.0, WHITE);
        let s0 = env.slot(0.0, offset);
        let s1 = env.slot(15.0, offset);
        env.frame.draw(&a, s0);
        env.frame.draw(&b, s1);
        frames.push(env.render(&Palette::default()));
    }
    let (p0, s0) = &frames[0];
    let (p1, s1) = &frames[1];
    assert!(!s0.index_list_reused);
    assert!(s1.index_list_reused);
    assert_eq!(s1.index_bytes, 0);
    assert!(s1.slot_bytes > 0);
    assert_eq!(rgba(p0.at(5, 5)), rgba(RED));
    assert_eq!(rgba(p0.at(5, 12)), rgba(WHITE));
    assert_eq!(rgba(p1.at(5, 5)), rgba(WHITE), "the chunk moved down");
    assert_eq!(rgba(p1.at(5, 12)), rgba(RED));
    assert_eq!(rgba(p1.at(20, 12)), rgba(BLUE));
}
