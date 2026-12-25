//! Cached fixed-pitch glyphs for drawing independent characters or cells.
//!
//! [`GlyphTable<Cell>`] keeps terminal placement relative to the cell, and
//! resolves clusters lazily. [`GlyphTable<Quarter>`] keeps four quarter-pixel
//! variants for changing ASCII measurements, with an explicit prewarm. The
//! policies share font, atlas identity, glyph lookup and instance construction;
//! they do not put contextual shaping, selection or line breaking in the hot path.
//! Before emitting into a retained chunk, the caller marks it with
//! [`ChunkBuilder::use_atlas`] using the table's [`GlyphTable::atlas`]. This
//! must precede glyph lookup so a rollover during painting invalidates the chunk.

use std::sync::Arc;

use rustc_hash::FxHashMap;

use super::{FontId, ShapeCache, ShapedGlyph, Shaper, StyleRun, TextStyle};
use crate::atlas::{Atlas, GlyphKey, GlyphSlot, SlotEntry};
use crate::chunk::ChunkBuilder;
use crate::color::{Paint, Rgba};
use crate::geom::{Point, Rect};
use crate::instance::Instance;

/// A table for one font and size, tied to its owning atlas. The policy
/// selects the placement and warming rules without a branch per glyph.
#[derive(Clone)]
pub struct GlyphTable<P> {
    shaper: Arc<dyn Shaper>,
    atlas: Atlas,
    style: TextStyle,
    policy: P,
}

