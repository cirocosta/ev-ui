//! `OffscreenTarget`: checked creation, and a readback that waits for the
//! target's own latest frame so callers never wait or pass a fence.
//! Skipped, with a message, without a Metal device.
#![cfg(target_os = "macos")]

mod support;

use ev_draw::color::Palette;
use ev_draw::geom::Rect;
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
