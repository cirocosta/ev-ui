//! The headless text backend: fixed metrics, so layout is exact in tests.

use std::cell::RefCell;

use unicode_segmentation::UnicodeSegmentation;

use super::chars::{char_width, cluster_width, is_emoji};
use super::{FontError, FontId, FontMetrics, ShapedGlyph, Shaper, StyleRun};
use crate::atlas::{Bitmap, GlyphKey};
use crate::geom::Rect;

const ASCENT: f32 = 0.8;
const DESCENT: f32 = 0.2;
/// Advance of a width-1 character, per unit of size.
const NARROW: f32 = 0.6;
const WIDE: f32 = 1.2;

thread_local! {
    /// What `register` was given on this thread, for tests: `FixedShaper`
    /// is a unit value, so the record lives beside it, and a thread of a
    /// test sees only its own calls.
    static REGISTERED: RefCell<Vec<&'static [u8]>> = const { RefCell::new(Vec::new()) };
}

/// A deterministic [`Shaper`]. Every font has ascent 0.8 and descent 0.2.
/// A character of display width 1 advances 0.6 times the size, a wide one
/// (CJK, emoji) 1.2 times, a combining mark 0. There is one glyph per
/// grapheme cluster, and its glyph id is the cluster's first character.
/// Rasterizing fills a box of the advance's size; spaces and marks leave
/// the bitmap empty.
/// It accepts registered fonts and ignores them; [`FixedShaper::registered`]
/// lists the calls.
#[derive(Copy, Clone, Debug, Default)]
pub struct FixedShaper;

impl FixedShaper {
    /// The data given to `register` on this thread, in order.
    pub fn registered() -> Vec<&'static [u8]> {
        REGISTERED.with_borrow(Clone::clone)
    }
}

impl Shaper for FixedShaper {
    /// Encodes the request in the id (weight in hundreds, then the slant),
    /// so equal requests give equal ids and the family is ignored.
    fn font(&self, _family: &str, weight: u16, italic: bool) -> FontId {
        FontId((weight / 100).min(9) << 1 | u16::from(italic))
    }

    fn register(&self, bytes: &'static [u8]) -> Result<(), FontError> {
        REGISTERED.with_borrow_mut(|calls| calls.push(bytes));
        Ok(())
    }

    fn metrics(&self, _font: FontId) -> FontMetrics {
        FontMetrics {
            ascent: ASCENT,
            descent: DESCENT,
            line_gap: 0.0,
        }
    }

    #[allow(clippy::cast_possible_truncation)] // text longer than 4 GiB is not shaped
    fn shape(&self, text: &str, runs: &[StyleRun], out: &mut Vec<ShapedGlyph>) {
        let Some(first) = runs.first() else {
            return;
        };
        let (mut run, mut run_end) = (0, first.len as usize);
        for (offset, cluster) in text.grapheme_indices(true) {
            while offset >= run_end && run + 1 < runs.len() {
                run += 1;
                run_end += runs[run].len as usize;
            }
            let style = &runs[run].style;
            let advance = match cluster_width(cluster) {
                0 => 0.0,
                1 => NARROW * style.size,
                _ => WIDE * style.size,
            };
            out.push(ShapedGlyph {
                glyph: cluster.chars().next().map_or(0, u32::from),
                font: style.font,
                cluster: offset as u32,
                advance,
                x_offset: 0.0,
                y_offset: 0.0,
                run: run as u16,
            });
        }
    }

    fn glyph_bounds(&self, size_q: u16) -> Rect {
        bounds(size_q, WIDE)
    }

    fn glyph_ink_bounds(&self, key: GlyphKey) -> Rect {
        placement(key).map_or_else(Rect::default, |(_, rect)| rect)
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )] // sizes are small positive pixel counts
    fn rasterize(&self, key: GlyphKey, out: &mut Bitmap) {
        let Some((c, bounds)) = placement(key) else {
            return;
        };
        out.width = bounds.w as u16;
        out.height = bounds.h as u16;
        out.left = 0;
        out.top = -bounds.y as i16;
        out.color = is_emoji(c);
        let pixels = usize::from(out.width) * usize::from(out.height);
        out.data
            .resize(pixels * if out.color { 4 } else { 1 }, 0xFF);
    }
}

fn placement(key: GlyphKey) -> Option<(char, Rect)> {
    let c = char::from_u32(key.glyph)?;
    let width = char_width(c);
    if width == 0 || c.is_whitespace() {
        return None;
    }
    let advance = if width >= 2 { WIDE } else { NARROW };
    Some((c, bounds(key.size_q, advance)))
}

