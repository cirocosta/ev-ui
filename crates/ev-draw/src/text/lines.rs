//! Line breaking for a width, and hit testing on the result.

mod cursor;
mod indexed;

pub use cursor::WrapCursor;
pub use indexed::{IndexedLines, IndexedWrapCursor};

use std::ops::Range;

use super::positions::{LineIndex, Lookup};
use super::shaped::{BREAK_AFTER, JOINED, Paragraph, SPACE, SPLIT};
use super::{Shaped, ShapedGlyph};
use crate::geom::{Point, Rect, Size};

/// Pen positions that fit within this much of the limit still fit; it
/// absorbs the rounding of summed advances.
const EPSILON: f32 = 1e-3;
/// The width of a caret rectangle, in logical pixels.
const CARET_WIDTH: f32 = 1.0;

/// Which side of a soft wrap a byte index sits on. A wrapped line ends
/// where the next begins, so that index is both the end of the upper line
/// and the start of the lower; the caret needs to know which.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Affinity {
    /// The end of the line before the index.
    Upstream,
    /// The start of the line after the index.
    #[default]
    Downstream,
}

/// How a block of text sits in a width, line by line.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Align {
    /// At the left edge.
    #[default]
    Start,
    Center,
    /// At the right edge.
    End,
}

/// One laid out line. Positions are relative to the text's origin.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// Indices into [`Shaped::glyphs`].
    pub glyphs: Range<u32>,
    /// The line's bytes, including spaces that hang at its end; the next
    /// line starts where this one ends, except across a newline.
    pub bytes: Range<u32>,
    /// Without the spaces that hang at the end.
    pub width: f32,
    /// Where the line starts, from the origin: 0 until [`Lines::align`]
    /// moves it. Hit testing, carets and selections all follow it.
    pub left: f32,
    pub top: f32,
    pub baseline: f32,
    pub height: f32,
}

impl Line {
    /// the part of [`Lines::selection`] on this line, in text coordinates.
    /// the line must come from the supplied shaping.
    pub fn selection(&self, shaped: &Shaped, range: Range<u32>) -> Option<Rect> {
        self.selection_with(shaped, range, Lookup::default())
    }

    fn selection_with(
        &self,
        shaped: &Shaped,
        range: Range<u32>,
        positions: Lookup<'_>,
    ) -> Option<Rect> {
        let end = range.end.min(shaped.len());
        if range.start >= end || self.bytes.start >= end {
            return None;
        }
        let lo = range.start.max(self.bytes.start);
        let hi = end.min(self.bytes.end);
        let empty_line_inside = self.bytes.is_empty() && range.start <= self.bytes.start;
        if lo >= hi && !empty_line_inside {
            return None;
        }
        let x0 = x_at(shaped, self, lo, positions);
        let x1 = x_at(shaped, self, hi, positions);
        Some(Rect::new(self.left + x0, self.top, x1 - x0, self.height))
    }

    /// The grapheme under `x`, clamped to this visual line. Word and line
    /// selection need the character hit, even in the last half of its glyph.
    #[allow(clippy::cast_precision_loss)] // a ligature covers a handful of graphemes
    pub fn grapheme_at(&self, shaped: &Shaped, x: f32) -> u32 {
        let (units, start) = Units::near(shaped, self, Lookup::default(), |pen, _| pen <= x);
        let mut pen = self.left + start;
        let mut last = self.bytes.start;
        for unit in units {
            let right = pen + unit.advance;
            let bounds = unit.bounds(shaped);
            if x < right {
                let width = unit.advance / (bounds.len() + 1) as f32;
                let crossed = bounds
                    .iter()
                    .enumerate()
                    .take_while(|(k, _)| x >= pen + (*k + 1) as f32 * width)
                    .last();
                return crossed.map_or(unit.start, |(_, &byte)| byte);
            }
            last = bounds.last().copied().unwrap_or(unit.start);
            pen = right;
        }
        last
    }
}

/// The lines of a text for one width. Keep one and pass it to
/// [`Shaped::wrap`] again: its buffer is reused.
#[derive(Clone, Debug, Default)]
pub struct Lines {
    pub lines: Vec<Line>,
    pub size: Size,
}

