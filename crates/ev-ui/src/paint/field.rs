//! a field owns all layout and input geometry. its paint cache holds just
//! the line blocks intersecting the last viewport, in document order.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::Arc;

use ev_draw::atlas::GlyphMiss;
use ev_draw::chunk::{Chunk, ChunkBuilder, LineFragment, PaintLines};
use ev_draw::frame::{Frame, SlotId};
use ev_draw::geom::{Point, Rect, Scale, Size};
use ev_draw::text::{Line, Lines, Shaped, ShapedGlyph};

use super::{PaintEnv, Painter, device_clip};
use crate::node::{NONE, Table, Unit, UnitKind};
use crate::style::Direction;
use crate::text_field::{BLOCK_GLYPHS, BLOCK_LINES, nearby_lines};

pub(super) fn uses_blocks(table: &Table, unit: &Unit) -> bool {
    unit.kind == UnitKind::Field
        || (unit.kind == UnitKind::FieldIfClipped
            && unit.clip.h < table.size[unit.root as usize][1])
}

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

/// cover both line backgrounds and glyphs or strokes reaching the clip
/// from outside their line boxes. rounding an empty span outwards would
/// keep a whole block for every paragraph outside an ancestor's clip.
fn block_range(
    rows: &[Line],
    visible: &Range<usize>,
    baselines: &Range<f32>,
    (up, down): (f32, f32),
) -> Range<usize> {
    let mut first = rows.partition_point(|line| line.baseline < baselines.start - down);
    let mut end = rows.partition_point(|line| line.baseline <= baselines.end - up);
    if !visible.is_empty() {
        first = first.min(visible.start);
        end = end.max(visible.end);
    }
    if first >= end {
        return 0..0;
    }
    first / BLOCK_LINES..end.div_ceil(BLOCK_LINES)
}

