//! a field owns all layout and input geometry. its paint cache holds just
//! the contiguous run of line blocks intersecting the last viewport.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::Arc;

use ev_draw::atlas::GlyphMiss;
use ev_draw::chunk::{Chunk, ChunkBuilder};
use ev_draw::frame::{Frame, SlotId};
use ev_draw::geom::{Point, Rect, Scale, Size};
use ev_draw::text::{Line, Lines, Shaped};

use super::{PaintEnv, Painter, local_clip};
use crate::node::{NONE, Table, Unit};
use crate::text_field::{BLOCK_LINES, nearby_lines};

/// the viewport contains only paragraph labels and empty spacers.
fn labels<'a>(table: &'a Table, unit: &Unit) -> impl Iterator<Item = usize> + 'a {
    let root = unit.root as usize;
    (root + 1..table.end(root)).filter(|&i| table.decl[i].label != NONE)
}

/// one font size per field, including marked runs. allow for the pen
/// snapping down in x and to the nearest pixel in y in `text_lines`.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // same clamped key as text_lines
fn ink_bounds(env: &PaintEnv, shaped: &Shaped) -> Rect {
    let Some(glyph) = shaped.glyphs().first() else {
        return Rect::default();
    };
    let scale = env.scale;
    let size = shaped.style(glyph.run).size;
    let size_q = (size * scale * 4.0).round().clamp(0.0, 65535.0) as u16;
    let rect = env.shaper.glyph_bounds(size_q);
    Rect::new(
        (rect.x - 1.0) / scale,
        (rect.y - 0.5) / scale,
        (rect.w + 1.0) / scale,
        (rect.h + 1.0) / scale,
    )
}

impl Painter {
    pub(super) fn build_field(&mut self, env: &PaintEnv, unit: &Unit) {
        let t = env.table;
        let [width, height] = t.size[unit.root as usize];
        let size = Size::new(width, height);
        for i in labels(t, unit) {
            let label = &t.labels[t.decl[i].label as usize];
            let (shaped, lines) = env.texts.parts(label.slot);
            let [x, y] = t.pos[i];
            // both positions are snapped. subtract in device pixels so
            // fractional scales don't change the key on a pure scroll.
            let local = |pos: f32, base: f32| {
                ((pos * env.scale).round() - (base * env.scale).round()) / env.scale
            };
            let origin = Point::new(local(x, unit.origin.x), local(y, unit.origin.y));
            let top = unit.clip.y - y;
            let bottom = top + unit.clip.h;
            let ink = ink_bounds(env, shaped);
            // line boxes cover decorations. a shifted or tall glyph can
            // reach the viewport from several lines outside those boxes.
            let (up, down) = shaped.y_offsets();
            let rows = &lines.lines;
            let visible = nearby_lines(rows, top..bottom);
            let first = rows.partition_point(|line| line.baseline < top - ink.max().y - down);
            let end = rows.partition_point(|line| line.baseline <= bottom - ink.y - up);
            let range =
                first.min(visible.start) / BLOCK_LINES..end.max(visible.end).div_ceil(BLOCK_LINES);
            let retained = self.paragraphs.entry(t.decl[i].id).or_default();
            retained.seen = self.epoch;
            retained.fit(range.clone());
            let left = unit.clip.x - unit.origin.x;
            let layout = Layout {
                fragment: retained.fragment(
                    shaped,
                    lines,
                    origin.x,
                    left - ink.max().x..left + unit.clip.w - ink.x,
                ),
                origin,
                clip: local_clip(unit),
                scale: env.scale,
                shaped: Arc::clone(shaped),
                lines: Arc::clone(lines),
            };
            for (number, slot) in range.zip(&mut retained.blocks) {
                if let Some(block) = slot
                    && !block.chunk.is_stale(env.atlas)
                    && retained
                        .layout
                        .as_ref()
                        .is_some_and(|old| layout.matches(old, number, block.clipped))
                {
                    continue;
                }
                match layout.build(
                    number,
                    &mut self.builder,
                    env,
                    size,
                    &mut self.glyphs.remaining,
                ) {
                    Ok(block) => {
                        self.rebuilt += 1;
                        self.emitted += block.chunk.instance_count();
                        *slot = Some(block);
                    }
                    Err(miss) => {
                        *slot = None;
                        self.glyphs.defer(miss, env);
                    }
                }
            }
            // one snapshot per visible paragraph, even when blocks have
            // survived edits to many different versions of the draft.
            retained.layout = Some(layout);
        }
    }

