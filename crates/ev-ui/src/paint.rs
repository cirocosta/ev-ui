//! Retained painting: units, chunks, hashes, transients.
//!
//! a **unit** shares one origin and clip. long paragraphs and tall clipped
//! fields retain chunks by visible line block (see `field`). large, flat
//! clipping units retain ordered chunks of nodes so a local change does
//! not repaint the entire list. other units retain a single chunk. units are the
//! root, every `floating` layer, every `Style::layer` container, and every
//! clipping container (including scroll containers). After layout each
//! unit gets a 64-bit hash of everything that determines its instances;
//! its chunk is rebuilt only when the hash differs from the one stored
//! for the unit's id, else the retained chunk is drawn again with a slot.
//!
//! an in-flight glyph defers the whole label or field block. the partial
//! unit has no reusable hash. visible misses subscribe the current frame
//! to publication. only absent keys spend the window's cold glyph budget.
//! a clipped label retains ready glyphs for scrolling. if it
//! omits cold ink, reuse the chunk only under the same local clip or
//! while the ink remains entirely above or below the new viewport.
//!
//! What the hash covers, for each node the unit paints, in paint order:
//! the node's rectangle relative to the unit's origin (quantized to 1/64
//! pixel), fill, border width and paint, corner radius, and for a label
//! the text revision (a number stamped by every shaping and every
//! re-wrapping, so it stands for the string, the style, and the line
//! breaks), plus the device scale. Nodes that paint nothing do not take
//! part.
//!
//! What it does not cover, so these rebuild nothing: the unit's own
//! position and clip (they live in its slot), the scroll offset of a
//! scroll container (the unit's origin moves instead), the palette
//! (paints are indices), hover, press and focus (transient instances),
//! and anything outside the unit. A chunk whose glyphs name atlas slots of
//! an earlier epoch ([`Chunk::is_stale`]) is rebuilt whatever its hash.
//!
//! A clipping container's own fill and border belong to its parent unit,
//! because its unit's origin follows the scroll offset; its children
//! belong to its unit. Every unit puts backgrounds in `back` and text in
//! `fore`; what must cover other content is a layer, not a sublayer.
//!
//! Layers: the tree's units go to layer 0 in unit order, with hover and
//! press overlays in `mid` and focus rings in `over`, and the
//! application's `paint` follows into the same layer. Each floating layer
//! then starts a layer of the frame, in float order, and paints its
//! units the same way, so a menu covers a focus ring below it and its own
//! hover highlight lies under its text.
//!
//! Limits: within a layer, draw order across units is the order of
//! `Frame::draw` calls, and a child unit's background lies under its
//! parent unit's text.

mod field;
#[cfg(test)]
mod field_test;
mod recovery;

use std::ops::Range;
use std::sync::Arc;

use ev_draw::arena::Arena;
use ev_draw::atlas::{Atlas, GlyphMiss};
use ev_draw::chunk::{Chunk, ChunkBuilder, PaintLines};
use ev_draw::color::{Paint, Rgba};
use ev_draw::frame::{Frame, Slot, SlotId};
use ev_draw::geom::{Point, Rect, Scale, Size};
use ev_draw::instance::Instance;
use ev_draw::text::Shaper;
use rustc_hash::FxHashMap;

use self::recovery::Recovery;
use crate::frame_wake::FrameWake;
use crate::id::Id;
use crate::interact::Interaction;
use crate::node::{NONE, Table, Unit, UnitKind, flag};
use crate::style::Role;
use crate::text_cache::TextCache;
use crate::text_field::CARET;
use crate::theme::{FocusRing, Theme};

#[cfg(test)]
#[path = "layout_reuse_tests.rs"]
mod layout_reuse;

/// The slot of a unit that was not drawn.
const SKIPPED: SlotId = SlotId(u32::MAX);

#[derive(Default)]
struct ChunkEntry {
    seen: u64,
    // almost every unit has one part. kept inline, a unit that scrolls
    // into view allocates no list for it.
    first: Option<Part>,
    rest: Vec<Part>,
}

impl ChunkEntry {
    fn part(&self, index: usize) -> Option<&Part> {
        match index.checked_sub(1) {
            None => self.first.as_ref(),
            Some(at) => self.rest.get(at),
        }
    }

    /// Replaces the part at `index`, or adds it as the last.
    fn set_part(&mut self, index: usize, part: Part) {
        match index.checked_sub(1) {
            None => self.first = Some(part),
            Some(at) if at < self.rest.len() => self.rest[at] = part,
            Some(_) => self.rest.push(part),
        }
    }

    fn parts(&self) -> impl Iterator<Item = &Part> {
        self.first.iter().chain(&self.rest)
    }
}

struct Part {
    hash: Option<u64>,
    omitted: Option<OmittedInk>,
    bounds: Option<(f32, f32)>,
    chunk: Chunk,
}

// Most parts of a long list lie entirely above or below the viewport.
// Keep the outer edges directly to avoid rounding an extent inward.
struct OmittedInk {
    clip: Rect,
    top: f32,
    bottom: f32,
}