impl Painter {
    pub(super) fn build_field(&mut self, env: &PaintEnv, unit: &Unit) {
        let t = env.table;
        let [width, height] = t.size[unit.root as usize];
        let size = Size::new(width, height);
        let horizontal = t.style(unit.root as usize).direction == Direction::Row;
        let left = unit.clip.x - unit.origin.x;
        // the renderer snaps the slot separately, then converts
        // bitmap positions to device pixels again. allow one pixel
        // for snapping and a rounding step per scale, sum and
        // conversion at the largest local coordinate.
        let distance = unit.origin.x.abs().max(unit.origin.y.abs()) + unit.clip.w.max(unit.clip.h);
        let slack = env.scale.recip() + 4.0 * f32::EPSILON * distance;
        for i in labels(t, unit) {
            let label = &t.labels[t.decl[i].label as usize];
            let (shaped, lines) = env.texts.parts(label.slot);
            let [x, y] = t.pos[i];
            let top = unit.clip.y - y;
            let bottom = top + unit.clip.h;
            let ink = ink_bounds(env, shaped).inset(-slack);
            let rows = &lines.lines;
            let visible = nearby_lines(rows, top - slack..bottom + slack);
            let baselines = top - ink.max().y..bottom - ink.y;
            let offsets = shaped.y_offsets();
            let all = block_range(rows, &visible, &baselines, offsets);
            if all.is_empty() {
                continue;
            }
            let regular = if offsets == (0.0, 0.0) {
                all.clone()
            } else {
                block_range(rows, &visible, &baselines, (0.0, 0.0))
            };
            let retained = self.paragraphs.entry(t.decl[i].id).or_default();
            retained.seen = self.epoch;
            // use paint_unit's exact subtraction. converting both positions
            // back to device pixels can change a distant glyph's phase.
            let origin = Point::new(
                horizontal_origin(shaped, lines, x - unit.origin.x, env.scale),
                y - unit.origin.y,
            );
            let clip = InkClip {
                x: left - ink.max().x..left + unit.clip.w - ink.x,
                y: baselines,
            };
            retained.fit(shaped, lines, regular, all, &clip, origin.x);
            // an ancestor can scroll across a wrapped field too. a
            // direct prefix suffices when the start is visible and no
            // offset can pull in ink from over a viewport away.
            let cropped = horizontal
                || width > unit.clip.w
                || left > 0.0
                || shaped.left_overhang() > unit.clip.w;
            let mut layout = Layout {
                cropped,
                parts: std::mem::take(&mut retained.spare),
                clip,
                viewport: device_clip(unit, env.scale),
                origin,
                scale: env.scale,
                shaped: Arc::clone(shaped),
                lines: Arc::clone(lines),
            };
            layout.parts.clear();
            for (number, block) in &mut retained.blocks {
                let number = *number;
                layout.split(number, block, retained.layout.as_ref());
                if block
                    .chunk
                    .as_ref()
                    .is_some_and(|chunk| !chunk.is_stale(env.atlas))
                    && retained.layout.as_ref().is_some_and(|old| {
                        (!block.clipped || layout.viewport == old.viewport)
                            && layout.matches(old, number)
                    })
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
                    Ok((chunk, complete)) => {
                        self.rebuilt += 1;
                        self.emitted += chunk.instance_count();
                        block.chunk = Some(chunk);
                        block.clipped = !complete;
                    }
                    Err(miss) => {
                        block.chunk = None;
                        self.glyphs.defer(miss, env);
                    }
                }
            }
            // one snapshot per visible paragraph, even when blocks have
            // survived edits to many different versions of the draft.
            if let Some(old) = retained.layout.replace(layout) {
                retained.spare = old.parts;
            }
        }
    }

    pub(super) fn draw_field(&self, t: &Table, unit: &Unit, frame: &mut Frame, slot: SlotId) {
        for i in labels(t, unit) {
            let Some(retained) = self.paragraphs.get(&t.decl[i].id) else {
                continue;
            };
            if retained.seen != self.epoch {
                continue;
            }
            for (_, block) in &retained.blocks {
                if let Some(chunk) = &block.chunk {
                    frame.draw(chunk, slot);
                }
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
    blocks: VecDeque<(usize, Block)>,
    vertical: Vec<Displaced>,
    spare: Vec<LineFragment>,
}

#[derive(Default)]
struct Block {
    chunk: Option<Chunk>,
    // cold ink was skipped inside the retained groups. revisit it on scroll.
    clipped: bool,
    // only long rows clipped horizontally need a pen table. retire
    // their positions with the corresponding visible block.
    rows: Vec<Fragments>,
}

#[derive(Default)]
struct Fragments {
    glyphs: Range<u32>,
    pens: Pens,
    history: Option<Vec<Pens>>,
}

/// a group whose ink can reach the clip from outside its usual span.
#[derive(Debug, PartialEq)]
struct Displaced {
    number: usize,
    ink: Ink,
}

/// possible pens after expanding the clip for bearings and rounding.
struct InkClip {
    x: Range<f32>,
    y: Range<f32>,
}

/// a single mark must reach the viewport on both axes. keep its
/// coordinates together without allocating for a lone pair.
#[derive(Debug, PartialEq)]
enum Ink {
    Pair(Point, Point),
    Many(Vec<Point>),
}

impl Displaced {
    fn collect(
        number: usize,
        mut positions: impl Iterator<Item = Point>,
        previous: Option<&mut Self>,
    ) -> Option<Self> {
        let a = positions.next()?;
        let b = positions.next().unwrap_or(a);
        let ink = if let Some(c) = positions.next() {
            // a fractional scroll may revisit this group before its pen
            // converges. keep the allocation across those refreshes.
            let mut points = match previous.map(|d| &mut d.ink) {
                Some(Ink::Many(v)) => std::mem::take(v),
                _ => Vec::new(),
            };
            points.clear();
            points.reserve(3 + positions.size_hint().1.unwrap_or(0).min(BLOCK_GLYPHS));
            points.extend([a, b, c]);
            for p in positions {
                if points.last() != Some(&p) {
                    points.push(p);
                }
            }
            points.sort_unstable_by(|a, b| a.x.total_cmp(&b.x).then_with(|| a.y.total_cmp(&b.y)));
            points.dedup();
            Ink::Many(points)
        } else {
            Ink::Pair(a, b)
        };
        Some(Self { number, ink })
    }

    fn touches(&self, clip: &InkClip) -> bool {
        let inside_y = |p: &Point| p.y >= clip.y.start && p.y <= clip.y.end;
        match &self.ink {
            Ink::Pair(a, b) => {
                let inside = |p: &Point| p.x >= clip.x.start && p.x <= clip.x.end && inside_y(p);
                inside(a) || inside(b)
            }
            Ink::Many(points) => {
                let first = points.partition_point(|p| p.x < clip.x.start);
                points[first..]
                    .iter()
                    .take_while(|p| p.x <= clip.x.end)
                    .any(inside_y)
            }
        }
    }
}

/// merge the ordinary range with displaced groups in document order.
/// a distant mark does not pull all the intervening groups into paint.
fn groups<'a>(
    range: Range<usize>,
    displaced: &'a [Displaced],
    clip: &'a InkClip,
) -> impl Iterator<Item = usize> + 'a {
    let before = displaced.partition_point(|d| d.number < range.start);
    let after = displaced.partition_point(|d| d.number < range.end);
    let touches = move |d: &Displaced| d.touches(clip).then_some(d.number);
    displaced[..before]
        .iter()
        .filter_map(touches)
        .chain(range)
        .chain(displaced[after..].iter().filter_map(touches))
}

