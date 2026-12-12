//! Compare a retained Metal target to a fresh, fully cleared one.
#![cfg(target_os = "macos")]

mod support;

use ev_draw::chunk::ChunkBuilder;
use ev_draw::color::{Paint, Palette, Rgba};
use ev_draw::frame::Slot;
use ev_draw::geom::{Point, Rect, Scale, Size};
use ev_draw::image::{ImageDraw, ImageKey, ImageStore};
use ev_draw::instance::Instance;
use ev_draw::metal::{OffscreenTarget, Present, Target};
use support::{BLUE, Env, GREEN, RED, WHITE, env, env_with_page_limit, quad, text_chunk};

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
fn a_transient_changes_layers_without_changing_the_index_list() {
    let Some(mut env) = env(64, 64) else { return };
    let mut target = env.target(100, 60);
    let cover = env.quads(&[(Rect::new(0.0, 0.0, 20.0, 20.0), BLUE)]);
    let mark = quad(2.0, 2.0, 5.0, 5.0, RED);
    for front in [false, true] {
        env.begin(100.0, 60.0, 1.0, WHITE);
        let slot = env.slot(0.0, 0.0);
        if !front {
            env.frame.mid(mark, slot);
        }
        env.frame.layer();
        env.frame.draw(&cover, slot);
        if front {
            env.frame.mid(mark, slot);
            compare(&mut env, &mut target, true, "moving between layers");
            assert_eq!(env.read(&mut target).at(3, 4), RED);
        } else {
            env.render_into(&mut target, &Palette::default());
            assert_eq!(env.read(&mut target).at(3, 4), BLUE);
        }
    }
}

#[test]
fn damage_is_bounded_at_half_the_visible_area() {
    let Some(mut env) = env(64, 64) else { return };
    let mut target = env.target(100, 60);
    // include the two-pixel margin and clip it to the target edges.
    for (width, partial) in [(48.0, true), (49.0, false)] {
        env.begin(100.0, 60.0, 1.0, WHITE);
        let slot = env.slot(0.0, 0.0);
        env.frame.mid(quad(0.0, 0.0, width, 60.0, RED), slot);
        env.render_into(&mut target, &Palette::default());
        env.wait();
        env.begin(100.0, 60.0, 1.0, WHITE);
        compare(&mut env, &mut target, partial, "visible damage");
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
            // an identical explicit submission still advances the fence.
            let steady = env.render_into(&mut target, &Palette::default());
            assert!(steady.index_list_reused);
            env.wait();
        }
    }
}