impl OmittedInk {
    fn include(&mut self, bounds: Rect) {
        let bottom = bounds.max().y;
        if bounds.y.is_finite() && bottom.is_finite() && bounds.h > 0.0 {
            self.top = self.top.min(bounds.y);
            self.bottom = self.bottom.max(bottom);
        } else {
            self.top = f32::NEG_INFINITY;
            self.bottom = f32::INFINITY;
        }
    }

    fn hidden(&self, unit: &Unit, scale: f32) -> bool {
        let clip = device_clip(unit, scale);
        let end = clip.max().y;
        // Allow the pen to round across a pixel boundary within the
        // hash's 1/64 logical pixel and the shader's resnapping slack.
        let slack = 1.0 + scale / 64.0 + 4.0 * f32::EPSILON * clip.y.abs().max(end.abs());
        self.bottom < clip.y - slack || self.top > end + slack
    }
}

impl Part {
    fn visible(&self, unit: &Unit, scale: f32) -> bool {
        let Some((top, bottom)) = self.bounds else {
            return true;
        };
        // both shaders snap the slot and glyphs separately. allow for
        // antialiasing, the one-pixel minimum shadow blur, and rounding
        // large coordinates before or after adding the clip extent.
        let y = unit.origin.y;
        let start = unit.clip.y;
        let end = start + unit.clip.h;
        let magnitude = top.abs().max(bottom.abs()) + y.abs() + start.abs().max(end.abs());
        let slack = 4.0 / scale + 16.0 * f32::EPSILON * magnitude;
        !(bottom + y < start - slack || top + y > end + slack)
    }

    fn current(&self, hash: u64, unit: &Unit, env: &PaintEnv, split: bool) -> bool {
        self.hash == Some(hash)
            && !self.chunk.is_stale(env.atlas)
            && self.omitted.as_ref().is_none_or(|ink| {
                ink.clip == local_clip(unit) || (split && ink.hidden(unit, env.scale))
            })
    }
}

fn nodes(table: &Table, u: usize) -> Range<usize> {
    let root = table.units[u].root as usize;
    root..table.end(root)
}

fn flat(table: &Table, u: usize, end: usize) -> bool {
    table
        .units
        .get(u + 1)
        .is_none_or(|next| next.root as usize >= end)
}

fn local_clip(unit: &Unit) -> Rect {
    unit.clip.translate(-unit.origin.x, -unit.origin.y)
}

// layout snapped the clip's edges to whole pixels. recover them before
// subtracting the shader's slot shift, or a fractional scale can turn
// two touching edges into overlapping ink.
fn device_clip(unit: &Unit, scale: f32) -> Rect {
    let edge = |x: f32| (x * scale).round();
    let shift = |x: f32| (x * scale + 0.5).floor();
    let x = edge(unit.clip.x);
    let y = edge(unit.clip.y);
    Rect::new(
        x - shift(unit.origin.x),
        y - shift(unit.origin.y),
        edge(unit.clip.max().x) - x,
        edge(unit.clip.max().y) - y,
    )
}

fn text_clip(rect: Rect, lines: Size, clip: Rect) -> Option<Rect> {
    // an unwrapped label can extend beyond its layout box.
    let bounds = Rect {
        w: rect.w.max(lines.w),
        h: rect.h.max(lines.h),
        ..rect
    };
    (bounds.intersect(clip) != bounds).then_some(clip)
}

/// Which layer of the frame the painter works on.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    /// The tree's units, layer 0.
    Tree,
    /// The units of the float with this index in the table's `floats`.
    Float(usize),
}

impl Scope {
    fn owner(self) -> u32 {
        match self {
            Scope::Tree => NONE,
            Scope::Float(k) => u32::try_from(k).unwrap_or(NONE),
        }
    }
}

/// What the paint phase needs to read.
pub(crate) struct PaintEnv<'a> {
    pub table: &'a Table,
    pub texts: &'a TextCache,
    pub shaper: &'a dyn Shaper,
    pub atlas: &'a Atlas,
    pub arena: &'a Arena,
    pub scale: f32,
    pub frame_wake: &'a FrameWake,
}

// one allowance shared by tree, fields and floats. hits do not spend it.
const COLD_GLYPHS: usize = 128;