#[derive(Default, Debug, PartialEq)]
struct Pens {
    x: Vec<f32>,
    displaced: Vec<Displaced>,
    // only backwards advances need explicit bounds on ordinary pen travel.
    spans: Vec<(f32, f32)>,
    // a field has one style unless composition introduces run edges.
    // keep the exact pen at each change, relative to the line's glyphs.
    changes: Vec<(usize, f32)>,
    end: f32,
}

impl Pens {
    fn clear(&mut self) {
        self.x.clear();
        self.displaced.clear();
        self.spans.clear();
        self.changes.clear();
    }

    /// a small change in the initial pen often disappears once the
    /// advances round at a larger magnitude. each group's bounds are
    /// local, so an identical checkpoint implies an identical suffix.
    fn refresh(&mut self, glyphs: &[ShapedGlyph], start: f32, ordered: bool) -> usize {
        if self.x.is_empty() {
            self.x.reserve(glyphs.len().div_ceil(BLOCK_GLYPHS));
            if !ordered {
                self.spans.reserve(glyphs.len().div_ceil(BLOCK_GLYPHS));
            }
        }
        let mut pen = start;
        let mut extra = 0;
        let mut run = glyphs[0].run;
        let mut changes = 0;
        let mut shifted = [Point::default(); BLOCK_GLYPHS];
        for (i, group) in glyphs.chunks(BLOCK_GLYPHS).enumerate() {
            let x = pen;
            if let Some(old) = self.x.get_mut(i) {
                if old.to_bits() == pen.to_bits() {
                    return i;
                }
                *old = pen;
            } else {
                self.x.push(pen);
            }
            let (mut min, mut max) = (x, x);
            let mut count = 0;
            for (j, glyph) in group.iter().enumerate() {
                if glyph.run != run {
                    run = glyph.run;
                    if let Some(edge) = self.changes.get_mut(changes) {
                        edge.1 = pen;
                    } else {
                        self.changes.push((i * BLOCK_GLYPHS + j, pen));
                    }
                    changes += 1;
                }
                if glyph.x_offset != 0.0 {
                    shifted[count] = Point::new(pen + glyph.x_offset, glyph.y_offset);
                    count += 1;
                }
                pen += glyph.advance;
                if !ordered {
                    min = min.min(pen);
                    max = max.max(pen);
                }
            }
            if ordered {
                max = pen;
            } else if let Some(span) = self.spans.get_mut(i) {
                *span = (min, max);
            } else {
                self.spans.push((min, max));
            }
            let outside = shifted[..count]
                .iter()
                .copied()
                .filter(|p| p.x < min || p.x > max);
            let old = self.displaced.get_mut(extra).filter(|d| d.number == i);
            let present = old.is_some();
            if let Some(bounds) = Displaced::collect(i, outside, old) {
                if present {
                    self.displaced[extra] = bounds;
                } else {
                    self.displaced.insert(extra, bounds);
                }
                extra += 1;
            } else if present {
                self.displaced.remove(extra);
            }
        }
        self.end = pen;
        self.x.len()
    }
}

