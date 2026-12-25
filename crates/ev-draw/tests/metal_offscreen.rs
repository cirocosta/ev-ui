//! `OffscreenTarget`: checked creation, and a readback that waits for the
//! target's own latest frame so callers never wait or pass a fence.
//! Skipped, with a message, without a Metal device.
#![cfg(target_os = "macos")]

mod support;

use ev_draw::arena::Arena;
use ev_draw::chunk::{Chunk, ChunkBuilder};
use ev_draw::color::{Paint, Palette, PaletteIndex, Rgba};
use ev_draw::geom::{Rect, Size};
use ev_draw::instance::Instance;
use ev_draw::metal::{Present, Target};
use support::{BLUE, RED, WHITE, env};

#[test]
fn creation_rejects_zero_and_overflowing_sizes() {
    let Some(env) = env(1 << 10, 64) else { return };
    for (w, h) in [
        (0, 8),
        (8, 0),
        (0, 0),
        (usize::MAX, 2),
        (2, usize::MAX),
        (usize::MAX / 4, 1),
        (1 << 40, 1 << 40),
    ] {
        let made = env.renderer.create_offscreen(w, h);
        assert!(made.is_err(), "{w}x{h} was accepted");
    }
    let ok = env.renderer.create_offscreen(8, 4).expect("a small target");
    assert_eq!((ok.width(), ok.height()), (8, 4));
}

#[test]
fn reading_before_any_frame_is_an_error() {
    let Some(env) = env(1 << 10, 64) else { return };
    let mut target = env.target(8, 8);
    assert!(target.read().is_err());
}

/// The caller never waits: `read` waits for the target's own frame. With the
/// old `read_target(texture)` this loop read before the GPU finished.
#[test]
fn a_read_after_a_render_returns_the_rendered_pixels_without_waiting() {
    let Some(mut env) = env(1 << 10, 64) else {
        return;
    };
    let chunk = env.quads(&[(Rect::new(0.0, 0.0, 64.0, 64.0), RED)]);
    let mut target = env.target(64, 64);
    for round in 0..200 {
        env.begin(64.0, 64.0, 1.0, WHITE);
        let slot = env.slot(0.0, 0.0);
        env.frame.draw(&chunk, slot);
        let stats = env.renderer.render_to(
            &env.frame,
            &Palette::default(),
            Target::Offscreen(&mut target),
            Present::Now,
        );
        assert!(!stats.skipped);
        assert_eq!(env.renderer.last_drawable_wait(), None);
        assert!(env.renderer.last_drawable_acquisition().is_none());
        // no wait of any kind between the render and the read
        let pixels = target.read().expect("read");
        assert_eq!(pixels.len(), 64 * 64 * 4);
        // BGRA: red
        assert_eq!(
            &pixels[(32 * 64 + 32) * 4..][..4],
            [0, 0, 255, 255],
            "round {round}"
        );
    }
}

#[test]
fn two_renders_then_a_read_return_the_second() {
    let Some(mut env) = env(1 << 10, 64) else {
        return;
    };
    let red = env.quads(&[(Rect::new(0.0, 0.0, 32.0, 32.0), RED)]);
    let blue = env.quads(&[(Rect::new(0.0, 0.0, 32.0, 32.0), BLUE)]);
    let mut target = env.target(32, 32);
    for _ in 0..50 {
        for chunk in [&red, &blue] {
            env.begin(32.0, 32.0, 1.0, WHITE);
            let slot = env.slot(0.0, 0.0);
            env.frame.draw(chunk, slot);
            env.render_into(&mut target, &Palette::default());
        }
        let pixels = env.read(&mut target);
        assert_eq!(pixels.at(16, 16), BLUE, "the read saw the first frame");
    }
}

// a border of the same paint forces the full distance calculation while
// keeping the outer geometry, vertex interpolation and fill unchanged.
fn cards(fills: &[Instance], size: Size, arena: &Arena) -> (Chunk, Chunk) {
    let mut builder = ChunkBuilder::new();
    let mut prepare = |reference| {
        for &card in fills {
            builder.back(if reference {
                card.border(1.0, card.fill_paint())
            } else {
                card
            });
        }
        builder.finish(size, arena)
    };
    (prepare(true), prepare(false))
}