#[derive(Default)]
struct Glyphs {
    remaining: usize,
    waiting: usize,
    spent: u64,
    drawn_limit: u32,
    more: bool,
    epoch: u64,
    repair: bool,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Glyphs {
    fn defer(&mut self, miss: GlyphMiss, env: &PaintEnv) {
        match miss {
            GlyphMiss::Absent => self.more = true,
            GlyphMiss::Pending(glyph) => {
                self.waiting += 1;
                let wake = self.wake.get_or_insert_with(|| {
                    let frame = env.frame_wake.clone();
                    Arc::new(move || frame.wake())
                });
                glyph.wake_when_ready(wake);
            }
        }
    }
}

/// The retained chunks, by unit id.
pub(crate) struct Painter {
    chunks: FxHashMap<Id, ChunkEntry>,
    paragraphs: FxHashMap<Id, field::Paragraph>,
    builder: ChunkBuilder,
    glyphs: Glyphs,
    recovery: Option<Recovery>,
    hashes: Vec<UnitHash>,
    spare: Vec<UnitHash>,
    slots: Vec<SlotId>,
    /// The float each unit belongs to; `NONE` for the tree's units.
    owner: Vec<u32>,
    epoch: u64,
    /// Counters for the frame being painted.
    pub rebuilt: u32,
    pub emitted: u32,
}

/// A multiply-fold mix; order sensitive when chained.
fn mix(hash: u64, v: u64) -> u64 {
    let wide = u128::from(hash ^ v) * u128::from(0x9E37_79B9_7F4A_7C15u64);
    #[allow(clippy::cast_possible_truncation)] // folding the halves is the point
    let folded = (wide as u64) ^ ((wide >> 64) as u64);
    folded
}

const EXACT_LENGTH: f32 = 131_072.0;

/// a length quantized to 1/64 pixel. above 2^17, adjacent floats are
/// already at least that far apart. keep the bits so long scrolls
/// cannot saturate the key and make distinct positions compare equal.
fn quant(v: f32) -> u64 {
    let rounded = if v.abs() < EXACT_LENGTH {
        (v * 64.0).round() * (1.0 / 64.0)
    } else {
        v
    };
    u64::from((rounded + 0.0).to_bits()) // fold negative zero
}

#[test]
fn packed_lengths_preserve_long_scrolls_and_subpixel_rounding() {
    assert_eq!(quant(-0.001), quant(0.0));
    assert_eq!(quant(-0.0), quant(0.0));
    assert_eq!(quant(-1.0 / 128.0), quant(-1.0 / 64.0));
    assert_eq!(quant(131_072.0 - 1.0 / 128.0), quant(131_072.0));
    assert_ne!(quant(-40_000_000.0), quant(-50_000_000.0));
    assert_ne!(quant(f32::MAX), quant(f32::MAX / 2.0));
}

fn pack(a: f32, b: f32) -> u64 {
    quant(a) << 32 | quant(b)
}

fn paint_code(p: Option<Paint>) -> u64 {
    match p {
        None => 0,
        Some(Paint::Literal(c)) => 1 << 40 | u64::from(c.pack()),
        Some(Paint::Indexed { index, alpha }) => {
            2 << 40 | u64::from(index.0) << 8 | u64::from(alpha)
        }
    }
}

fn decorated(table: &Table, i: usize) -> bool {
    let s = table.style(i);
    s.fill.is_some() || s.border.is_some() || s.shadow.is_some()
}

/// Calls `f(node, decoration_only)` for what unit `u` paints, in paint
/// order. A clipping child unit's own decoration is painted here; its
/// subtree is not.
fn visit(table: &Table, u: usize, range: Range<usize>, mut f: impl FnMut(usize, bool)) {
    let units = &table.units;
    let root = units[u].root as usize;
    let mut i = range.start;
    while i < range.end {
        let unit = table.decl[i].unit as usize;
        if unit == u {
            // a clipping root's own decoration is its parent's
            if !(i == root && units[u].kind.clips()) {
                f(i, false);
            }
            i += 1;
        } else {
            if units[unit].kind.clips() {
                f(i, true);
            }
            i = table.end(i);
        }
    }
}

/// even a whole-pixel move can change local edges when a half pixel
/// crosses zero or a float clamps. compare exactly what the unit hashes,
/// including a clipped child's decoration in the parent unit.
fn same_geometry(table: &Table, prev: &Table, u: usize, source: usize) -> bool {
    // at fractional scales, subtracting two snapped edges can introduce
    // noise below the precision of the paint hash
    let equal = |a: [f32; 2], b: [f32; 2]| {
        a.map(f32::to_bits) == b.map(f32::to_bits) || pack(a[0], a[1]) == pack(b[0], b[1])
    };
    let unit = &table.units[u];
    let old = &prev.units[source];
    // a unit with no nested units paints a contiguous range. compare its
    // snapped local edges directly before visiting individual decorations.
    let root = unit.root as usize;
    let end = table.end(root);
    if flat(table, u, end) {
        let skip = usize::from(unit.kind == UnitKind::Clip);
        let current = root + skip..end;
        let start = old.root as usize + skip;
        let previous = start..start + current.len();
        #[allow(
            clippy::float_cmp,
            clippy::needless_bitwise_bool,
            reason = "only exact matches can skip the hash checks. independent comparisons vectorize"
        )]
        let matches = |a: &[[f32; 2]], b: &[[f32; 2]], p: Point, q: Point| {
            a[current.clone()]
                .iter()
                .zip(&b[previous.clone()])
                .fold(true, |same, (x, y)| {
                    same & (x[0] - p.x == y[0] - q.x) & (x[1] - p.y == y[1] - q.y)
                })
        };
        if matches(&table.size, &prev.size, Point::default(), Point::default())
            && matches(&table.pos, &prev.pos, unit.origin, old.origin)
        {
            return true;
        }
    }
    let mut same = true;
    visit(table, u, nodes(table, u), |i, only_decoration| {
        // a copied unit may have moved to a different node and unit index
        let j = old.root as usize + (i - unit.root as usize);
        let local = [
            table.pos[i][0] - unit.origin.x,
            table.pos[i][1] - unit.origin.y,
        ];
        let before = [prev.pos[j][0] - old.origin.x, prev.pos[j][1] - old.origin.y];
        if (!equal(local, before) || !equal(table.size[i], prev.size[j]))
            && (decorated(table, i) || (!only_decoration && table.has(i, flag::TEXT)))
        {
            same = false;
        }
    });
    same
}