impl Fragments {
    /// small changes normally converge within a short prefix. if the
    /// difference survives more than 128 groups, remember recent exact
    /// origins so a one-pixel oscillation cannot replay the entire line.
    /// near a power of two, snapping the label and slot separately can
    /// produce several distinct origins within the same viewport.
    fn refresh(&mut self, glyphs: &[ShapedGlyph], start: f32, ordered: bool) -> usize {
        const ORIGINS: usize = 8;
        let exact = |p: &Pens| p.x.first().is_some_and(|x| x.to_bits() == start.to_bits());
        if exact(&self.pens) {
            return 0;
        }
        if let Some(history) = &mut self.history {
            let next = if let Some(index) = history.iter().position(exact) {
                history.remove(index)
            } else if history.len() == ORIGINS - 1 {
                let mut oldest = history.remove(0);
                oldest.clear();
                oldest
            } else {
                Pens::default()
            };
            history.push(std::mem::replace(&mut self.pens, next));
        }
        let moving = !self.pens.x.is_empty();
        let count = self.pens.refresh(glyphs, start, ordered);
        if moving && count > 128 {
            self.history = Some(Vec::new());
        }
        count
    }

    /// paint and hit testing have different starting pens. preserve the
    /// exact sum from the chunk's origin so resuming the glyph loop does
    /// not change its rounding or subpixel phase far along a line.
    fn split(
        &mut self,
        shaped: &Shaped,
        line: &Line,
        x: f32,
        clip: &InkClip,
        reuse: bool,
        parts: &mut Vec<LineFragment>,
    ) {
        if !reuse || self.glyphs != line.glyphs {
            self.glyphs = line.glyphs.clone();
            self.pens.clear();
            self.history = None;
        }
        let ordered = shaped.left_overhang().is_finite();
        let glyphs = &shaped.glyphs()[line.glyphs.start as usize..line.glyphs.end as usize];
        self.refresh(glyphs, x + line.left, ordered);
        let pens = &self.pens.x;
        let range = if ordered {
            let first = pens
                .partition_point(|&pen| pen < clip.x.start)
                .saturating_sub(2);
            let end = pens.partition_point(|&pen| pen <= clip.x.end) + 1;
            first..end.min(pens.len())
        } else {
            // for backwards advances, keep the contiguous range covering
            // all visible pens so a decoration can double back too.
            let spans = &self.pens.spans;
            let visible = |&(min, max): &(f32, f32)| max >= clip.x.start && min <= clip.x.end;
            let first = spans.iter().position(visible).unwrap_or(0);
            first..spans.iter().rposition(visible).map_or(0, |last| last + 1)
        };
        let first_part = parts.len();
        // a rewrap can move this line without changing its pens.
        let relative = InkClip {
            x: clip.x.clone(),
            y: clip.y.start - line.baseline..clip.y.end - line.baseline,
        };
        for number in groups(range, &self.pens.displaced, &relative) {
            let lo = line.glyphs.start + u32::try_from(number * BLOCK_GLYPHS).unwrap();
            let hi = lo
                .saturating_add(u32::try_from(BLOCK_GLYPHS).unwrap())
                .min(line.glyphs.end);
            let changes = &self.pens.changes;
            let after = changes.partition_point(|&(at, _)| at < (hi - line.glyphs.start) as usize);
            let run_end = changes.get(after).map_or(self.pens.end, |edge| edge.1);
            if let Some(previous) = parts[first_part..].last_mut()
                && previous.glyphs.end == lo
            {
                previous.glyphs.end = hi;
                previous.run_end = run_end;
                continue;
            }
            let first = changes.partition_point(|&(at, _)| at <= number * BLOCK_GLYPHS);
            let run_start = changes[..first].last().map_or(pens[0], |edge| edge.1);
            parts.push(LineFragment {
                glyphs: lo..hi,
                pen: pens[number],
                run_start,
                run_end,
            });
        }
    }
}

