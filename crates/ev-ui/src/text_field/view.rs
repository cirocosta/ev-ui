//! A field's layout: its text shaped and wrapped by paragraph, and every
//! question geometry answers (where a caret is, which index a point is
//! over, where a visual line ends, what a selection covers).
//!
//! Each `'\n'`-separated paragraph is shaped on its own and kept with its
//! lines, its height and its distance from the top. A change of the text
//! compares the paragraphs of the new text with the old ones from both
//! ends, by a hash of their content, and shapes only the ones between: typing
//! in a 64 KiB draft re-shapes one paragraph and re-wraps it, and the
//! pass that finds it costs one scan of the text (splitting and hashing),
//! not shaping. The new paragraphs replace the old ones in the retained
//! vector with one splice: unchanged paragraphs are not cloned or moved
//! (their `Arc`s are not touched), and their distances from the top are
//! written again only when the change moved them. A new width re-wraps every paragraph (a resize, not
//! typing); a new style shapes them all.
//!
//! Only the paragraphs in view are given to the toolkit as labels, so the
//! retained chunk and the glyph work do not grow with the draft either.
//!
//! Limits: one paragraph of 64 KiB without a newline is shaped whole on
//! every keystroke; left-to-right text only.

use std::hash::Hasher;
use std::ops::Range;
use std::sync::Arc;

use ev_draw::geom::{Point, Rect};
use ev_draw::text::{Affinity, Lines, Shaped, Shaper, StyleRun, TextStyle, shape};
use rustc_hash::FxHasher;

use unicode_segmentation::UnicodeSegmentation;

use super::buffer::Buffer;

/// What a masked field shows for each grapheme cluster.
pub(crate) const BULLET: char = '\u{2022}';
/// The bytes of one bullet: the unit of a masked paragraph's shaped text.
const BULLET_LEN: usize = BULLET.len_utf8();

/// What a field of the secret kind draws.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub(crate) enum Mask {
    /// The text itself: a field that is not a secret.
    #[default]
    Plain,
    /// One bullet per grapheme cluster.
    Bullets,
    /// The real glyphs of a secret; its labels still say bullets.
    Revealed,
}

/// One paragraph, shaped and wrapped.
pub(crate) struct Para {
    /// Byte offset in the text.
    pub start: usize,
    /// Bytes, without the newline.
    pub len: usize,
    key: u64,
    pub shaped: Arc<Shaped>,
    pub lines: Arc<Lines>,
    /// Distance from the top of the text.
    pub top: f32,
    pub height: f32,
    /// Names these glyphs and lines: a new number whenever either changes.
    pub generation: u64,
    /// Empty for a plain paragraph. For a masked one, the byte offset in
    /// the paragraph of each grapheme cluster and then of its end: entry
    /// `k` is where bullet `k` stands for. The shaped text is the bullets
    /// alone, so the offsets of its glyphs and lines are in bullets (three
    /// bytes each) and go through this table to reach the real text.
    map: Vec<u32>,
    /// The bullets a masked paragraph shows, empty for a plain one: its
    /// label, which is what the layout dump writes for it.
    pub shown: String,
}

impl Para {
    /// A byte offset of the paragraph's real text as an offset of its
    /// shaped text: the start of the bullet of the cluster it is in.
    fn shaped_at(&self, real: usize) -> u32 {
        if self.map.is_empty() {
            return u32::try_from(real).unwrap_or(u32::MAX);
        }
        let k = self
            .map
            .partition_point(|&b| b as usize <= real)
            .saturating_sub(1);
        u32::try_from(k * BULLET_LEN).unwrap_or(u32::MAX)
    }

    /// The offset of the paragraph's real text that an offset of its
    /// shaped text stands for.
    fn real_at(&self, shaped: u32) -> usize {
        if self.map.is_empty() {
            return shaped as usize;
        }
        let k = (shaped as usize / BULLET_LEN).min(self.map.len() - 1);
        self.map[k] as usize
    }
}

