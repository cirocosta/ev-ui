//! The one instance format that draws everything: a rectangle with a fill,
//! a corner radius, a border, and an optional atlas glyph or image, or a
//! round-capped segment. A row's paint order is its instance order.
//!
//! Layout is exactly 32 bytes so a GPU backend can read an array of them
//! as is. Colors are either literal RGBA8 or a palette reference, selected
//! by flag bits, so a theme switch changes no instance.
//!
//! Limits: a radius is stored in 1/16 px up to 4095 px, a border width in
//! 1/16 px up to about 15.9 px; larger values clamp.

use crate::atlas::GlyphSlot;
use crate::color::{Paint, PaletteIndex, Rgba};
use crate::geom::{Point, Rect};

/// `fill` holds a palette index and alpha, not a literal color.
pub const FILL_INDEXED: u32 = 1 << 24;
/// `border` holds a palette index and alpha, not a literal color.
pub const BORDER_INDEXED: u32 = 1 << 25;
/// The glyph is an RGBA8 bitmap (emoji); the fill paint is ignored.
pub const GLYPH_COLOR: u32 = 1 << 26;
/// A soft shadow: the rounded rectangle's edge fades out over the blur,
/// which `border` holds in 1/16 px (a shadow has no border).
pub const SOFT: u32 = 1 << 27;
/// A segment: `rect` holds its start and delta, with the stroke radius
/// in `shape`.
pub const SEGMENT: u32 = 1 << 28;
/// An atlas glyph sampled like an image, with raw mask coverage.
pub const GLYPH_IMAGE: u32 = 1 << 29;
/// A rounded rectangle with square top corners.
const SQUARE_TOP: u32 = 1 << 30;
/// A rounded rectangle with square bottom corners.
const SQUARE_BOTTOM: u32 = 1 << 31;

const FLAGS: u32 = 0xFF00_0000;
const RADIUS_MAX: f32 = 65535.0;
const BORDER_MAX: f32 = 255.0;

/// One rectangle, glyph or segment.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
#[repr(C)]
#[must_use]
pub struct Instance {
    /// x, y, w, h in chunk-local logical pixels, or x, y, dx, dy for a segment.
    pub rect: [f32; 4],
    /// Literal RGBA8, or palette index (low 8 bits) and alpha (bits 8..16)
    /// when `FILL_INDEXED` is set.
    pub fill: u32,
    /// The same encoding, selected by `BORDER_INDEXED`.
    pub border: u32,
    /// Atlas slot id plus one; zero means a plain rectangle.
    pub glyph: u32,
    /// Bits 0..16 corner radius in 1/16 px; bits 16..24 border width in
    /// 1/16 px; bits 24..32 flags.
    pub shape: u32,
}

const _: () = assert!(size_of::<Instance>() == 32 && align_of::<Instance>() == 4);

fn encode(paint: Paint) -> (u32, bool) {
    match paint {
        Paint::Literal(c) => (c.pack(), false),
        Paint::Indexed { index, alpha } => (u32::from(index.0) | u32::from(alpha) << 8, true),
    }
}

fn decode(value: u32, indexed: bool) -> Paint {
    if indexed {
        let bytes = value.to_le_bytes();
        Paint::Indexed {
            index: PaletteIndex(bytes[0]),
            alpha: bytes[1],
        }
    } else {
        Paint::Literal(Rgba::unpack(value))
    }
}

/// Rounds a length to 1/16 px, clamped to `max` steps.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped just before
fn sixteenths(px: f32, max: f32) -> u32 {
    // NaN clamps to zero through `max`/`min` ordering
    (px * 16.0).round().max(0.0).min(max) as u32
}

impl Instance {
    /// A filled rectangle.
    pub fn quad(rect: Rect, fill: Paint) -> Self {
        let (fill, indexed) = encode(fill);
        Self {
            rect: [rect.x, rect.y, rect.w, rect.h],
            fill,
            border: 0,
            glyph: 0,
            shape: if indexed { FILL_INDEXED } else { 0 },
        }
    }

    /// A line from `from` to `to` with round caps and width `width`.
    pub fn segment(from: Point, to: Point, width: f32, fill: Paint) -> Self {
        let mut segment = Self::quad(
            Rect::new(from.x, from.y, to.x - from.x, to.y - from.y),
            fill,
        )
        .radius(width * 0.5);
        segment.shape |= SEGMENT;
        segment
    }

