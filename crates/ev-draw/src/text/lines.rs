//! Line breaking for a width, and hit testing on the result.

use std::ops::Range;

use super::Shaped;
use super::shaped::{BREAK_AFTER, JOINED, Paragraph, SPACE, SPLIT};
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
        let x0 = x_at(shaped, self, lo);
        let x1 = x_at(shaped, self, hi);
        Some(Rect::new(self.left + x0, self.top, x1 - x0, self.height))
    }

    /// The grapheme under `x`, clamped to this visual line. Word and line
    /// selection need the character hit, even in the last half of its glyph.
    #[allow(clippy::cast_precision_loss)] // a ligature covers a handful of graphemes
    pub fn grapheme_at(&self, shaped: &Shaped, x: f32) -> u32 {
        let (units, start) = Units::near(shaped, self, |pen, _| pen <= x);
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
    /// line's end hang: they do not count against the width. A line always
    /// has at least one glyph, however narrow `width` is.
    pub fn wrap(&self, width: Option<f32>, into: &mut Lines) {
        into.lines.clear();
        let limit = width.unwrap_or(f32::INFINITY);
        into.lines.reserve(self.line_estimate(limit));
        let mut top = 0.0f32;
        let mut widest = 0.0f32;
        for p in &self.paragraphs {
            self.wrap_paragraph(p, limit, &mut top, &mut into.lines);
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
        let total: f32 = self.glyphs.iter().map(|g| g.advance).sum();
        let lines = (total / limit.max(1.0)).ceil().clamp(0.0, 65536.0) as usize;
        // lines break early at words, so they hold less than the limit
        paragraphs + lines + lines / 3 + 1
    }

    fn wrap_paragraph(&self, p: &Paragraph, limit: f32, top: &mut f32, out: &mut Vec<Line>) {
        let (first, end) = (p.glyphs.start as usize, p.glyphs.end as usize);
        if first == end {
            out.push(self.empty_line(p, *top));
            *top += out.last().map_or(0.0, |l| l.height);
            return;
        }
        let mut start = first;
        let mut pen = 0.0f32;
        // the glyph that would start the next line if this one broke now
        let mut opening: Option<usize> = None;
        let mut i = first;
        while i < end {
            let advance = self.glyphs[i].advance;
            let flags = self.flags[i];
            if flags & SPACE == 0 && i > start && pen + advance > limit + EPSILON {
                let next = match opening {
                    Some(b) if b > start => Some(b),
                    // no opportunity: the word alone is too wide, so break
                    // inside it, but not inside a unit
                    _ => self.unit_start(start, i),
                };
                if let Some(next) = next {
                    self.push_line(p, start..next, top, out);
                    start = next;
                    pen = self.glyphs[start..i].iter().map(|g| g.advance).sum();
                    opening = None;
                    continue;
                }
                // the unit is the whole line so far: it overflows alone
            }
            pen += advance;
            if flags & BREAK_AFTER != 0 {
                opening = Some(i + 1);
            }
            i += 1;
        }
        self.push_line(p, start..end, top, out);
    }

    /// The start of the unit that holds glyph `i`, if a line starting at
    /// `start` may break there.
    fn unit_start(&self, start: usize, i: usize) -> Option<usize> {
        let mut j = i;
        while j > start && self.flags[j] & JOINED != 0 {
            j -= 1;
        }
        (j > start).then_some(j)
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

    #[allow(clippy::cast_possible_truncation)] // glyph indices fit u32 by construction
    fn push_line(&self, p: &Paragraph, range: Range<usize>, top: &mut f32, out: &mut Vec<Line>) {
        let glyphs = &self.glyphs[range.clone()];
        let mut full = 0.0f32;
        let mut hanging = 0.0f32;
        let (mut height, mut ascent, mut descent) = (0.0f32, 0.0f32, 0.0f32);
        let mut last_run = None;
        for (g, flags) in glyphs.iter().zip(&self.flags[range.clone()]) {
            full += g.advance;
            hanging = if flags & SPACE != 0 {
                hanging + g.advance
            } else {
                0.0
            };
            if last_run != Some(g.run) {
                last_run = Some(g.run);
                let run = &self.runs[usize::from(g.run)];
                height = height.max(run.style.line_height);
                ascent = ascent.max(run.ascent);
                descent = descent.max(run.descent);
            }
        }
        let bytes_end = self
            .glyphs
            .get(range.end)
            .filter(|_| range.end < p.glyphs.end as usize)
            .map_or(p.bytes.end, |g| g.cluster);
        out.push(Line {
            glyphs: range.start as u32..range.end as u32,
            bytes: glyphs[0].cluster..bytes_end,
            width: full - hanging,
            left: 0.0,
            top: *top,
            baseline: *top + (height - (ascent + descent)) / 2.0 + ascent,
            height,
        });
        *top += height;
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
    #[allow(clippy::cast_precision_loss)] // a ligature covers a handful of graphemes
    pub fn index_at(&self, shaped: &Shaped, point: Point) -> (u32, Affinity) {
        let Some(last) = self.lines.len().checked_sub(1) else {
            return (0, Affinity::Downstream);
        };
        let at = self
            .lines
            .partition_point(|l| l.top + l.height <= point.y)
            .min(last);
        let line = &self.lines[at];
        let (units, start) = Units::near(shaped, line, |pen, _| pen <= point.x);
        let mut x = line.left + start;
        // where the run of spaces that ends the line starts
        let mut hanging = None;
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
        let x = x_at(shaped, line, index);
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
    fn near(shaped: &'a Shaped, line: &Line, before: impl Fn(f32, u32) -> bool) -> (Self, f32) {
        let (next, x) = line
            .seek(shaped, before)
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
fn x_at(shaped: &Shaped, line: &Line, index: u32) -> f32 {
    let (units, mut x) = Units::near(shaped, line, |_, byte| byte <= index);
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