/// Writes one bullet per grapheme cluster of `body` into `shown` and the
/// cluster starts into `map` (see `Para::map`).
fn bullets_of(body: &str, shown: &mut String, map: &mut Vec<u32>) {
    shown.clear();
    map.clear();
    for (at, _) in body.grapheme_indices(true) {
        map.push(u32::try_from(at).unwrap_or(u32::MAX));
        shown.push(BULLET);
    }
    map.push(u32::try_from(body.len()).unwrap_or(u32::MAX));
}

/// What the last `ensure` did, for the frame counters.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Work {
    pub shaped: u32,
    pub wrapped: u32,
}

struct Built {
    rev: u64,
    style: TextStyle,
    width: Option<f32>,
    mask: Mask,
}

/// The paragraphs of a field's text.
#[derive(Default)]
pub(crate) struct Layout {
    paras: Vec<Para>,
    built: Option<Built>,
    total: f32,
    next_generation: u64,
    /// The splits of the new text, reused between passes.
    splits: Vec<(usize, usize, u64)>,
    /// The paragraphs a pass shaped, before they go into `paras`.
    fresh: Vec<Para>,
}

/// What a field gives the painter: where the selection and the caret go,
/// in the viewport's content coordinates.
#[derive(Clone, Debug)]
pub(crate) struct FieldOverlay {
    /// The viewport node, whose unit the rectangles live in.
    pub viewport: crate::Id,
    /// A range of the interaction's rectangle buffer.
    pub rects: Range<u32>,
    pub caret: Option<Rect>,
    pub selection: ev_draw::color::Paint,
    pub caret_paint: ev_draw::color::Paint,
    /// The width the lines were wrapped to; `None` for a field that does
    /// not wrap. A different width of the viewport asks for a frame.
    pub wrapped_to: Option<f32>,
    pub wraps: bool,
    /// The corner radius of the rectangles: 0 for a selection.
    pub radius: f32,
    /// extra width on either side of a mark.
    pub bleed: f32,
    /// Inline marks, which never carry the caret.
    pub marks: bool,
}

/// most fields can give the painter a few rectangles directly. keep
/// long selections in text coordinates until the final clip is known.
#[derive(Clone)]
pub(crate) enum FieldRects {
    One(Rect),
    Paragraph {
        shaped: Arc<Shaped>,
        lines: Arc<Lines>,
        bytes: Range<u32>,
        top: f32,
        newline: Option<f32>,
    },
}

impl FieldRects {
    pub fn visit(&self, viewport: Range<f32>, mut emit: impl FnMut(Rect)) {
        match self {
            Self::One(r) => emit(*r),
            Self::Paragraph {
                shaped,
                lines,
                bytes,
                top,
                newline,
            } => {
                let nearby =
                    super::nearby_lines(&lines.lines, viewport.start - top..viewport.end - top);
                selection_rects(shaped, lines, nearby, bytes.clone(), *top, *newline, emit);
            }
        }
    }
}

fn selection_rects(
    shaped: &Shaped,
    lines: &Lines,
    nearby: Range<usize>,
    bytes: Range<u32>,
    top: f32,
    newline: Option<f32>,
    mut emit: impl FnMut(Rect),
) {
    for line in &lines.lines[nearby.clone()] {
        if let Some(mut rect) = line.selection(shaped, bytes.clone()) {
            rect.y += top;
            emit(rect);
        }
    }
    if let Some(width) = newline
        && nearby.end == lines.lines.len()
    {
        let last = lines.caret(shaped, shaped.len(), Affinity::Downstream);
        emit(Rect::new(last.x, last.y + top, width, last.h));
    }
}

fn same_width(a: Option<f32>, b: Option<f32>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.to_bits() == b.to_bits(),
        _ => false,
    }
}

fn key_of(text: &str, comp: Option<(usize, usize)>) -> u64 {
    let mut h = FxHasher::default();
    h.write(text.as_bytes());
    h.write_usize(text.len());
    match comp {
        Some((a, b)) => {
            h.write_usize(a + 1);
            h.write_usize(b);
        }
        None => h.write_usize(0),
    }
    h.finish()
}