    /// A glyph or image from the atlas, tinted by `color` (ignored for
    /// color bitmaps, see [`Instance::color_bitmap`]).
    #[inline]
    pub fn glyph(rect: Rect, slot: GlyphSlot, color: Paint) -> Self {
        Self {
            glyph: slot.0.saturating_add(1),
            ..Self::quad(rect, color)
        }
    }

    /// An atlas glyph drawn at its image scale with linear filtering.
    /// A mask uses its raw coverage, independent of text contrast settings.
    /// Use [`Self::color_bitmap`] for an RGBA8 glyph.
    pub fn image_glyph(rect: Rect, slot: GlyphSlot, color: Paint) -> Self {
        let mut glyph = Self::glyph(rect, slot, color);
        glyph.shape |= GLYPH_IMAGE;
        glyph
    }

    /// Rounds the corners.
    pub fn radius(mut self, radius: f32) -> Self {
        self.shape = (self.shape & !0xFFFF) | sixteenths(radius, RADIUS_MAX);
        self
    }

    /// Rounds the selected ends of a rectangle, leaving the others square.
    pub fn round_ends(mut self, radius: f32, top: bool, bottom: bool) -> Self {
        self.shape &= !(SQUARE_TOP | SQUARE_BOTTOM);
        if !top && !bottom {
            return self.radius(0.0);
        }
        if !top {
            self.shape |= SQUARE_TOP;
        }
        if !bottom {
            self.shape |= SQUARE_BOTTOM;
        }
        self.radius(radius)
    }

    /// Draws a border of `width` inside the rectangle's edge.
    pub fn border(mut self, width: f32, paint: Paint) -> Self {
        let (border, indexed) = encode(paint);
        self.border = border;
        self.shape = (self.shape & !(0xFF << 16 | BORDER_INDEXED))
            | sixteenths(width, BORDER_MAX) << 16
            | if indexed { BORDER_INDEXED } else { 0 };
        self
    }

    /// A soft shadow of `rect` in `fill`: its rounded edge fades out over
    /// `blur`, half inside the edge and all of it outside.
    pub fn shadow(rect: Rect, fill: Paint, radius: f32, blur: f32) -> Self {
        let mut quad = Self::quad(rect, fill).radius(radius);
        quad.border = sixteenths(blur, RADIUS_MAX);
        quad.shape |= SOFT;
        quad
    }

    /// The blur of a soft shadow in logical pixels; zero for anything
    /// else.
    pub fn blur(&self) -> f32 {
        if self.shape & SOFT == 0 {
            return 0.0;
        }
        f32::from(u16::try_from(self.border & 0xFFFF).unwrap_or(0)) / 16.0
    }

    /// Marks the glyph as an RGBA8 bitmap that keeps its own colors.
    pub fn color_bitmap(mut self) -> Self {
        self.shape |= GLYPH_COLOR;
        self
    }

    pub fn rect(&self) -> Rect {
        let [x, y, w, h] = self.rect;
        if self.shape & SEGMENT != 0 {
            let radius = self.corner_radius();
            return Rect::new(
                x + w.min(0.0) - radius,
                y + h.min(0.0) - radius,
                w.abs() + 2.0 * radius,
                h.abs() + 2.0 * radius,
            );
        }
        Rect::new(x, y, w, h)
    }

    pub fn fill_paint(&self) -> Paint {
        decode(self.fill, self.shape & FILL_INDEXED != 0)
    }

    // only plain fills request depth. opaque_vertex checks the palette,
    // slot opacity and alignment and can then include rounded interiors.
    #[cfg(target_os = "macos")]
    pub(crate) fn opaque_candidate(&self) -> bool {
        let alpha = match self.fill_paint() {
            Paint::Literal(color) => color.a,
            Paint::Indexed { alpha, .. } => alpha,
        };
        self.glyph == 0 && self.shape & (SOFT | SEGMENT | !FLAGS) == 0 && alpha == 255
    }

    pub fn border_paint(&self) -> Paint {
        decode(self.border, self.shape & BORDER_INDEXED != 0)
    }

    /// The corner radius in logical pixels.
    pub fn corner_radius(&self) -> f32 {
        f32::from(u16::try_from(self.shape & 0xFFFF).unwrap_or(0)) / 16.0
    }

