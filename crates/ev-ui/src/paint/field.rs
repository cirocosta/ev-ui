//! a field owns all layout and input geometry. its paint cache holds just
//! the contiguous run of line blocks intersecting the last viewport.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::Arc;

use ev_draw::chunk::{Chunk, ChunkBuilder};
use ev_draw::frame::{Frame, SlotId};
use ev_draw::geom::{Point, Rect, Scale, Size};
use ev_draw::text::{Line, Lines, Shaped, ShapedGlyph};

use super::{PaintEnv, Painter};
use crate::node::{NONE, Table, Unit};
use crate::style::Direction;
use crate::text_field::{BLOCK_GLYPHS, BLOCK_LINES, nearby_lines};

/// the viewport contains only paragraph labels and empty spacers.
fn labels<'a>(table: &'a Table, unit: &Unit) -> impl Iterator<Item = usize> + 'a {
    let root = unit.root as usize;
    (root + 1..table.end(root)).filter(|&i| table.decl[i].label != NONE)
}

/// one font and size per field, including marked runs. a rule follows the
/// pen span and the font's line metrics, independently of bitmap bearings.
/// allow for snapping down in x and to the nearest pixel in y.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // same clamped key as text_lines
fn ink_bounds(env: &PaintEnv, shaped: &Shaped) -> Rect {
    let Some(glyph) = shaped.glyphs().first() else {
        return Rect::default();
    };
    let scale = env.scale;
    let style = shaped.style(glyph.run);
    let size = style.size;
    let size_q = (size * scale * 4.0).round().clamp(0.0, 65535.0) as u16;
    let rect = env.shaper.glyph_bounds(size_q);
    let metrics = env.shaper.line_metrics(style.font);
    let thickness = |value: f32| (value * size * scale).round().max(1.0);
    let underline = metrics.underline_position * size * scale;
    let center = -metrics.strike_position * size * scale;
    let half = thickness(metrics.strike_thickness) * 0.5;
    let top = rect.y.min(underline).min(center - half) - 0.5;
    let bottom = rect
        .max()
        .y
        .max(underline + thickness(metrics.underline_thickness))
        .max(center + half)
        + 0.5;
    let left = (rect.x - 1.0).min(0.0);
    let right = rect.max().x.max(0.0);
    Rect::new(
        left / scale,
        top / scale,
        (right - left) / scale,
        (bottom - top) / scale,
    )
}

impl Painter {
    pub(super) fn build_field(&mut self, env: &PaintEnv, unit: &Unit) {
        if unit.clip.is_empty() {
            return;
        }
        let t = env.table;
        let [width, height] = t.size[unit.root as usize];
        let size = Size::new(width, height);
        let horizontal = t.style(unit.root as usize).direction == Direction::Row;
        for i in labels(t, unit) {
            let label = &t.labels[t.decl[i].label as usize];
            let (shaped, lines) = env.texts.parts(label.slot);
            let [x, y] = t.pos[i];
            // use paint_unit's exact subtraction. converting both positions
            // back to device pixels can change a distant glyph's phase.
            let origin = Point::new(
                horizontal_origin(shaped, lines, x - unit.origin.x, env.scale),
                y - unit.origin.y,
            );
            let top = unit.clip.y - y;
            let bottom = top + unit.clip.h;
            let ink = ink_bounds(env, shaped);
            // line boxes cover backgrounds. glyphs and strokes can reach
            // the viewport from several lines outside those boxes.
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
            let right = left + unit.clip.w - ink.x;
            // only a horizontally scrolling field needs random access to
            // distant glyphs. wrapped lines always paint from the start.
            let fragment = if horizontal {
                retained.fragment(shaped, lines, origin.x, left - ink.max().x..right)
            } else {
                retained.pens = Vec::new();
                None
            };
            let layout = Layout {
                fragment,
                right,
                origin,
                scale: env.scale,
                shaped: Arc::clone(shaped),
                lines: Arc::clone(lines),
            };
            for (number, slot) in range.zip(&mut retained.blocks) {
                if slot
                    .as_ref()
                    .is_some_and(|chunk| !chunk.is_stale(env.atlas))
                    && retained
                        .layout
                        .as_ref()
                        .is_some_and(|old| layout.matches(old, number))
                {
                    continue;
                }
                let chunk = layout.build(number, &mut self.builder, env, size);
                self.rebuilt += 1;
                self.emitted += chunk.instance_count();
                *slot = Some(chunk);
            }
            // one snapshot per visible paragraph, even when blocks have
            // survived edits to many different versions of the draft.
            retained.layout = Some(layout);
        }
    }