impl Layout {
    pub fn paras(&self) -> &[Para] {
        &self.paras
    }

    /// The height of all the text.
    pub fn height(&self) -> f32 {
        self.total
    }

    /// Whether the paragraphs are those of `rev` at this width and style.
    pub fn is_current(&self, rev: u64, style: &TextStyle, width: Option<f32>, mask: Mask) -> bool {
        self.built.as_ref().is_some_and(|b| {
            b.rev == rev && b.style == *style && same_width(b.width, width) && b.mask == mask
        })
    }

    fn generation(&mut self) -> u64 {
        self.next_generation += 1;
        self.next_generation
    }

    fn shape_para(
        shaper: &dyn Shaper,
        text: &str,
        comp: Option<(usize, usize)>,
        style: &TextStyle,
    ) -> Shaped {
        let marked = TextStyle {
            underline: true,
            ..*style
        };
        let run = |len: usize, style: TextStyle| StyleRun {
            len: u32::try_from(len).unwrap_or(u32::MAX),
            style,
        };
        let mut runs = [run(0, *style); 3];
        let mut n = 0;
        match comp {
            Some((a, b)) if a < b => {
                for (len, style) in [(a, *style), (b - a, marked), (text.len() - b, *style)] {
                    if len > 0 {
                        runs[n] = run(len, style);
                        n += 1;
                    }
                }
            }
            _ => {
                runs[0] = run(text.len(), *style);
                n = 1;
            }
        }
        shape(shaper, text, &runs[..n])
    }

    /// A paragraph's glyphs, with its map and bullets when it is masked.
    fn shape_body(
        shaper: &dyn Shaper,
        body: &str,
        comp: Option<(usize, usize)>,
        style: &TextStyle,
        mask: Mask,
    ) -> (Shaped, Vec<u32>, String) {
        match mask {
            Mask::Bullets => Self::shape_masked(shaper, body, comp, style),
            Mask::Revealed => {
                let (mut shown, mut map) = (String::new(), Vec::new());
                bullets_of(body, &mut shown, &mut map);
                (
                    Self::shape_para(shaper, body, comp, style),
                    Vec::new(),
                    shown,
                )
            }
            Mask::Plain => (
                Self::shape_para(shaper, body, comp, style),
                Vec::new(),
                String::new(),
            ),
        }
    }

    /// The same for a masked paragraph: the bullets are shaped, and the
    /// marked range moves to the bullets of its clusters.
    fn shape_masked(
        shaper: &dyn Shaper,
        body: &str,
        comp: Option<(usize, usize)>,
        style: &TextStyle,
    ) -> (Shaped, Vec<u32>, String) {
        let mut shown = String::new();
        let mut map = Vec::new();
        bullets_of(body, &mut shown, &mut map);
        let bullet_of = |real: usize, up: bool| {
            let k = map
                .partition_point(|&b| b as usize <= real)
                .saturating_sub(1);
            let exact = map.get(k).is_some_and(|&b| b as usize == real);
            (k + usize::from(up && !exact)) * BULLET_LEN
        };
        let comp = comp.map(|(a, b)| (bullet_of(a, false), bullet_of(b, true)));
        (Self::shape_para(shaper, &shown, comp, style), map, shown)
    }

