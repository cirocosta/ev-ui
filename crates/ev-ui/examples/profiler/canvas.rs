//! The profiler redraws hundreds of changing ASCII measurements. Shape and
//! rasterize that small alphabet once per scale, then place glyphs directly.
//! Use Ui labels for unrestricted text or scripts that need contextual shaping.

use std::fmt::{self, Write};
use std::sync::Arc;

use ev_draw::atlas::{Atlas, GlyphKey, GlyphSlot};
use ev_draw::color::{Paint, Rgba};
use ev_draw::frame::{Frame, Slot, SlotId};
use ev_draw::geom::{Point, Rect};
use ev_draw::instance::Instance;
use ev_draw::text::{Shaper, StyleRun, TextStyle};
use ev_ui::PaintCx;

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
}

pub struct Fonts {
    shaper: Arc<dyn Shaper>,
    atlas: Atlas,
    letters: Vec<Letter>,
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
            epoch: 0,
            scale: 0.,
        }
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn refresh(&mut self, scale: f32) {
        let epoch = self.atlas.epoch();
        if self.epoch == epoch && self.scale.to_bits() == scale.to_bits() {
            return;
        }
        self.letters.clear();
        let mut glyphs = Vec::new();
        for (name, weight, size) in FACES {
            let style = TextStyle {
                font: self.shaper.font(name, weight, false),
                size,
                line_height: size,
                paint: ink(0),
                underline: false,
                strike: false,
                background: None,
            };
            for byte in b' '..=b'~' {
                glyphs.clear();
                let text = [byte];
                self.shaper.shape(
                    std::str::from_utf8(&text).unwrap(),
                    &[StyleRun { len: 1, style }],
                    &mut glyphs,
                );
                let g = glyphs[0];
                let key = GlyphKey {
                    font: g.font,
                    glyph: g.glyph,
                    size_q: (size * scale * 4.).round() as u16,
                    subpixel: 0,
                };
                let (slot, e) = self
                    .atlas
                    .glyph_entry(key, &mut |bitmap| self.shaper.rasterize(key, bitmap));
                let rect = Rect::new(
                    g.x_offset + f32::from(e.left) / scale,
                    g.y_offset - f32::from(e.top) / scale,
                    f32::from(e.w) / scale,
                    f32::from(e.h) / scale,
                );
                self.letters.push(Letter {
                    advance: g.advance,
                    rect,
                    slot,
                });
            }
        }
        self.scale = scale;
        self.epoch = epoch;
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
    fonts: &'a Fonts,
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

    pub fn right(&mut self, edge: f32, y: f32, face: Face, color: u32, text: &str) {
        self.text(edge - self.width(face, text), y, face, color, text);
    }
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
