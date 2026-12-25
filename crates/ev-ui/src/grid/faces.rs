//! Cell metrics, glyph tables and the builder of one line's chunk.
//!
//! A grid is monospace, so a glyph's place is a cell, not a running pen:
//! the builder puts each cluster at `col * cell_width` and never adds
//! advances up (a fallback font's wider glyph, a box-drawing character
//! from another font, an emoji cannot push the rest of the line off the
//! grid). The cell width is the font's advance rounded to a whole device
//! pixel, so every glyph starts on a pixel and box-drawing joins without
//! seams.
//!
//! Shaping happens once per distinct cluster and face, through the shared
//! [`ShapeCache`], and what comes back (the atlas slot and where the
//! bitmap sits in the cell) is kept in a table: a line of plain ASCII is
//! one table read per character and shapes nothing, whatever the line
//! says. The tables are dropped when the scale or the atlas epoch
//! changes.

use std::sync::Arc;

use ev_draw::arena::Arena;
use ev_draw::atlas::{Atlas, GlyphKey, GlyphSlot};
use ev_draw::chunk::{Chunk, ChunkBuilder};
use ev_draw::color::{Paint, Rgba};
use ev_draw::geom::{Rect, Size};
use ev_draw::instance::Instance;
use ev_draw::text::{FontId, ShapeCache, Shaper, StyleRun, TextStyle};
use rustc_hash::FxHashMap;

use super::lines::{GridRun, LineBuf, attr};
use super::{GridColors, GridStyle};

/// Where the cells are, in logical pixels, for one scale.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Metrics {
    pub cell_w: f32,
    pub line_h: f32,
    /// From the top of a line to the baseline.
    pub baseline: f32,
    pub scale: f32,
}

/// One drawn glyph of a cluster: the atlas slot and the rectangle of its
/// bitmap relative to the cell's top-left corner.
struct Placed {
    slot: GlyphSlot,
    rect: [f32; 4],
    color: bool,
}

const MAX_GLYPHS_PER_CLUSTER: usize = 4;

enum Entry {
    /// Draws nothing (a space).
    Blank,
    One(Placed),
    Many(Box<[Placed]>),
}

impl Entry {
    #[inline]
    fn emit(&self, builder: &mut ChunkBuilder, x: f32, color: Rgba) {
        let mut draw = |p: &Placed| {
            let r = Rect::new(x + p.rect[0], p.rect[1], p.rect[2], p.rect[3]);
            let i = Instance::glyph(r, p.slot, Paint::Literal(color));
            builder.fore(if p.color { i.color_bitmap() } else { i });
        };
        match self {
            Self::Blank => {}
            Self::One(p) => draw(p),
            Self::Many(many) => {
                for p in many {
                    draw(p);
                }
            }
        }
    }
}

struct Face {
    font: FontId,
    ascii: Box<[Option<Entry>; 128]>,
    other: FxHashMap<Box<str>, Entry>,
}

impl Face {
    fn new(font: FontId) -> Self {
        Self {
            font,
            ascii: Box::new(std::array::from_fn(|_| None)),
            other: FxHashMap::default(),
        }
    }
}

/// What the builder shares with its owner.
pub struct Backend {
    pub shaper: Arc<dyn Shaper>,
    pub shapes: Arc<ShapeCache>,
    pub atlas: Atlas,
    pub arena: Arena,
}

/// Counters, for tests and reports.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct BuildStats {
    /// Clusters shaped (a miss of the glyph tables).
    pub shaped: u64,
    /// Chunks built.
    pub chunks: u64,
}

/// The glyph tables and metrics for one scale, and the builder.
pub struct Faces {
    pub metrics: Metrics,
    size: f32,
    by_face: [Face; 4],
    epoch: u64,
    pub stats: BuildStats,
    builder: ChunkBuilder,
    /// Underline position and thickness, then strikethrough's, in logical
    /// pixels for the font size.
    underline: [f32; 4],
}

fn face_index(attrs: u8) -> usize {
    usize::from(attrs & attr::BOLD != 0) | usize::from(attrs & attr::ITALIC != 0) << 1
}

