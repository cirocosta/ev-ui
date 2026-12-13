//! The profiler redraws hundreds of changing ASCII measurements. Shape and
//! rasterize that small alphabet once per scale, then place glyphs directly.
//! Imported symbols can also contain arbitrary UTF-8. Keep a small cache of
//! shaped runs for those. Only the bytes that could fit on screen matter.

use std::fmt::{self, Write};
use std::sync::Arc;

use ev_draw::atlas::{Atlas, GlyphKey, GlyphSlot};
use ev_draw::color::{Paint, Rgba};
use ev_draw::frame::{Frame, Slot, SlotId};
use ev_draw::geom::{Point, Rect};
use ev_draw::instance::Instance;
use ev_draw::text::{ShapedGlyph, Shaper, StyleRun, TextStyle};
use ev_ui::PaintCx;
use rustc_hash::FxHashMap;

#[derive(Clone, Copy)]
pub enum Face {
    Small,
    Normal,
    Bold,
    Title,
    Value,
}

const FACES: [(&str, u16, f32); 5] = [
    ("Menlo", 400, 11.0),
    ("system", 400, 13.0),
    ("system", 600, 13.0),
    ("system", 650, 17.0),
    ("system", 600, 24.0),
];

#[derive(Clone, Copy)]
struct Letter {
    advance: f32,
    rect: Rect,
    slot: GlyphSlot,
    bitmap: bool,
}

#[derive(Default)]
struct Runs {
    by_text: FxHashMap<String, Vec<Letter>>,
    glyphs: usize,
}

pub struct Fonts {
    shaper: Arc<dyn Shaper>,
    atlas: Atlas,
    letters: Vec<Letter>,
    runs: [Runs; FACES.len()],
    epoch: u64,
    scale: f32,
}

const COUNT: usize = 95;

impl Fonts {
    pub fn new(shaper: Arc<dyn Shaper>, atlas: Atlas) -> Self {
        Self {
            shaper,
            atlas,
            letters: Vec::with_capacity(COUNT * FACES.len()),
            runs: std::array::from_fn(|_| Runs::default()),
            epoch: 0,
            scale: 0.,
        }
    }

    fn style(&self, (name, weight, size): (&str, u16, f32)) -> TextStyle {
        TextStyle {
            font: self.shaper.font(name, weight, false),
            size,
            line_height: size,
            paint: ink(0),
            underline: false,
            strike: false,
            background: None,
        }
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn letter(&self, g: ShapedGlyph, size: f32) -> Letter {
        let scale = self.scale;
        let key = GlyphKey {
            font: g.font,
            glyph: g.glyph,
            size_q: (size * scale * 4.).round() as u16,
            subpixel: 0,
        };
        let (slot, e) = self
            .atlas
            .glyph_entry(key, &mut |image| self.shaper.rasterize(key, image));
        Letter {
            advance: g.advance,
            slot,
            bitmap: e.kind == 1,
            rect: Rect::new(
                g.x_offset + f32::from(e.left) / scale,
                g.y_offset - f32::from(e.top) / scale,
                f32::from(e.w) / scale,
                f32::from(e.h) / scale,
            ),
        }
    }

    fn refresh(&mut self, scale: f32) {
        let epoch = self.atlas.epoch();
        if self.epoch == epoch && self.scale.to_bits() == scale.to_bits() {
            return;
        }
        self.scale = scale;
        self.letters.clear();
        for runs in &mut self.runs {
            runs.by_text.clear();
            runs.glyphs = 0;
        }
        let mut glyphs = Vec::new();
        for face in FACES {
            let style = self.style(face);
            for byte in b' '..=b'~' {
                glyphs.clear();
                let text = [byte];
                self.shaper.shape(
                    std::str::from_utf8(&text).unwrap(),
                    &[StyleRun { len: 1, style }],
                    &mut glyphs,
                );
                self.letters.push(self.letter(glyphs[0], style.size));
            }
        }
        self.epoch = epoch;
    }

    fn shaped(&mut self, face: Face, text: &str) -> &[Letter] {
        let i = face as usize;
        if !self.runs[i].by_text.contains_key(text) {
            let style = self.style(FACES[i]);
            let mut glyphs = Vec::new();
            let plain: String = text
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            self.shaper.shape(
                &plain,
                &[StyleRun {
                    len: u32::try_from(plain.len()).unwrap(),
                    style,
                }],
                &mut glyphs,
            );
            let run: Vec<_> = glyphs
                .into_iter()
                .map(|g| self.letter(g, style.size))
                .collect();
            let runs = &mut self.runs[i];
            if runs.glyphs + run.len() > 16_384 || runs.by_text.len() >= 512 {
                runs.by_text.clear();
                runs.glyphs = 0;
            }
            runs.glyphs += run.len();
            runs.by_text.insert(text.into(), run);
        }
        &self.runs[i].by_text[text]
    }

    fn face(&self, face: Face) -> &[Letter] {
        let start = face as usize * COUNT;
        &self.letters[start..start + COUNT]
    }
}

fn ink(rgb: u32) -> Paint {
    Paint::Literal(Rgba::hex((rgb << 8) | 0xff))
}

pub struct Canvas<'a> {
    frame: &'a mut Frame,
    slot: SlotId,
    fonts: &'a mut Fonts,
    pub area: Rect,
}

