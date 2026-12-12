//! Does text weigh what CoreGraphics draws? The same string is drawn white
//! on black and black on white through the Metal renderer (CoreText
//! masks from the atlas, blended in gamma space) and through
//! `CTLineDraw` into a bitmap context with the same colors. The measure
//! is ink: the summed difference of every pixel from its ground, in units
//! of a fully covered pixel. Skipped, with a message, without a Metal
//! device. Run with `--nocapture` to see the table.
#![cfg(target_os = "macos")]
#![allow(unsafe_code)] // the reference draws with CoreText into a CoreGraphics context
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::many_single_char_names,
    clippy::similar_names,
    clippy::chunks_exact_to_as_chunks
)]

mod support;

use std::ffi::c_void;
use std::sync::Arc;

use ev_draw::chunk::ChunkBuilder;
use ev_draw::color::{Paint, Palette, Rgba};
use ev_draw::geom::{Point, Scale, Size};
use ev_draw::metal::DEFAULT_TEXT_CONTRAST;
use ev_draw::text::{CoreTextShaper, Lines, Shaper, StyleRun, TextStyle, shape};
use objc2_core_foundation::{CFAttributedString, CFDictionary, CFString, CFType};
use objc2_core_graphics::{CGBitmapContextCreate, CGColorSpace, CGContext};
use objc2_core_text::{
    CTFont, CTFontUIFontType, CTLine, kCTFontAttributeName,
    kCTForegroundColorFromContextAttributeName,
};
use support::{BLACK, Env, WHITE, env};

/// 70 characters of the kind of text a feed shows.
const TEXT: &str = "Reading src/lib.rs: 12 matches in 4 files, then running cargo test -q.";
/// 13 pt at scale 2: 26 device pixels.
const SIZE: f32 = 13.0;
const SCALE: f32 = 2.0;
const WIDTH: usize = 1000;
const HEIGHT: usize = 64;

/// The ink of an image: how far pixels are from `ground`, per fully
/// covered pixel, from the green channel.
fn ink(pixels: impl Iterator<Item = u8>, ground: u8) -> f64 {
    pixels.map(|g| f64::from(g.abs_diff(ground)) / 255.0).sum()
}

/// Draws `TEXT` through the Metal renderer and returns its ink.
fn metal_ink(env: &mut Env, text: Rgba, ground: Rgba) -> f64 {
    let shaper = CoreTextShaper::new();
    let font = shaper.font("system-ui", 400, false);
    let style = TextStyle {
        font,
        size: SIZE,
        line_height: 16.0,
        paint: Paint::Literal(text),
        underline: false,
        strike: false,
        background: None,
    };
    let runs = [StyleRun {
        len: TEXT.len() as u32,
        style,
    }];
    let shaped = Arc::new(shape(&shaper, TEXT, &runs));
    let mut lines = Lines::default();
    shaped.wrap(None, &mut lines);
    let mut builder = ChunkBuilder::new();
    builder.text(
        Point::new(4.0, 4.0),
        &shaped,
        &Arc::new(lines),
        &shaper,
        &env.atlas,
        Scale(SCALE),
    );
    let chunk = builder.finish(Size::new(500.0, 32.0), &env.arena);
    env.begin(WIDTH as f32 / SCALE, HEIGHT as f32 / SCALE, SCALE, ground);
    let slot = env.slot(0.0, 0.0);
    env.frame.draw(&chunk, slot);
    let (pixels, _) = env.render(&Palette::default());
    let all = (0..HEIGHT).flat_map(|y| (0..WIDTH).map(move |x| (x, y)));
    ink(all.map(|(x, y)| pixels.at(x, y).g), ground.g)
}

/// Draws `TEXT` with `CTLineDraw` and returns its ink.
fn coregraphics_ink(text: Rgba, ground: Rgba) -> f64 {
    let mut data = vec![0u8; WIDTH * HEIGHT * 4];
    let space = CGColorSpace::new_device_rgb().expect("a color space");
    // SAFETY: `data` holds WIDTH * HEIGHT * 4 bytes and outlives the
    // context, which is dropped before `data` is read; the line and font
    // are live CoreText objects; the attribute key is CoreText's constant.
    unsafe {
        let context = CGBitmapContextCreate(
            data.as_mut_ptr().cast::<c_void>(),
            WIDTH,
            HEIGHT,
            8,
            WIDTH * 4,
            Some(&space),
            1, // kCGImageAlphaPremultipliedLast
        )
        .expect("a bitmap context");
        let c = Some(&*context);
        CGContext::set_allows_font_smoothing(c, true);
        CGContext::set_should_smooth_fonts(c, true);
        CGContext::set_allows_antialiasing(c, true);
        CGContext::set_should_antialias(c, true);
        CGContext::set_allows_font_subpixel_positioning(c, true);
        CGContext::set_should_subpixel_position_fonts(c, true);
        let channel = |v: u8| f64::from(v) / 255.0;
        CGContext::set_rgb_fill_color(
            c,
            channel(ground.r),
            channel(ground.g),
            channel(ground.b),
            1.0,
        );
        CGContext::fill_rect(
            c,
            objc2_core_foundation::CGRect {
                origin: objc2_core_foundation::CGPoint { x: 0.0, y: 0.0 },
                size: objc2_core_foundation::CGSize {
                    width: WIDTH as f64,
                    height: HEIGHT as f64,
                },
            },
        );
        CGContext::scale_ctm(c, f64::from(SCALE), f64::from(SCALE));
        CGContext::set_rgb_fill_color(c, channel(text.r), channel(text.g), channel(text.b), 1.0);
        let font =
            CTFont::new_ui_font_for_language(CTFontUIFontType::System, f64::from(SIZE), None)
                .expect("the system font");
        // without this CoreText draws black whatever the context's fill is
        let from_context = objc2_core_foundation::kCFBooleanTrue.expect("a true");
        let attrs = CFDictionary::<CFString, CFType>::from_slices(
            &[
                kCTFontAttributeName,
                kCTForegroundColorFromContextAttributeName,
            ],
            &[font.as_ref(), from_context.as_ref()],
        );
        let string = CFAttributedString::new(
            None,
            Some(&CFString::from_str(TEXT)),
            Some(attrs.as_opaque()),
        )
        .expect("an attributed string");
        let line = CTLine::with_attributed_string(&string);
        // the same origin as the Metal chunk: 4 px in, baseline 4 + ascent
        // down from the top (CoreGraphics counts up from the bottom)
        let baseline = f64::from(HEIGHT as f32 / SCALE) - 4.0 - f64::from(SIZE) * 0.95;
        CGContext::set_text_position(c, 4.0, baseline);
        line.draw(&context);
    }
    drop(space);
    let green = data.chunks_exact(4).map(|p| p[1]);
    ink(green, ground.g)
}