fn rgba(rgb: u32) -> Rgba {
    Rgba::new(
        u8::try_from(rgb >> 16 & 0xff).unwrap_or(0),
        u8::try_from(rgb >> 8 & 0xff).unwrap_or(0),
        u8::try_from(rgb & 0xff).unwrap_or(0),
        255,
    )
}

impl Faces {
    /// Measures the font at `scale`: the cell is the advance of `M`
    /// rounded to whole device pixels, the line the font's height times
    /// `style.line_height` rounded up to whole device pixels.
    pub fn new(backend: &Backend, style: &GridStyle, scale: f32) -> Self {
        let shaper = &*backend.shaper;
        let faces = [
            Face::new(shaper.font(&style.family, 400, false)),
            Face::new(shaper.font(&style.family, 700, false)),
            Face::new(shaper.font(&style.family, 400, true)),
            Face::new(shaper.font(&style.family, 700, true)),
        ];
        let regular = faces[0].font;
        let probe = TextStyle {
            font: regular,
            size: style.size,
            line_height: style.size,
            paint: Paint::indexed(0),
            underline: false,
            strike: false,
            background: None,
        };
        let runs = [StyleRun {
            len: 1,
            style: probe,
        }];
        let advance = backend
            .shapes
            .shape(shaper, "M", &runs)
            .glyphs()
            .first()
            .map_or(style.size * 0.6, |g| g.advance);
        let cell_w = ((advance * scale).round().max(1.0)) / scale;
        let m = shaper.metrics(regular);
        let height = (m.ascent + m.descent) * style.size;
        let line_h = ((height + m.line_gap * style.size).max(height * style.line_height) * scale)
            .ceil()
            .max(1.0)
            / scale;
        let top = (line_h - height) / 2.0;
        let baseline = ((top + m.ascent * style.size) * scale).round() / scale;
        let lm = shaper.line_metrics(regular);
        Self {
            metrics: Metrics {
                cell_w,
                line_h,
                baseline,
                scale,
            },
            size: style.size,
            by_face: faces,
            epoch: backend.atlas.epoch(),
            stats: BuildStats::default(),
            builder: ChunkBuilder::new(),
            underline: [
                lm.underline_position * style.size,
                lm.underline_thickness * style.size,
                lm.strike_position * style.size,
                lm.strike_thickness * style.size,
            ],
        }
    }

    /// Whether the atlas started a new epoch since the tables were made:
    /// every slot they hold draws nothing, and every chunk is stale.
    pub fn stale(&self, atlas: &Atlas) -> bool {
        self.epoch != atlas.epoch()
    }

    /// Shapes `cluster` in face `face` and finds its atlas slots.
    #[cold]
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped
    fn entry(&mut self, backend: &Backend, face: usize, cluster: &str) -> Entry {
        self.stats.shaped += 1;
        let m = self.metrics;
        let style = TextStyle {
            font: self.by_face[face].font,
            size: self.size,
            line_height: m.line_h,
            paint: Paint::indexed(0),
            underline: false,
            strike: false,
            background: None,
        };
        let runs = [StyleRun {
            len: u32::try_from(cluster.len()).unwrap_or(u32::MAX),
            style,
        }];
        let shaped = backend.shapes.shape(&*backend.shaper, cluster, &runs);
        let s = m.scale;
        let size_q = (self.size * s * 4.0).round().clamp(0.0, 65535.0) as u16;
        let mut placed = shaped.glyphs().iter().filter_map(|g| {
            let key = GlyphKey {
                font: g.font,
                glyph: g.glyph,
                size_q,
                subpixel: 0,
            };
            let (slot, e) = backend.atlas.glyph_entry(key, &mut |bitmap| {
                backend.shaper.rasterize(key, bitmap);
            });
            if e.w == 0 || e.h == 0 {
                return None;
            }
            let pen_y = ((m.baseline + g.y_offset) * s).round();
            Some(Placed {
                slot,
                rect: [
                    g.x_offset + f32::from(e.left) / s,
                    (pen_y - f32::from(e.top)) / s,
                    f32::from(e.w) / s,
                    f32::from(e.h) / s,
                ],
                color: e.kind == 1,
            })
        });
        let Some(first) = placed.next() else {
            return Entry::Blank;
        };
        let Some(second) = placed.next() else {
            return Entry::One(first);
        };
        // resolve every slot even past the drawing limit. a lookup can
        // start a new atlas epoch and invalidate this chunk.
        let mut many = Vec::with_capacity(MAX_GLYPHS_PER_CLUSTER);
        many.extend([first, second]);
        for p in placed {
            if many.len() < MAX_GLYPHS_PER_CLUSTER {
                many.push(p);
            }
        }
        Entry::Many(many.into())
    }