impl<P> GlyphTable<P> {
    pub fn atlas(&self) -> &Atlas {
        &self.atlas
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped
fn size_q(size: f32, scale: f32) -> u16 {
    (size * scale * 4.0).round().clamp(0.0, 65535.0) as u16
}

#[derive(Clone, Copy)]
struct Glyph {
    font: FontId,
    id: u32,
    advance: f32,
}

impl From<ShapedGlyph> for Glyph {
    fn from(g: ShapedGlyph) -> Self {
        Self {
            font: g.font,
            id: g.glyph,
            advance: g.advance,
        }
    }
}

fn lookup(
    shaper: &dyn Shaper,
    atlas: &Atlas,
    glyph: Glyph,
    size_q: u16,
    subpixel: u8,
) -> (GlyphSlot, SlotEntry) {
    let key = GlyphKey {
        font: glyph.font,
        glyph: glyph.id,
        size_q,
        subpixel,
    };
    atlas.glyph_entry(key, &mut |bitmap| shaper.rasterize(key, bitmap))
}

#[inline]
fn instance(rect: Rect, slot: GlyphSlot, color: bool, paint: Paint) -> Instance {
    let ink = Instance::glyph(rect, slot, paint);
    if color { ink.color_bitmap() } else { ink }
}

/// One pixel-snapped cell. A cluster cannot advance the rest of the row;
/// glyphs are positioned relative to its top-left, not a running pen.
pub struct Cell {
    shapes: Arc<ShapeCache>,
    scale: f32,
    baseline: f32,
    epoch: u64,
    shaped: u64,
    ascii: Box<[Option<CellEntry>; 128]>,
    other: FxHashMap<Box<str>, CellEntry>,
}

struct CellInk {
    // Encoded instance slot (atlas id plus one), computed on the miss.
    glyph: u32,
    rect: [f32; 4],
    color: bool,
}

const MAX_CELL_GLYPHS: usize = 4;

enum CellEntry {
    Blank,
    One(CellInk),
    Many(Box<[CellInk]>),
}

impl CellEntry {
    #[inline]
    fn emit(&self, builder: &mut ChunkBuilder, x: f32, color: Rgba) {
        let mut draw = |p: &CellInk| {
            let ink = Instance {
                rect: [x + p.rect[0], p.rect[1], p.rect[2], p.rect[3]],
                fill: color.pack(),
                border: 0,
                glyph: p.glyph,
                shape: 0,
            };
            builder.fore(if p.color { ink.color_bitmap() } else { ink });
        };
        match self {
            Self::Blank => {}
            Self::One(p) => draw(p),
            Self::Many(many) => {
                for glyph in many {
                    draw(glyph);
                }
            }
        }
    }
}

// A cold entry borrows only shaping inputs, never the mutable cache. The
// ASCII loop can retain the table pointer across a miss.
struct CellSource<'a> {
    shaper: &'a dyn Shaper,
    shapes: &'a ShapeCache,
    atlas: &'a Atlas,
    style: TextStyle,
    scale: f32,
    baseline: f32,
}

impl CellSource<'_> {
    #[cold]
    fn entry(&self, cluster: &str) -> CellEntry {
        let runs = [StyleRun {
            len: u32::try_from(cluster.len()).unwrap_or(u32::MAX),
            style: self.style,
        }];
        let shaped = self.shapes.shape(self.shaper, cluster, &runs);
        let s = self.scale;
        let size = size_q(self.style.size, s);
        let mut placed = shaped.glyphs().iter().filter_map(|&g| {
            let (slot, e) = lookup(self.shaper, self.atlas, g.into(), size, 0);
            if e.w == 0 || e.h == 0 {
                return None;
            }
            let pen_y = ((self.baseline + g.y_offset) * s).round();
            Some(CellInk {
                glyph: Instance::glyph(Rect::default(), slot, Paint::indexed(0)).glyph,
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
            return CellEntry::Blank;
        };
        let Some(second) = placed.next() else {
            return CellEntry::One(first);
        };
        // Resolve even the omitted glyphs: a lookup can change the atlas epoch.
        let mut many = Vec::with_capacity(MAX_CELL_GLYPHS);
        many.extend([first, second]);
        for p in placed {
            if many.len() < MAX_CELL_GLYPHS {
                many.push(p);
            }
        }
        CellEntry::Many(many.into())
    }

    #[inline]
    fn ascii<'a>(
        &self,
        entries: &'a mut [Option<CellEntry>; 128],
        shaped: &mut u64,
        byte: u8,
    ) -> &'a CellEntry {
        let at = &mut entries[usize::from(byte)];
        if let Some(entry) = at {
            entry
        } else {
            let entry = self.entry(char::from(byte).encode_utf8(&mut [0; 4]));
            *shaped += 1;
            at.insert(entry)
        }
    }
}

impl GlyphTable<Cell> {
    /// The caller supplies measured cell metrics. Recreate the table if
    /// scale/metrics change or [`Self::stale`] is true at the start of a frame.
    ///
    /// # Panics
    /// Panics if `scale` is not positive and finite.
    pub fn cells(
        shaper: Arc<dyn Shaper>,
        cache: Arc<ShapeCache>,
        atlas: Atlas,
        style: TextStyle,
        scale: f32,
        baseline: f32,
    ) -> Self {
        assert!(scale.is_finite() && scale > 0.0, "invalid device scale");
        let epoch = atlas.epoch();
        Self {
            shaper,
            atlas,
            style,
            policy: Cell {
                shapes: cache,
                scale,
                baseline,
                epoch,
                shaped: 0,
                ascii: Box::new(std::array::from_fn(|_| None)),
                other: FxHashMap::default(),
            },
        }
    }

    /// The old slots no longer draw. The owner must also discard its old chunks.
    pub fn stale(&self) -> bool {
        self.policy.epoch != self.atlas.epoch()
    }

    /// Number of clusters shaped when this table filled a missing entry.
    pub fn shaped(&self) -> u64 {
        self.policy.shaped
    }

    /// Emit a row-local ASCII run using a caller-snapped cell width and
    /// left origin; spaces advance without emitting ink. Every input byte
    /// must be ASCII. A warm hit needs no locks or allocations.
    ///
    /// # Panics
    /// Panics if a byte is outside ASCII (0..=127).
    #[inline]
    #[allow(clippy::cast_precision_loss)] // the caller bounds the row to cells
    pub fn ascii_cells(
        &mut self,
        builder: &mut ChunkBuilder,
        text: &[u8],
        x: f32,
        cell_width: f32,
        color: Rgba,
    ) {
        let Cell {
            shapes,
            scale,
            baseline,
            shaped,
            ascii,
            ..
        } = &mut self.policy;
        let source = CellSource {
            shaper: &*self.shaper,
            shapes,
            atlas: &self.atlas,
            style: self.style,
            scale: *scale,
            baseline: *baseline,
        };
        for (i, &byte) in text.iter().enumerate() {
            if byte != b' ' {
                let entry = source.ascii(ascii, shaped, byte);
                entry.emit(builder, x + i as f32 * cell_width, color);
            }
        }
    }