    pub(super) fn draw_field(&self, t: &Table, unit: &Unit, frame: &mut Frame, slot: SlotId) {
        for i in labels(t, unit) {
            for chunk in self.paragraphs[&t.decl[i].id].blocks.iter().flatten() {
                frame.draw(chunk, slot);
            }
        }
    }
}

/// a fractional scroll can put the first pen a fraction of an ulp away
/// from zero. keep the pen table only if the first glyph has the same
/// pixel and phase, and every subsequent pen is exactly the same.
#[allow(clippy::float_cmp)] // exact equality is required for reuse
fn horizontal_origin(shaped: &Shaped, lines: &Lines, x: f32, scale: f32) -> f32 {
    if x != 0.0
        && let [line] = lines.lines.as_slice()
        && let Some(g) = shaped.glyphs().first()
    {
        let first = shaped.style(g.run);
        let phase = |pen: f32| ((pen + g.x_offset) * scale * 4.0).floor();
        let pen = x + line.left;
        if !first.underline
            && !first.strike
            && first.background.is_none()
            && phase(pen) == phase(line.left)
            && pen + g.advance == line.left + g.advance
            && pen + line.width == line.left + line.width
        {
            return 0.0;
        }
    }
    x
}

#[derive(Default)]
pub(super) struct Paragraph {
    pub(super) seen: u64,
    layout: Option<Layout>,
    first: usize,
    blocks: VecDeque<Option<Chunk>>,
    pens: Vec<Pen>,
}

#[derive(Debug, PartialEq)]
struct Pen {
    x: f32,
    left: f32,
    right: f32,
}

/// a small change in the initial pen often disappears once the advances
/// round at a larger magnitude. replace only the prefix up to the first
/// identical checkpoint. both the pen and the furthest right edge feed
/// the next group, so both must converge before reusing its suffix.
fn refresh_pens(pens: &mut Vec<Pen>, glyphs: &[ShapedGlyph], start: f32) -> usize {
    if pens
        .first()
        .is_some_and(|p| p.x.to_bits() == start.to_bits())
    {
        return 0;
    }
    if pens.is_empty() {
        pens.reserve(glyphs.len().div_ceil(BLOCK_GLYPHS));
    }
    let mut pen = start;
    let mut right = pen;
    let mut changed = 0;
    for (i, group) in glyphs.chunks(BLOCK_GLYPHS).enumerate() {
        let x = pen;
        let mut left = pen;
        for glyph in group {
            let ink = pen + glyph.x_offset;
            pen += glyph.advance;
            left = left.min(ink).min(pen);
            right = right.max(ink).max(pen);
        }
        changed += 1;
        let checkpoint = Pen { x, left, right };
        if let Some(old) = pens.get_mut(i) {
            let same_edge = right.to_bits() == old.right.to_bits();
            *old = checkpoint;
            if same_edge
                && pens
                    .get(i + 1)
                    .is_some_and(|next| next.x.to_bits() == pen.to_bits())
            {
                break;
            }
        } else {
            pens.push(checkpoint);
        }
    }
    // prefix maxima and suffix minima keep both searches monotone with
    // negative advances and marks far from their pens.
    for i in (0..changed.min(pens.len().saturating_sub(1))).rev() {
        pens[i].left = pens[i].left.min(pens[i + 1].left);
    }
    changed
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
        const STEP: usize = BLOCK_GLYPHS;
        let [line] = lines.lines.as_slice() else {
            self.pens = Vec::new();
            return None;
        };
        if line.glyphs.len() <= STEP {
            return None;
        }
        let start = x + line.left;
        if !self
            .layout
            .as_ref()
            .is_some_and(|old| Arc::ptr_eq(shaped, &old.shaped))
        {
            self.pens.clear();
        }
        refresh_pens(&mut self.pens, shaped.glyphs(), start);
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
    right: f32,
    origin: Point,
    scale: f32,
    shaped: Arc<Shaped>,
    lines: Arc<Lines>,
}

