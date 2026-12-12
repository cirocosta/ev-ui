//! Rasterizing one glyph into a bitmap context of its own.

use std::ffi::c_void;
use std::ptr::NonNull;

use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{CGBitmapContextCreate, CGColorSpace, CGContext};
use objc2_core_text::CTFontOrientation;

use super::fonts::{Fonts, Sized};
use crate::atlas::{Bitmap, GlyphKey};
use crate::geom::Rect;

/// Glyphs larger than this many pixels on a side are not drawn: they
/// would not fit an atlas page anyway.
const MAX_SIDE: i32 = 1024;
/// `kCGImageAlphaOnly` and `kCGImageAlphaPremultipliedLast`.
const ALPHA_ONLY: u32 = 7;
const PREMULTIPLIED_LAST: u32 = 1;

thread_local! {
    /// Color spaces cost more to make than a small glyph to draw.
    static RGB: Option<CFRetained<CGColorSpace>> = CGColorSpace::new_device_rgb();
}

struct Placement {
    sized: Sized,
    glyph: u16,
    origin: CGPoint,
    left: i16,
    top: i16,
    width: u16,
    height: u16,
}

// clipping and rasterization must agree down to the last device pixel.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)] // bounds are checked against MAX_SIDE before narrowing
fn placement(fonts: &Fonts, key: GlyphKey) -> Option<Placement> {
    let glyph = u16::try_from(key.glyph).ok()?;
    let size = f32::from(key.size_q) / 4.0;
    if size <= 0.0 {
        return None;
    }
    let sized = fonts.sized(key.font, size);
    let shift = f64::from(key.subpixel.min(3)) / 4.0;

    // SAFETY: one glyph on the stack; the per-glyph rectangles are
    // optional (null), and the union of one rectangle is that rectangle.
    let ink = unsafe {
        sized.font.bounding_rects_for_glyphs(
            CTFontOrientation::Default,
            NonNull::from(&glyph),
            std::ptr::null_mut(),
            1,
        )
    };
    if ink.size.width <= 0.0 || ink.size.height <= 0.0 {
        return None;
    }
    // whole pixels around the ink moved by the subpixel shift, plus one
    // pixel for antialiasing on every side
    let left = (ink.origin.x + shift).floor() as i32 - 1;
    let right = (ink.origin.x + ink.size.width + shift).ceil() as i32 + 1;
    let bottom = ink.origin.y.floor() as i32 - 1;
    let top = (ink.origin.y + ink.size.height).ceil() as i32 + 1;
    let (width, height) = (right - left, top - bottom);
    if width > MAX_SIDE || height > MAX_SIDE || width <= 0 || height <= 0 {
        return None;
    }
    Some(Placement {
        sized,
        glyph,
        origin: CGPoint {
            x: -f64::from(left) + shift,
            y: -f64::from(bottom),
        },
        left: left as i16,
        top: top as i16,
        width: width as u16,
        height: height as u16,
    })
}

pub(super) fn ink_bounds(fonts: &Fonts, key: GlyphKey) -> Rect {
    let Some(p) = placement(fonts, key) else {
        return Rect::default();
    };
    Rect::new(
        f32::from(p.left),
        -f32::from(p.top),
        f32::from(p.width),
        f32::from(p.height),
    )
}

/// Draws `key` into `out`, which arrives empty.
pub(super) fn rasterize(fonts: &Fonts, key: GlyphKey, out: &mut Bitmap) {
    out.data.clear();
    let Some(p) = placement(fonts, key) else {
        return;
    };
    let (w, h) = (usize::from(p.width), usize::from(p.height));

    let bytes = if p.sized.color { 4 } else { 1 };
    out.data.resize(w * h * bytes, 0);
    let context = if p.sized.color {
        RGB.with(|space| make_context(&mut out.data, w, h, space.as_deref(), PREMULTIPLIED_LAST))
    } else {
        make_context(&mut out.data, w, h, None, ALPHA_ONLY)
    };
    let Some(context) = context else {
        out.data.clear();
        return;
    };
    configure(&context);
    // SAFETY: one glyph and one position, on the stack, drawn into a live
    // context.
    unsafe {
        p.sized.font.draw_glyphs(
            NonNull::from(&p.glyph),
            NonNull::from(&p.origin),
            1,
            &context,
        );
    }
    drop(context);
    out.width = p.width;
    out.height = p.height;
    out.left = p.left;
    out.top = p.top;
    out.color = p.sized.color;
}

/// A bitmap context drawing into `data`, which holds `w * h` pixels.
fn make_context(
    data: &mut [u8],
    w: usize,
    h: usize,
    space: Option<&CGColorSpace>,
    info: u32,
) -> Option<CFRetained<CGContext>> {
    let bytes = data.len() / (w * h);
    // SAFETY: `data` holds `w * h * bytes` writable bytes, and the context
    // is dropped by the caller before `data` is used again.
    unsafe {
        CGBitmapContextCreate(
            data.as_mut_ptr().cast::<c_void>(),
            w,
            h,
            8,
            w * bytes,
            space,
            info,
        )
    }
}

fn configure(context: &CGContext) {
    let c = Some(context);
    CGContext::set_should_antialias(c, true);
    CGContext::set_allows_antialiasing(c, true);
    CGContext::set_allows_font_subpixel_positioning(c, true);
    CGContext::set_should_subpixel_position_fonts(c, true);
    CGContext::set_allows_font_subpixel_quantization(c, false);
    CGContext::set_should_subpixel_quantize_fonts(c, false);
    // Font smoothing (stroke dilation) stays on, set explicitly so the
    // result does not follow the user's AppleFontSmoothing preference and
    // the atlas stays deterministic. Measured on 70 characters of system
    // UI text at 26 px (13 pt at scale 2), summing coverage: smoothing off
    // gives 4448, on gives 5235 (+18%); AppKit-style `CTLineDraw` into an
    // RGB context, black on white, gives 4570 off and 5378 on. The old
    // renderer sets nothing, which behaves as on: 5235. So on matches
    // what macOS draws. CoreGraphics dilates light text on a dark
    // background more (6163 for white on dark, +15% over dark on light),
    // and a coverage mask cannot know its color: a renderer that wants
    // that weight must boost the coverage of light text itself, as the
    // Metal renderer does (`MetalRenderer::set_text_contrast`).
    CGContext::set_allows_font_smoothing(c, true);
    CGContext::set_should_smooth_fonts(c, true);
}