    /// Emit the first four visible glyphs of one row-local cluster,
    /// preserving independent cell placement at `x`.
    #[inline]
    pub fn cell_cluster(&mut self, builder: &mut ChunkBuilder, cluster: &str, x: f32, color: Rgba) {
        let Cell {
            shapes,
            scale,
            baseline,
            shaped,
            ascii,
            other,
            ..
        } = &mut self.policy;
        let source = CellSource {
            shaper: &*self.shaper,
            shapes,
            atlas: &self.atlas,
            style: self.style,
            scale: *scale,
            baseline: *baseline,
        };
        if let &[byte] = cluster.as_bytes() {
            source.ascii(ascii, shaped, byte).emit(builder, x, color);
        } else if let Some(entry) = other.get(cluster) {
            entry.emit(builder, x, color);
        } else {
            let entry = source.entry(cluster);
            *shaped += 1;
            entry.emit(builder, x, color);
            other.insert(cluster.into(), entry);
        }
    }
}

const FIRST: u8 = b' ';
const LAST: u8 = b'~';
const PRINTABLE: usize = (LAST - FIRST + 1) as usize;

fn ascii_index(byte: u8) -> usize {
    usize::from(
        if (FIRST..=LAST).contains(&byte) {
            byte
        } else {
            b'?'
        } - FIRST,
    )
}

/// Independent printable ASCII, with a running pen and quarter-pixel x
/// placement. Other bytes draw `?`; this is not a Unicode or ligature API.
#[derive(Clone)]
pub struct Quarter {
    glyphs: Box<[Option<Glyph>]>,
    warmed_for: f32,
    warm: Option<Arc<Warm>>,
}

#[derive(Clone, Copy)]
struct PenInk {
    slot: GlyphSlot,
    // Bearings in device pixels, dimensions in logical pixels.
    bounds: [f32; 4],
    color: bool,
}

impl PenInk {
    const EMPTY: Self = Self {
        slot: GlyphSlot(0),
        bounds: [0.0; 4],
        color: false,
    };
}

struct Warm {
    epoch: u64,
    entries: Box<[[PenInk; 4]]>,
}

impl GlyphTable<Quarter> {
    /// Shape each printable byte once. Use a fixed-pitch face; each byte
    /// uses its first shaped glyph and advance, without contextual offsets or
    /// shaping with neighbours. Use the ordinary text path for other faces.
    pub fn quarters(shaper: Arc<dyn Shaper>, atlas: Atlas, style: TextStyle) -> Self {
        Self::quarters_with_scratch(shaper, atlas, style, &mut Vec::new())
    }

    /// Construct independent tables for several styles in order, reusing
    /// one shaping scratch buffer across the set. Each table keeps the same
    /// owning atlas and its own per-scale prewarm state.
    pub fn quarters_many<const N: usize>(
        shaper: &Arc<dyn Shaper>,
        atlas: &Atlas,
        styles: [TextStyle; N],
    ) -> [Self; N] {
        let mut scratch = Vec::new();
        styles.map(|style| {
            Self::quarters_with_scratch(shaper.clone(), atlas.clone(), style, &mut scratch)
        })
    }

    fn quarters_with_scratch(
        shaper: Arc<dyn Shaper>,
        atlas: Atlas,
        style: TextStyle,
        out: &mut Vec<ShapedGlyph>,
    ) -> Self {
        let mut glyphs = Vec::with_capacity(PRINTABLE);
        let mut utf8 = [0; 4];
        for byte in FIRST..=LAST {
            out.clear();
            shaper.shape(
                char::from(byte).encode_utf8(&mut utf8),
                &[StyleRun { len: 1, style }],
                out,
            );
            glyphs.push(out.first().copied().map(Glyph::from));
        }
        Self {
            shaper,
            atlas,
            style,
            policy: Quarter {
                glyphs: glyphs.into_boxed_slice(),
                warmed_for: 0.0,
                warm: None,
            },
        }
    }

