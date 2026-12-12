//! Retained painting: units, chunks, hashes, transients.
//!
//! a **unit** shares one origin and clip. long paragraphs and tall clipped
//! fields retain chunks by visible line block (see `field`). for other units
//! the subtree paints into one retained `ev_draw::Chunk`. units are the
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
//! omits cold ink, reuse the chunk only under the same local clip.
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

use std::sync::Arc;

use ev_draw::arena::Arena;
use ev_draw::atlas::{Atlas, GlyphMiss};
use ev_draw::chunk::{Chunk, ChunkBuilder};
use ev_draw::color::{Paint, Rgba};
use ev_draw::frame::{Frame, Slot, SlotId};
use ev_draw::geom::{Point, Rect, Scale, Size};
use ev_draw::instance::Instance;
use ev_draw::text::Shaper;
use rustc_hash::FxHashMap;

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

struct ChunkEntry {
    hash: Option<u64>,
    clip: Option<Rect>,
    seen: u64,
    chunk: Chunk,
}

fn local_clip(unit: &Unit) -> Rect {
    unit.clip.translate(-unit.origin.x, -unit.origin.y)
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

// only a recovery frame compares demand. a scroll can expose new ink
// with the same unit hash, and unrelated decoration can change that hash.
fn label_demand(env: &PaintEnv) -> u64 {
    let t = env.table;
    let mut h = u64::from(env.scale.to_bits());
    for label in &t.labels {
        let i = label.node as usize;
        let unit = &t.units[t.decl[i].unit as usize];
        if unit.clip.is_empty() {
            continue;
        }
        let rect = Rect::new(
            t.pos[i][0] - unit.origin.x,
            t.pos[i][1] - unit.origin.y,
            t.size[i][0],
            t.size[i][1],
        );
        h = mix(h, env.texts.glyph_rev(label.slot));
        h = mix(h, pack(rect.x, rect.y));
        let (_, lines) = env.texts.parts(label.slot);
        if let Some(clip) = text_clip(rect, lines.size, local_clip(unit)) {
            let bits = |a: f32, b: f32| u64::from(a.to_bits()) << 32 | u64::from(b.to_bits());
            h = mix(h, bits(clip.x, clip.y));
            h = mix(h, bits(clip.w, clip.h));
        }
    }
    h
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
struct Recovery {
    // actual packer state after the application and presenter finished.
    frame_end: u64,
    images: u64,
    epoch: u64,
    // submissions expected if only our own glyphs filled the new page.
    expected: Option<u64>,
    other_images: bool,
    retried: bool,
    app_resets: u8,
    yield_left: u8,
    backoff: u8,
    quiet: bool,
}

impl Recovery {
    fn begin(&mut self, atlas: &Atlas) {
        let (glyphs, images) = atlas.submissions();
        self.other_images |= images != self.images;
        let quiet = self.frame_end == glyphs && self.epoch == atlas.epoch();
        let yielding = self.yield_left != 0;
        if yielding {
            // callback order can reverse between refreshes. one quiet
            // callback may only mean this window ran twice in a row.
            self.yield_left = if quiet && self.quiet {
                0
            } else {
                self.yield_left - 1
            };
        }
        self.quiet = quiet;
        if quiet {
            return;
        }
        // other submissions between callbacks invalidate a size estimate.
        self.expected = None;
        self.retried = false;
        self.app_resets = 0;
        if !yielding && self.epoch != atlas.epoch() {
            // after repeated losses to another window, leave it enough
            // consecutive budgets to finish.
            self.yield_left = self.backoff;
            self.backoff = self.backoff.saturating_mul(2).max(2);
        }
    }
}

#[derive(Default)]
struct Glyphs {
    demand: Option<u64>,
    remaining: usize,
    spent: u64,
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
    hashes: Vec<u64>,
    spare: Vec<u64>,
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

/// A length quantized to 1/64 pixel, as bits. Saturating, NaN-safe.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // quantizing is the point
fn quant(v: f32) -> u64 {
    u64::from((v * 64.0).round() as i32 as u32)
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
fn visit(table: &Table, u: usize, mut f: impl FnMut(usize, bool)) {
    let units = &table.units;
    let root = units[u].root as usize;
    let end = table.end(root);
    let mut i = root;
    while i < end {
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
    if table
        .units
        .get(u + 1)
        .is_none_or(|next| next.root as usize >= end)
    {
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
    visit(table, u, |i, only_decoration| {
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

#[allow(clippy::many_single_char_names)] // the hash chain reads best with short names
fn unit_hash(env: &PaintEnv, u: usize) -> u64 {
    let unit = &env.table.units[u];
    let mut h = mix(
        u64::from(env.scale.to_bits()) << 8 | u64::from(unit.kind == UnitKind::Root),
        0xA5A5,
    );
    let (ox, oy) = (unit.origin.x, unit.origin.y);
    let t = env.table;
    visit(t, u, |i, only_decoration| {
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
        fresh.clear();
        for (u, unit) in env.table.units.iter().enumerate() {
            // a unit copied unchanged from the frame on screen keeps its hash
            let kept = self.hashes.get(unit.reuse as usize).copied();
            fresh.push(kept.unwrap_or_else(|| unit_hash(env, u)));
        }
        self.spare = std::mem::replace(&mut self.hashes, fresh);
    }

    pub fn build(&mut self, env: &PaintEnv) {
        let demand = self.recovery.as_ref().map(|_| label_demand(env));
        if self.glyphs.demand.is_some() && self.glyphs.demand != demand {
            self.recovery = None;
        }
        let yielding = self.recovery.as_ref().is_some_and(|r| r.yield_left != 0);
        let before = self.recovery.as_ref().map(|_| env.atlas.submissions());
        let budget = if yielding { 0 } else { COLD_GLYPHS };
        self.glyphs = Glyphs {
            demand,
            remaining: budget,
            ..Glyphs::default()
        };
        let epoch = env.atlas.epoch();
        self.build_units(env);
        let mut after = env.atlas.epoch();
        self.glyphs.epoch = after;
        if after != epoch {
            // a later chunk can evict glyphs in an earlier one. repair
            // once with the remaining budget and rearm visible interests.
            self.glyphs.more = false;
            self.glyphs.wake = None;
            if self.repair_order(env.atlas, before, budget, epoch, after) {
                after = env.atlas.epoch();
            }
            self.build_units(env);
            self.glyphs.epoch = env.atlas.epoch();
            self.glyphs.repair = self.glyphs.epoch != after || self.glyphs.more;
        }
        if self.glyphs.more || self.glyphs.repair {
            self.glyphs.demand.get_or_insert_with(|| label_demand(env));
        }
        self.glyphs.spent = (budget - self.glyphs.remaining) as u64;
        if let Some((start, images)) = before {
            // workers may also fill the page while we rasterize.
            let (glyphs, end_images) = env.atlas.submissions();
            if glyphs.wrapping_sub(start) != self.glyphs.spent {
                self.recovery = None;
            } else if let Some(r) = &mut self.recovery {
                r.other_images |= end_images != images;
            }
        }
    }

    fn repair_order(
        &mut self,
        atlas: &Atlas,
        before: Option<(u64, u64)>,
        budget: usize,
        epoch: u64,
        after: u64,
    ) -> bool {
        let Some(rollover) = atlas.local_rollover(after) else {
            self.recovery = None;
            return false;
        };
        let recovery = self.recovery.get_or_insert_default();
        if let Some((start, start_images)) = before {
            let (glyphs, images) = atlas.submissions();
            recovery.other_images |= images != start_images;
            if glyphs.wrapping_sub(start) != (budget - self.glyphs.remaining) as u64
                || (rollover.color() && recovery.other_images)
            {
                self.recovery = None;
                return false;
            }
        }
        // starting the shelves with an arbitrary suffix can overflow
        // even when these glyphs fit in natural paint order.
        if recovery.retried || (after.wrapping_sub(epoch) == 1 && recovery.expected.is_none()) {
            return false;
        }
        if !rollover.retry() {
            self.recovery = None;
            return false;
        }
        recovery.retried = true;
        recovery.expected = None;
        true
    }

    /// app paint or another producer can invalidate the slots after
    /// building the chunks. check once the presenter has used them.
    pub fn needs_frame(&mut self, atlas: &Atlas, frame: &Frame) -> bool {
        let epoch = atlas.epoch();
        let late_reset =
            (self.glyphs.more || frame.atlas_slot_limit() != 0) && self.glyphs.epoch != epoch;
        let reset = self.glyphs.repair || late_reset;
        if !reset && !self.glyphs.more {
            self.recovery = None;
            return false;
        }
        if reset && atlas.local_rollover(epoch).is_none() {
            // a worker displaced this frame during repair or app paint.
            self.recovery = None;
            return true;
        }
        let (glyphs, images) = atlas.submissions();
        let recovery = self.recovery.get_or_insert_with(|| Recovery {
            // an empty atlas already gave us a natural-order attempt.
            retried: !reset && glyphs == self.glyphs.spent && images == 0,
            ..Recovery::default()
        });
        recovery.frame_end = glyphs;
        recovery.images = images;
        recovery.epoch = epoch;
        if let Some(expected) = &mut recovery.expected {
            *expected = expected.wrapping_add(self.glyphs.spent);
            if reset {
                // bound app resets and stop when our own glyphs do not
                // fit even after starting in natural order.
                if (!late_reset && *expected == recovery.frame_end) || recovery.app_resets >= 2 {
                    self.recovery = None;
                    return false;
                }
                recovery.app_resets += 1;
            }
        }
        if reset {
            recovery.expected = Some(recovery.frame_end);
        }
        true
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
            let hash = self.hashes[u];
            if let Some(entry) = self.chunks.get_mut(&unit.id) {
                entry.seen = self.epoch;
                // a stale chunk has glyphs of an atlas epoch that is gone
                if entry.hash == Some(hash)
                    && entry.clip.is_none_or(|clip| clip == local_clip(unit))
                    && !entry.chunk.is_stale(env.atlas)
                {
                    continue;
                }
            }
            let entry = self.paint_unit(env, u);
            self.rebuilt += 1;
            self.emitted += entry.chunk.instance_count();
            self.chunks.insert(unit.id, entry);
        }
    }

    fn paint_unit(&mut self, env: &PaintEnv, u: usize) -> ChunkEntry {
        let t = env.table;
        let unit = &t.units[u];
        let root = unit.root as usize;
        let b = &mut self.builder;
        let mut complete = true;
        let mut omitted = false;
        let o = unit.origin;
        let clip = local_clip(unit);
        visit(t, u, |i, only_decoration| {
            let rect = Rect::new(
                t.pos[i][0] - o.x,
                t.pos[i][1] - o.y,
                t.size[i][0],
                t.size[i][1],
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
                match b.try_text_lines_with_clip(
                    Point::new(rect.x, rect.y),
                    shaped,
                    &lines.lines,
                    env.shaper,
                    env.atlas,
                    Scale(env.scale),
                    &mut self.glyphs.remaining,
                    text_clip(rect, lines.size, clip),
                ) {
                    Ok(retained) => omitted |= !retained,
                    Err(miss) => {
                        complete = false;
                        self.glyphs.defer(miss, env);
                    }
                }
            }
        });
        ChunkEntry {
            hash: complete.then_some(self.hashes[u]),
            clip: omitted.then_some(clip),
            seen: self.epoch,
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
                frame.draw(&entry.chunk, slot);
            }
        }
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
    pub(crate) table: &'f Table,
    pub(crate) frame: &'f mut Frame,
    pub(crate) scale: Scale,
    /// The first call that asked for another frame.
    pub(crate) request: &'f mut Option<&'static std::panic::Location<'static>>,
    /// The earliest time asked for, and the call that asked.
    pub(crate) request_at: &'f mut Option<(ev_host::Time, &'static std::panic::Location<'static>)>,
    pub(crate) capture: &'f mut Option<u64>,
    /// Where surfaces report their rows; `None` unless tracing is on.
    pub(crate) trace: Option<&'f mut crate::trace::Trace>,
    pub(crate) scene: Option<&'f mut crate::scene_guard::SceneGuard>,
    pub(crate) window: ev_host::WindowId,
    pub(crate) now: ev_host::Time,
    pub(crate) target: ev_host::Time,
    pub(crate) started: std::time::Instant,
}

impl PaintCx<'_> {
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

    /// Asks for the pixels of this frame: after it is presented, the
    /// presenter reads it back and the application gets it in
    /// `App::captured` with `tag`. For screenshots; it waits for the GPU.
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