    fn ascii(&mut self, backend: &Backend, face: usize, byte: u8, x: f32, color: Rgba) {
        let at = usize::from(byte);
        let entry = if let Some(entry) = &self.by_face[face].ascii[at] {
            entry
        } else {
            // only a miss needs the byte as a string.
            let entry = self.entry(backend, face, char::from(byte).encode_utf8(&mut [0; 4]));
            self.by_face[face].ascii[at].insert(entry)
        };
        entry.emit(&mut self.builder, x, color);
    }

    fn cluster(&mut self, backend: &Backend, face: usize, cluster: &str, x: f32, color: Rgba) {
        if let &[byte] = cluster.as_bytes() {
            self.ascii(backend, face, byte, x, color);
        } else if let Some(entry) = self.by_face[face].other.get(cluster) {
            entry.emit(&mut self.builder, x, color);
        } else {
            let entry = self.entry(backend, face, cluster);
            entry.emit(&mut self.builder, x, color);
            self.by_face[face].other.insert(cluster.into(), entry);
        }
    }

    /// Builds the chunk of one line: backgrounds, glyphs, decorations.
    pub fn build(
        &mut self,
        backend: &Backend,
        line: &LineBuf,
        colors: &GridColors,
        cols: u16,
    ) -> Chunk {
        let m = self.metrics;
        backend_use(&mut self.builder, backend);
        let background = colors.background;
        let mut at = 0usize;
        for run in &line.runs {
            let text = &line.text[at..at + run.len as usize];
            at += run.len as usize;
            self.run(backend, run, text, line, background);
        }
        self.stats.chunks += 1;
        let width = m.cell_w * f32::from(cols.max(line.cells));
        self.builder
            .finish(Size::new(width, m.line_h), &backend.arena)
    }

    #[allow(clippy::cast_precision_loss)] // a cell index in a line of at most 500
    #[allow(clippy::too_many_lines)] // one run: backgrounds, glyphs, lines
    fn run(&mut self, backend: &Backend, run: &GridRun, text: &str, line: &LineBuf, pane: u32) {
        let m = self.metrics;
        let inverse = run.attrs & attr::INVERSE != 0;
        let (fg, bg) = if inverse {
            (run.bg, run.fg)
        } else {
            (run.fg, run.bg)
        };
        let x0 = f32::from(run.col) * m.cell_w;
        let width = f32::from(run.cells) * m.cell_w;
        if bg != pane {
            self.builder.back(Instance::quad(
                Rect::new(x0, 0.0, width, m.line_h),
                Paint::Literal(rgba(bg)),
            ));
        }
        let color = rgba(fg);
        let face = face_index(run.attrs);
        if run.clusters.is_empty() {
            for (i, &byte) in text.as_bytes().iter().enumerate() {
                if byte == b' ' {
                    continue;
                }
                let x = x0 + i as f32 * m.cell_w;
                self.ascii(backend, face, byte, x, color);
            }
        } else {
            let mut x = x0;
            for (_, width, cluster, _) in clusters_of_run(line, run, text) {
                if cluster != " " && !self.cell_drawing(cluster, x, fg) {
                    self.cluster(backend, face, cluster, x, color);
                }
                x += f32::from(width) * m.cell_w;
            }
        }
        let paint = Paint::Literal(color);
        let thick = |t: f32| ((t * m.scale).round().max(1.0)) / m.scale;
        if run.attrs & attr::UNDERLINE != 0 {
            let top = ((m.baseline + self.underline[0]) * m.scale).round() / m.scale;
            self.builder.fore(Instance::quad(
                Rect::new(x0, top, width, thick(self.underline[1])),
                paint,
            ));
        }
        if run.attrs & attr::STRIKE != 0 {
            let t = thick(self.underline[3]);
            let center = ((m.baseline - self.underline[2]) * m.scale).round() / m.scale;
            self.builder.fore(Instance::quad(
                Rect::new(x0, center - t / 2.0, width, t),
                paint,
            ));
        }
    }