#[test]
fn wide_cards_keep_both_edges_with_palette_and_slot_changes() {
    let Some(mut env) = env(128, 64) else { return };
    let size = Size::new(1512.0, 982.0);
    let mut palette = Palette::default();
    let rects = [
        Rect::new(156.25, 16.5, 1200.25, 110.5),
        Rect::new(156.0, 136.0, 1200.25, 110.0),
        Rect::new(156.25, 256.0, 1199.75, 110.0),
        Rect::new(156.0, 376.25, 1200.0, 109.75),
        Rect::new(156.0, 496.0, 1200.0, 110.25),
        Rect::new(156.0, 616.0, 1200.0, 110.0),
    ];
    let fills = rects.map(|rect| Instance::quad(rect, Paint::indexed(2)).radius(6.0));
    let (reference, cards) = cards(&fills, size, &env.arena);
    for (s, w, h) in [(1.0, 1512, 982), (1.5, 2268, 1473), (2.0, 3024, 1964)] {
        let mut target = env.target(w, h);
        for (offset, clip, color, opacity) in [
            ([0.0, 0.0], [0.0; 4], 0x3a70_afff, 1.0),
            ([0.25, 1.7], [0.0; 4], 0x3a70_af7b, 1.0),
            ([-11.25, -9.375], [0.0; 4], 0x3a70_afff, 0.5),
            (
                [6.375, -6.0625],
                [2.0, 16.0, 1446.0, 886.0],
                0xffff_ffff,
                0.5,
            ),
            (
                [-9.625, 0.6875],
                [10.0, 0.0, 1462.0, 950.0],
                0x3a70_afff,
                0.75,
            ),
            ([1.0, 0.0], [152.0, 28.0, 1198.0, 904.0], 0x3a70_af7b, 1.0),
            ([0.0, 0.0], [154.1, 617.1, 1206.0, 108.1], 0x3a70_afff, 1.0),
        ] {
            palette.set(PaletteIndex(2), Rgba::hex(color));
            let mut capture = |chunk: &Chunk| {
                env.begin(size.w, size.h, s, Rgba::TRANSPARENT);
                let slot = env.slot(0.0, 0.0);
                env.frame.draw(chunk, slot);
                let slot = env.frame.slot_mut(slot);
                slot.offset = offset;
                slot.clip = clip;
                slot.opacity = opacity;
                let stats = env.render_into(&mut target, &palette);
                assert_eq!(stats.instances, 6);
                target.read().unwrap()
            };
            let expected = capture(&reference);
            let actual = capture(&cards);
            if expected != actual {
                let i = expected
                    .iter()
                    .zip(&actual)
                    .position(|(a, b)| a != b)
                    .unwrap();
                let (x, y) = (i / 4 % w, i / 4 / w);
                panic!(
                    "{s}x offset {offset:?} clip {clip:?} at ({x}, {y}) expected {} got {}",
                    expected[i], actual[i]
                );
            }
        }
    }
}

#[test]
fn tiny_rounded_fills_match_full_distance_around_half_a_device_pixel() {
    let Some(mut env) = env(128, 64) else { return };
    let size = Size::new(180.0, 32.0);
    let fill = |x, w, h, r| Instance::quad(Rect::new(x, 4.25, w, h), WHITE.into()).radius(r);
    let fills = [
        fill(1.25, 18.0, 20.0, 0.4375),
        fill(21.5, 18.0, 20.0, 0.5),
        fill(41.25, 18.0, 20.0, 0.5625),
        fill(61.5, 18.0, 20.0, 0.25),
        fill(81.25, 18.0, 18.0, 9.0),
        fill(101.5, 0.75, 20.0, 6.0),
        fill(121.25, 20.0, 1.0, 6.0),
        fill(141.5, 20.0, 0.0, 6.0),
    ];
    let (reference, rounded) = cards(&fills, size, &env.arena);
    for scale in [1.0, 1.3, 1.5, 2.0] {
        let mut capture = |chunk: &Chunk| {
            env.begin(size.w, size.h, scale, Rgba::TRANSPARENT);
            let slot = env.slot(0.0, 0.0);
            env.frame.draw(chunk, slot);
            let slot = env.frame.slot_mut(slot);
            slot.clip = [1.3, 4.4, 170.1, 20.5];
            slot.opacity = 0.5;
            env.render(&Palette::default()).0
        };
        let expected = capture(&reference);
        capture(&rounded).assert_same(&expected, &format!("tiny fills at scale {scale}"));
    }
}

