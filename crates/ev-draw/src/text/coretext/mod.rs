//! The macOS text backend: CoreText shapes and rasterizes.
//!
//! [`CoreTextShaper`] implements [`Shaper`]. Share one behind an `Arc`;
//! every method may run on many threads at once.
//!
//! Contract:
//!
//! - Fonts are resolved by family name. `"system-ui"` is the system UI
//!   font (San Francisco) and `"ui-monospace"` the system monospaced font
//!   (SF Mono), both honoring weight and slant. An unknown family becomes
//!   the system UI font. A `FontId` is stable: equal requests, and
//!   requests that resolve to one font, give one id, from any thread. The
//!   fonts CoreText picks for fallback (CJK, emoji, symbols) get ids when
//!   first seen in a shaped run.
//! - [`Shaper::register`] reads font data for this shaper only (CoreText
//!   makes descriptors from the bytes; nothing is installed or written).
//!   A registered family answers requests by its own name, choosing among
//!   its faces as CSS font matching does: slant first, then weight (a
//!   missing weight takes the nearest, heavier first for bold), with no
//!   synthesized bold or italic. Fallback for characters a registered
//!   face lacks still goes through CoreText's cascade.
//! - Shaping makes one `CTLine` per call, with kerning and ligatures at
//!   CoreText's defaults, and returns its glyphs in visual order. A
//!   glyph's `cluster` is the UTF-8 byte offset of the text it draws;
//!   one glyph may cover several characters (ligatures, emoji sequences)
//!   and several glyphs may share a cluster. `x_offset` is the difference
//!   between CoreText's position for the glyph and the running pen, and
//!   `y_offset` is positive downward.
//! - Rasterizing draws one glyph with grayscale antialiasing and
//!   quarter-pixel horizontal positioning. Mask glyphs give 8-bit
//!   coverage, color glyphs (emoji) premultiplied RGBA.
//!
//! Limits: layout is left to right. CoreText applies the Unicode
//! bidirectional algorithm itself, so right-to-left text shapes without
//! panics and comes out in CoreText's visual order, with clusters
//! decreasing along a right-to-left run; line breaking, carets and clicks
//! do not follow that order. Variable fonts are used through CoreText's
//! named weights only. A glyph larger than 1024 pixels on a side is left
//! empty, and a font that fails to resolve becomes the system font.

#![allow(unsafe_code)] // CoreText and CoreGraphics are C APIs; each block states why it is sound

mod fonts;
mod raster;
mod shape;

use crate::atlas::{Bitmap, GlyphKey};
use crate::geom::Rect;
use crate::text::{FontError, FontId, FontMetrics, LineMetrics, ShapedGlyph, Shaper, StyleRun};
use fonts::Fonts;

/// Shapes and rasterizes with CoreText. Share one behind an `Arc`: every
/// method may be called from many threads at once.
pub struct CoreTextShaper {
    fonts: Fonts,
}

impl CoreTextShaper {
    /// A shaper with the system font loaded.
    pub fn new() -> Self {
        Self {
            fonts: Fonts::new(),
        }
    }
}

impl Default for CoreTextShaper {
    fn default() -> Self {
        Self::new()
    }
}

// SAFETY: the shaper holds Core Foundation objects (CTFont, CFDictionary)
// that the bindings do not mark Send or Sync. CTFont and the immutable
// CFDictionary of attributes are immutable and documented as safe to use
// from several threads; the tables that hold them sit behind `RwLock`s.
// CTLine and CTRun objects, which are not thread safe, are created, used
// and released inside one call on one thread and never stored, and each
// rasterization draws into a bitmap context it creates itself.
unsafe impl Send for CoreTextShaper {}
// SAFETY: see the `Send` impl; every method takes `&self` and shares
// only the locked tables and the immutable fonts in them.
unsafe impl Sync for CoreTextShaper {}

impl Shaper for CoreTextShaper {
    fn font(&self, family: &str, weight: u16, italic: bool) -> FontId {
        self.fonts.font(family, weight, italic)
    }

    fn register(&self, bytes: &'static [u8]) -> Result<(), FontError> {
        self.fonts.register_data(bytes)
    }

    fn metrics(&self, font: FontId) -> FontMetrics {
        self.fonts.metrics(font)
    }

    fn line_metrics(&self, font: FontId) -> LineMetrics {
        self.fonts.line_metrics(font)
    }

    fn shape(&self, text: &str, runs: &[StyleRun], out: &mut Vec<ShapedGlyph>) {
        shape::shape(&self.fonts, text, runs, out);
    }

    fn glyph_bounds(&self, size_q: u16) -> Rect {
        self.fonts.glyph_bounds(size_q)
    }

    fn glyph_ink_bounds(&self, key: GlyphKey) -> Rect {
        raster::ink_bounds(&self.fonts, key)
    }

    fn rasterize(&self, key: GlyphKey, out: &mut Bitmap) {
        raster::rasterize(&self.fonts, key, out);
    }
}