impl Paragraph {
    /// allow neighboring blocks only for a paragraph already in view.
    /// otherwise even one extra block per paragraph can span the field.
    fn fit(
        &mut self,
        shaped: &Arc<Shaped>,
        lines: &Arc<Lines>,
        regular: Range<usize>,
        all: Range<usize>,
        clip: &InkClip,
        x: f32,
    ) {
        let rows = &lines.lines;
        if !self.layout.as_ref().is_some_and(|old| {
            Arc::ptr_eq(shaped, &old.shaped)
                && Arc::ptr_eq(lines, &old.lines)
                && old.origin.x.to_bits() == x.to_bits()
        }) {
            self.vertical.clear();
        }
        let range = if !regular.is_empty() && all.len() <= regular.len() + 2 {
            all
        } else {
            if self.vertical.is_empty() {
                for (number, block) in rows.chunks(BLOCK_LINES).enumerate() {
                    let positions = block.iter().flat_map(|line| {
                        let range = line.glyphs.start as usize..line.glyphs.end as usize;
                        let mut pen = x + line.left;
                        shaped.glyphs()[range].iter().filter_map(move |g| {
                            let at = pen;
                            pen += g.advance;
                            (g.y_offset != 0.0)
                                .then(|| Point::new(at + g.x_offset, line.baseline + g.y_offset))
                        })
                    });
                    if let Some(ink) = Displaced::collect(number, positions, None) {
                        self.vertical.push(ink);
                    }
                }
            }
            regular
        };
        let mut kept = 0;
        for number in groups(range, &self.vertical, clip) {
            while self.blocks.get(kept).is_some_and(|b| b.0 < number) {
                self.blocks.remove(kept);
            }
            if self.blocks.get(kept).is_none_or(|b| b.0 != number) {
                self.blocks.insert(kept, (number, Block::default()));
            }
            kept += 1;
        }
        self.blocks.truncate(kept);
    }
}

struct Layout {
    cropped: bool,
    parts: Vec<LineFragment>,
    clip: InkClip,
    viewport: Rect,
    origin: Point,
    scale: f32,
    shaped: Arc<Shaped>,
    lines: Arc<Lines>,
}

impl Layout {
    fn split(&mut self, number: usize, block: &mut Block, old: Option<&Self>) {
        if !self.cropped {
            block.rows.clear();
            return;
        }
        let reuse = old.is_some_and(|old| Arc::ptr_eq(&self.shaped, &old.shaped));
        let mut count = 0;
        for line in &self.lines.lines[self.range(number)] {
            if line.glyphs.len() <= BLOCK_GLYPHS {
                continue;
            }
            if count == block.rows.len() {
                block.rows.push(Fragments::default());
            }
            block.rows[count].split(
                &self.shaped,
                line,
                self.origin.x,
                &self.clip,
                reuse,
                &mut self.parts,
            );
            count += 1;
        }
        block.rows.truncate(count);
    }

    /// fragments are ordered by global glyph index, even across rows.
    fn parts(&self, lines: &[Line]) -> &[LineFragment] {
        let first = lines[0].glyphs.start;
        let end = lines[lines.len() - 1].glyphs.end;
        let start = self.parts.partition_point(|part| part.glyphs.start < first);
        let end = self.parts.partition_point(|part| part.glyphs.start < end);
        &self.parts[start..end]
    }

    fn paint_end(&self, line: &Line) -> u32 {
        if line.glyphs.len() <= BLOCK_GLYPHS {
            return line.glyphs.end;
        }
        let mut pen = self.origin.x + line.left;
        let start = line.glyphs.start as usize;
        let glyphs = &self.shaped.glyphs()[start..line.glyphs.end as usize];
        for (i, group) in glyphs.chunks(BLOCK_GLYPHS).enumerate() {
            if pen - self.shaped.left_overhang() > self.clip.x.end {
                return u32::try_from(start + i * BLOCK_GLYPHS).unwrap();
            }
            for g in group {
                pen += g.advance;
            }
        }
        line.glyphs.end
    }

    fn range(&self, number: usize) -> Range<usize> {
        let start = number * BLOCK_LINES;
        start..(start + BLOCK_LINES).min(self.lines.lines.len())
    }

    #[allow(clippy::float_cmp)] // compare actual placement inputs exactly
    fn matches(&self, old: &Self, number: usize) -> bool {
        let block = &self.lines.lines[self.range(number)];
        let previous = &old.lines.lines[old.range(number)];
        if self.scale.to_bits() != old.scale.to_bits()
            || self.origin.x != old.origin.x
            || self.cropped != old.cropped
            || (self.cropped && self.parts(block) != old.parts(previous))
        {
            return false;
        }
        // fractional scroll can change the subtraction but leave every
        // baseline (and, for backgrounds, top) exactly where it was.
        if self.origin.y != old.origin.y {
            let background = self.shaped.style(0).background.is_some();
            let same = |y: f32| self.origin.y + y == old.origin.y + y;
            if block
                .iter()
                .any(|line| !same(line.baseline) || (background && !same(line.top)))
            {
                return false;
            }
        }
        if (self.cropped || self.clip.x == old.clip.x)
            && Arc::ptr_eq(&self.lines, &old.lines)
            && Arc::ptr_eq(&self.shaped, &old.shaped)
        {
            return true;
        }
        // after a rewrap or edit compare just the inputs to text_lines.
        if block != previous {
            return false;
        }
        let mut run = None;
        let mut same = |glyphs: Range<u32>| {
            let range = glyphs.start as usize..glyphs.end as usize;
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
            true
        };
        block.iter().all(|line| {
            if self.cropped && line.glyphs.len() > BLOCK_GLYPHS {
                self.parts(std::slice::from_ref(line))
                    .iter()
                    .all(|part| same(part.glyphs.clone()))
            } else {
                let end = self.paint_end(line);
                end == old.paint_end(line) && same(line.glyphs.start..end)
            }
        })
    }