#[test]
fn opening_and_closing_a_clipped_float_restores_the_underlay() {
    let Some(mut env) = env(1, 64) else { return };
    let size = Size::new(120.0, 90.0);
    let mut builder = ChunkBuilder::new();
    builder.back(quad(4.0, 3.0, 100.0, 80.0, WHITE).radius(8.0));
    let card = builder.finish(size, &env.arena);
    // the split float enables the depth pass for the rounded card too.
    builder.back(quad(0.0, 0.0, 60.0, 60.0, RED));
    builder.back(quad(8.0, 3.0, 10.0, 14.0, GREEN.with_alpha(94)));
    builder.fore(quad(19.0, 6.0, 8.0, 6.0, BLUE.with_alpha(70)));
    let float = builder.finish(size, &env.arena);
    let glass = env.quads(&[(Rect::new(18.0, 0.0, 68.0, 45.0), BLUE.with_alpha(30))]);
    let mut target = env.target(120, 90);
    let build = |env: &mut Env, visible| {
        env.begin(size.w, size.h, 1.0, BLUE);
        let slot = env.slot(0.0, 0.0);
        env.frame.draw(&card, slot);
        env.frame
            .over(quad(5.0, 0.0, 55.0, 18.0, GREEN.with_alpha(53)), slot);
        env.frame.layer();
        if visible {
            let slot = env.frame.slot(Slot::new(
                Point::default(),
                Rect::new(9.0, 4.0, 21.0, 18.0),
                1.0,
            ));
            env.frame.draw(&float, slot);
        }
        env.frame.layer();
        let top = env.slot(0.0, 0.0);
        env.frame.draw(&glass, top);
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
fn removing_a_retained_clip_exposes_the_whole_chunk() {
    let Some(mut env) = env(64, 64) else { return };
    let mut target = env.target(100, 60);
    let chunk = env.quads(&[(Rect::new(0.0, 0.0, 90.0, 58.0), BLUE)]);
    env.begin(100.0, 60.0, 1.0, WHITE);
    let slot = env.frame.slot(Slot::new(
        Point::default(),
        Rect::new(2.0, 2.0, 10.0, 10.0),
        1.0,
    ));
    env.frame.draw(&chunk, slot);
    env.render_into(&mut target, &Palette::default());
    env.wait();
    env.frame.slot_mut(slot).clip = [0.0; 4];
    compare(&mut env, &mut target, false, "removed clip");
}

#[test]
fn palette_or_glyph_epoch_changes_repaint_unchanged_text() {
    for epoch in [false, true] {
        let Some(mut env) = env_with_page_limit(64, 64, 1) else {
            return;
        };
        let mut target = env.target(100, 60);
        let mut palette = Palette::default();
        let paint = if epoch {
            RED.into()
        } else {
            palette.colors[0] = RED;
            Paint::indexed(0)
        };
        let line = |env: &Env, s| {
            text_chunk(
                &env.arena,
                &env.atlas,
                s,
                Point::default(),
                Scale(1.0),
                None,
                paint,
            )
        };
        let text = line(&env, "a");
        env.begin(100.0, 60.0, 1.0, WHITE);
        let slot = env.slot(0.0, 0.0);
        env.frame.draw(&text, slot);
        env.render_into(&mut target, &palette);
        let before = env.read(&mut target);
        assert!((0..20).any(|y| (0..10).any(|x| before.at(x, y) == RED)));
        if epoch {
            let _ = line(&env, "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJ");
            assert!(text.is_stale(&env.atlas));
        }
        env.frame.over(quad(60.0, 0.0, 1.0, 10.0, BLUE), slot);
        compare(&mut env, &mut target, false, "unchanged text");
    }
}

#[test]
fn resolving_and_replacing_an_image_repaint_outside_the_caret() {
    let Some(mut env) = env(64, 64) else { return };
    let mut target = env.target(100, 60);
    let store = ImageStore::new();
    env.renderer.set_images(&store);
    let key = ImageKey(1);
    env.begin(100.0, 60.0, 1.0, WHITE);
    let slot = env.slot(0.0, 0.0);
    env.frame
        .image(ImageDraw::new(Rect::new(0.0, 0.0, 8.0, 8.0), key), slot);
    let caret = env.slot(0.0, 0.0);
    env.frame.over(quad(60.0, 0.0, 1.0, 10.0, BLUE), caret);
    for (x, color) in [(1.0, RED), (2.0, GREEN)] {
        env.render_into(&mut target, &Palette::default());
        env.wait();
        store
            .insert_rgba(key, 1, 1, color.pack().to_le_bytes().to_vec())
            .unwrap();
        env.frame.slot_mut(caret).offset[0] = x;
        compare(&mut env, &mut target, false, "changed image");
        assert_eq!(env.read(&mut target).at(2, 2), color);
    }
}

#[test]
fn reclaimed_ranges_change_pixels_and_a_stale_replay_invalidates_history() {
    let Some(mut env) = env(1, 64) else { return };
    let mut target = env.target(100, 60);
    let palette = Palette::default();
    let clip = Rect::new(2.0, 3.0, 10.0, 8.0);
    let old = env.quads(&[(clip, RED)]);
    env.begin(100.0, 60.0, 1.0, WHITE);
    let slot = env.frame.slot(Slot::new(Point::default(), clip, 1.0));
    env.frame.draw(&old, slot);
    let overlay = env.slot(0.0, 0.0);
    env.frame.over(quad(40.0, 1.0, 2.0, 8.0, BLUE), overlay);
    env.render_into(&mut target, &palette);
    env.wait();
    let stale = std::mem::take(&mut env.frame);
    drop(old);
    env.renderer.discard_frame(&mut env.frame);

    // the index list and slots are unchanged. a distant change would
    // incorrectly limit the scissor to the transient alone.
    let replacement = env.quads(&[(clip, GREEN)]);
    assert_eq!(
        replacement.back_ranges().next(),
        Some(stale.back()[0].range)
    );
    env.begin(100.0, 60.0, 1.0, WHITE);
    let slot = env.frame.slot(Slot::new(Point::default(), clip, 1.0));
    env.frame.draw(&replacement, slot);
    let overlay = env.slot(0.0, 0.0);
    env.frame.over(quad(42.0, 1.0, 2.0, 8.0, BLUE), overlay);
    assert_eq!(stale.slots(), env.frame.slots());
    let updated = env.render_into(&mut target, &palette);
    let pixels = env.read(&mut target);
    assert_eq!(pixels.at(3, 4), GREEN);
    assert_eq!(pixels.at(42, 3), BLUE);
    assert!(updated.index_list_reused);
    assert_eq!(updated.draw_calls, 4, "the scissored clear and three draws");

    env.renderer.render_to(
        &stale,
        &palette,
        Target::Offscreen(&mut target),
        Present::Now,
    );
    assert!(env.renderer.take_error().is_some());
    assert_eq!(env.renderer.submitted_serial(), env.frames);
    env.frame.slot_mut(overlay).offset = [2.0, 0.0];
    compare(&mut env, &mut target, false, "after a failed replay");
}

#[test]
fn new_glyphs_force_full_but_a_warm_streaming_append_is_bounded() {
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
        compare(&mut env, &mut target, append, "new text");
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
fn a_subnormal_offset_can_move_several_pixels_at_an_extreme_scale() {
    let Some(mut env) = env(64, 64) else { return };
    let mut target = env.target(64, 32);
    let scale = f32::MAX;
    let (w, h) = (64.0 / scale, 32.0 / scale);
    env.begin(w, h, scale, BLUE);
    // the CPU rounds this to four device pixels. Metal can flush it to zero.
    let slot = env.slot(f32::from_bits(0x007f_ffff), 0.0);
    env.frame
        .over(quad(0.0, 0.0, 8.0 / scale, 8.0 / scale, RED), slot);
    env.render_into(&mut target, &Palette::default());
    assert_eq!(env.read(&mut target).at(5, 4), RED);
    env.begin(w, h, scale, BLUE);
    compare(&mut env, &mut target, false, "extreme scale");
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