    /// Draws a box-drawing or block-element character as rectangles that
    /// fill the cell edge to edge, so lines join across cells and rows
    /// whatever the font's line height is (a font's own glyphs stop short
    /// of a line that is taller than they are). False for any other
    /// character, which a glyph draws.
    // one table of shapes: the names are the cell's width and height and
    // the arms' lengths, and the counts are far below any precision limit
    #[allow(
        clippy::many_single_char_names,
        clippy::too_many_lines,
        clippy::cast_precision_loss
    )]
    fn cell_drawing(&mut self, cluster: &str, x: f32, fg: u32) -> bool {
        let mut chars = cluster.chars();
        let (Some(c), None) = (chars.next(), chars.next()) else {
            return false;
        };
        let m = self.metrics;
        let snap = |v: f32| (v * m.scale).round() / m.scale;
        let color = rgba(fg);
        let quad = |this: &mut Self, rx: f32, ry: f32, rw: f32, rh: f32, alpha: u8| {
            if rw > 0.0 && rh > 0.0 {
                this.builder.fore(Instance::quad(
                    Rect::new(x + rx, ry, rw, rh),
                    Paint::Literal(color.with_alpha(alpha)),
                ));
            }
        };
        let (w, h) = (m.cell_w, m.line_h);
        if let Some((l, r, u, d)) = line_weights(c) {
            let light = snap((self.size * 0.075).max(1.0 / m.scale)).max(1.0 / m.scale);
            let (cx, cy) = (snap(w / 2.0), snap(h / 2.0));
            let t = |weight: u8| if weight > 1 { light * 2.0 } else { light };
            let half = |weight: u8| snap(t(weight) / 2.0);
            let reach = [l, r, u, d].into_iter().map(t).fold(0.0, f32::max) / 2.0;
            // each arm runs from the cell's edge to past the center by
            // half the thickest arm, so corners and crosses are solid
            if l > 0 {
                quad(self, 0.0, cy - half(l), cx + snap(reach), t(l), 255);
            }
            if r > 0 {
                quad(
                    self,
                    cx - snap(reach),
                    cy - half(r),
                    w - cx + snap(reach),
                    t(r),
                    255,
                );
            }
            if u > 0 {
                quad(self, cx - half(u), 0.0, t(u), cy + snap(reach), 255);
            }
            if d > 0 {
                quad(
                    self,
                    cx - half(d),
                    cy - snap(reach),
                    t(d),
                    h - cy + snap(reach),
                    255,
                );
            }
            return true;
        }
        let n = u32::from(c);
        let eighths = |k: f32, whole: f32| snap(whole * k / 8.0);
        match n {
            0x2580 => quad(self, 0.0, 0.0, w, eighths(4.0, h), 255),
            0x2581..=0x2588 => {
                let k = (n - 0x2580) as f32;
                let top = h - eighths(k, h);
                quad(self, 0.0, top, w, h - top, 255);
            }
            0x2589..=0x258f => quad(self, 0.0, 0.0, eighths((0x2590 - n) as f32, w), h, 255),
            0x2590 => quad(self, eighths(4.0, w), 0.0, w - eighths(4.0, w), h, 255),
            0x2591 => quad(self, 0.0, 0.0, w, h, 64),
            0x2592 => quad(self, 0.0, 0.0, w, h, 128),
            0x2593 => quad(self, 0.0, 0.0, w, h, 192),
            0x2594 => quad(self, 0.0, 0.0, w, eighths(1.0, h), 255),
            0x2595 => quad(self, w - eighths(1.0, w), 0.0, eighths(1.0, w), h, 255),
            0x2596..=0x259f => {
                // quadrants: upper left, upper right, lower left, lower right
                const Q: [[bool; 4]; 10] = [
                    [false, false, true, false],
                    [false, false, false, true],
                    [true, false, false, false],
                    [true, false, true, true],
                    [true, false, false, true],
                    [true, true, true, false],
                    [true, true, false, true],
                    [false, true, false, false],
                    [false, true, true, false],
                    [false, true, true, true],
                ];
                let (hw, hh) = (eighths(4.0, w), eighths(4.0, h));
                for (on, (qx, qy)) in Q[(n - 0x2596) as usize].into_iter().zip([
                    (0.0, 0.0),
                    (hw, 0.0),
                    (0.0, hh),
                    (hw, hh),
                ]) {
                    if on {
                        quad(
                            self,
                            qx,
                            qy,
                            if qx > 0.0 { w - hw } else { hw },
                            if qy > 0.0 { h - hh } else { hh },
                            255,
                        );
                    }
                }
            }
            _ => return false,
        }
        true
    }
}