impl Layout {
    /// stop at a group boundary beyond the last possible visible pen.
    /// adding the advances in order preserves the builder's rounding.
    fn paint_end(&self, line: &Line) -> u32 {
        if self.fragment.is_some() || line.glyphs.len() <= BLOCK_GLYPHS {
            return line.glyphs.end;
        }
        let mut pen = self.origin.x + line.left;
        let start = line.glyphs.start as usize;
        let glyphs = &self.shaped.glyphs()[start..line.glyphs.end as usize];
        for (i, group) in glyphs.chunks(BLOCK_GLYPHS).enumerate() {
            if pen - self.shaped.left_overhang() > self.right {
                return u32::try_from(start + i * BLOCK_GLYPHS).unwrap();
            }
            for g in group {
                pen += g.advance;
            }
        }
        line.glyphs.end
    }

    fn block(&self, number: usize) -> &[Line] {
        if let Some(fragment) = &self.fragment {
            return std::slice::from_ref(fragment);
        }
        let start = number * BLOCK_LINES;
        let lines = &self.lines.lines;
        &lines[start..(start + BLOCK_LINES).min(lines.len())]
    }

    #[allow(clippy::float_cmp)] // compare actual placement inputs exactly
    fn matches(&self, old: &Self, number: usize) -> bool {
        if self.scale.to_bits() != old.scale.to_bits()
            || self.origin.x != old.origin.x
            || self.fragment != old.fragment
        {
            return false;
        }
        // fractional scroll can change the subtraction but leave every
        // baseline (and, for backgrounds, top) exactly where it was.
        if self.origin.y != old.origin.y {
            let background = self.shaped.style(0).background.is_some();
            let same = |y: f32| self.origin.y + y == old.origin.y + y;
            if self
                .block(number)
                .iter()
                .any(|line| !same(line.baseline) || (background && !same(line.top)))
            {
                return false;
            }
        }
        if (self.fragment.is_some() || self.right == old.right)
            && Arc::ptr_eq(&self.lines, &old.lines)
            && Arc::ptr_eq(&self.shaped, &old.shaped)
        {
            return true;
        }
        // after a rewrap or edit compare just the inputs to text_lines.
        let block = self.block(number);
        if block != old.block(number) {
            return false;
        }
        let mut run = None;
        for line in block {
            let end = self.paint_end(line);
            if end != old.paint_end(line) {
                return false;
            }
            let range = line.glyphs.start as usize..end as usize;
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
    ) -> Chunk {
        // a horizontal fragment already includes origin.x in its pen.
        let mut origin = self.origin;
        if self.fragment.is_some() {
            origin.x = 0.0;
        }
        let mut paint = |lines: &[Line]| {
            builder.text_lines(
                origin,
                &self.shaped,
                lines,
                env.shaper,
                env.atlas,
                Scale(self.scale),
            );
        };
        let block = self.block(number);
        if self.fragment.is_none() && block.iter().any(|line| line.glyphs.len() > BLOCK_GLYPHS) {
            for line in block {
                let mut prefix = line.clone();
                prefix.glyphs.end = self.paint_end(line);
                paint(std::slice::from_ref(&prefix));
            }
        } else {
            paint(block);
        }
        builder.finish(size, env.arena)
    }
}

#[cfg(test)]
mod tests {
    use ev_draw::text::{FontId, ShapedGlyph};

    use super::refresh_pens;

    #[test]
    fn fractional_scroll_preserves_the_exact_suffix_after_convergence() {
        let glyph = ShapedGlyph {
            glyph: 0,
            font: FontId(0),
            cluster: 0,
            advance: 6.0,
            x_offset: 0.0,
            y_offset: 0.0,
            run: 0,
        };
        for len in [65_536, 1_048_576] {
            let mut glyphs = vec![glyph; len];
            glyphs[len - 1].x_offset = -10_000_000.0;
            let mut pens = Vec::new();
            refresh_pens(&mut pens, &glyphs, 0.0);
            assert_eq!(refresh_pens(&mut pens, &glyphs, 0.0), 0);
            for start in [-1.0 / 256.0, 0.0] {
                let changed = refresh_pens(&mut pens, &glyphs, start);
                assert!(changed < 100, "{changed} groups for {len} glyphs");
                let mut fresh = Vec::new();
                refresh_pens(&mut fresh, &glyphs, start);
                assert_eq!(pens, fresh);
            }
        }
    }
}
