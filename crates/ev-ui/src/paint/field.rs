//! a field owns all layout and input geometry. its paint cache holds just
//! the contiguous run of line blocks intersecting the last viewport.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::Arc;

use ev_draw::atlas::GlyphMiss;
use ev_draw::chunk::{Chunk, ChunkBuilder};
use ev_draw::frame::{Frame, SlotId};
use ev_draw::geom::{Point, Scale, Size};
use ev_draw::text::{Line, Lines, Shaped};

use super::{PaintEnv, Painter};
use crate::node::{NONE, Table, Unit};
use crate::text_field::{BLOCK_LINES, nearby_lines};

/// the viewport contains only paragraph labels and empty spacers.
fn labels<'a>(table: &'a Table, unit: &Unit) -> impl Iterator<Item = usize> + 'a {
    let root = unit.root as usize;
    (root + 1..table.end(root)).filter(|&i| table.decl[i].label != NONE)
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
            // the field uses one font size. when line boxes are shorter
            // than an em, glyphs can overhang by more than a whole line.
            let bleed = shaped.glyphs().first().map_or(0.0, |g| {
                let style = shaped.style(g.run);
                (style.size - style.line_height).max(0.0)
            });
            let (up, down) = shaped.y_offsets();
            let visible = nearby_lines(
                &lines.lines,
                top - bleed - down..top + unit.clip.h + bleed - up,
            );
            let range = visible.start / BLOCK_LINES..visible.end.div_ceil(BLOCK_LINES);
            let retained = self.paragraphs.entry(t.decl[i].id).or_default();
            retained.seen = self.epoch;
            retained.fit(range.clone());
            let left = unit.clip.x - x;
            let layout = Layout {
                fragment: match lines.lines.as_slice() {
                    [line] => line.visible_glyphs(shaped, left..left + unit.clip.w),
                    _ => None,
                },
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
                match layout.build(
                    number,
                    &mut self.builder,
                    env,
                    size,
                    &mut self.glyphs.remaining,
                ) {
                    Ok(chunk) => {
                        self.rebuilt += 1;
                        self.emitted += chunk.instance_count();
                        *slot = Some(chunk);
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
            for chunk in self.paragraphs[&t.decl[i].id].blocks.iter().flatten() {
                frame.draw(chunk, slot);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Paragraph {
    pub(super) seen: u64,
    layout: Option<Layout>,
    first: usize,
    blocks: VecDeque<Option<Chunk>>,
}

impl Paragraph {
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

    fn matches(&self, old: &Self, number: usize) -> bool {
        if self.scale.to_bits() != old.scale.to_bits()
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
    ) -> Result<Chunk, GlyphMiss> {
        builder.try_text_lines(
            self.origin,
            &self.shaped,
            self.block(number),
            env.shaper,
            env.atlas,
            Scale(self.scale),
            remaining,
        )?;
        Ok(builder.finish(size, env.arena))
    }
}
