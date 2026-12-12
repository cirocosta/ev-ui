//! Compare a retained Metal target to a fresh, fully cleared one.
#![cfg(target_os = "macos")]

mod support;

use ev_draw::color::{Palette, Rgba};
use ev_draw::frame::Slot;
use ev_draw::geom::{Point, Rect, Scale};
use ev_draw::instance::Instance;
use ev_draw::metal::{OffscreenTarget, Present, Target};
use support::{BLUE, Env, GREEN, RED, WHITE, env, quad, text_chunk};

/// The reference comes last so it cannot interrupt the retained pair.
fn compare(env: &mut Env, target: &mut OffscreenTarget, partial: bool, label: &str) {
    let palette = Palette::default();
    let stats = env.render_into(target, &palette);
    let actual = env.read(target);
    let (reference, full) = env.render(&palette);
    actual.assert_same(&reference, label);
    assert_eq!(stats.instances, full.instances);
    assert_eq!(
        stats.draw_calls,
        full.draw_calls + u32::from(partial),
        "{label}, only the partial pass draws a scissored clear"
    );
}

#[test]
fn removing_a_caret_restores_the_translucent_clear_color() {
    let Some(mut env) = env(64, 64) else { return };
    let mut target = env.target(128, 96);
    let clear = Rgba::new(219, 2, 101, 92);
    env.begin(64.0, 48.0, 2.0, clear);
    let slot = env.slot(0.25, 0.5);
    env.frame.over(
        quad(11.0, 8.0, 1.0, 16.0, Rgba::new(10, 90, 151, 160)),
        slot,
    );
    env.render_into(&mut target, &Palette::default());
    assert_ne!(env.read(&mut target).at(24, 20).a, clear.a);

    env.begin(64.0, 48.0, 2.0, clear);
    compare(&mut env, &mut target, true, "blink off");
}

#[test]
fn hover_moves_across_layers_and_renumbers_a_later_slot() {
    let Some(mut env) = env(64, 64) else { return };
    let layer = env.quads(&[
        (Rect::new(25.0, 10.0, 8.0, 6.0), RED),
        (Rect::new(12.5, 6.0, 24.0, 10.0), BLUE.with_alpha(94)),
    ]);
    for (scale, w, h) in [(1.0, 100, 60), (1.5, 150, 90), (2.0, 200, 120)] {
        let mut target = env.target(w, h);
        for active in [true, false] {
            env.begin(100.0, 60.0, scale, Rgba::TRANSPARENT);
            let hover = quad(8.25, 5.75, 19.5, 10.25, GREEN.with_alpha(100)).radius(2.75);
            if active {
                let old = env.slot(-0.3, 1.125);
                env.frame.mid(hover, old);
            }
            env.frame.layer();
            let top = env.slot(0.0, 0.0);
            env.frame.draw(&layer, top);
            if active {
                env.render_into(&mut target, &Palette::default());
                env.wait();
            } else {
                let new = env.slot(13.5, 4.0);
                env.frame.over(hover, new);
                compare(&mut env, &mut target, true, "moving hover");
            }
        }
    }
}

#[test]
fn scrolling_covers_both_clips_and_handles_opacity() {
    let Some(mut env) = env(64, 64) else { return };
    let row = env.quads(&[
        (Rect::new(-20.0, -20.0, 80.0, 80.0), BLUE),
        (Rect::new(0.0, 4.0, 50.0, 10.0), GREEN),
    ]);
    let mut target = env.target(150, 90);
    for (y, alpha) in [(14.0, 1.0), (7.5, 0.7)] {
        env.begin(100.0, 60.0, 1.5, WHITE);
        let clip = Rect::new(7.25, y, 35.5, 26.0);
        let slot = env
            .frame
            .slot(Slot::new(Point::new(0.0, y - 2.0), clip, alpha));
        env.frame.draw(&row, slot);
        if alpha < 1.0 {
            compare(&mut env, &mut target, true, "scroll");
        } else {
            env.render_into(&mut target, &Palette::default());
            env.wait();
        }
    }
}

#[test]
fn opening_and_closing_a_clipped_float_restores_the_underlay() {
    let Some(mut env) = env(64, 64) else { return };
    let float = env.quads(&[(Rect::new(0.0, 0.0, 60.0, 60.0), RED)]);
    let mut target = env.target(100, 60);
    let build = |env: &mut Env, visible| {
        env.begin(100.0, 60.0, 1.0, BLUE);
        let slot = env.slot(0.0, 0.0);
        env.frame
            .over(quad(5.0, 0.0, 55.0, 18.0, GREEN.with_alpha(53)), slot);
        if visible {
            env.frame.layer();
            let slot = env.frame.slot(Slot::new(
                Point::default(),
                Rect::new(9.0, 4.0, 21.0, 18.0),
                1.0,
            ));
            env.frame.draw(&float, slot);
        }
    };
    for open in [true, false] {
        build(&mut env, !open);
        env.render_into(&mut target, &Palette::default());
        env.wait();
        build(&mut env, open);
        compare(&mut env, &mut target, true, "float");
    }
}

