//! Text shaping for the Linux preview, using Desk's bundled Plex fonts.
//! Leaves fallback fonts, bidi/caret parity, color glyphs and native IME
//! to later integration work. No filesystem scan or system font mutation.

use rustybuzz::ttf_parser::{GlyphId, OutlineBuilder};
use rustybuzz::{Face, UnicodeBuffer};
use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Transform};

use super::{FontError, FontId, FontMetrics, ShapedGlyph, Shaper, StyleRun};
use crate::atlas::{Bitmap, GlyphKey};

/// Bundled text backend for the Linux preview.
pub struct LinuxShaper {
    faces: Vec<Face<'static>>,
}

impl Default for LinuxShaper {
    fn default() -> Self {
        Self::new()
    }
}

impl LinuxShaper {
    /// Parses the internal bundled faces once; their IDs are fixed by order.
    pub fn new() -> Self {
        Self {
            faces: ev_fonts::all()
                .iter()
                .map(|font| Face::from_slice(font.data, 0).expect("invalid bundled Plex face"))
                .collect(),
        }
    }

    fn face(&self, id: FontId) -> &Face<'static> {
        self.faces.get(usize::from(id.0)).unwrap_or(&self.faces[0])
    }
}

impl Shaper for LinuxShaper {
    fn font(&self, family: &str, weight: u16, italic: bool) -> FontId {
        let family = if family == ev_fonts::MONO || family == "ui-monospace" {
            ev_fonts::MONO
        } else {
            ev_fonts::SANS
        };
        let at = ev_fonts::all()
            .iter()
            .enumerate()
            .filter(|(_, font)| font.family == family)
            .min_by_key(|(_, font)| {
                (
                    font.italic != italic,
                    font.weight.abs_diff(weight),
                    std::cmp::Reverse(font.weight),
                )
            })
            .map_or(0, |(index, _)| index);
        FontId(u16::try_from(at).expect("bundled face index"))
    }

    fn register(&self, bytes: &'static [u8]) -> Result<(), FontError> {
        if ev_fonts::all().iter().any(|font| font.data == bytes) {
            Ok(())
        } else {
            Err(FontError(
                "Linux render probe only supports bundled Plex faces".into(),
            ))
        }
    }

    fn metrics(&self, font: FontId) -> FontMetrics {
        let face = self.face(font);
        let em = f32::from(face.as_ref().units_per_em());
        FontMetrics {
            ascent: f32::from(face.ascender()) / em,
            descent: -f32::from(face.descender()) / em,
            line_gap: f32::from(face.line_gap()) / em,
        }
    }