    /// The corner radius at the selected end, or zero for square corners.
    pub fn end_radius(&self, top: bool) -> f32 {
        let square = if top { SQUARE_TOP } else { SQUARE_BOTTOM };
        if self.shape & square == 0 {
            self.corner_radius()
        } else {
            0.0
        }
    }

    /// The border width in logical pixels; zero means no border.
    pub fn border_width(&self) -> f32 {
        f32::from(u8::try_from((self.shape >> 16) & 0xFF).unwrap_or(0)) / 16.0
    }

    /// The atlas slot, or `None` for a plain rectangle.
    pub fn glyph_slot(&self) -> Option<GlyphSlot> {
        self.glyph.checked_sub(1).map(GlyphSlot)
    }

    pub fn is_color_bitmap(&self) -> bool {
        self.shape & GLYPH_COLOR != 0
    }

    /// The instance's shape flags, excluding the encoded radius and border width.
    pub fn flags(&self) -> u32 {
        self.shape & FLAGS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shadow_keeps_its_blur_and_has_no_border() {
        let fill = Paint::Literal(Rgba::new(0, 0, 0, 36));
        let shadow = Instance::shadow(Rect::new(0.0, 4.0, 100.0, 40.0), fill, 8.0, 16.0);
        assert_eq!(shadow.blur(), 16.0);
        assert_eq!(shadow.corner_radius(), 8.0);
        assert_eq!(shadow.border_width(), 0.0, "a ring finder sees none");
        assert_eq!(shadow.fill_paint(), fill);
        assert_eq!(
            Instance::quad(Rect::new(0.0, 0.0, 1.0, 1.0), fill).blur(),
            0.0
        );
    }

    #[test]
    fn size_is_32_bytes() {
        assert_eq!(size_of::<Instance>(), 32);
    }

    #[test]
    fn quad_with_literal_fill() {
        let i = Instance::quad(Rect::new(1.0, 2.0, 3.0, 4.0), Rgba::hex(0x1122_3344).into());
        assert_eq!(i.rect(), Rect::new(1.0, 2.0, 3.0, 4.0));
        assert_eq!(i.fill_paint(), Paint::Literal(Rgba::hex(0x1122_3344)));
        assert_eq!(i.flags(), 0);
        assert_eq!(i.glyph_slot(), None);
        assert!((i.border_width()).abs() < f32::EPSILON);
    }

    #[test]
    fn indexed_fill_and_border_use_their_own_flags() {
        let i = Instance::quad(Rect::default(), Paint::indexed(9))
            .radius(4.5)
            .border(
                1.5,
                Paint::Indexed {
                    index: PaletteIndex(200),
                    alpha: 77,
                },
            );
        assert_eq!(i.flags(), FILL_INDEXED | BORDER_INDEXED);
        assert_eq!(i.fill_paint(), Paint::indexed(9));
        assert_eq!(
            i.border_paint(),
            Paint::Indexed {
                index: PaletteIndex(200),
                alpha: 77
            }
        );
        assert!((i.corner_radius() - 4.5).abs() < 1e-6);
        assert!((i.border_width() - 1.5).abs() < 1e-6);
        // a literal border replaces an indexed one
        let j = i.border(2.0, Rgba::hex(0xff).into());
        assert_eq!(j.flags(), FILL_INDEXED);
        assert_eq!(j.border_paint(), Paint::Literal(Rgba::hex(0xff)));
    }

    #[test]
    fn glyph_stores_slot_plus_one() {
        let i = Instance::glyph(Rect::default(), GlyphSlot(0), Paint::indexed(1));
        assert_eq!(i.glyph, 1);
        assert_eq!(i.glyph_slot(), Some(GlyphSlot(0)));
        assert!(!i.is_color_bitmap());
        assert!(i.color_bitmap().is_color_bitmap());
    }

    #[test]
    fn radius_and_border_clamp() {
        let i = Instance::quad(Rect::default(), Paint::indexed(0))
            .radius(1.0e9)
            .border(1.0e9, Paint::indexed(0));
        assert!((i.corner_radius() - 4095.9375).abs() < 1e-3);
        assert!((i.border_width() - 15.9375).abs() < 1e-3);
        let flat = Instance::quad(Rect::default(), Paint::indexed(0)).radius(-3.0);
        assert!(flat.corner_radius().abs() < f32::EPSILON);
    }
}
