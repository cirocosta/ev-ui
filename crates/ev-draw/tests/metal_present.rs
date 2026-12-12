//! The Metal renderer's targets and presentation: a layer that supplies its
//! drawable late, a drawable the caller holds, and both present modes. The
//! layer is not in a window, so frames reach no screen. Skipped, with a
//! message, without a Metal device.
#![cfg(target_os = "macos")]

mod support;

use std::time::{Duration, Instant};

use ev_draw::color::Palette;
use ev_draw::geom::Rect;
use ev_draw::metal::{Present, Target};
use objc2_core_foundation::CGSize;
use objc2_quartz_core::CAMetalLayer;
use support::{RED, WHITE, env};

fn layer(env: &support::Env, w: f64, h: f64) -> objc2::rc::Retained<CAMetalLayer> {
    let layer = CAMetalLayer::new();
    env.renderer.configure_layer(&layer);
    // the pixels are read back below, which a framebuffer-only layer forbids
    layer.setFramebufferOnly(false);
    layer.setDrawableSize(CGSize {
        width: w,
        height: h,
    });
    layer
}

fn wait_for(env: &support::Env, what: &str) {
    let start = Instant::now();
    while env.renderer.completed_serial() < env.renderer.submitted_serial() {
        assert!(start.elapsed() < Duration::from_secs(10), "{what}");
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

#[test]
fn a_held_drawable_draws_and_presents_in_both_modes() {
    let Some(mut env) = env(1 << 10, 64) else {
        return;
    };
    let layer = layer(&env, 16.0, 16.0);
    let _chunk = scene(&mut env);
    for present in [Present::Now, Present::InTransaction] {
        layer.setPresentsWithTransaction(present == Present::InTransaction);
        let drawable = layer.nextDrawable().expect("a drawable");
        let stats = env.renderer.render_to(
            &env.frame,
            &Palette::default(),
            Target::Drawable(&drawable),
            present,
        );
        assert!(
            !stats.skipped && stats.draw_calls == 2,
            "{present:?}: {stats:?}"
        );
        wait_for(&env, "the drawable frame");
    }
    // a drawable's pixels are not readable through the safe API (nothing
    // tracks when the GPU is done with it), so the scene is checked on an
    // offscreen target of the same size
    let mut target = env.target(16, 16);
    env.render_into(&mut target, &Palette::default());
    let pixels = env.read(&mut target);
    // the quad at (4,4) is red, the corner is white
    assert_eq!(pixels.at(6, 6), RED);
    assert_eq!(pixels.at(0, 0), WHITE);
}

#[test]
fn changing_the_drawable_count_keeps_layer_redraws_full() {
    let Some(mut env) = env(64, 64) else { return };
    let layer = layer(&env, 100.0, 60.0);
    for (step, count) in (0_u16..).zip([2, 2, 3, 3, 2, 2]) {
        layer.setMaximumDrawableCount(count);
        assert_eq!(layer.maximumDrawableCount(), count);
        env.begin(100.0, 60.0, 1.0, WHITE);
        let slot = env.slot(f32::from(step), 0.0);
        env.frame.over(support::quad(1.0, 3.0, 2.0, 8.0, RED), slot);
        let stats = env.renderer.render_to(
            &env.frame,
            &Palette::default(),
            Target::Layer(&layer),
            Present::Now,
        );
        assert_eq!(stats.draw_calls, 1, "no scissored clear on pooled textures");
        wait_for(&env, "layer frame");
    }
}

#[test]
fn a_layer_target_gets_its_drawable_late_and_skips_when_it_has_none() {
    let Some(mut env) = env(1 << 10, 64) else {
        return;
    };
    let layer = layer(&env, 16.0, 16.0);
    let _chunk = scene(&mut env);
    let before = env.renderer.completed_serial();
    let stats = env.renderer.render_to(
        &env.frame,
        &Palette::default(),
        Target::Layer(&layer),
        Present::Now,
    );
    assert!(!stats.skipped);
    assert_eq!(stats.draw_calls, 2);
    wait_for(&env, "the layer frame");
    assert!(env.renderer.completed_serial() > before);
    assert!(env.renderer.take_error().is_none());

    // a layer with no device has no drawable: the frame is skipped and
    // nothing is drawn
    let unconfigured = CAMetalLayer::new();
    let stats = env.renderer.render_to(
        &env.frame,
        &Palette::default(),
        Target::Layer(&unconfigured),
        Present::Now,
    );
    assert!(stats.skipped, "{stats:?}");
    assert_eq!(stats.draw_calls, 0);
    assert!(env.renderer.take_error().is_none());

    // and the renderer carries on with the next frame
    let stats = env.renderer.render_to(
        &env.frame,
        &Palette::default(),
        Target::Layer(&layer),
        Present::InTransaction,
    );
    assert!(!stats.skipped, "{stats:?}");
    wait_for(&env, "the frame after a skip");
}

#[cfg(feature = "perf")]
#[test]
fn measured_stages_belong_to_one_render_attempt() {
    let Some(mut env) = env(1 << 10, 64) else {
        return;
    };
    let layer = layer(&env, 16.0, 16.0);
    let _chunk = scene(&mut env);
    let palette = Palette::default();
    let (stats, drawn) =
        env.renderer
            .render_measured(&env.frame, &palette, Target::Layer(&layer), Present::Now);
    assert!(!stats.skipped);
    assert_eq!(stats.draw_calls, 2);
    assert!(drawn.resize_wait.is_none());
    let order = [
        drawn.atlas,
        drawn.drawable,
        drawn.command_buffer,
        drawn.encode,
        drawn.commit,
    ]
    .map(Option::unwrap);
    assert!(order.iter().all(|stage| stage.begin <= stage.end));
    assert!(order.windows(2).all(|pair| pair[0].end <= pair[1].begin));
    wait_for(&env, "measured frame");
    let serial = env.renderer.submitted_serial();

    let unconfigured = CAMetalLayer::new();
    let (stats, skipped) = env.renderer.render_measured(
        &env.frame,
        &palette,
        Target::Layer(&unconfigured),
        Present::Now,
    );
    assert!(stats.skipped);
    assert_eq!(env.renderer.submitted_serial(), serial);
    assert!(skipped.atlas.unwrap().end <= skipped.drawable.unwrap().begin);
    assert!(skipped.command_buffer.is_none());
    assert!(skipped.encode.is_none());
    assert!(skipped.commit.is_none());
    assert!(skipped.resize_wait.is_none());

    layer.setPresentsWithTransaction(true);
    let held = layer.nextDrawable().expect("held drawable");
    let (stats, resize) = env.renderer.render_measured(
        &env.frame,
        &palette,
        Target::Drawable(&held),
        Present::InTransaction,
    );
    assert!(!stats.skipped);
    assert_eq!(stats.draw_calls, 2);
    assert!(resize.drawable.is_none());
    let commit = resize.commit.unwrap();
    let wait = resize.resize_wait.unwrap();
    assert!(resize.encode.unwrap().end <= commit.begin);
    assert!(commit.end <= wait.begin && wait.begin <= wait.end);
    assert!(env.renderer.submitted_serial() > serial);
    wait_for(&env, "measured resize frame");
}

#[test]
fn presentation_tracking_is_off_until_asked() {
    let Some(mut env) = env(1 << 10, 64) else {
        return;
    };
    assert!(env.renderer.last_presented_time().is_none());
    let layer = layer(&env, 16.0, 16.0);
    let _chunk = scene(&mut env);
    env.renderer.track_presentation(true);
    let _ = env.renderer.render_to(
        &env.frame,
        &Palette::default(),
        Target::Layer(&layer),
        Present::Now,
    );
    wait_for(&env, "the tracked frame");
    // a layer outside a window may never reach a display, so only the
    // absence of failures is certain here
    let _ = env.renderer.last_presented_time();
    assert!(env.renderer.take_error().is_none());
}