pub(crate) fn keep_cached_hashes(table: &mut Table, prev: &Table) {
    let copied = table.cached.records.iter().filter(|r| r.copied);
    for (span, range) in table.spans.iter().zip(copied) {
        for u in range.start.unit as usize..range.end.unit as usize {
            let source = table.units[u].reuse;
            if !span.same || !same_geometry(table, prev, u, source as usize) {
                table.units[u].reuse = NONE;
            }
        }
    }
}

pub(crate) fn keep_scroll_hashes(table: &mut Table, prev: &Table) -> bool {
    let mut all = true;
    for u in 0..table.units.len() {
        let same = same_geometry(table, prev, u, u);
        table.units[u].reuse = if same {
            u32::try_from(u).unwrap_or(NONE)
        } else {
            NONE
        };
        all &= same;
    }
    all
}

const PART_NODES: usize = 256;

// keep the common single hash inline. a long list needs only the
// individual hashes, including when repairing after an atlas reset.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct UnitHash {
    first: u64,
    rest: Vec<u64>,
}

impl UnitHash {
    fn compute(&mut self, env: &PaintEnv, u: usize) {
        self.rest.clear();
        let all = nodes(env.table, u);
        // a boundary inside a nested unit could land in a skipped subtree.
        if env.table.units[u].kind != UnitKind::Clip
            || all.len() < 2 * PART_NODES
            || !flat(env.table, u, all.end)
        {
            self.first = range_hash(env, u, all);
            return;
        }
        let next = all.start + PART_NODES;
        self.first = range_hash(env, u, all.start..next);
        for start in (next..all.end).step_by(PART_NODES) {
            self.rest
                .push(range_hash(env, u, start..all.end.min(start + PART_NODES)));
        }
    }
}

#[allow(clippy::many_single_char_names)] // the hash chain reads best with short names
fn range_hash(env: &PaintEnv, u: usize, range: Range<usize>) -> u64 {
    let unit = &env.table.units[u];
    let mut h = mix(
        u64::from(env.scale.to_bits()) << 8
            | u64::from(env.table.has(unit.root as usize, flag::SCROLL)) << 1
            | u64::from(unit.kind == UnitKind::Root),
        0xA5A5,
    );
    let (ox, oy) = (unit.origin.x, unit.origin.y);
    let t = env.table;
    visit(t, u, range, |i, only_decoration| {
        let has_text = t.has(i, flag::TEXT) && !only_decoration;
        if !decorated(t, i) && !has_text {
            return;
        }
        h = mix(h, pack(t.pos[i][0] - ox, t.pos[i][1] - oy));
        h = mix(h, pack(t.size[i][0], t.size[i][1]));
        let style = t.style(i);
        let (bw, bp) = match style.border {
            Some((w, p)) => (w, Some(p)),
            None => (0.0, None),
        };
        // two steps: folding both paints into one word lets some pairs
        // of changes cancel
        h = mix(h, paint_code(style.fill));
        h = mix(h, paint_code(bp));
        h = mix(h, quant(style.radius) << 32 | quant(bw));
        if let Some(shadow) = style.shadow {
            h = mix(h, paint_code(Some(shadow.paint)));
            h = mix(h, quant(shadow.blur) << 32 | quant(shadow.y));
        }
        if has_text {
            h = mix(h, env.texts.rev(t.labels[t.decl[i].label as usize].slot));
        }
    });
    h
}

impl Painter {
    pub fn new() -> Self {
        Self {
            chunks: FxHashMap::default(),
            paragraphs: FxHashMap::default(),
            builder: ChunkBuilder::new(),
            glyphs: Glyphs::default(),
            recovery: None,
            hashes: Vec::new(),
            spare: Vec::new(),
            slots: Vec::new(),
            owner: Vec::new(),
            epoch: 0,
            rebuilt: 0,
            emitted: 0,
        }
    }

    pub fn renew_glyph_retries(&mut self) {
        if let Some(recovery) = &mut self.recovery {
            recovery.renew();
        }
    }

    pub fn begin(&mut self, atlas: &Atlas) {
        if let Some(recovery) = &mut self.recovery {
            recovery.begin(atlas);
        }
        self.epoch += 1;
        self.rebuilt = 0;
        self.emitted = 0;
    }

    /// Hashes every unit.
    pub fn hash(&mut self, env: &PaintEnv) {
        let mut fresh = std::mem::take(&mut self.spare);
        fresh.resize_with(env.table.units.len(), UnitHash::default);
        for (u, unit) in env.table.units.iter().enumerate() {
            if let Some(kept) = self.hashes.get(unit.reuse as usize) {
                fresh[u].first = kept.first;
                fresh[u].rest.clone_from(&kept.rest);
            } else {
                fresh[u].compute(env, u);
            }
        }
        self.spare = std::mem::replace(&mut self.hashes, fresh);
    }