impl Shaped {
    /// Breaks into lines for `width` (`None` does not wrap). Lines break
    /// after whitespace (not no-break spaces) and after `'-'` and U+200B,
    /// between CJK characters, and inside a word only when the word alone
    /// is wider than `width`, never inside a cluster. Spaces at a
    /// line's end hang: they do not count against the width. Each line in
    /// a nonempty paragraph holds at least one whole unit, even when the
    /// unit alone exceeds `width`.
    pub fn wrap(&self, width: Option<f32>, into: &mut Lines) {
        self.wrap_with(width, into, None);
    }

    pub(super) fn wrap_with(
        &self,
        width: Option<f32>,
        into: &mut Lines,
        mut positions: Option<&mut LineIndex>,
    ) {
        into.lines.clear();
        let limit = width.unwrap_or(f32::INFINITY);
        into.lines.reserve(self.line_estimate(limit));
        let mut top = 0.0f32;
        let mut widest = 0.0f32;
        for p in &self.paragraphs {
            self.wrap_paragraph(
                p,
                limit,
                &mut top,
                &mut into.lines,
                positions.as_deref_mut(),
            );
        }
        for line in &into.lines {
            widest = widest.max(line.width);
        }
        into.size = Size::new(widest, top);
    }

    /// About how many lines `limit` makes, so that the buffer of a fresh
    /// `Lines` grows once and not at every doubling. A hint, never a
    /// bound.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // a hint, clamped
    fn line_estimate(&self, limit: f32) -> usize {
        let paragraphs = self.paragraphs.len();
        if !limit.is_finite() {
            return paragraphs;
        }
        let total = if paragraphs == 1 {
            self.width()
        } else {
            self.glyphs.iter().map(|g| g.advance).sum()
        };
        let lines = (total / limit.max(1.0)).ceil().clamp(0.0, 65536.0) as usize;
        // lines break early at words, so they hold less than the limit.
        // each paragraph gets one line, even when empty. every extra
        // line needs another glyph after the first in that paragraph.
        let extra = (lines + lines / 3 + 1).min(self.glyphs.len().saturating_sub(1));
        paragraphs + extra
    }

    fn wrap_paragraph(
        &self,
        p: &Paragraph,
        limit: f32,
        top: &mut f32,
        out: &mut Vec<Line>,
        mut positions: Option<&mut LineIndex>,
    ) {
        let (first, end) = (p.glyphs.start as usize, p.glyphs.end as usize);
        if first == end {
            out.push(self.empty_line(p, *top));
            *top += out.last().map_or(0.0, |l| l.height);
            return;
        }
        let mut scan = Scan::new(first);
        loop {
            let next = scan.find_break(self, limit, end).unwrap_or(end);
            let mut metrics = Metrics::default();
            metrics.include(
                self,
                scan.start..next,
                scan.start..next,
                positions.as_deref_mut(),
            );
            let line = metrics.line(self, p, scan.start..next, *top);
            *top += line.height;
            out.push(line);
            if next == end {
                break;
            }
            scan.restart(next);
            scan.replay(self, next..scan.at);
        }
    }

    /// A line for a paragraph without glyphs: as tall as the run at its
    /// offset, or the first run.
    fn empty_line(&self, p: &Paragraph, top: f32) -> Line {
        let at = p.bytes.start;
        // runs are in order, so the last one that starts at or before `at`
        let run = match self.runs.partition_point(|r| r.start <= at) {
            0 => self.runs.first(),
            n => self.runs.get(n - 1),
        };
        let (height, ascent, descent) = run.map_or((0.0, 0.0, 0.0), |r| {
            (r.style.line_height, r.ascent, r.descent)
        });
        Line {
            glyphs: p.glyphs.clone(),
            bytes: p.bytes.clone(),
            width: 0.0,
            left: 0.0,
            top,
            baseline: top + (height - (ascent + descent)) / 2.0 + ascent,
            height,
        }
    }
}

/// the state needed to find the next soft break, including when a
/// slice ends inside a word or joined unit.
struct Scan {
    start: usize,
    at: usize,
    unit: usize,
    pen: f32,
    opening: Option<usize>,
}

impl Scan {
    fn new(start: usize) -> Self {
        Self {
            start,
            at: start,
            unit: start,
            pen: 0.0,
            opening: None,
        }
    }

