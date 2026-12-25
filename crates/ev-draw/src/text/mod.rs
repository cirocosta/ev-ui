//! Text, in two steps. Shaping turns text and style runs into positioned
//! glyphs and does not depend on width, so its result ([`Shaped`]) is cached
//! with a row. Line breaking ([`Shaped::wrap`]) fits those glyphs to a width
//! and is cheap, so a resize only breaks lines again.
//!
//! A [`Shaper`] is the text backend: CoreText implements it on macOS, and
//! [`FixedShaper`] is the deterministic headless one. [`ShapeCache`] keeps
//! the result of shaping, so identical text is never shaped twice, and
//! [`Lines::align`] places wrapped lines in a width (start, center, end).
//!
//! Glyphs and characters need not pair one to one. A glyph's `cluster` is
//! the byte offset of the text it draws; a ligature covers several
//! characters, and several glyphs may share a cluster or follow a base as
//! marks with clusters of their own. Layout treats such glyphs as one
//! unit: a line never breaks inside it, a caret never sits inside it, and
//! a caret inside a ligature is placed in proportion among the grapheme
//! clusters it covers.
//!
//! Limits: text is left to right only; there is no bidirectional
//! reordering. A shaper may give right-to-left glyphs in visual order
//! (decreasing clusters): layout keeps that order and does not panic, but
//! carets and clicks are only meaningful for left-to-right text. A
//! paragraph ends at `'\n'`. Break opportunities are after whitespace
//! (but not after no-break spaces U+00A0, U+2007 and U+202F), after `'-'`
//! and U+200B (zero width space), and between CJK characters; there is no
//! hyphenation and no dictionary-based word breaking.

mod cache;
mod chars;
#[cfg(target_os = "macos")]
pub mod coretext;
mod fixed;
pub mod glyph_table;
mod lines;
#[cfg(all(target_os = "linux", feature = "linux-preview"))]
mod linux;
mod positions;
#[cfg(all(target_os = "linux", feature = "linux-preview"))]
pub use linux::LinuxShaper;
mod shaped;

use crate::atlas::{Bitmap, GlyphKey};
use crate::color::Paint;
use crate::geom::Rect;

pub use cache::{CacheStats, DEFAULT_CACHE_BYTES, ShapeCache};
#[cfg(target_os = "macos")]
pub use coretext::CoreTextShaper;
pub use fixed::FixedShaper;
pub use lines::{Affinity, Align, IndexedLines, IndexedWrapCursor, Line, Lines, WrapCursor};
pub use shaped::{Shaped, shape};

/// A font a [`Shaper`] knows, by an id it chose.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct FontId(pub u16);

/// Vertical metrics for size 1.0; scale by the font size.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct FontMetrics {
    pub ascent: f32,
    pub descent: f32,
    pub line_gap: f32,
}

/// Where a font draws underlines and strikethroughs, for size 1.0; scale by
/// the font size.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct LineMetrics {
    /// From the baseline down to the underline's top edge.
    pub underline_position: f32,
    pub underline_thickness: f32,
    /// From the baseline up to the strikethrough's center.
    pub strike_position: f32,
    pub strike_thickness: f32,
}

impl LineMetrics {
    /// What a font without its own numbers gets, from its [`FontMetrics`]:
    /// strokes a twentieth of the size thick, the underline starting
    /// halfway down the descent, the strikethrough centered at 30% of the
    /// ascent.
    pub fn derived(metrics: FontMetrics) -> Self {
        Self {
            underline_position: metrics.descent * 0.5,
            underline_thickness: 0.05,
            strike_position: metrics.ascent * 0.3,
            strike_thickness: 0.05,
        }
    }
}

/// How a run of text looks.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct TextStyle {
    pub font: FontId,
    /// Logical pixels.
    pub size: f32,
    /// Logical pixels; a line is as tall as its tallest run's line height.
    pub line_height: f32,
    pub paint: Paint,
    /// Draw a line under the run, in `paint`.
    pub underline: bool,
    /// Draw a line through the run, in `paint`.
    pub strike: bool,
    /// A paint behind the run (inline code, a search hit), as tall as its
    /// lines.
    pub background: Option<Paint>,
}

impl TextStyle {
    /// This style in `paint`, as a label in another colour is.
    #[must_use]
    #[inline]
    pub fn with_paint(self, paint: Paint) -> Self {
        Self { paint, ..self }
    }
}

/// A span of bytes with one style. Runs cover the text in order.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct StyleRun {
    /// Bytes.
    pub len: u32,
    pub style: TextStyle,
}