    /// A worker can publish after this frame retired the previous wake.
    /// Count whole labels and field blocks, since each miss rolls back
    /// its block. Some can appear while others still need a wake.
    pub fn build(&mut self, env: &PaintEnv) -> bool {
        let waiting = self.glyphs.waiting;
        let budget = self
            .recovery
            .as_mut()
            .map_or(COLD_GLYPHS, |r| r.budget(env));
        self.glyphs = Glyphs {
            remaining: budget,
            ..Glyphs::default()
        };
        let epoch = env.atlas.epoch();
        self.build_units(env);
        let after = env.atlas.epoch();
        self.glyphs.epoch = after;
        self.glyphs.spent = (budget - self.glyphs.remaining) as u64;
        if after == epoch && !self.glyphs.more {
            return self.glyphs.waiting < waiting;
        }
        let recovery = self
            .recovery
            .get_or_insert_with(|| Recovery::first(env, epoch, self.glyphs.spent));
        if after != epoch {
            // a later chunk can evict glyphs in an earlier one. repair
            // once with the remaining budget and rearm visible interests.
            self.glyphs.more = false;
            self.glyphs.wake = None;
            self.glyphs.waiting = 0;
            let fresh = recovery.repair_order(env.atlas, epoch, after, self.glyphs.spent);
            let start = after.wrapping_add(u64::from(fresh));
            self.build_units(env);
            self.glyphs.spent = (budget - self.glyphs.remaining) as u64;
            self.glyphs.epoch = env.atlas.epoch();
            self.glyphs.repair = self.glyphs.epoch != start || (!fresh && self.glyphs.more);
        }
        self.glyphs.waiting < waiting
    }

    /// app paint or another producer can invalidate the slots after
    /// building the chunks. check once the presenter has used them.
    pub fn needs_frame(&mut self, atlas: &Atlas, frame: &Frame) -> bool {
        let late = (self.glyphs.more || frame.atlas_slot_limit() != 0)
            && self.glyphs.epoch != atlas.epoch();
        if (self.glyphs.more || self.glyphs.repair || late)
            && self
                .recovery
                .get_or_insert_default()
                .advance(atlas, &self.glyphs, late)
        {
            return true;
        }
        self.recovery = None;
        false
    }

    fn build_units(&mut self, env: &PaintEnv) {
        for (u, unit) in env.table.units.iter().enumerate() {
            if unit.clip.is_empty() {
                continue;
            }
            if field::uses_blocks(env.table, unit) {
                self.build_field(env, unit);
                continue;
            }
            let keys = &self.hashes[u];
            let entry = self.chunks.entry(unit.id).or_default();
            entry.seen = self.epoch;
            entry.rest.truncate(keys.rest.len());
            let mut changed = false;
            for (index, &hash) in std::iter::once(&keys.first).chain(&keys.rest).enumerate() {
                if let Some(part) = entry.part(index)
                    && part.current(hash, unit, env, !keys.rest.is_empty())
                {
                    continue;
                }
                let mut range = nodes(env.table, u);
                if !keys.rest.is_empty() {
                    range.start += index * PART_NODES;
                    range.end = range.end.min(range.start + PART_NODES);
                }
                let part = Self::paint_part(
                    &mut self.builder,
                    &mut self.glyphs,
                    env,
                    u,
                    range,
                    hash,
                    !keys.rest.is_empty(),
                );
                changed = true;
                self.emitted += part.chunk.instance_count();
                entry.set_part(index, part);
            }
            self.rebuilt += u32::from(changed);
        }
    }

    fn paint_part(
        b: &mut ChunkBuilder,
        glyphs: &mut Glyphs,
        env: &PaintEnv,
        u: usize,
        range: Range<usize>,
        hash: u64,
        split: bool,
    ) -> Part {
        let t = env.table;
        let unit = &t.units[u];
        let root = unit.root as usize;
        let mut complete = true;
        let mut omitted = false;
        let o = unit.origin;
        let clip = local_clip(unit);
        let mut ink = OmittedInk {
            clip,
            top: f32::INFINITY,
            bottom: f32::NEG_INFINITY,
        };
        let scale = env.scale;
        let inverse = scale.recip();
        // layout snapped both ends and the scroll offset to device
        // pixels. subtraction in logical units can still move a glyph
        // baseline across a half pixel when just one part is rebuilt.
        let scrolling = t.has(root, flag::SCROLL) && !matches!(scale, 1.0 | 2.0);
        // leave horizontal subpixel phases alone. at large offsets
        // the key already uses exact lengths, and a round trip through
        // device pixels can move the origin by multiple logical pixels.
        let local_y = |v: f32| {
            if scrolling && v.abs() < EXACT_LENGTH {
                (v * scale).round() * inverse
            } else {
                v
            }
        };
        visit(t, u, range, |i, only_decoration| {
            let rect = Rect::new(
                t.pos[i][0] - o.x,
                local_y(t.pos[i][1] - o.y),
                t.size[i][0],
                local_y(t.size[i][1]),
            );
            let style = t.style(i);
            if let Some(shadow) = style.shadow {
                let under = Rect::new(rect.x, rect.y + shadow.y, rect.w, rect.h);
                b.back(Instance::shadow(
                    under,
                    shadow.paint,
                    style.radius,
                    shadow.blur,
                ));
            }
            if decorated(t, i) {
                let fill = style.fill.unwrap_or(Paint::Literal(Rgba::TRANSPARENT));
                let mut quad = Instance::quad(rect, fill);
                if style.radius > 0.0 {
                    quad = quad.radius(style.radius);
                }
                if let Some((w, p)) = style.border {
                    quad = quad.border(w, p);
                }
                b.back(quad);
            }
            if t.has(i, flag::TEXT) && !only_decoration {
                let (shaped, lines) = env.texts.parts(t.labels[t.decl[i].label as usize].slot);
                match b.try_text_block_with_omissions(
                    Point::new(rect.x, rect.y),
                    shaped,
                    [PaintLines::Whole(&lines.lines)],
                    env.shaper,
                    env.atlas,
                    Scale(env.scale),
                    &mut glyphs.remaining,
                    text_clip(rect, lines.size, clip).map(|_| device_clip(unit, env.scale)),
                    |bounds| ink.include(bounds),
                ) {
                    Ok(retained) => omitted |= !retained,
                    Err(miss) => {
                        complete = false;
                        glyphs.defer(miss, env);
                    }
                }
            }
        });
        Part {
            hash: complete.then_some(hash),
            omitted: omitted.then_some(ink),
            bounds: if split { b.vertical_bounds() } else { None },
            chunk: b.finish(Size::new(t.size[root][0], t.size[root][1]), env.arena),
        }
    }