    /// stop before examining glyph `end`. a break leaves the overflowing
    /// glyph to be examined again on the next line.
    #[inline]
    fn find_break(&mut self, shaped: &Shaped, limit: f32, end: usize) -> Option<usize> {
        while self.at < end {
            let advance = shaped.glyphs[self.at].advance;
            let flags = shaped.flags[self.at];
            if flags & JOINED == 0 {
                self.unit = self.at;
            }
            if flags & SPACE == 0 && self.at > self.start && self.pen + advance > limit + EPSILON {
                if let Some(next) = self.opening {
                    return Some(next);
                }
                // the word alone is too wide. only split between units.
                if self.unit > self.start {
                    return Some(self.unit);
                }
            }
            self.pen += advance;
            self.at += 1;
            if flags & BREAK_AFTER != 0 {
                self.opening = Some(self.at);
            }
        }
        None
    }

    fn restart(&mut self, start: usize) {
        self.start = start;
        self.pen = 0.0;
        self.opening = None;
    }

    /// after a break at an earlier opportunity, replay advances in
    /// order from zero. subtraction or summing chunks changes rounding.
    #[inline]
    fn replay(&mut self, shaped: &Shaped, range: Range<usize>) {
        for glyph in &shaped.glyphs[range] {
            self.pen += glyph.advance;
        }
    }
}

#[derive(Default)]
struct Metrics {
    full: f32,
    hanging: f32,
    height: f32,
    ascent: f32,
    descent: f32,
}

impl Metrics {
    #[inline]
    fn include(
        &mut self,
        shaped: &Shaped,
        line: Range<usize>,
        part: Range<usize>,
        positions: Option<&mut LineIndex>,
    ) {
        if LineIndex::long(line.len())
            && let Some(index) = positions
        {
            index.record(line, part.clone(), |table| {
                self.measure(shaped, part, |i, g, flags| table.include(i, g, flags));
            });
        } else {
            self.measure(shaped, part, |_, _, _| {});
        }
    }

    #[inline]
    fn measure(
        &mut self,
        shaped: &Shaped,
        range: Range<usize>,
        mut record: impl FnMut(usize, &ShapedGlyph, u8),
    ) {
        let mut last_run = None;
        let glyphs = &shaped.glyphs[range.clone()];
        let first = range.start;
        for (i, (g, flags)) in glyphs.iter().zip(&shaped.flags[range]).enumerate() {
            record(first + i, g, *flags);
            self.full += g.advance;
            self.hanging = if flags & SPACE != 0 {
                self.hanging + g.advance
            } else {
                0.0
            };
            if last_run != Some(g.run) {
                last_run = Some(g.run);
                let run = &shaped.runs[usize::from(g.run)];
                self.height = self.height.max(run.style.line_height);
                self.ascent = self.ascent.max(run.ascent);
                self.descent = self.descent.max(run.descent);
            }
        }
    }

    #[allow(clippy::cast_possible_truncation)] // glyph indices fit u32 by construction
    fn line(&self, shaped: &Shaped, p: &Paragraph, range: Range<usize>, top: f32) -> Line {
        let bytes_end = shaped
            .glyphs
            .get(range.end)
            .filter(|_| range.end < p.glyphs.end as usize)
            .map_or(p.bytes.end, |g| g.cluster);
        Line {
            glyphs: range.start as u32..range.end as u32,
            bytes: shaped.glyphs[range.start].cluster..bytes_end,
            width: self.full - self.hanging,
            left: 0.0,
            top,
            baseline: top + (self.height - (self.ascent + self.descent)) / 2.0 + self.ascent,
            height: self.height,
        }
    }
}

impl Lines {
    /// Moves every line within `width` (a block's width, usually the one
    /// the text wrapped to): `Start` at 0, `Center` halfway, `End` flush
    /// right. A line wider than `width` stays at 0. The next
    /// [`Shaped::wrap`] starts over from `Start`, so align after wrapping.
    /// `size` keeps the text's own extent.
    pub fn align(&mut self, align: Align, width: f32) {
        let share = match align {
            Align::Start => 0.0,
            Align::Center => 0.5,
            Align::End => 1.0,
        };
        for line in &mut self.lines {
            line.left = ((width - line.width) * share).max(0.0);
        }
    }