impl<'a> Canvas<'a> {
    pub fn new(cx: &'a mut PaintCx, fonts: &'a mut Fonts, area: Rect) -> Self {
        fonts.refresh(cx.scale().0);
        let frame = cx.frame();
        let slot = frame.slot(Slot::new(Point::default(), area, 1.));
        Self {
            frame,
            slot,
            fonts,
            area,
        }
    }

    pub fn fill(&mut self, rect: Rect, color: u32, radius: f32) {
        if rect.w > 0. && rect.h > 0. {
            self.frame
                .mid(Instance::quad(rect, ink(color)).radius(radius), self.slot);
        }
    }

    /// Keep the fill and its selection ring in one instance, even on dense tracks.
    pub fn bar(&mut self, rect: Rect, color: u32, edge: Option<(f32, u32)>) {
        let radius = if rect.w >= 5. { 1.5 } else { 0. };
        let mut bar = Instance::quad(rect, ink(color)).radius(radius);
        if let Some((width, stroke)) = edge
            && rect.w >= 3.
        {
            bar = bar.border(width.min((rect.w - 1.) * 0.5), ink(stroke));
        }
        self.frame.mid(bar, self.slot);
    }

    pub fn shade(&mut self, rect: Rect, color: u32, alpha: u8) {
        if !rect.is_empty() {
            self.frame.mid(
                Instance::quad(
                    rect,
                    Paint::Literal(Rgba::hex((color << 8) | u32::from(alpha))),
                ),
                self.slot,
            );
        }
    }
    pub fn outline(&mut self, rect: Rect, color: u32, width: f32, radius: f32) {
        if !rect.is_empty() {
            self.frame.mid(
                Instance::quad(rect, Paint::Literal(Rgba::TRANSPARENT))
                    .radius(radius)
                    .border(width, ink(color)),
                self.slot,
            );
        }
    }

    pub fn line(&mut self, a: (f32, f32), b: (f32, f32), width: f32, color: u32) {
        self.frame.mid(
            Instance::segment(
                Point::new(a.0, a.1),
                Point::new(b.0, b.1),
                width,
                ink(color),
            ),
            self.slot,
        );
    }

    pub fn width(&self, face: Face, text: &str) -> f32 {
        let letters = self.fonts.face(face);
        text.bytes().map(|b| letters[index(b)].advance).sum()
    }

    /// Return the next pen position so different faces can share a baseline.
    pub fn text(&mut self, x: f32, baseline: f32, face: Face, color: u32, text: &str) -> f32 {
        let letters = self.fonts.face(face);
        let scale = self.fonts.scale;
        let paint = ink(color);
        let mut x = x;
        for b in text.bytes() {
            let letter = &letters[index(b)];
            let mut r = letter.rect;
            if r.w > 0. {
                r.x += (x * scale).round() / scale;
                r.y += (baseline * scale).round() / scale;
                self.frame
                    .mid(Instance::glyph(r, letter.slot, paint), self.slot);
            }
            x += letter.advance;
        }
        x
    }

    /// Single-line external label. Stop before the edge of the cell and
    /// show when text was omitted. Never format a path into a numeric Label.
    pub fn fit(&mut self, x: f32, y: f32, width: f32, face: Face, color: u32, text: &str) {
        self.fit_end(x, y, width, face, color, text);
    }