struct Row {
    case: &'static str,
    metal: f64,
    coregraphics: f64,
}

impl Row {
    fn ratio(&self) -> f64 {
        self.metal / self.coregraphics
    }
}

fn measure(env: &mut Env) -> [Row; 2] {
    [
        Row {
            case: "white on black",
            metal: metal_ink(env, WHITE, BLACK),
            coregraphics: coregraphics_ink(WHITE, BLACK),
        },
        Row {
            case: "black on white",
            metal: metal_ink(env, BLACK, WHITE),
            coregraphics: coregraphics_ink(BLACK, WHITE),
        },
    ]
}

fn table(strength: f32, rows: &[Row]) {
    println!("text contrast {strength}");
    println!(
        "  {:<16}{:>10}{:>16}{:>8}",
        "case", "metal", "coregraphics", "ratio"
    );
    for row in rows {
        println!(
            "  {:<16}{:>10.0}{:>16.0}{:>8.3}",
            row.case,
            row.metal,
            row.coregraphics,
            row.ratio()
        );
    }
}

/// The renderer's own default weighs text like CoreGraphics, either way
/// round, within 5% (the measured gap is under 1%).
#[test]
fn the_default_matches_coregraphics_on_both_grounds() {
    let Some(mut env) = env(1 << 14, 2048) else {
        return;
    };
    assert!((env.renderer.text_contrast() - DEFAULT_TEXT_CONTRAST).abs() < f32::EPSILON);
    let rows = measure(&mut env);
    table(env.renderer.text_contrast(), &rows);
    for row in &rows {
        assert!(
            (row.ratio() - 1.0).abs() < 0.05,
            "{}: ink {:.0} against CoreGraphics {:.0}",
            row.case,
            row.metal,
            row.coregraphics
        );
    }
}

/// With the correction off the renderer is a plain coverage blend: both
/// grounds weigh the same, and white text is the lighter one by the gap
/// the correction exists to close.
#[test]
fn without_the_correction_light_text_is_too_light() {
    let Some(mut env) = env(1 << 14, 2048) else {
        return;
    };
    env.renderer.set_text_contrast(0.0);
    let [white, black] = measure(&mut env);
    assert!(
        (white.metal - black.metal).abs() < 1.0,
        "a plain blend is symmetric"
    );
    assert!(white.ratio() < 0.9, "{:.3}", white.ratio());
    // and the setting survives a hostile value
    env.renderer.set_text_contrast(f32::NAN);
    assert!(env.renderer.text_contrast().abs() < f32::EPSILON);
    env.renderer.set_text_contrast(-3.0);
    assert!(env.renderer.text_contrast().abs() < f32::EPSILON);
}

/// A stronger setting thickens light text more and never thins any.
#[test]
fn contrast_grows_ink_with_strength_and_luma() {
    let Some(mut env) = env(1 << 14, 2048) else {
        return;
    };
    let mut last = [0.0, 0.0];
    for strength in [0.0, 0.8, 1.5, 3.0] {
        env.renderer.set_text_contrast(strength);
        let [white, black] = measure(&mut env);
        assert!(white.metal >= last[0] && black.metal >= last[1]);
        assert!(white.metal - last[0] >= black.metal - last[1] || strength == 0.0);
        last = [white.metal, black.metal];
    }
}

/// Not a check: prints the table for a few strengths, which is how the
/// default was picked. `cargo test --test text_contrast -- --ignored --nocapture`.
#[test]
#[ignore = "prints the table that picked the default"]
fn contrast_table() {
    let Some(mut env) = env(1 << 14, 2048) else {
        return;
    };
    for strength in [0.0, 1.0, 1.2, 1.4, 1.5, 1.6, 1.8, 2.0] {
        env.renderer.set_text_contrast(strength);
        table(strength, &measure(&mut env));
    }
    println!("default {DEFAULT_TEXT_CONTRAST}");
}
