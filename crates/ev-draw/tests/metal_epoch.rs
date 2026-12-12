//! An atlas that runs out of pages starts a new epoch. Chunks built before
//! it draw their quads but no glyphs; rebuilt chunks draw as if the atlas
//! had never been full. Skipped, with a message, without a Metal device.
#![cfg(target_os = "macos")]
// pixel arithmetic on small, known values
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::many_single_char_names
)]

mod support;

use std::sync::Arc;

use ev_draw::arena::Arena;
use ev_draw::atlas::Atlas;
use ev_draw::chunk::{Chunk, ChunkBuilder};
use ev_draw::color::{Paint, Palette, PaletteIndex, Rgba};
use ev_draw::geom::{Point, Rect, Scale, Size};
use ev_draw::instance::Instance;
use ev_draw::metal::MetalRenderer;
use ev_draw::text::{FixedShaper, FontId, Lines, StyleRun, TextStyle, shape};
use support::{BLUE, Env, GREEN, RED, WHITE, env, env_with_page_limit};

/// `count` distinct one-column letters from `first` up.
fn letters(first: u32, count: u32) -> String {
    (first..first + count)
        .map(|c| char::from_u32(c).unwrap())
        .collect()
}

/// A background quad behind two lines of green text, in a chunk of `arena`.
fn chunk(arena: &Arena, atlas: &Atlas, text: &str, back: Rgba) -> Chunk {
    let style = TextStyle {
        font: FontId(0),
        size: 10.0,
        line_height: 12.0,
        paint: Paint::indexed(7),
        underline: false,
        strike: false,
        background: None,
    };
    let runs = [StyleRun {
        len: u32::try_from(text.len()).unwrap(),
        style,
    }];
    let shaped = Arc::new(shape(&FixedShaper, text, &runs));
    let mut lines = Lines::default();
    shaped.wrap(Some(190.0), &mut lines);
    let mut builder = ChunkBuilder::new();
    builder.back(Instance::quad(
        Rect::new(0.0, 0.0, 200.0, 24.0),
        back.into(),
    ));
    builder.text(
        Point::new(0.0, 0.0),
        &shaped,
        &Arc::new(lines),
        &FixedShaper,
        atlas,
        Scale(1.0),
    );
    builder.finish(Size::new(200.0, 24.0), arena)
}

fn palette() -> Palette {
    let mut palette = Palette::default();
    palette.set(PaletteIndex(7), GREEN);
    palette
}

/// Draws `chunks` at the given y offsets into a 200 by 60 frame.
fn draw(env: &mut Env, chunks: &[(&Chunk, f32)]) -> support::Pixels {
    env.begin(200.0, 60.0, 1.0, WHITE);
    for (chunk, y) in chunks {
        let slot = env.slot(0.0, *y);
        env.frame.draw(chunk, slot);
    }
    env.render(&palette()).0
}

fn has(pixels: &support::Pixels, rows: std::ops::Range<usize>, color: Rgba) -> bool {
    rows.into_iter()
        .any(|y| (0..pixels.w).any(|x| pixels.at(x, y) == color))
}

#[test]
fn stale_chunks_draw_no_glyphs_and_rebuilt_ones_draw_correctly() {
    // a 64 px page holds 36 of these 6 by 10 glyphs: two pages hold 72
    let Some(mut env) = env_with_page_limit(1 << 12, 64, 2) else {
        return;
    };
    let (a_text, b_text) = (letters(0x21, 30), letters(0x100, 50));
    let a = chunk(&env.arena, &env.atlas, &a_text, RED);
    assert_eq!(env.atlas.epoch(), 0);
    assert!(!a.is_stale(&env.atlas));
    let before = draw(&mut env, &[(&a, 0.0)]);
    assert!(has(&before, 0..24, GREEN), "glyphs draw in their own epoch");

    // 30 + 50 distinct glyphs do not fit 72: B's build starts epoch 1
    let b = chunk(&env.arena, &env.atlas, &b_text, BLUE);
    assert_eq!(env.atlas.epoch(), 1);
    assert_eq!(env.atlas.stats().epoch, 1);
    assert!(a.is_stale(&env.atlas), "A predates the epoch");
    assert!(b.is_stale(&env.atlas), "B was built across it");
    assert_eq!(a.atlas_epoch(), Some(0));

    // stale chunks keep their quads and lose their glyphs
    let stale = draw(&mut env, &[(&a, 0.0), (&b, 30.0)]);
    assert!(has(&stale, 0..24, RED) && !has(&stale, 0..24, GREEN));
    // B straddles the epoch: its glyphs from before it are gone, its last
    // ones are real glyphs of the new epoch, so it draws partly
    let partial = has(&stale, 30..54, BLUE);
    assert!(partial);

    // rebuilt, B draws its glyphs: epoch 1 holds 8 of them, 42 are new
    let b2 = chunk(&env.arena, &env.atlas, &b_text, BLUE);
    assert!(!b2.is_stale(&env.atlas));
    assert_eq!(b2.atlas_epoch(), Some(1));
    let fresh = draw(&mut env, &[(&a, 0.0), (&b2, 30.0)]);
    assert!(!has(&fresh, 0..24, GREEN) && has(&fresh, 0..24, RED));
    assert!(has(&fresh, 30..54, GREEN));

    // 80 glyphs do not fit 72, so rebuilding A as well starts epoch 2 and
    // makes B2 stale in turn: a working set above the limit thrashes
    let a2 = chunk(&env.arena, &env.atlas, &a_text, RED);
    assert!(a2.is_stale(&env.atlas) && b2.is_stale(&env.atlas));
    assert_eq!(env.atlas.epoch(), 2);
}

