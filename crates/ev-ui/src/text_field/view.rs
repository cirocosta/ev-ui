//! A field's layout: its text shaped and wrapped by paragraph, and every
//! question geometry answers (where a caret is, which index a point is
//! over, where a visual line ends, what a selection covers).
//!
//! Each hard line owns its glyphs and soft wraps. The buffer tracks the
//! unchanged ends of a batch of edits. Only the paragraphs intersecting
//! the splice and changed composition are split and shaped. A different
//! style or mask invalidates all glyphs. A new width reuses them.
//!
//! Only the paragraphs in view are given to the toolkit as labels.
//! Shaping is contextual across a whole paragraph. Text is left to right.

use std::ops::Range;
use std::sync::Arc;

use ev_draw::geom::{Point, Rect};
use ev_draw::text::{Affinity, Lines, Shaped, Shaper, StyleRun, TextStyle, shape};

use unicode_segmentation::UnicodeSegmentation;

use super::buffer::{Buffer, Unchanged};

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
    comp: Option<Range<usize>>,
}

/// The paragraphs of a field's text.
#[derive(Default)]
pub(crate) struct Layout {
    paras: Vec<Para>,
    built: Option<Built>,
    total: f32,
    next_generation: u64,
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
    /// Inline marks, which never carry the caret.
    pub marks: bool,
}