    /// Drops chunks of units that no frame used since the last sweep.
    pub fn sweep(&mut self) {
        let epoch = self.epoch;
        self.chunks.retain(|_, e| e.seen == epoch);
        self.paragraphs.retain(|_, p| p.seen == epoch);
    }

    /// Says which float each unit belongs to: the innermost one whose
    /// subtree holds the unit's root.
    pub fn assign(&mut self, table: &Table) {
        self.owner.clear();
        for unit in &table.units {
            let root = unit.root;
            // floats are in pre-order, so the last one that starts at or
            // before the root and has not ended is the innermost
            let before = table.floats.partition_point(|f| f.node <= root);
            let found = table.floats[..before]
                .iter()
                .rposition(|f| root < table.hot[f.node as usize].end);
            self.owner
                .push(found.map_or(NONE, |k| u32::try_from(k).unwrap_or(NONE)));
        }
    }

    /// Draws the chunks of the units of `scope`, each with a slot for its
    /// origin and clip, into the frame's current layer.
    pub fn draw(&mut self, env: &PaintEnv, frame: &mut Frame, scope: Scope) {
        let before = frame.atlas_slot_limit();
        let units = &env.table.units;
        if self.slots.len() != units.len() {
            self.slots.clear();
            self.slots.resize(units.len(), SKIPPED);
        }
        for (u, unit) in units.iter().enumerate() {
            if self.owner[u] != scope.owner() {
                continue;
            }
            // `Slot` reads an empty clip as no clip: skip what nothing shows
            self.slots[u] = SKIPPED;
            if unit.clip.is_empty() {
                continue;
            }
            let slot = frame.slot(Slot::new(unit.origin, unit.clip, 1.0));
            self.slots[u] = slot;
            if field::uses_blocks(env.table, unit) {
                self.draw_field(env.table, unit, frame, slot);
            } else if let Some(entry) = self.chunks.get(&unit.id) {
                for part in entry.parts() {
                    if part.visible(unit, env.scale) {
                        frame.draw(&part.chunk, slot);
                    }
                }
            }
        }
        // Only our own chunks count. A worker can finish a visible glyph
        // without spending this frame's raster budget. App images added
        // between the tree and a float are already included in `before`.
        if frame.atlas_slot_limit() > before {
            self.glyphs.drawn_limit = frame.atlas_slot_limit();
        }
    }

    pub fn glyph_progress(&self) -> (u64, u32) {
        (self.glyphs.epoch, self.glyphs.drawn_limit)
    }

    /// Hover or press overlay and focus ring of the nodes of `scope`, as
    /// transient instances of the frame's current layer: the overlay in
    /// `mid`, under the text, the ring in `over`, above everything of the
    /// layer.
    pub fn transients(
        &mut self,
        env: &PaintEnv,
        frame: &mut Frame,
        inter: &Interaction,
        theme: &Theme,
        scope: Scope,
    ) {
        let table = env.table;
        self.fields(env, frame, inter, scope);
        let mine = |i: usize| self.owner[table.decl[i].unit as usize] == scope.owner();
        let overlay = |id: Id, paint: Paint| {
            let i = table.find(id)?;
            (table.has(i, flag::HIGHLIGHT) && mine(i)).then_some((i, paint))
        };
        let pressed_here = inter.pressed.filter(|&p| inter.hover == Some(p));
        let shown = match pressed_here {
            Some(id) => overlay(id, theme.press),
            None => inter.hover.and_then(|id| overlay(id, theme.hover)),
        };
        if let Some(((rect, slot), i, paint)) =
            shown.and_then(|(i, p)| Some((self.local(env, i)?, i, p)))
        {
            let quad = Instance::quad(rect, paint).radius(table.style(i).radius);
            frame.mid(quad, slot);
            self.emitted += 1;
        }
        let focused = inter
            .focus
            .and_then(|id| table.find(id))
            .filter(|&i| mine(i) && !table.has(i, flag::NO_RING));
        // a list or menu item with the keyboard shows it as a fill, never
        // as a ring
        if theme.focus_ring == FocusRing::Keyboard
            && inter.focus_visible
            && let Some(i) = focused
            && matches!(table.decl[i].role, Role::ListItem | Role::MenuItem)
            && let Some((rect, slot)) = self.local(env, i)
        {
            let quad = Instance::quad(rect, theme.row_focus).radius(table.style(i).radius);
            frame.mid(quad, slot);
            self.emitted += 1;
        }
        if let Some(i) = focused.filter(|&i| match theme.focus_ring {
            FocusRing::Always => true,
            FocusRing::Keyboard => {
                inter.focus_visible && matches!(table.decl[i].role, Role::Button | Role::Tab)
            }
        }) {
            let Some((rect, slot)) = self.local(env, i) else {
                return;
            };
            // outside the control: a ring inside it would cover the first
            // letter of a field or a button whose text fills its box. The
            // keyboard-only ring sits one point out; its width is drawn
            // inward, so the quad is one point larger per side
            let out = if theme.focus_ring == FocusRing::Keyboard {
                1.0
            } else {
                theme.focus_width
            };
            let ring = Instance::quad(rect.inset(-out), Paint::Literal(Rgba::TRANSPARENT))
                .radius(table.style(i).radius + out)
                .border(theme.focus_width, theme.focus);
            frame.over(ring, slot);
            self.emitted += 1;
        }
    }