    #[allow(clippy::cast_precision_loss)] // font units are bounded by the font's em and size
    fn shape(&self, text: &str, runs: &[StyleRun], out: &mut Vec<ShapedGlyph>) {
        let mut start = 0;
        for (run_no, run) in runs.iter().enumerate() {
            let end = start + run.len as usize;
            let Some(span) = text.get(start..end) else {
                break;
            };
            let (Ok(run_no), Ok(base)) = (u16::try_from(run_no), u32::try_from(start)) else {
                break;
            };
            if !span.is_empty() {
                let face = self.face(run.style.font);
                let unit = run.style.size / face.units_per_em() as f32;
                let mut buffer = UnicodeBuffer::new();
                buffer.push_str(span);
                let result = rustybuzz::shape(face, &[], buffer);
                out.extend(
                    result
                        .glyph_infos()
                        .iter()
                        .zip(result.glyph_positions())
                        .map(|(glyph, pos)| ShapedGlyph {
                            glyph: glyph.glyph_id,
                            font: run.style.font,
                            cluster: base + glyph.cluster,
                            advance: pos.x_advance as f32 * unit,
                            x_offset: pos.x_offset as f32 * unit,
                            y_offset: -(pos.y_offset as f32) * unit,
                            run: run_no,
                        }),
                );
            }
            start = end;
        }
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)] // font-space bounds fit i32; output checked before narrowing
    fn rasterize(&self, key: GlyphKey, out: &mut Bitmap) {
        out.width = 0;
        out.height = 0;
        out.left = 0;
        out.top = 0;
        out.color = false;
        out.data.clear();
        let (Ok(id), false) = (u16::try_from(key.glyph), key.size_q == 0) else {
            return;
        };
        let face = self.face(key.font);
        let scale = f32::from(key.size_q) / (4.0 * face.units_per_em() as f32);
        let shift = f32::from(key.subpixel.min(3)) / 4.0;
        let mut outline = Outline(PathBuilder::new());
        let Some(bounds) = face.outline_glyph(GlyphId(id), &mut outline) else {
            return;
        };
        let Some(path) = outline.0.finish() else {
            return;
        };
        let left = (f32::from(bounds.x_min) * scale + shift).floor() as i32 - 1;
        let right = (f32::from(bounds.x_max) * scale + shift).ceil() as i32 + 1;
        let top = (f32::from(bounds.y_max) * scale).ceil() as i32 + 1;
        let bottom = (f32::from(bounds.y_min) * scale).floor() as i32 - 1;
        let (width, height) = (right - left, top - bottom);
        if !(1..=1024).contains(&width) || !(1..=1024).contains(&height) {
            return;
        }
        let (Ok(left), Ok(top)) = (i16::try_from(left), i16::try_from(top)) else {
            return;
        };
        let (Ok(w), Ok(h)) = (u16::try_from(width), u16::try_from(height)) else {
            return;
        };
        let Some(mut pixmap) = Pixmap::new(u32::from(w), u32::from(h)) else {
            return;
        };
        let mut paint = Paint::default();
        paint.set_color_rgba8(255, 255, 255, 255);
        let tx = Transform::from_row(
            scale,
            0.0,
            0.0,
            -scale,
            shift - f32::from(left),
            f32::from(top),
        );
        pixmap.fill_path(&path, &paint, FillRule::Winding, tx, None);
        out.data
            .extend(pixmap.pixels().iter().map(|pixel| pixel.alpha()));
        (out.width, out.height, out.left, out.top) = (w, h, left, top);
    }
}

struct Outline(PathBuilder);
impl OutlineBuilder for Outline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to(x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to(x, y);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.0.quad_to(x1, y1, x, y);
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.0.cubic_to(x1, y1, x2, y2, x, y);
    }
    fn close(&mut self) {
        self.0.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::Rgba;
    use crate::text::TextStyle;

    #[test]
    fn plex_faces_keep_stable_metrics_clusters_and_real_masks() {
        let shaper = LinuxShaper::new();
        for font in ev_fonts::all() {
            shaper.register(font.data).unwrap();
        }
        let sans = shaper.font(ev_fonts::SANS, 400, false);
        let mono = shaper.font(ev_fonts::MONO, 400, false);
        assert_ne!(sans, mono);
        assert_ne!(sans, shaper.font(ev_fonts::SANS, 400, true));
        assert!(shaper.metrics(sans).ascent > 0.5);
        let style = TextStyle {
            font: sans,
            size: 16.0,
            line_height: 22.0,
            paint: Rgba::hex(0xffff_ffff).into(),
            underline: false,
            strike: false,
            background: None,
        };
        let text = "Widé here";
        let mut glyphs = Vec::new();
        shaper.shape(
            text,
            &[
                StyleRun { len: 5, style },
                StyleRun {
                    len: 5,
                    style: TextStyle {
                        font: mono,
                        ..style
                    },
                },
            ],
            &mut glyphs,
        );
        assert_eq!(glyphs.first().unwrap().font, sans);
        assert_eq!(glyphs.last().unwrap().font, mono);
        assert!(
            glyphs
                .iter()
                .all(|glyph| text.is_char_boundary(glyph.cluster as usize))
        );
        assert!(glyphs.iter().all(|glyph| glyph.advance.is_finite()));
        let key = GlyphKey {
            font: sans,
            glyph: glyphs[0].glyph,
            size_q: 128,
            subpixel: 0,
        };
        let (mut aligned, mut shifted) = (Bitmap::default(), Bitmap::default());
        shaper.rasterize(key, &mut aligned);
        shaper.rasterize(GlyphKey { subpixel: 3, ..key }, &mut shifted);
        assert_eq!(
            aligned.data.len(),
            usize::from(aligned.width) * usize::from(aligned.height)
        );
        assert!(aligned.data.contains(&0));
        assert!(aligned.data.contains(&255));
        assert!(aligned.data.iter().any(|&c| c > 0 && c < 255));
        assert_ne!(aligned.data, shifted.data);
    }
}