/// The arms of a box-drawing character: left, right, up, down, each 0
/// (none), 1 (light) or 2 (heavy). Double lines draw heavy; rounded
/// corners and dashes draw as their square, solid kin.
fn line_weights(c: char) -> Option<(u8, u8, u8, u8)> {
    Some(match c {
        '─' | '┄' | '┈' | '╌' => (1, 1, 0, 0),
        '━' | '┅' | '┉' | '╍' | '═' => (2, 2, 0, 0),
        '│' | '┆' | '┊' | '╎' => (0, 0, 1, 1),
        '┃' | '┇' | '┋' | '╏' | '║' => (0, 0, 2, 2),
        '┌' | '╭' => (0, 1, 0, 1),
        '┏' | '╔' => (0, 2, 0, 2),
        '┐' | '╮' => (1, 0, 0, 1),
        '┓' | '╗' => (2, 0, 0, 2),
        '└' | '╰' => (0, 1, 1, 0),
        '┗' | '╚' => (0, 2, 2, 0),
        '┘' | '╯' => (1, 0, 1, 0),
        '┛' | '╝' => (2, 0, 2, 0),
        '├' => (0, 1, 1, 1),
        '┣' | '╠' => (0, 2, 2, 2),
        '┤' => (1, 0, 1, 1),
        '┫' | '╣' => (2, 0, 2, 2),
        '┬' => (1, 1, 0, 1),
        '┳' | '╦' => (2, 2, 0, 2),
        '┴' => (1, 1, 1, 0),
        '┻' | '╩' => (2, 2, 2, 0),
        '┼' => (1, 1, 1, 1),
        '╋' | '╬' => (2, 2, 2, 2),
        '╴' => (1, 0, 0, 0),
        '╵' => (0, 0, 1, 0),
        '╶' => (0, 1, 0, 0),
        '╷' => (0, 0, 0, 1),
        '╸' => (2, 0, 0, 0),
        '╹' => (0, 0, 2, 0),
        '╺' => (0, 2, 0, 0),
        '╻' => (0, 0, 0, 2),
        _ => return None,
    })
}

fn backend_use(builder: &mut ChunkBuilder, backend: &Backend) {
    builder.use_atlas(&backend.atlas);
}