#[test]
fn late_card_clips_and_offsets_keep_the_full_rounded_fill() {
    let Some(mut env) = env(128, 64) else { return };
    let size = Size::new(330.0, 130.0);
    let rect = Rect::new(4.25, 3.0, 320.25, 110.5);
    let fill = Instance::quad(rect, Rgba::hex(0x45a5_defd).into()).radius(6.0);
    let (reference, card) = cards(&[fill], size, &env.arena);
    for (s, width) in [(1.0, 350.0), (1.5, 330.0), (2.0, 330.0)] {
        for clip in [[0.0; 4], [0.0, 8.104, width, 129.0]] {
            let mut capture = |chunk: &Chunk| {
                env.begin(size.w, size.h, s, Rgba::hex(0x0000_11ff));
                let slot = env.slot(0.0, 0.0);
                env.frame.draw(chunk, slot);
                let slot = env.frame.slot_mut(slot);
                slot.offset = [0.25, 1.7];
                slot.opacity = 0.85;
                slot.clip = clip;
                env.render(&Palette::default()).0
            };
            let expected = capture(&reference);
            capture(&card).assert_same(&expected, &format!("scale {s} with late clip {clip:?}"));
        }
    }
}

#[test]
fn scrolled_cards_keep_the_full_extent_at_large_local_coordinates() {
    let Some(mut env) = env(128, 64) else { return };
    let size = Size::new(330.0, 130.0);
    for (y, h) in [(1_048_576.0, 110.0625), (16_777_216.0, 111.0)] {
        let rect = Rect::new(4.0, y, 320.0, h);
        let fill = Instance::quad(rect, RED.into()).radius(6.0);
        let (reference, card) = cards(&[fill], size, &env.arena);
        let mut capture = |chunk: &Chunk| {
            env.begin(size.w, size.h, 1.0, WHITE);
            let slot = env.slot(0.0, -y);
            env.frame.draw(chunk, slot);
            env.render(&Palette::default()).0
        };
        let expected = capture(&reference);
        capture(&card).assert_same(&expected, &format!("scrolled from {y} with height {h}"));
    }
}

#[test]
fn prewarmed_numeric_transients_match_native_text_pixels() {
    use std::sync::Arc;

    use ev_draw::geom::{Point, Scale};
    use ev_draw::text::glyph_table::GlyphTable;
    use ev_draw::text::{CoreTextShaper, Lines, Shaper, StyleRun, TextStyle, shape};

    let Some(mut env) = env(256, 1024) else {
        return;
    };
    let shaper = Arc::new(CoreTextShaper::new());
    for font in ev_fonts::all() {
        shaper.register(font.data).unwrap();
    }
    let font = shaper.font("IBM Plex Mono", 400, false);
    let style = TextStyle {
        font,
        size: 13.0,
        line_height: 17.0,
        paint: Paint::Literal(RED),
        underline: false,
        strike: false,
        background: None,
    };
    let text = "12,345.67 -89.0 +1%";
    let glyphs = shape(
        &*shaper,
        text,
        &[StyleRun {
            len: u32::try_from(text.len()).unwrap(),
            style,
        }],
    );
    let mut lines = Lines::default();
    glyphs.wrap(None, &mut lines);
    let mut table = GlyphTable::quarters(shaper.clone(), env.atlas.clone(), style);
    for scale in [1.0, 1.25, 2.0] {
        table.prewarm(scale);
        let mut builder = ChunkBuilder::new();
        for (row, phase) in [0.125, 0.375, 0.625, 0.875].into_iter().enumerate() {
            let origin = Point::new(
                5.0 + phase / scale,
                f32::from(u16::try_from(row).unwrap()) * 20.0,
            );
            builder.text_lines(
                origin,
                &glyphs,
                &lines.lines,
                &*shaper,
                &env.atlas,
                Scale(scale),
            );
        }
        let chunk = builder.finish(Size::new(200.0, 80.0), &env.arena);
        env.begin(200.0, 80.0, scale, WHITE);
        let slot = env.slot(0.0, 0.0);
        env.frame.draw(&chunk, slot);
        let (reference, _) = env.render(&Palette::default());
        // A nonempty rendering is the control: blank vs. blank would pass.
        assert!((0..reference.h).any(|y| (0..reference.w).any(|x| reference.at(x, y) != WHITE)));
        env.begin(200.0, 80.0, scale, WHITE);
        let slot = env.slot(0.0, 0.0);
        for (row, phase) in [0.125, 0.375, 0.625, 0.875].into_iter().enumerate() {
            let baseline = f32::from(u16::try_from(row).unwrap()) * 20.0 + lines.lines[0].baseline;
            table.ascii_run(
                Point::new(5.0 + phase / scale, baseline),
                text,
                style.paint,
                scale,
                |ink| env.frame.mid(ink, slot),
            );
        }
        let (actual, _) = env.render(&Palette::default());
        actual.assert_same(&reference, "prewarmed ASCII vs CoreText retained chunk");
    }
}