    /// One character advance, for right-aligning fixed-pitch measurements.
    pub fn advance(&self) -> f32 {
        self.policy.glyphs[ascii_index(b'0')].map_or(self.style.size * 0.6, |g| g.advance)
    }

    /// Make the four variants resident once per scale, before painting.
    /// If warming rolls the atlas, or a later roll invalidates it, do not
    /// eagerly refill at the same scale: resolve only visible glyphs instead.
    pub fn prewarm(&mut self, scale: f32) {
        if !scale.is_finite() || scale <= 0.0 {
            return;
        }
        let epoch = self.atlas.epoch();
        if self.policy.warmed_for.to_bits() == scale.to_bits() {
            if self
                .policy
                .warm
                .as_ref()
                .is_some_and(|warm| warm.epoch != epoch)
            {
                self.policy.warm = None;
            }
            return;
        }
        let mut entries = vec![[PenInk::EMPTY; 4]; PRINTABLE].into_boxed_slice();
        let inverse = 1.0 / scale;
        let size = size_q(self.style.size, scale);
        for (at, glyph) in self.policy.glyphs.iter().copied().enumerate().skip(1) {
            if let Some(glyph) = glyph {
                for subpixel in 0..4 {
                    entries[at][usize::from(subpixel)] =
                        self.pen_entry(glyph, size, subpixel, inverse);
                }
            }
        }
        self.policy.warmed_for = scale;
        self.policy.warm = (self.atlas.epoch() == epoch).then(|| Arc::new(Warm { epoch, entries }));
    }

    fn pen_entry(&self, glyph: Glyph, size: u16, subpixel: u8, inverse: f32) -> PenInk {
        let (slot, e) = lookup(&*self.shaper, &self.atlas, glyph, size, subpixel);
        if e.w == 0 || e.h == 0 {
            return PenInk::EMPTY;
        }
        PenInk {
            slot,
            bounds: [
                f32::from(e.left),
                f32::from(e.top),
                f32::from(e.w) * inverse,
                f32::from(e.h) * inverse,
            ],
            color: e.kind == 1,
        }
    }

    /// Draw one independent-byte run at a left origin and baseline. Returns
    /// the next pen position. A warm hit adds no allocations or atlas locks;
    /// callers keep their own hit/selection data and reserve sink capacity.
    #[inline]
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // quarter phase 0..3
    pub fn ascii_run(
        &self,
        origin: Point,
        text: &str,
        paint: Paint,
        scale: f32,
        mut sink: impl FnMut(Instance),
    ) -> f32 {
        let mut x = origin.x;
        if text.is_empty() || !scale.is_finite() || scale <= 0.0 {
            return x;
        }
        let inverse = 1.0 / scale;
        let size = size_q(self.style.size, scale);
        let warm = self
            .policy
            .warm
            .as_deref()
            .filter(|_| self.policy.warmed_for.to_bits() == scale.to_bits());
        let pen_y = (origin.y * scale).round();
        for b in text.bytes() {
            let at = ascii_index(b);
            let Some(glyph) = self.policy.glyphs[at] else {
                continue;
            };
            let pen_x = x * scale;
            x += glyph.advance;
            if b == b' ' {
                continue;
            }
            let whole = pen_x.floor();
            let subpixel = (((pen_x - whole) * 4.0) as u8).min(3);
            // Recheck the epoch each glyph: a sink or another producer may roll it.
            let ink = match warm {
                Some(warm) if warm.epoch == self.atlas.epoch() => {
                    warm.entries[at][usize::from(subpixel)]
                }
                _ => self.pen_entry(glyph, size, subpixel, inverse),
            };
            let [left, top, w, h] = ink.bounds;
            if w == 0.0 || h == 0.0 {
                continue;
            }
            let rect = Rect::new((whole + left) * inverse, (pen_y - top) * inverse, w, h);
            sink(instance(rect, ink.slot, ink.color, paint));
        }
        x
    }
}
