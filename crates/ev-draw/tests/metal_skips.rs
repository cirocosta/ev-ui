//! Skipped frames (a layer with no drawable) on the Metal renderer: they
//! take no serial and no buffer, `submitted_serial` still reaches
//! `completed_serial`, and what they drained from the atlas is drawn by the
//! next real frame. Skipped, with a message, without a Metal device.
#![cfg(target_os = "macos")]

mod support;

use std::time::{Duration, Instant};

use ev_draw::color::{Paint, Palette, PaletteIndex};
use ev_draw::geom::{Point, Rect, Scale};
use ev_draw::metal::{OffscreenTarget, Present, Target};
use objc2_quartz_core::CAMetalLayer;
use support::{BLACK, GREEN, RED, WHITE, env, text_chunk};

/// A layer that never has a drawable: no device is set on it.
fn drawable_less() -> objc2::rc::Retained<CAMetalLayer> {
    CAMetalLayer::new()
}

fn skip(env: &mut support::Env, layer: &CAMetalLayer) {
    let stats = env.renderer.render_to(
        &env.frame,
        &Palette::default(),
        Target::Layer(layer),
        Present::Now,
    );
    assert!(stats.skipped, "{stats:?}");
    assert!(env.renderer.take_error().is_none());
}

/// The wait the review calls `wait_idle`: every submitted frame completes.
fn wait_idle(env: &support::Env) {
    let start = Instant::now();
    while env.renderer.completed_serial() < env.renderer.submitted_serial() {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "wait_idle: completed {} of {} submitted",
            env.renderer.completed_serial(),
            env.renderer.submitted_serial()
        );
        std::thread::sleep(Duration::from_micros(100));
    }
}

fn scene(env: &mut support::Env) -> ev_draw::chunk::Chunk {
    let chunk = env.quads(&[(Rect::new(4.0, 4.0, 8.0, 8.0), RED)]);
    env.begin(16.0, 16.0, 1.0, WHITE);
    let slot = env.slot(0.0, 0.0);
    env.frame.draw(&chunk, slot);
    chunk
}

fn render_ok(env: &mut support::Env, texture: &mut OffscreenTarget) {
    let stats = env.render_into(texture, &Palette::default());
    assert!(!stats.skipped);
}

#[test]
fn a_hundred_skips_allocate_nothing_after_the_first() {
    let Some(mut env) = env(1 << 10, 64) else {
        return;
    };
    let layer = drawable_less();
    let _chunk = scene(&mut env);
    skip(&mut env, &layer);
    let pool = env.renderer.pool_stats();
    for _ in 0..100 {
        skip(&mut env, &layer);
    }
    assert_eq!(env.renderer.pool_stats(), pool, "skips grew the pool");
    assert_eq!(env.renderer.submitted_serial(), 0, "a skip is not a frame");
    wait_idle(&env);
}

#[test]
fn skips_between_real_frames_leave_the_pool_alone() {
    let Some(mut env) = env(1 << 10, 64) else {
        return;
    };
    let layer = drawable_less();
    let _chunk = scene(&mut env);
    let mut texture = env.target(16, 16);
    render_ok(&mut env, &mut texture);
    env.wait();
    skip(&mut env, &layer);
    render_ok(&mut env, &mut texture);
    env.wait();
    let pool = env.renderer.pool_stats();
    for round in 0..50 {
        for _ in 0..=(round % 3) {
            skip(&mut env, &layer);
        }
        render_ok(&mut env, &mut texture);
        env.wait();
        assert_eq!(env.renderer.pool_stats(), pool, "round {round}");
        assert_eq!(
            env.renderer.submitted_serial(),
            env.renderer.completed_serial()
        );
    }
    let pixels = env.read(&mut texture);
    assert_eq!(pixels.at(8, 8), RED);
}

#[test]
fn a_skip_as_the_last_frame_still_lets_the_renderer_go_idle() {
    let Some(mut env) = env(1 << 10, 64) else {
        return;
    };
    let layer = drawable_less();
    let _chunk = scene(&mut env);
    let mut texture = env.target(16, 16);
    render_ok(&mut env, &mut texture);
    skip(&mut env, &layer);
    skip(&mut env, &layer);
    wait_idle(&env);
    assert_eq!(env.renderer.submitted_serial(), 1);
    assert_eq!(env.renderer.completed_serial(), 1);
}

#[test]
fn glyphs_built_during_a_skipped_frame_draw_in_the_next_frame() {
    let Some(mut env) = env(1 << 12, 128) else {
        return;
    };
    let layer = drawable_less();
    // an earlier real frame, so the skip is not the first thing it does
    let _first = scene(&mut env);
    let mut texture = env.target(16, 16);
    render_ok(&mut env, &mut texture);
    env.wait();

    // the glyphs rasterize now, and the skipped frame drains them
    let text = "Hello, atlas";
    let scale = 1.0;
    let chunk = text_chunk(
        &env.arena,
        &env.atlas,
        text,
        Point::new(3.0, 2.0),
        Scale(scale),
        None,
        Paint::indexed(7),
    );
    let mut palette = Palette::default();
    palette.set(PaletteIndex(7), GREEN);
    env.begin(120.0, 20.0, scale, BLACK);
    let slot = env.slot(0.0, 0.0);
    env.frame.draw(&chunk, slot);
    skip(&mut env, &layer);
    skip(&mut env, &layer);

    let (pixels, stats) = env.render(&palette);
    assert!(!stats.skipped);
    let expected = support::oracle(
        support::null_scene(scale, text, None).into_iter(),
        120,
        20,
        scale,
        BLACK,
        &palette,
    );
    pixels.assert_same(&expected, "glyphs after skipped frames");
    assert!(
        (0..120).any(|x| (0..20).any(|y| pixels.at(x, y) == GREEN)),
        "the text drew"
    );
}
