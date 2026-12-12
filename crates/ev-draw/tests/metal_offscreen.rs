//! `OffscreenTarget`: checked creation, and a readback that waits for the
//! target's own latest frame so callers never wait or pass a fence.
//! Skipped, with a message, without a Metal device.
#![cfg(target_os = "macos")]

mod support;

use ev_draw::chunk::{Chunk, ChunkBuilder};
use ev_draw::color::{Paint, Palette, PaletteIndex, Rgba};
use ev_draw::frame::Slot;
use ev_draw::geom::{Point, Rect, Scale, Size};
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

#[test]
fn card_caps_match_one_rounded_fill_at_every_edge_and_join() {
    let Some(mut env) = env(128, 64) else { return };
    let size = Size::new(340.0, 140.0);
    let mut palette = Palette::default();
    palette.set(PaletteIndex(1), Rgba::hex(0x45a5_deef));
    let mut builder = ChunkBuilder::new();
    for rect in [
        Rect::new(4.0, 4.0, 320.0, 110.0),
        Rect::new(4.25, 3.5, 320.25, 110.5),
    ] {
        for paint in [Paint::indexed(1), RED.into()] {
            let card = Instance::quad(rect, paint).radius(6.0);
            builder.back(card);
            let original = builder.finish(size, &env.arena);
            for prepared in [1.0, 1.5, 2.0] {
                builder.back(card);
                let split = builder.finish_at_scale(size, &env.arena, Scale(prepared));
                assert_eq!(split.back().len, 3, "{rect:?} at {prepared}");
                for (scale, clip, opacity, count) in [
                    (prepared, Rect::default(), 1.0, 3),
                    (prepared, Rect::new(5.25, 7.25, 318.5, 102.5), 0.85, 3),
                    (prepared, Rect::new(0.0, 8.104, 330.0, 129.0), 0.85, 1),
                    (1.3, Rect::default(), 0.85, 1),
                ] {
                    let mut capture = |chunk: &Chunk| {
                        env.begin(size.w, size.h, scale, Rgba::hex(0x1010_11ff));
                        let slot = env
                            .frame
                            .slot(Slot::new(Point::new(0.25, 1.7), clip, opacity));
                        env.frame.draw(chunk, slot);
                        env.render(&palette)
                    };
                    let (expected, _) = capture(&original);
                    let (actual, stats) = capture(&split);
                    assert_eq!(stats.instances, count);
                    actual.assert_same(&expected, &format!("{rect:?} at {scale} with {clip:?}"));
                }
            }
        }
    }
}