    /// The byte index nearest to `point` (relative to the text's origin),
    /// for clicks and selection, with the side of a soft wrap it belongs
    /// to. The index is always a cluster boundary (inside a ligature, a
    /// grapheme boundary). Above or below the text it clamps to the first
    /// or last line. Past the end of a line that wrapped, the index is the
    /// line's end, which is also the next line's start, so the affinity is
    /// [`Affinity::Upstream`]: pass it to [`Lines::caret`] and the caret
    /// stays at the end of the line that was clicked. When the line ends
    /// with hanging spaces, the index is where they start instead, and
    /// the affinity is downstream.
    pub fn index_at(&self, shaped: &Shaped, point: Point) -> (u32, Affinity) {
        self.index_at_with(shaped, point, &LineIndex::default())
    }

    #[allow(clippy::cast_precision_loss)] // a ligature covers a handful of graphemes
    fn index_at_with(
        &self,
        shaped: &Shaped,
        point: Point,
        positions: &LineIndex,
    ) -> (u32, Affinity) {
        let Some(last) = self.lines.len().checked_sub(1) else {
            return (0, Affinity::Downstream);
        };
        let at = self
            .lines
            .partition_point(|l| l.top + l.height <= point.y)
            .min(last);
        let line = &self.lines[at];
        let lookup = positions.lookup(line);
        let (units, start) = Units::near(shaped, line, lookup, |pen, _| pen <= point.x);
        let mut x = line.left + start;
        // the checkpoint may already be inside the trailing spaces.
        let mut hanging = lookup.hanging;
        for unit in units {
            // a ligature has a stop at each grapheme cluster it covers,
            // spaced evenly; stop `k` owns the points up to the midpoint
            // to stop `k + 1`
            let bounds = unit.bounds(shaped);
            let n = bounds.len() + 1;
            for k in 0..n {
                let upper = x + unit.advance * (2 * k + 1) as f32 / (2 * n) as f32;
                if point.x < upper {
                    let index = if k == 0 { unit.start } else { bounds[k - 1] };
                    return (index, Affinity::Downstream);
                }
            }
            x += unit.advance;
            if shaped.flags[unit.first] & SPACE == 0 {
                hanging = None;
            } else {
                hanging.get_or_insert(unit.start);
            }
        }
        let wrapped = self
            .lines
            .get(at + 1)
            .is_some_and(|next| next.bytes.start == line.bytes.end);
        match (wrapped, hanging) {
            (true, Some(start)) => (start, Affinity::Downstream),
            (true, None) => (line.bytes.end, Affinity::Upstream),
            (false, _) => (line.bytes.end, Affinity::Downstream),
        }
    }

    /// The caret rectangle before byte `index`. An index inside a cluster
    /// snaps to the cluster's start. At a soft wrap, where one index ends
    /// a line and starts the next, `affinity` picks the line:
    /// [`Affinity::Downstream`] the start of the next line,
    /// [`Affinity::Upstream`] the end of the upper one, which stops at
    /// the line's width, before any hanging spaces.
    pub fn caret(&self, shaped: &Shaped, index: u32, affinity: Affinity) -> Rect {
        self.caret_with(shaped, index, affinity, &LineIndex::default())
    }

    fn caret_with(
        &self,
        shaped: &Shaped,
        index: u32,
        affinity: Affinity,
        positions: &LineIndex,
    ) -> Rect {
        let index = index.min(shaped.len());
        let mut at = self
            .lines
            .partition_point(|l| l.bytes.start <= index)
            .saturating_sub(1);
        let mut upstream = false;
        if affinity == Affinity::Upstream
            && at > 0
            && self.lines[at].bytes.start == index
            && self.lines[at - 1].bytes.end == index
        {
            at -= 1;
            upstream = true;
        }
        let Some(line) = self.lines.get(at) else {
            return Rect::new(0.0, 0.0, CARET_WIDTH, 0.0);
        };
        let x = x_at(shaped, line, index, positions.lookup(line));
        let x = if upstream { x.min(line.width) } else { x };
        Rect::new(line.left + x, line.top, CARET_WIDTH, line.height)
    }