fn clusters_of_run<'a>(
    line: &'a LineBuf,
    run: &'a GridRun,
    text: &'a str,
) -> impl Iterator<Item = (u16, u8, &'a str, &'a GridRun)> + 'a {
    let mut byte = 0usize;
    let mut col = run.col;
    (run.clusters.start..run.clusters.end).filter_map(move |i| {
        let c = line.clusters.get(i as usize)?;
        let piece = text.get(byte..c.end as usize)?;
        let at = col;
        byte = c.end as usize;
        col = col.saturating_add(u16::from(c.width));
        Some((at, c.width, piece, run))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ev_draw::arena::HeapBlocks;
    use ev_draw::text::FixedShaper;

    #[test]
    fn a_line_past_the_cell_range_draws_only_the_cells_it_counts() {
        let heap = Arc::new(HeapBlocks::new());
        let backend = Backend {
            shaper: Arc::new(FixedShaper),
            shapes: Arc::new(ShapeCache::default()),
            atlas: Atlas::with_page_limit(64, 1),
            arena: Arena::new(heap.clone(), 1 << 16),
        };
        let mut faces = Faces::new(&backend, &GridStyle::default(), 1.0);
        for piece in ["x", "\u{e9}"] {
            let mut line = LineBuf::default();
            let text = piece.repeat(70_005);
            if piece == "x" {
                line.push_ascii(0, &text, 0x12_34_56, 0, 0);
            } else {
                line.push_text(0, &text, 0x12_34_56, 0, 0, |_| 1);
            }
            line.cells = u16::MAX;
            let chunk = faces.build(&backend, &line, &GridColors::default(), 1);
            let drawn: u32 = chunk.fore_ranges().map(|r| r.len).sum();
            assert_eq!(drawn, u32::from(u16::MAX));
            let last = heap.read(chunk.fore_ranges().last().unwrap());
            let edge = f32::from(u16::MAX) * faces.metrics.cell_w;
            assert!(last.last().unwrap().rect[0] < edge);
        }
    }

    #[test]
    fn a_cached_cluster_keeps_the_first_four_visible_glyphs_until_an_epoch_change() {
        let heap = Arc::new(HeapBlocks::new());
        let backend = Backend {
            shaper: Arc::new(FixedShaper),
            shapes: Arc::new(ShapeCache::default()),
            atlas: Atlas::with_page_limit(64, 1),
            arena: Arena::new(heap.clone(), 64),
        };
        let mut faces = Faces::new(&backend, &GridStyle::default(), 1.0);
        let mut line = LineBuf::default();
        // a source cluster with six shaped glyphs, including an empty bitmap
        let text = "e\u{301} \u{1f600}abc";
        let end = u32::try_from(text.len()).unwrap();
        line.push_clusters(1, text, 0x12_34_56, 0, 0, std::iter::once((end, 2)));
        let cold = faces.build(&backend, &line, &GridColors::default(), 3);
        let warm = faces.build(&backend, &line, &GridColors::default(), 3);
        assert_eq!(faces.stats.shaped, 1);
        assert_eq!(faces.stats.chunks, 2);
        assert_eq!(backend.atlas.stats().misses, 6);
        let glyphs = heap.read(cold.fore_ranges().next().unwrap());
        assert_eq!(glyphs, heap.read(warm.fore_ranges().next().unwrap()));
        assert_eq!(glyphs.len(), 4);
        // drawing the first four visible glyphs separately must give
        // the same atlas slots in the same order.
        line.clear();
        line.push_text(1, "e\u{301}\u{1f600}ab", 0x12_34_56, 0, 0, |_| 1);
        let separate = faces.build(&backend, &line, &GridColors::default(), 5);
        let expected = heap.read(separate.fore_ranges().next().unwrap());
        assert_eq!(expected.len(), glyphs.len());
        for (index, instance) in glyphs.iter().enumerate() {
            assert!(instance.glyph_slot().is_some());
            assert_eq!(instance.glyph_slot(), expected[index].glyph_slot());
            assert_eq!(instance.is_color_bitmap(), index == 1);
            assert_eq!(instance.rect[0], faces.metrics.cell_w);
        }
        assert!(!faces.stale(&backend.atlas));
        assert!(!warm.is_stale(&backend.atlas));
        backend.atlas.image(64, 64, &[0; 64 * 64 * 4]);
        assert!(faces.stale(&backend.atlas));
        assert!(warm.is_stale(&backend.atlas));
    }
}