    /// Brings the paragraphs up to date with the buffer. Returns what it
    /// shaped and wrapped; nothing when nothing changed. A new style or
    /// mask shapes every paragraph again.
    // the steps of one pass over the paragraphs, in order
    #[allow(clippy::too_many_lines)]
    pub fn ensure(
        &mut self,
        buf: &Buffer,
        rev: u64,
        style: &TextStyle,
        width: Option<f32>,
        shaper: &dyn Shaper,
        mask: Mask,
    ) -> Work {
        if self.is_current(rev, style, width, mask) {
            return Work::default();
        }
        let mut work = Work::default();
        let restyled = self
            .built
            .as_ref()
            .is_none_or(|b| b.style != *style || b.mask != mask);
        let rewrap = self
            .built
            .as_ref()
            .is_none_or(|b| !same_width(b.width, width));
        let text = buf.text.as_str();
        let comp = buf.comp.clone().filter(|c| c.start < c.end);

        self.splits.clear();
        let mut start = 0;
        for line in text.split('\n') {
            let rel = comp.as_ref().and_then(|c| {
                let (lo, hi) = (c.start.max(start), c.end.min(start + line.len()));
                (lo < hi).then_some((lo - start, hi - start))
            });
            self.splits.push((start, line.len(), key_of(line, rel)));
            start += line.len() + 1;
        }
        let new = &self.splits;
        let old = &self.paras;
        let (mut prefix, mut suffix) = (0, 0);
        if !restyled {
            let same = |o: &Para, n: &(usize, usize, u64)| o.key == n.2 && o.len == n.1;
            while prefix < old.len().min(new.len()) && same(&old[prefix], &new[prefix]) {
                prefix += 1;
            }
            while suffix < old.len().min(new.len()) - prefix
                && same(&old[old.len() - 1 - suffix], &new[new.len() - 1 - suffix])
            {
                suffix += 1;
            }
        }

        // the paragraphs between the unchanged ends are the only ones that
        // are shaped: they replace the old ones in the retained vector,
        // and the unchanged paragraphs stay where they are (not cloned,
        // their reference counts untouched)
        let splits = std::mem::take(&mut self.splits);
        let mut fresh = std::mem::take(&mut self.fresh);
        let changed = prefix..splits.len() - suffix;
        for &(start, len, key) in &splits[changed.clone()] {
            let body = &text[start..start + len];
            let rel = comp.as_ref().and_then(|c| {
                let (lo, hi) = (c.start.max(start), c.end.min(start + len));
                (lo < hi).then_some((lo - start, hi - start))
            });
            let (glyphs, map, shown) = Self::shape_body(shaper, body, rel, style, mask);
            let mut lines = Lines::default();
            glyphs.wrap(width, &mut lines);
            work.shaped += 1;
            work.wrapped += 1;
            fresh.push(Para {
                start,
                len,
                key,
                shaped: Arc::new(glyphs),
                lines: Arc::new(lines),
                top: 0.0,
                height: 0.0,
                generation: self.generation(),
                map,
                shown,
            });
        }
        // where the first unchanged paragraph after the change sat
        let old_end = self.paras.len() - suffix;
        let was_at = self.paras.get(old_end).map(|p| p.top);
        self.paras.splice(prefix..old_end, fresh.drain(..));
        self.fresh = fresh;

        // positions in the text of the paragraphs after the change
        let shifted = self
            .paras
            .get(changed.end)
            .is_some_and(|p| p.start != splits[changed.end].0);
        if shifted {
            for (p, split) in self.paras[changed.end..]
                .iter_mut()
                .zip(&splits[changed.end..])
            {
                p.start = split.0;
            }
        }
        if rewrap {
            // a new width breaks every paragraph again
            for k in (0..prefix).chain(changed.end..splits.len()) {
                let p = &mut self.paras[k];
                let mut lines = Lines::default();
                p.shaped.wrap(width, &mut lines);
                p.lines = Arc::new(lines);
                p.generation = self.next_generation + 1;
                self.next_generation += 1;
                work.wrapped += 1;
            }
        }
        self.splits = splits;

        self.place(prefix, changed.end, was_at, rewrap);
        self.built = Some(Built {
            rev,
            style: *style,
            width,
            mask,
        });
        work
    }

    /// Sets the distances from the top: from the first changed paragraph
    /// on (all of them after a new width), and past the change only when
    /// the change moved what follows it. `was_at` is where the paragraph
    /// after the change sat before.
    fn place(&mut self, prefix: usize, mid_end: usize, was_at: Option<f32>, rewrap: bool) {
        let first = if rewrap { 0 } else { prefix };
        let mut top = first
            .checked_sub(1)
            .map_or(0.0, |k| self.paras[k].top + self.paras[k].height);
        for p in &mut self.paras[first..mid_end] {
            p.top = top;
            p.height = p.lines.size.h;
            top += p.height;
        }
        if rewrap || was_at.is_none_or(|t| t.to_bits() != top.to_bits()) {
            for p in &mut self.paras[mid_end..] {
                p.top = top;
                p.height = p.lines.size.h;
                top += p.height;
            }
        } else if let Some(last) = self.paras.last() {
            top = last.top + last.height;
        }
        self.total = top;
    }