    /// Replaces `out` with one rectangle per line that `range` touches.
    /// Rectangles are relative to the text's origin and cover hanging
    /// spaces when the range does. An empty line inside the range gets a
    /// zero-width rectangle. A range is bytes, so a soft wrap needs no
    /// affinity: a range that ends at a wrap point ends the upper line's
    /// rectangle and adds none below, and one that starts there starts on
    /// the lower line.
    pub fn selection(&self, shaped: &Shaped, range: Range<u32>, out: &mut Vec<Rect>) {
        out.clear();
        let range = range.start..range.end.min(shaped.len());
        if range.start >= range.end {
            return;
        }
        for line in &self.lines {
            if line.bytes.end < range.start {
                continue;
            }
            if line.bytes.start >= range.end {
                break;
            }
            if let Some(rect) = line.selection(shaped, range.clone()) {
                out.push(rect);
            }
        }
    }
}

/// A caret unit: glyphs that cannot be separated, because they share a
/// cluster or one starts inside a grapheme cluster of the other. Its text
/// runs from its first cluster to the next unit's first cluster.
struct Unit {
    /// Index of its first glyph.
    first: usize,
    start: u32,
    end: u32,
    advance: f32,
}

impl Unit {
    /// Byte offsets inside the unit that a caret may sit at (a ligature
    /// covering several grapheme clusters), after its start.
    fn bounds<'a>(&self, shaped: &'a Shaped) -> &'a [u32] {
        if shaped.flags[self.first] & SPLIT == 0 {
            return &[];
        }
        let at = u32::try_from(self.first).unwrap_or(u32::MAX);
        shaped
            .splits
            .binary_search_by_key(&at, |s| s.glyph)
            .map_or(&[][..], |i| &shaped.splits[i].bounds)
    }
}

/// The units of a line, in glyph order.
struct Units<'a> {
    shaped: &'a Shaped,
    next: usize,
    end: usize,
    bytes_end: u32,
}

impl<'a> Units<'a> {
    fn near(
        shaped: &'a Shaped,
        line: &Line,
        positions: Lookup<'_>,
        before: impl Fn(f32, u32) -> bool,
    ) -> (Self, f32) {
        let (next, x) = line
            .seek(shaped, positions, before)
            .unwrap_or((line.glyphs.start as usize, 0.0));
        let units = Self {
            shaped,
            next,
            end: line.glyphs.end as usize,
            bytes_end: line.bytes.end,
        };
        (units, x)
    }
}

impl Iterator for Units<'_> {
    type Item = Unit;

    fn next(&mut self) -> Option<Unit> {
        let first = self.next;
        if first >= self.end {
            return None;
        }
        let glyphs = &self.shaped.glyphs;
        let mut j = first + 1;
        while j < self.end && self.shaped.flags[j] & JOINED != 0 {
            j += 1;
        }
        self.next = j;
        let start = glyphs[first].cluster;
        // clusters do not increase in right-to-left text: keep the unit
        // empty then, so offsets stay ordered and nothing panics
        let end = if j < self.end {
            glyphs[j].cluster
        } else {
            self.bytes_end
        };
        Some(Unit {
            first,
            start,
            end: end.max(start),
            advance: glyphs[first..j].iter().map(|g| g.advance).sum(),
        })
    }
}

/// The pen x before byte `index` on `line`: the advance of every unit that
/// ends at or before it. Inside a ligature the caret sits at the grapheme
/// boundary at or before `index`, placed in proportion to the number of
/// grapheme clusters the ligature covers; inside any other unit it snaps
/// to the unit's start.
#[allow(clippy::cast_precision_loss)] // a ligature covers a handful of graphemes
fn x_at(shaped: &Shaped, line: &Line, index: u32, positions: Lookup<'_>) -> f32 {
    let (units, mut x) = Units::near(shaped, line, positions, |_, byte| byte <= index);
    for unit in units {
        if unit.end <= index {
            x += unit.advance;
            continue;
        }
        if unit.start < index {
            let bounds = unit.bounds(shaped);
            let before = bounds.iter().filter(|&&b| b <= index).count();
            x += unit.advance * before as f32 / (bounds.len() + 1) as f32;
        }
        break;
    }
    x
}