fn bounds(size_q: u16, advance: f32) -> Rect {
    let size = f32::from(size_q) / 4.0;
    let top = (ASCENT * size - 1e-3).ceil();
    Rect::new(0.0, -top, pixels(advance * size), pixels(size))
}

fn pixels(extent: f32) -> f32 {
    // the small subtraction keeps 0.6 * 20 = 12.0000005 from rounding up.
    (extent - 1e-3).ceil().max(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::{Paint, Rgba};
    use crate::text::TextStyle;

    fn style(size: f32) -> TextStyle {
        TextStyle {
            font: FontId(0),
            size,
            line_height: size * 1.25,
            paint: Paint::Literal(Rgba::hex(0xff)),
            underline: false,
            strike: false,
            background: None,
        }
    }

    #[test]
    fn advances_follow_display_width() {
        let text = "a世e\u{0301}😀";
        let runs = [StyleRun {
            len: u32::try_from(text.len()).unwrap(),
            style: style(10.0),
        }];
        let mut out = Vec::new();
        FixedShaper.shape(text, &runs, &mut out);
        let advances: Vec<f32> = out.iter().map(|g| g.advance).collect();
        assert_eq!(advances, vec![6.0, 12.0, 6.0, 12.0]);
        let clusters: Vec<u32> = out.iter().map(|g| g.cluster).collect();
        assert_eq!(clusters, vec![0, 1, 4, 7]);
    }

    #[test]
    fn rasterize_fills_a_box_and_leaves_spaces_empty() {
        let key = |glyph| GlyphKey {
            font: FontId(0),
            glyph,
            size_q: 40,
            subpixel: 0,
        };
        let mut bm = Bitmap::default();
        FixedShaper.rasterize(key(u32::from('a')), &mut bm);
        assert_eq!((bm.width, bm.height, bm.top), (6, 10, 8));
        assert_eq!(
            FixedShaper.glyph_ink_bounds(key(u32::from('a'))),
            Rect::new(0.0, -8.0, 6.0, 10.0)
        );
        assert_eq!(bm.data.len(), 60);
        let mut empty = Bitmap::default();
        FixedShaper.rasterize(key(u32::from(' ')), &mut empty);
        assert!(empty.data.is_empty() && empty.width == 0);
        let mut emoji = Bitmap::default();
        FixedShaper.rasterize(key(0x1F600), &mut emoji);
        assert!(emoji.color);
        assert_eq!(emoji.data.len(), usize::from(emoji.width) * 10 * 4);
    }

    #[test]
    fn bitmap_bounds_cover_wide_glyphs_and_match_their_vertical_extent() {
        for size_q in [0, 1, 40, 45, 80, 129] {
            let mut bitmap = Bitmap::default();
            let key = GlyphKey {
                font: FontId(0),
                glyph: u32::from('界'),
                size_q,
                subpixel: 0,
            };
            FixedShaper.rasterize(key, &mut bitmap);
            let bounds = FixedShaper.glyph_bounds(size_q);
            assert_eq!(
                bounds,
                Rect::new(
                    0.0,
                    -f32::from(bitmap.top),
                    f32::from(bitmap.width),
                    f32::from(bitmap.height)
                )
            );
        }
        assert_eq!(
            FixedShaper.glyph_bounds(40),
            Rect::new(0.0, -8.0, 12.0, 10.0)
        );
    }

    #[test]
    fn registering_is_accepted_and_recorded() {
        static A: [u8; 2] = [1, 2];
        static B: [u8; 1] = [3];
        assert_eq!(FixedShaper::registered().len(), 0);
        assert_eq!(FixedShaper.register(&A), Ok(()));
        assert_eq!(FixedShaper.register(&B), Ok(()));
        assert_eq!(FixedShaper::registered(), vec![&A[..], &B[..]]);
        // the family still maps by request alone
        assert_eq!(
            FixedShaper.font("IBM Plex Sans", 400, false),
            FixedShaper.font("x", 400, false)
        );
    }

    #[test]
    fn font_ids_are_stable() {
        assert_eq!(
            FixedShaper.font("x", 400, false),
            FixedShaper.font("y", 400, false)
        );
        assert_ne!(
            FixedShaper.font("x", 400, false),
            FixedShaper.font("x", 700, false)
        );
        assert_ne!(
            FixedShaper.font("x", 400, false),
            FixedShaper.font("x", 400, true)
        );
    }
}