fn same_width(a: Option<f32>, b: Option<f32>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.to_bits() == b.to_bits(),
        _ => false,
    }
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

    /// old paragraphs to replace and the corresponding bytes of the new text
    fn changed(
        &self,
        buf: &mut Buffer,
        style: &TextStyle,
        mask: Mask,
    ) -> (Range<usize>, Range<usize>) {
        let edit = buf.unchanged.take();
        let Some(built) = &self.built else {
            return (0..0, 0..buf.len());
        };
        if built.style != *style || built.mask != mask {
            return (0..self.paras.len(), 0..buf.len());
        }
        let last = self.paras.last().expect("a built layout has a paragraph");
        let old_len = last.start + last.len;
        let mut ends = match edit {
            Some(ends) => ends,
            // ending a composition can remove an underline without editing
            None if built.comp != buf.comp => Unchanged {
                prefix: old_len,
                suffix: old_len,
            },
            None => return (0..self.paras.len(), 0..buf.len()),
        };
        if built.comp != buf.comp {
            if let Some(old) = &built.comp {
                ends.exclude(old, old_len);
            }
            if let Some(new) = &buf.comp {
                ends.exclude(new, buf.len());
            }
        }
        let first = self.para_of(ends.prefix);
        let last = self.para_of(old_len - ends.suffix);
        let start = self.paras[first].start;
        let end = self.paras[last].start + self.paras[last].len;
        (first..last + 1, start..buf.len() - (old_len - end))
    }

    /// brings the paragraphs up to date with the buffer
    pub fn ensure(
        &mut self,
        buf: &mut Buffer,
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
        let rewrap = self
            .built
            .as_ref()
            .is_some_and(|b| !same_width(b.width, width));
        let reshape = self
            .built
            .as_ref()
            .is_none_or(|b| b.rev != rev || b.style != *style || b.mask != mask);
        let (old, bytes) = if reshape {
            self.changed(buf, style, mask)
        } else {
            (0..0, 0..0)
        };
        let mut start = bytes.start;
        if reshape {
            for body in buf.text[bytes].split('\n') {
                let len = body.len();
                let rel = buf.comp.as_ref().and_then(|c| {
                    let (lo, hi) = (c.start.max(start), c.end.min(start + len));
                    (lo < hi).then(|| (lo - start, hi - start))
                });
                let (glyphs, map, shown) = Self::shape_body(shaper, body, rel, style, mask);
                let mut lines = Lines::default();
                glyphs.wrap(width, &mut lines);
                let generation = self.generation();
                self.fresh.push(Para {
                    start,
                    len,
                    shaped: Arc::new(glyphs),
                    height: lines.size.h,
                    lines: Arc::new(lines),
                    top: 0.0,
                    generation,
                    map,
                    shown,
                });
                work.shaped += 1;
                work.wrapped += 1;
                start += len + 1;
            }
        }
        let changed = old.start..old.start + self.fresh.len();
        let was_at = self.paras.get(old.end).map(|p| p.top);
        if reshape {
            self.paras.splice(old, self.fresh.drain(..));
            if self
                .paras
                .get(changed.end)
                .is_some_and(|p| p.start != start)
            {
                for p in &mut self.paras[changed.end..] {
                    p.start = start;
                    start += p.len + 1;
                }
            }
        }
        if rewrap {
            for k in (0..changed.start).chain(changed.end..self.paras.len()) {
                let p = &mut self.paras[k];
                let mut lines = Lines::default();
                p.shaped.wrap(width, &mut lines);
                p.lines = Arc::new(lines);
                self.next_generation += 1;
                p.generation = self.next_generation;
                work.wrapped += 1;
            }
        }

        self.place(changed.start, changed.end, was_at, rewrap);
        self.built = Some(Built {
            rev,
            style: *style,
            width,
            mask,
            comp: buf.comp.clone(),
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

    /// Replaces `out` with the rectangles that `range` covers in the
    /// paragraphs of `visible`, in text coordinates. A newline inside the
    /// range adds `newline` pixels at its line's end.
    pub fn selection(
        &self,
        range: Range<usize>,
        visible: Range<usize>,
        newline: f32,
        out: &mut Vec<Rect>,
        one: &mut Vec<Rect>,
    ) {
        out.clear();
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
            p.lines.selection(&p.shaped, lo..hi, one);
            out.extend(one.iter().map(|r| Rect::new(r.x, r.y + p.top, r.w, r.h)));
            if range.end > end && range.start <= end {
                let last = p
                    .lines
                    .caret(&p.shaped, p.shaped_at(p.len), Affinity::Downstream);
                out.push(Rect::new(last.x, last.y + p.top, newline, last.h));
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
        let mut text = buf("alpha\nbeta\ngamma\ndelta");
        let work = layout.ensure(
            &mut text,
            1,
            &style(),
            Some(200.0),
            &FixedShaper,
            Mask::Plain,
        );
        assert_eq!(work.shaped, 4);
        let table = layout.paras().as_ptr();
        let shaped: Vec<_> = layout
            .paras()
            .iter()
            .map(|p| Arc::as_ptr(&p.shaped))
            .collect();
        text.splice(10..10, "!");
        let work = layout.ensure(
            &mut text,
            2,
            &style(),
            Some(200.0),
            &FixedShaper,
            Mask::Plain,
        );
        assert_eq!(work.shaped, 1);
        let starts: Vec<usize> = layout.paras().iter().map(|p| p.start).collect();
        assert_eq!(starts, vec![0, 6, 12, 18]);
        assert_eq!(layout.paras().as_ptr(), table, "the vector was kept");
        for k in [0, 2, 3] {
            let p = &layout.paras()[k];
            assert_eq!(Arc::as_ptr(&p.shaped), shaped[k], "paragraph {k}");
            assert_eq!(Arc::strong_count(&p.shaped), 1, "paragraph {k} not cloned");
        }
        assert_ne!(Arc::as_ptr(&layout.paras()[1].shaped), shaped[1]);
        text.splice(8..8, "\n");
        let work = layout.ensure(
            &mut text,
            3,
            &style(),
            Some(200.0),
            &FixedShaper,
            Mask::Plain,
        );
        assert_eq!(work.shaped, 2);
        assert_eq!(layout.paras().len(), 5);
        let work = layout.ensure(
            &mut text,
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
    fn equal_paragraphs_follow_the_splice() {
        let mut text = buf("a\na\na\n");
        let mut layout = Layout::default();
        layout.ensure(
            &mut text,
            1,
            &style(),
            Some(100.0),
            &FixedShaper,
            Mask::Plain,
        );
        let second = Arc::clone(&layout.paras()[1].shaped);
        text.splice(0..0, "a\n");
        layout.ensure(
            &mut text,
            2,
            &style(),
            Some(100.0),
            &FixedShaper,
            Mask::Plain,
        );
        assert!(Arc::ptr_eq(&second, &layout.paras()[2].shaped));
    }

    fn check_against_fresh(field: &mut crate::TextFieldState, mask: Mask) {
        let layout = &mut field.layout;
        let mut fresh = Layout::default();
        let width = Some(36.0);
        layout.ensure(
            &mut field.buf,
            field.revision,
            &style(),
            width,
            &FixedShaper,
            mask,
        );
        fresh.ensure(
            &mut field.buf.clone(),
            1,
            &style(),
            width,
            &FixedShaper,
            mask,
        );
        assert_eq!(layout.height(), fresh.height());
        assert_eq!(layout.paras().len(), fresh.paras().len());
        for (p, q) in layout.paras().iter().zip(fresh.paras()) {
            assert_eq!(
                (p.start, p.len, p.top, p.height),
                (q.start, q.len, q.top, q.height)
            );
            assert_eq!(p.shaped.glyphs(), q.shaped.glyphs());
            assert_eq!(p.lines.lines, q.lines.lines);
            assert_eq!(p.map, q.map);
            assert_eq!(p.shown, q.shown);
            for g in p.shaped.glyphs() {
                assert_eq!(p.shaped.style(g.run), q.shaped.style(g.run));
            }
        }
        for (at, _) in field.buf.text.char_indices() {
            let side = Affinity::Downstream;
            let caret = layout.caret(at, side);
            assert_eq!(caret, fresh.caret(at, side));
            let point = Point::new(caret.x, caret.y + caret.h / 2.0);
            assert_eq!(layout.index_at(point), fresh.index_at(point));
        }
    }

    #[test]
    fn edits_leave_the_same_table_as_a_fresh_layout() {
        use crate::text_field::edit::Kind;
        use ev_host::Time;

        let now = Time::default();
        for mask in [Mask::Plain, Mask::Bullets, Mask::Revealed] {
            let mut field = crate::TextFieldState::new();
            field.set_text("a\nb\nc\nd\ne\n");
            check_against_fresh(&mut field, mask);
            field.replace(4..5, "xx yy zz ww\n界e\u{301}", Kind::Other, now);
            check_against_fresh(&mut field, mask);
            field.undo(now);
            check_against_fresh(&mut field, mask);
            field.redo(now);
            check_against_fresh(&mut field, mask);
            // several edits between frames, including a join and a split
            field.replace(1..2, "", Kind::Other, now);
            field.replace(0..0, "new\n", Kind::Other, now);
            field.replace(5..6, "three\n", Kind::Other, now);
            check_against_fresh(&mut field, mask);
            field.buf.comp = Some(1..6);
            field.bump(now);
            check_against_fresh(&mut field, mask);
            field.buf.comp = None;
            field.bump(now);
            check_against_fresh(&mut field, mask);
            field.set_text("");
            check_against_fresh(&mut field, mask);
        }
    }

    #[test]
    fn marked_text_is_underlined_and_the_rest_is_not() {
        let mut layout = Layout::default();
        let mut marked = buf("ab\ncdefgh");
        marked.comp = Some(5..7);
        layout.ensure(
            &mut marked,
            1,
            &style(),
            Some(200.0),
            &FixedShaper,
            Mask::Plain,
        );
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
        let work = layout.ensure(
            &mut marked,
            2,
            &style(),
            Some(200.0),
            &FixedShaper,
            Mask::Plain,
        );
        assert_eq!(work.shaped, 1);
        assert!(underlined(&layout.paras()[1]).iter().all(|u| !u));
    }

    #[test]
    fn geometry_follows_the_wraps() {
        let mut layout = Layout::default();
        // 6 px per character: 5 characters fit in 30 px
        layout.ensure(
            &mut buf("aaaa bbbb\ncc"),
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