    /// Return the pen after the full label, or the cell edge after clipping.
    pub fn fit_end(
        &mut self,
        x: f32,
        y: f32,
        width: f32,
        face: Face,
        color: u32,
        text: &str,
    ) -> f32 {
        let dots = self.width(face, "...");
        if width < dots {
            return x + width;
        }
        // Bound shaping even for an adversarial name containing thousands of
        // zero-advance marks. The inspector can always copy the original.
        let end = text.floor_char_boundary(text.len().min(1024));
        let clipped = end < text.len();
        let text = &text[..end];
        let scale = self.fonts.scale;
        let (pen, omitted) = if text.as_bytes().iter().all(|b| (b' '..=b'~').contains(b)) {
            let letters = self.fonts.face(face);
            let (n, advance) = prefix(
                text.bytes().map(|b| letters[index(b)].advance),
                width,
                dots,
                clipped,
            );
            self.text(x, y, face, color, &text[..n]);
            (x + advance, n < text.len() || clipped)
        } else {
            let run = self.fonts.shaped(face, text);
            let (n, advance) = prefix(run.iter().map(|l| l.advance), width, dots, clipped);
            let mut pos = x;
            for letter in &run[..n] {
                let rect = letter
                    .rect
                    .translate((pos * scale).round() / scale, (y * scale).round() / scale);
                if !rect.is_empty() {
                    let glyph = Instance::glyph(rect, letter.slot, ink(color));
                    self.frame.mid(
                        if letter.bitmap {
                            glyph.color_bitmap()
                        } else {
                            glyph
                        },
                        self.slot,
                    );
                }
                pos += letter.advance;
            }
            (x + advance, n < run.len() || clipped)
        };
        if omitted {
            self.text(pen, y, face, color, "...");
            x + width
        } else {
            pen
        }
    }

    pub fn right(&mut self, edge: f32, y: f32, face: Face, color: u32, text: &str) {
        self.text(edge - self.width(face, text), y, face, color, text);
    }
}

fn prefix(
    advances: impl Iterator<Item = f32>,
    width: f32,
    dots: f32,
    clipped: bool,
) -> (usize, f32) {
    let (mut n, mut sum) = (0, 0.);
    let mut cut = (0, 0.);
    for advance in advances {
        sum += advance;
        if sum > width {
            return cut;
        }
        n += 1;
        if sum + dots <= width {
            cut = (n, sum);
        }
    }
    if clipped { cut } else { (n, sum) }
}

fn index(b: u8) -> usize {
    usize::from(if (b' '..=b'~').contains(&b) { b } else { b'?' } - b' ')
}

/// Reused by `format_args!` for short numeric labels.
pub struct Label {
    bytes: [u8; 256],
    len: usize,
}

impl Label {
    pub fn new() -> Self {
        Self {
            bytes: [0; 256],
            len: 0,
        }
    }

    pub fn format(&mut self, args: fmt::Arguments<'_>) -> &str {
        self.len = 0;
        self.write_fmt(args).expect("bounded profiler label");
        std::str::from_utf8(&self.bytes[..self.len]).unwrap()
    }
}

impl Write for Label {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let end = self.len + s.len();
        self.bytes
            .get_mut(self.len..end)
            .ok_or(fmt::Error)?
            .copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ev_draw::text::FixedShaper;

    #[test]
    fn labels_reserve_ellipsis_only_when_needed() {
        let fit = |w, cut| prefix([2., 4., 1., 3.].into_iter(), w, 3., cut).0;
        assert_eq!(fit(10., false), 4);
        assert_eq!(fit(10., true), 3);
        assert_eq!(fit(9., false), 2);
        assert_eq!(fit(4., false), 0);
    }

    #[test]
    fn external_text_cache_tracks_scale_and_bounds_names() {
        let mut fonts = Fonts::new(Arc::new(FixedShaper), Atlas::default());
        fonts.refresh(1.);
        for i in 0..520 {
            assert!(!fonts.shaped(Face::Bold, &format!("調査\n{i}")).is_empty());
        }
        let count = || fonts.runs[Face::Bold as usize].by_text.len();
        assert!(count() > 0 && count() <= 512);
        fonts.refresh(2.);
        assert!(fonts.runs[Face::Bold as usize].by_text.is_empty());
    }
}