    /// The paragraph that `at` belongs to: the one it is in or the end of.
    pub fn para_of(&self, at: usize) -> usize {
        self.paras
            .partition_point(|p| p.start <= at)
            .saturating_sub(1)
    }

    /// The paragraphs that touch the rows `from..from + height`.
    pub fn visible(&self, from: f32, height: f32) -> Range<usize> {
        let first = self.paras.partition_point(|p| p.top + p.height <= from);
        let last = self.paras.partition_point(|p| p.top < from + height);
        let first = first.min(self.paras.len().saturating_sub(1));
        first..last.max(first + 1).min(self.paras.len())
    }

    /// The caret rectangle before `at`, in text coordinates (1 px wide).
    pub fn caret(&self, at: usize, affinity: Affinity) -> Rect {
        let Some(p) = self.paras.get(self.para_of(at)) else {
            return Rect::new(0.0, 0.0, 1.0, 0.0);
        };
        let local = p.shaped_at(at.saturating_sub(p.start));
        let r = p.lines.caret(&p.shaped, local, affinity);
        Rect::new(r.x, r.y + p.top, r.w, r.h)
    }

    /// The index nearest to a point in text coordinates.
    pub fn index_at(&self, point: Point) -> (usize, Affinity) {
        let Some(last) = self.paras.len().checked_sub(1) else {
            return (0, Affinity::Downstream);
        };
        let k = self
            .paras
            .partition_point(|p| p.top + p.height <= point.y)
            .min(last);
        let p = &self.paras[k];
        let (local, affinity) = p
            .lines
            .index_at(&p.shaped, Point::new(point.x, point.y - p.top));
        (p.start + p.real_at(local), affinity)
    }

    /// The visual line holding `at`: its paragraph and its number in it.
    fn locate(&self, at: usize, affinity: Affinity) -> Option<(usize, usize)> {
        let k = self.para_of(at);
        let p = self.paras.get(k)?;
        let local = p.shaped_at(at.saturating_sub(p.start)) as usize;
        let lines = &p.lines.lines;
        let mut j = lines
            .partition_point(|l| l.bytes.start as usize <= local)
            .saturating_sub(1);
        if affinity == Affinity::Upstream
            && j > 0
            && lines[j].bytes.start as usize == local
            && lines[j - 1].bytes.end as usize == local
        {
            j -= 1;
        }
        Some((k, j))
    }

    /// The start or the end of the visual line holding `at`, and the
    /// affinity that keeps the caret on that line.
    pub fn line_edge(&self, at: usize, affinity: Affinity, end: bool) -> (usize, Affinity) {
        let Some((k, j)) = self.locate(at, affinity) else {
            return (at, affinity);
        };
        let p = &self.paras[k];
        let line = &p.lines.lines[j];
        if !end {
            return (p.start + p.real_at(line.bytes.start), Affinity::Downstream);
        }
        let wrapped = p
            .lines
            .lines
            .get(j + 1)
            .is_some_and(|n| n.bytes.start == line.bytes.end);
        let side = if wrapped {
            Affinity::Upstream
        } else {
            Affinity::Downstream
        };
        (p.start + p.real_at(line.bytes.end), side)
    }

    /// One visual line up or down at `x`; `None` past the first or last
    /// line.
    pub fn vertical(
        &self,
        at: usize,
        affinity: Affinity,
        down: bool,
        x: f32,
    ) -> Option<(usize, Affinity)> {
        let (k, j) = self.locate(at, affinity)?;
        let (k, j) = if down {
            if j + 1 < self.paras[k].lines.lines.len() {
                (k, j + 1)
            } else if k + 1 < self.paras.len() {
                (k + 1, 0)
            } else {
                return None;
            }
        } else if j > 0 {
            (k, j - 1)
        } else if k > 0 {
            (k - 1, self.paras[k - 1].lines.lines.len() - 1)
        } else {
            return None;
        };
        let p = &self.paras[k];
        let line = &p.lines.lines[j];
        let (local, affinity) = p
            .lines
            .index_at(&p.shaped, Point::new(x, line.top + line.height / 2.0));
        Some((p.start + p.real_at(local), affinity))
    }