    pub(super) fn draw_field(&self, t: &Table, unit: &Unit, frame: &mut Frame, slot: SlotId) {
        for i in labels(t, unit) {
            for block in self.paragraphs[&t.decl[i].id].blocks.iter().flatten() {
                frame.draw(&block.chunk, slot);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Paragraph {
    pub(super) seen: u64,
    layout: Option<Layout>,
    first: usize,
    blocks: VecDeque<Option<Block>>,
    pens: Vec<Pen>,
}

struct Block {
    chunk: Chunk,
    // cold glyphs in overscan were skipped. revisit them on scroll.
    clipped: bool,
}

struct Pen {
    x: f32,
    left: f32,
    right: f32,
}

impl Paragraph {
    /// paint and hit testing have different starting pens. preserve the
    /// exact sum from the chunk's origin so resuming the glyph loop does
    /// not change its rounding or subpixel phase far along a line.
    fn fragment(
        &mut self,
        shaped: &Arc<Shaped>,
        lines: &Arc<Lines>,
        x: f32,
        clip: Range<f32>,
    ) -> Option<Line> {
        const STEP: usize = 128;
        let [line] = lines.lines.as_slice() else {
            self.pens = Vec::new();
            return None;
        };
        if line.glyphs.len() <= STEP {
            return None;
        }
        let start = x + line.left;
        if !self.layout.as_ref().is_some_and(|old| {
            Arc::ptr_eq(shaped, &old.shaped)
                && Arc::ptr_eq(lines, &old.lines)
                && old.origin.x.to_bits() == x.to_bits()
        }) {
            self.pens.clear();
            self.pens.reserve(shaped.glyphs().len().div_ceil(STEP));
            let mut pen = start;
            let mut right = pen;
            for group in shaped.glyphs().chunks(STEP) {
                let x = pen;
                let mut left = pen;
                for glyph in group {
                    let ink = pen + glyph.x_offset;
                    pen += glyph.advance;
                    left = left.min(ink).min(pen);
                    right = right.max(ink).max(pen);
                }
                self.pens.push(Pen { x, left, right });
            }
            // prefix maxima and suffix minima keep both searches monotone
            // with negative advances and marks far from their pens.
            for i in (1..self.pens.len()).rev() {
                self.pens[i - 1].left = self.pens[i - 1].left.min(self.pens[i].left);
            }
        }
        // paint a contiguous span to avoid decoration seams inside the clip.
        let first = self
            .pens
            .partition_point(|p| p.right < clip.start)
            .saturating_sub(1);
        let end = self.pens.partition_point(|p| p.left <= clip.end) + 1;
        let left = self.pens[first].x;
        let lo = u32::try_from(first * STEP).unwrap();
        let hi = u32::try_from(end * STEP)
            .unwrap_or(u32::MAX)
            .min(line.glyphs.end);
        Some(Line {
            glyphs: lo..hi,
            left,
            width: (start + line.width - left).max(0.0),
            ..line.clone()
        })
    }

    /// keep just the overlap. empty slots need a new chunk.
    fn fit(&mut self, range: Range<usize>) {
        if self.first < range.start {
            let skip = (range.start - self.first).min(self.blocks.len());
            self.blocks.drain(..skip);
        } else if self.first > range.start {
            self.blocks.truncate(range.end.saturating_sub(self.first));
            for _ in range.start..self.first.min(range.end) {
                self.blocks.push_front(None);
            }
        }
        self.first = range.start;
        self.blocks.resize_with(range.len(), || None);
    }
}

struct Layout {
    fragment: Option<Line>,
    origin: Point,
    clip: Rect,
    scale: f32,
    shaped: Arc<Shaped>,
    lines: Arc<Lines>,
}

impl Layout {
    fn block(&self, number: usize) -> &[Line] {
        if let Some(fragment) = &self.fragment {
            return std::slice::from_ref(fragment);
        }
        let start = number * BLOCK_LINES;
        let lines = &self.lines.lines;
        &lines[start..(start + BLOCK_LINES).min(lines.len())]
    }

    fn matches(&self, old: &Self, number: usize, clipped: bool) -> bool {
        if self.scale.to_bits() != old.scale.to_bits()
            || (clipped && self.clip != old.clip)
            || self.origin != old.origin
            || self.fragment != old.fragment
        {
            return false;
        }
        if Arc::ptr_eq(&self.lines, &old.lines) && Arc::ptr_eq(&self.shaped, &old.shaped) {
            return true;
        }
        // after a rewrap or edit compare just the inputs to text_lines.
        let block = self.block(number);
        if block != old.block(number) {
            return false;
        }
        let mut run = None;
        for line in block {
            let range = line.glyphs.start as usize..line.glyphs.end as usize;
            let glyphs = &self.shaped.glyphs()[range.clone()];
            if glyphs != &old.shaped.glyphs()[range] {
                return false;
            }
            for glyph in glyphs {
                if run != Some(glyph.run) {
                    run = Some(glyph.run);
                    if self.shaped.style(glyph.run) != old.shaped.style(glyph.run) {
                        return false;
                    }
                }
            }
        }
        true
    }

    fn build(
        &self,
        number: usize,
        builder: &mut ChunkBuilder,
        env: &PaintEnv,
        size: Size,
        remaining: &mut usize,
    ) -> Result<Block, GlyphMiss> {
        // a horizontal fragment already includes origin.x in its pen.
        let mut origin = self.origin;
        if self.fragment.is_some() {
            origin.x = 0.0;
        }
        let complete = builder.try_text_lines_with_clip(
            origin,
            &self.shaped,
            self.block(number),
            env.shaper,
            env.atlas,
            Scale(self.scale),
            remaining,
            Some(self.clip),
        )?;
        Ok(Block {
            chunk: builder.finish(size, env.arena),
            clipped: !complete,
        })
    }
}