#[test]
fn a_rebuilt_chunk_matches_a_never_full_atlas() {
    let Some(mut env) = env_with_page_limit(1 << 12, 64, 2) else {
        return;
    };
    let Some(mut control) = env_with_page_limit(1 << 12, 64, 16) else {
        return;
    };
    let (a_text, b_text) = (letters(0x21, 30), letters(0x100, 50));
    let a = chunk(&env.arena, &env.atlas, &a_text, RED);
    let _ = draw(&mut env, &[(&a, 0.0)]);
    let b = chunk(&env.arena, &env.atlas, &b_text, BLUE);
    assert!(a.is_stale(&env.atlas) && b.is_stale(&env.atlas));
    let rebuilt = chunk(&env.arena, &env.atlas, &b_text, BLUE);
    assert!(!rebuilt.is_stale(&env.atlas));
    let got = draw(&mut env, &[(&a, 0.0), (&rebuilt, 30.0)]);

    let fresh = chunk(&control.arena, &control.atlas, &b_text, BLUE);
    let expected = draw(&mut control, &[(&fresh, 30.0)]);
    assert!(
        has(&got, 30..54, GREEN),
        "the rebuilt chunk drew its glyphs"
    );
    for y in 30..54 {
        for x in 0..200 {
            assert_eq!(got.at(x, y), expected.at(x, y), "({x}, {y})");
        }
    }
    assert!(
        !has(&got, 0..24, GREEN),
        "A is still stale and draws no glyphs"
    );
}

#[test]
fn glyphs_made_after_the_epoch_use_the_fresh_table() {
    let Some(mut env) = env_with_page_limit(1 << 12, 64, 1) else {
        return;
    };
    // one page of 36 glyphs: the second text starts an epoch for sure
    let first = chunk(&env.arena, &env.atlas, &letters(0x21, 30), RED);
    let second = chunk(&env.arena, &env.atlas, &letters(0x100, 30), BLUE);
    assert_eq!(env.atlas.epoch(), 1);
    let again = chunk(&env.arena, &env.atlas, &letters(0x100, 30), BLUE);
    assert!(!again.is_stale(&env.atlas));
    let pixels = draw(&mut env, &[(&first, 0.0), (&second, 30.0)]);
    assert!(!has(&pixels, 0..24, GREEN) && has(&pixels, 0..24, RED));
    assert!(second.is_stale(&env.atlas), "second straddled the epoch");
    let pixels = draw(&mut env, &[(&again, 30.0)]);
    assert!(has(&pixels, 30..54, GREEN));
}

#[test]
fn a_renderer_refuses_an_atlas_it_cannot_bind() {
    let Some(device) = MetalRenderer::system_device() else {
        eprintln!("skipped: no Metal device on this machine");
        return;
    };
    let blocks = Arc::new(ev_draw::metal::MetalBlocks::new(device.clone()));
    let arena = Arena::new(blocks.clone(), 1 << 12);
    let atlas = Atlas::with_page_limit(64, 17);
    let error = MetalRenderer::new(device, arena, blocks, atlas)
        .err()
        .expect("17 pages per kind exceed the 16 bindings");
    assert!(error.to_string().contains("17"), "{error}");
    // the default is accepted
    assert!(env(1 << 12, 64).is_some());
}