#[test]
fn typing_and_a_streaming_append_that_upload_ranges_force_full() {
    let Some(mut env) = env(64, 128) else { return };
    let mut target = env.target(100, 60);
    let line = |env: &Env, s| {
        text_chunk(
            &env.arena,
            &env.atlas,
            s,
            Point::default(),
            Scale(1.0),
            None,
            RED.into(),
        )
    };
    let old = line(&env, "a");
    for append in [false, true] {
        env.begin(100.0, 60.0, 1.0, WHITE);
        let slot = env.frame.slot(Slot::new(
            Point::default(),
            Rect::new(0.0, 0.0, 40.0, 25.0),
            1.0,
        ));
        env.frame.draw(&old, slot);
        env.render_into(&mut target, &Palette::default());
        env.wait();
        let new = line(&env, if append { "aa" } else { "ab" });
        env.begin(100.0, 60.0, 1.0, WHITE);
        let first = env.frame.slot(Slot::new(
            Point::default(),
            Rect::new(0.0, 0.0, 40.0, 25.0),
            1.0,
        ));
        if append {
            env.frame.draw(&old, first);
        }
        let y = if append { 12.0 } else { 0.0 };
        let next = env.frame.slot(Slot::new(
            Point::new(0.0, y),
            Rect::new(0.0, y, 40.0, 12.0),
            1.0,
        ));
        env.frame.draw(&new, next);
        compare(&mut env, &mut target, false, "new text");
    }
}

#[test]
fn changing_target_count_and_transactions_do_not_carry_history() {
    let Some(mut env) = env(64, 64) else { return };
    let mut targets = [
        env.target(100, 60),
        env.target(100, 60),
        env.target(100, 60),
    ];
    for (step, at) in [0, 1, 0, 2, 0, 1, 0, 2].into_iter().enumerate() {
        env.begin(100.0, 60.0, 1.0, BLUE);
        let slot = env.slot(0.0, 0.0);
        let x = f32::from(u16::try_from(step).unwrap()) * 3.0;
        env.frame.over(quad(x, 4.0, 2.0, 10.0, RED), slot);
        let stats = env.render_into(&mut targets[at], &Palette::default());
        assert_eq!(stats.draw_calls, 1);
        assert_eq!(env.read(&mut targets[at]).at(step * 3, 5), RED);
    }
    env.begin(100.0, 60.0, 1.0, BLUE);
    let stats = env.renderer.render_to(
        &env.frame,
        &Palette::default(),
        Target::Offscreen(&mut targets[2]),
        Present::InTransaction,
    );
    assert_eq!(stats.draw_calls, 0);
    assert_eq!(env.read(&mut targets[2]).at(21, 5), BLUE);
}

#[test]
fn a_segment_with_a_clip_that_underflows_can_draw_anywhere() {
    let Some(mut env) = env(64, 64) else { return };
    let mut target = env.target(100, 60);
    env.begin(200.0, 120.0, 0.5, BLUE);
    let slot = env.frame.slot(Slot::new(
        Point::default(),
        Rect::new(1.0, 2.0, f32::from_bits(1), 4.0),
        1.0,
    ));
    env.frame.over(
        Instance::segment(
            Point::new(40.0, 20.0),
            Point::new(60.0, 20.0),
            6.0,
            RED.into(),
        ),
        slot,
    );
    env.render_into(&mut target, &Palette::default());
    env.wait();
    env.begin(200.0, 120.0, 0.5, BLUE);
    compare(&mut env, &mut target, false, "underflowed segment clip");
}

#[test]
fn unbounded_or_large_changes_and_renderer_mutation_use_a_full_pass() {
    let Some(mut env) = env(64, 64) else { return };
    let mut target = env.target(100, 60);
    let chunk = env.quads(&[(Rect::new(5.0, 2.0, 2.0, 2.0), WHITE)]);
    for reason in [
        "unclipped",
        "large",
        "contrast",
        "scale",
        "palette",
        "size",
        "clear",
    ] {
        let mut palette = Palette::default();
        if reason == "palette" {
            palette.colors[0] = BLUE;
        }
        env.begin(100.0, 60.0, 1.0, BLUE);
        let slot = env.slot(0.0, 0.0);
        if reason == "unclipped" {
            env.frame.draw(&chunk, slot);
        } else {
            let w = if reason == "large" { 95.0 } else { 3.0 };
            env.frame.over(quad(1.0, 2.0, w, 54.0, RED), slot);
        }
        env.render_into(&mut target, &palette);
        env.wait();
        if reason == "contrast" {
            env.renderer.set_text_contrast(0.0);
        }
        let clear = if reason == "clear" { GREEN } else { BLUE };
        let (w, h, scale) = match reason {
            "scale" => (50.0, 30.0, 2.0),
            "size" => (100.1, 60.0, 1.0),
            _ => (100.0, 60.0, 1.0),
        };
        env.begin(w, h, scale, clear);
        compare(&mut env, &mut target, false, reason);
    }
}