    /// The selection rectangles of the text fields of `scope` in `mid`, under
    /// their text, and their carets in `over`. The rectangles are in the
    /// coordinates of the unit of the field's viewport, so moving a caret
    /// or changing a selection rebuilds no chunk.
    fn fields(&mut self, env: &PaintEnv, frame: &mut Frame, inter: &Interaction, scope: Scope) {
        let table = env.table;
        for o in &inter.overlays {
            let Some(i) = table.find(o.viewport) else {
                continue;
            };
            let unit = table.decl[i].unit as usize;
            if self.owner[unit] != scope.owner() || self.slots[unit] == SKIPPED {
                continue;
            }
            let slot = self.slots[unit];
            let u = &table.units[unit];
            // the renderer scales the local quad and snaps its slot
            // separately. after a deep scroll the logical sum can lose
            // a visible pixel. keep either intersection for clipping.
            let scale = env.scale;
            let device = |r: Rect| Rect::new(r.x * scale, r.y * scale, r.w * scale, r.h * scale);
            let snap = |v: f32| (v * scale + 0.5).floor();
            let shift = Point::new(snap(u.origin.x), snap(u.origin.y));
            // a fractional edge can share a pixel with an antialiased
            // rectangle just outside the clip.
            let d = device(u.clip);
            let clip = Rect::new(
                d.x.floor(),
                d.y.floor(),
                d.max().x.ceil() - d.x.floor(),
                d.max().y.ceil() - d.y.floor(),
            );
            let top = (u.clip.y - u.origin.y).min((clip.y - shift.y) / scale);
            let bottom = (u.clip.max().y - u.origin.y).max((clip.max().y - shift.y) / scale);
            for rects in &inter.overlay_rects[o.rects.start as usize..o.rects.end as usize] {
                rects.visit(top..bottom, |mut r| {
                    if o.marks {
                        r = Rect::new(r.x - o.bleed, r.y + 1.0, r.w + 2.0 * o.bleed, r.h - 2.0);
                    }
                    if !r
                        .translate(u.origin.x, u.origin.y)
                        .intersect(u.clip)
                        .is_empty()
                        || !device(r)
                            .translate(shift.x, shift.y)
                            .intersect(clip)
                            .is_empty()
                    {
                        frame.mid(Instance::quad(r, o.selection).radius(o.radius), slot);
                        self.emitted += 1;
                    }
                });
            }
            if let Some(c) = o.caret {
                // at a line's start the caret stands before its insertion
                // point, in the field's padding: its slot is the viewport's
                // with the clip widened to take it
                let caret = snap_caret(c.rect, u.origin, env.scale);
                let clip = u.clip;
                let left = (u.origin.x + caret.x).min(clip.x);
                let wide = Rect::new(left, clip.y, clip.x + clip.w - left, clip.h);
                let own = frame.slot(Slot::new(u.origin, wide, 1.0));
                if c.visible {
                    frame.over(Instance::quad(caret, o.caret_paint), own);
                    self.emitted += 1;
                }
            }
        }
    }

    /// A node's rectangle in its unit's coordinates, and the unit's slot;
    /// `None` when nothing of the node shows.
    fn local(&self, env: &PaintEnv, i: usize) -> Option<(Rect, SlotId)> {
        let t = env.table;
        let unit = t.decl[i].unit as usize;
        let o = t.units[unit].origin;
        let slot = self.slots[unit];
        if slot == SKIPPED || t.clip[i].is_empty() {
            return None;
        }
        Some((
            Rect::new(
                t.pos[i][0] - o.x,
                t.pos[i][1] - o.y,
                t.size[i][0],
                t.size[i][1],
            ),
            slot,
        ))
    }
}