    fn build(
        &self,
        number: usize,
        builder: &mut ChunkBuilder,
        env: &PaintEnv,
        size: Size,
        remaining: &mut usize,
    ) -> Result<(Chunk, bool), GlyphMiss> {
        let block = &self.lines.lines[self.range(number)];
        let scale = Scale(self.scale);
        let complete = if block.iter().all(|line| line.glyphs.len() <= BLOCK_GLYPHS) {
            builder.try_text_block_device_clip(
                self.origin,
                &self.shaped,
                [PaintLines::Whole(block)],
                env.shaper,
                env.atlas,
                scale,
                remaining,
                Some(self.viewport),
            )?
        } else {
            let rows = block.iter().map(|line| {
                if self.cropped && line.glyphs.len() > BLOCK_GLYPHS {
                    PaintLines::Fragments(line, self.parts(std::slice::from_ref(line)))
                } else {
                    PaintLines::Prefix(line, self.paint_end(line))
                }
            });
            builder.try_text_block_device_clip(
                self.origin,
                &self.shaped,
                rows,
                env.shaper,
                env.atlas,
                scale,
                remaining,
                Some(self.viewport),
            )?
        };
        Ok((builder.finish(size, env.arena), complete))
    }
}

#[cfg(test)]
mod tests {
    use ev_draw::text::{FontId, ShapedGlyph};

    use super::{Fragments, Pens};

    #[test]
    fn revisiting_a_nonconverging_origin_replays_no_glyph_groups() {
        let glyph = ShapedGlyph {
            glyph: 0,
            font: FontId(0),
            cluster: 0,
            advance: 6.0,
            x_offset: 0.0,
            y_offset: 0.0,
            run: 0,
        };
        let mut glyphs = vec![glyph; 65_536];
        glyphs[30_000].run = 1;
        glyphs[40_000].x_offset = -240_001.0;
        let mut row = Fragments::default();
        // at 1.5x, scroll offsets 6_289_955 and 6_289_956 give starting
        // pens -0.5 and 0.0. the difference survives every advance.
        let starts = [0.0, -0.5, 0.5, -1.0, 1.0, 1.5, -1.5, -2.0];
        for round in 0..3 {
            for start in starts {
                let groups = row.refresh(&glyphs, start, true);
                if round == 2 {
                    assert_eq!(groups, 0, "starting at {start}");
                }
                let mut fresh = Pens::default();
                fresh.refresh(&glyphs, start, true);
                assert_eq!(row.pens, fresh);
            }
        }
        // a ninth origin evicts the least recently used table.
        assert!(row.refresh(&glyphs, 2.0, true) > 0);
        assert_eq!(row.refresh(&glyphs, -2.0, true), 0);
        assert!(row.refresh(&glyphs, 0.0, true) > 0);
    }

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
            // run edges before and after convergence must keep their
            // original pens, just like displaced glyphs.
            glyphs[0].run = 1;
            glyphs[1].x_offset = 10_000.0;
            glyphs[2].x_offset = -20_000.0;
            glyphs[3].x_offset = 30_000.0;
            glyphs[len - 1].run = 2;
            glyphs[len - 1].x_offset = -10_000_000.0;
            let mut pens = Pens::default();
            pens.refresh(&glyphs, 0.0, true);
            assert_eq!(pens.refresh(&glyphs, 0.0, true), 0);
            for start in [-1.0 / 256.0, 0.0] {
                let changed = pens.refresh(&glyphs, start, true);
                assert!(changed < 100, "{changed} groups for {len} glyphs");
                let mut fresh = Pens::default();
                fresh.refresh(&glyphs, start, true);
                assert_eq!(pens, fresh);
            }
        }
    }
}