    /// appends the rectangles that `range` covers in the
    /// paragraphs of `visible`, in text coordinates. A newline inside the
    /// range adds `newline` pixels at its line's end.
    pub fn selection(
        &self,
        range: Range<usize>,
        visible: Range<usize>,
        newline: f32,
        out: &mut Vec<FieldRects>,
    ) {
        if range.is_empty() {
            return;
        }
        for p in &self.paras[visible] {
            let end = p.start + p.len;
            if range.end <= p.start || range.start > end {
                continue;
            }
            let lo = p.shaped_at(range.start.max(p.start) - p.start);
            let hi = p.shaped_at(range.end.min(end) - p.start);
            let newline = (range.end > end).then_some(newline);
            let count = p.lines.lines.len();
            if count > super::BLOCK_LINES {
                out.push(FieldRects::Paragraph {
                    shaped: Arc::clone(&p.shaped),
                    lines: p.lines.clone(),
                    bytes: lo..hi,
                    top: p.top,
                    newline,
                });
            } else {
                selection_rects(&p.shaped, &p.lines, 0..count, lo..hi, p.top, newline, |r| {
                    out.push(FieldRects::One(r));
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use ev_draw::color::Paint;
    use ev_draw::text::{FixedShaper, FontId};

    use super::*;

    fn style() -> TextStyle {
        TextStyle {
            font: FontId(0),
            size: 10.0,
            line_height: 14.0,
            paint: Paint::indexed(3),
            underline: false,
            strike: false,
            background: None,
        }
    }

    fn buf(text: &str) -> Buffer {
        Buffer {
            text: text.to_owned(),
            ..Buffer::default()
        }
    }

    #[test]
    fn an_edit_reshapes_only_its_paragraph() {
        let mut layout = Layout::default();
        let text = "alpha\nbeta\ngamma\ndelta";
        let work = layout.ensure(
            &buf(text),
            1,
            &style(),
            Some(200.0),
            &FixedShaper,
            Mask::Plain,
        );
        assert_eq!(work.shaped, 4);
        let edited = "alpha\nbeta!\ngamma\ndelta";
        let work = layout.ensure(
            &buf(edited),
            2,
            &style(),
            Some(200.0),
            &FixedShaper,
            Mask::Plain,
        );
        assert_eq!(work.shaped, 1);
        let starts: Vec<usize> = layout.paras().iter().map(|p| p.start).collect();
        assert_eq!(starts, vec![0, 6, 12, 18]);
        // a newline splits one paragraph in two: two are shaped
        let split = "alpha\nbe\nta!\ngamma\ndelta";
        let work = layout.ensure(
            &buf(split),
            3,
            &style(),
            Some(200.0),
            &FixedShaper,
            Mask::Plain,
        );
        assert_eq!(work.shaped, 2);
        assert_eq!(layout.paras().len(), 5);
        // a new width wraps again and shapes nothing
        let work = layout.ensure(
            &buf(split),
            3,
            &style(),
            Some(20.0),
            &FixedShaper,
            Mask::Plain,
        );
        assert_eq!(work.shaped, 0);
        assert_eq!(work.wrapped, 5);
        assert!(layout.height() > 5.0 * 14.0);
    }

    #[test]
    fn an_edit_keeps_the_unchanged_paragraphs_in_place() {
        let mut layout = Layout::default();
        let text = "alpha\nbeta\ngamma\ndelta";
        layout.ensure(
            &buf(text),
            1,
            &style(),
            Some(200.0),
            &FixedShaper,
            Mask::Plain,
        );
        let table = layout.paras().as_ptr();
        let shaped: Vec<_> = layout
            .paras()
            .iter()
            .map(|p| Arc::as_ptr(&p.shaped))
            .collect();
        layout.ensure(
            &buf("alpha\nbeta!\ngamma\ndelta"),
            2,
            &style(),
            Some(200.0),
            &FixedShaper,
            Mask::Plain,
        );
        assert_eq!(layout.paras().as_ptr(), table, "the vector was kept");
        for k in [0, 2, 3] {
            let p = &layout.paras()[k];
            assert_eq!(Arc::as_ptr(&p.shaped), shaped[k], "paragraph {k}");
            assert_eq!(Arc::strong_count(&p.shaped), 1, "paragraph {k} not cloned");
        }
        assert_ne!(Arc::as_ptr(&layout.paras()[1].shaped), shaped[1]);
    }

    #[test]
    fn edits_leave_the_same_table_as_a_fresh_layout() {
        let steps = [
            "a\nb\nc\nd\ne",
            "a\nb\nxx yy zz ww vv uu tt ss rr qq pp oo\nd\ne",
            "a\nb\nc\nd\ne",
            "a\nb\nc\ne",
            "a\n\nb\nc\ne\nf\ng",
            "z",
            "",
            "a\nb\nc",
        ];
        let mut layout = Layout::default();
        for (rev, text) in steps.iter().enumerate() {
            // a narrow box, so paragraphs wrap to several lines
            layout.ensure(
                &buf(text),
                rev as u64 + 1,
                &style(),
                Some(60.0),
                &FixedShaper,
                Mask::Plain,
            );
            let mut fresh = Layout::default();
            fresh.ensure(
                &buf(text),
                1,
                &style(),
                Some(60.0),
                &FixedShaper,
                Mask::Plain,
            );
            let table = |l: &Layout| -> Vec<(usize, usize, f32, f32)> {
                l.paras()
                    .iter()
                    .map(|p| (p.start, p.len, p.top, p.height))
                    .collect()
            };
            assert_eq!(table(&layout), table(&fresh), "after {text:?}");
            assert_eq!(layout.height().to_bits(), fresh.height().to_bits());
        }
    }

    #[test]
    fn marked_text_is_underlined_and_the_rest_is_not() {
        let mut layout = Layout::default();
        let mut marked = buf("ab\ncdefgh");
        marked.comp = Some(5..7);
        layout.ensure(&marked, 1, &style(), Some(200.0), &FixedShaper, Mask::Plain);
        let underlined = |p: &Para| -> Vec<bool> {
            let glyphs = p.shaped.glyphs();
            glyphs
                .iter()
                .map(|g| p.shaped.style(g.run).underline)
                .collect()
        };
        assert_eq!(underlined(&layout.paras()[0]), vec![false, false]);
        assert_eq!(
            underlined(&layout.paras()[1]),
            vec![false, false, true, true, false, false]
        );
        // ending the composition shapes that paragraph again, plain
        marked.comp = None;
        let work = layout.ensure(&marked, 2, &style(), Some(200.0), &FixedShaper, Mask::Plain);
        assert_eq!(work.shaped, 1);
        assert!(underlined(&layout.paras()[1]).iter().all(|u| !u));
    }

    #[test]
    fn geometry_follows_the_wraps() {
        let mut layout = Layout::default();
        // 6 px per character: 5 characters fit in 30 px
        layout.ensure(
            &buf("aaaa bbbb\ncc"),
            1,
            &style(),
            Some(30.0),
            &FixedShaper,
            Mask::Plain,
        );
        let (line_end, side) = layout.line_edge(0, Affinity::Downstream, true);
        assert_eq!((line_end, side), (5, Affinity::Upstream));
        let up = layout.caret(5, Affinity::Upstream);
        let down = layout.caret(5, Affinity::Downstream);
        assert!(down.y > up.y);
        let (at, _) = layout
            .vertical(2, Affinity::Downstream, true, 12.0)
            .expect("a line below");
        assert_eq!(at, 7);
        assert!(
            layout
                .vertical(0, Affinity::Downstream, false, 0.0)
                .is_none()
        );
    }
}