/// The caret of the insertion point `c` (in a unit whose origin is
/// `origin` in the window) with its edges on device pixels: 1.5 logical
/// pixels wide, at least one device pixel. At a line's start it ends at
/// the insertion point, clear of the first glyph; elsewhere it starts
/// there, clear of the glyph it follows (`text_field::caret_left`).
pub(crate) fn snap_caret(c: Rect, origin: Point, scale: f32) -> Rect {
    let device = |v: f32| (v * scale).round() / scale;
    let at = device(origin.x + c.x) - origin.x;
    let top = device(origin.y + c.y) - origin.y;
    let bottom = device(origin.y + c.y + c.h) - origin.y;
    let width = device(CARET).max(1.0 / scale);
    let x = if crate::text_field::starts_line(c.x) {
        at - width
    } else {
        at
    };
    Rect::new(x, top, width, (bottom - top).max(1.0 / scale))
}

/// What the application's `paint` can use: this frame's rectangles and
/// the frame to draw into.
pub struct PaintCx<'f> {
    pub(crate) frame_wake: &'f FrameWake,
    pub(crate) row_progress: &'f mut bool,
    pub(crate) table: &'f Table,
    pub(crate) frame: &'f mut Frame,
    pub(crate) scale: Scale,
    /// The first call that asked for another frame.
    pub(crate) request: &'f mut Option<&'static std::panic::Location<'static>>,
    /// The earliest time asked for, and the call that asked.
    pub(crate) request_at: &'f mut Option<(ev_host::Time, &'static std::panic::Location<'static>)>,
    pub(crate) capture: &'f mut Option<u64>,
    pub(crate) semantics: &'f mut crate::core::PendingSemantics,
    /// Where surfaces report their rows; `None` unless tracing is on.
    pub(crate) trace: Option<&'f mut crate::trace::Trace>,
    pub(crate) scene: Option<&'f mut crate::scene_guard::SceneGuard>,
    pub(crate) window: ev_host::WindowId,
    pub(crate) now: ev_host::Time,
    pub(crate) target: ev_host::Time,
    pub(crate) started: std::time::Instant,
}

impl PaintCx<'_> {
    /// Stage the window's accessibility snapshot using this frame's layout.
    /// Replaces any earlier update from build or paint. The driver retains
    /// the update across missed presentations, like [`crate::Ui::set_semantics`].
    pub fn set_semantics(&mut self, semantics: Option<std::sync::Arc<ev_host::Semantics>>) {
        *self.semantics = Some(semantics);
    }

    /// The geometry being painted, after this frame's layout.
    pub fn geometry(&self) -> crate::Geometry<'_> {
        crate::Geometry::new(self.table)
    }

    /// This frame's full layout rectangle. Pass the scoped id returned by
    /// [`Response::id`](crate::Response::id) during build. The rectangle
    /// on that response describes the previous frame.
    pub fn rect(&self, id: Id) -> Option<Rect> {
        self.table.rect_of(id)
    }

    /// The part of this frame's rectangle inside its inherited clip, in
    /// window coordinates. Returns `None` for a missing or fully clipped
    /// node. Use this for clipping and [`Self::rect`] for content placement.
    pub fn visible_rect(&self, id: Id) -> Option<Rect> {
        let i = self.table.find(id)?;
        let visible = self.table.rect(i).intersect(self.table.clip[i]);
        (!visible.is_empty()).then_some(visible)
    }

    /// The node's effective inherited clip, in window coordinates. Its full
    /// layout rectangle is unchanged. An empty clip must not become a slot.
    pub fn clip(&self, id: Id) -> Option<Rect> {
        self.table.find(id).map(|at| self.table.clip[at])
    }

    /// The frame to draw into. The application's content lands above the
    /// toolkit's tree and below floating layers.
    pub fn frame(&mut self) -> &mut Frame {
        self.frame
    }

    /// The device scale.
    pub fn scale(&self) -> Scale {
        self.scale
    }

    /// Asks for another frame, for an animation inside a surface.
    #[track_caller]
    pub fn request_frame(&mut self) {
        self.request.get_or_insert(std::panic::Location::caller());
    }

    /// Asks for a frame at `time`; the driver keeps the earliest time and
    /// arms one host timer for it.
    #[track_caller]
    pub fn request_frame_at(&mut self, time: ev_host::Time) {
        if self.request_at.is_none_or(|(t, _)| time < t) {
            *self.request_at = Some((time, std::panic::Location::caller()));
        }
    }

    /// Asks for the pixels of this frame, delivered to `App::captured`
    /// with `tag`. As with [`crate::Ui::capture`], the latest request
    /// follows the next ready scene, and a frame too large to read goes to
    /// `App::capture_failed`. Readback waits for the GPU.
    pub fn capture(&mut self, tag: u64) {
        *self.capture = Some(tag);
    }

    /// The trace to report rows to, when one was asked for.
    pub(crate) fn trace(&mut self) -> Option<&mut crate::trace::Trace> {
        self.trace.as_deref_mut()
    }

    /// The window being drawn.
    pub fn window(&self) -> ev_host::WindowId {
        self.window
    }

    /// When the frame started, in the host's timebase.
    pub fn now(&self) -> ev_host::Time {
        self.now
    }

    /// How much of the time before the frame's refresh target is left:
    /// `target - now` less what the frame has used so far, never
    /// negative. For work that can take what is left, such as the inline
    /// prepares of a surface.
    pub fn remaining(&self) -> std::time::Duration {
        self.target
            .since(self.now)
            .saturating_sub(self.started.elapsed())
    }
}