/// One positioned glyph.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct ShapedGlyph {
    pub glyph: u32,
    pub font: FontId,
    /// Byte offset of the cluster this glyph belongs to.
    pub cluster: u32,
    pub advance: f32,
    pub x_offset: f32,
    pub y_offset: f32,
    /// Index of its [`StyleRun`].
    pub run: u16,
}

/// Why a [`Shaper`] did not take a font's data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FontError(pub String);

impl std::fmt::Display for FontError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for FontError {}

/// A text backend.
pub trait Shaper: Send + Sync {
    /// The font for a family, weight (100..=900) and slant. Called when
    /// styles are built, not per glyph.
    fn font(&self, family: &str, weight: u16, italic: bool) -> FontId;

    /// Makes the font file `bytes` (TrueType or OpenType) available to
    /// [`Shaper::font`] by its own family name, for this shaper only: no
    /// file is written and nothing is installed system wide. Registering
    /// the same data twice is not an error and changes nothing. Call it
    /// before the first [`Shaper::font`] that should see the face; ids
    /// already handed out keep their meaning. The default has no way to
    /// register and says so.
    fn register(&self, _bytes: &'static [u8]) -> Result<(), FontError> {
        Err(FontError("this text backend cannot register fonts".into()))
    }

    fn metrics(&self, font: FontId) -> FontMetrics;

    /// Where `font` puts underlines and strikethroughs. The default
    /// derives them from [`Shaper::metrics`].
    fn line_metrics(&self, font: FontId) -> LineMetrics {
        LineMetrics::derived(self.metrics(font))
    }

    /// Appends the glyphs of `text` (one paragraph, no newlines) in visual
    /// order. `runs` cover `text` exactly; cluster offsets are relative to
    /// `text`.
    ///
    /// A glyph's `cluster` is the byte offset of the first character it
    /// draws and must sit on a character boundary inside `text` (a debug
    /// build asserts it; a release build moves a bad one back to the start
    /// of its character). The glyphs of one grapheme cluster share one
    /// cluster, the base glyph first and its marks after it; a ligature is
    /// one glyph whose cluster is its first character. Layout also copes
    /// with a mark that has a cluster of its own, because it joins every
    /// glyph that starts inside a grapheme cluster to the glyph before it.
    /// In left-to-right text clusters do not decrease along the output;
    /// right-to-left runs may decrease, and layout then keeps the order.
    fn shape(&self, text: &str, runs: &[StyleRun], out: &mut Vec<ShapedGlyph>);

    /// a finite rectangle enclosing every bitmap at this size, including
    /// fallback fonts and all subpixel variants. `size_q` is the font
    /// size in quarter device pixels, as in [`GlyphKey`]. the rectangle
    /// is in device pixels relative to the snapped pen, after applying
    /// glyph offsets and flooring x and rounding y. a bitmap starts at
    /// `(left, -top)` in these coordinates.
    ///
    /// query after shaping. the bound may grow as new faces, including
    /// fallback fonts, are identified by the shaper.
    ///
    /// clipped paint can skip glyphs outside this bound. override it
    /// for a rasterizer with ink farther from the pen than two em plus
    /// two pixels of rounding and antialiasing on any side.
    fn glyph_bounds(&self, size_q: u16) -> Rect {
        let radius = f32::from(size_q) / 2.0 + 2.0;
        Rect::new(-radius, -radius, 2.0 * radius, 2.0 * radius)
    }

    /// A tighter bound for one bitmap at a clip edge, in the same
    /// device coordinates as [`Self::glyph_bounds`]. Include bearings,
    /// subpixel positioning and antialiasing. An empty rectangle means
    /// the glyph draws nothing. The default keeps the size-wide bound.
    fn glyph_ink_bounds(&self, key: GlyphKey) -> Rect {
        self.glyph_bounds(key.size_q)
    }

    /// Draws one glyph into `out`, which arrives empty. Leaving it empty
    /// (a space) is valid. `key.size_q` is in device pixels times four.
    fn rasterize(&self, key: GlyphKey, out: &mut Bitmap);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A backend that does not override `register`.
    struct Bare;

    impl Shaper for Bare {
        fn font(&self, _: &str, _: u16, _: bool) -> FontId {
            FontId(0)
        }
        fn metrics(&self, _: FontId) -> FontMetrics {
            FontMetrics {
                ascent: 1.0,
                descent: 0.0,
                line_gap: 0.0,
            }
        }
        fn shape(&self, _: &str, _: &[StyleRun], _: &mut Vec<ShapedGlyph>) {}
        fn rasterize(&self, _: GlyphKey, _: &mut Bitmap) {}
    }

    #[test]
    fn a_backend_without_registration_says_so() {
        let error = Bare.register(b"font").unwrap_err();
        assert!(error.to_string().contains("cannot register"), "{error}");
    }
}
