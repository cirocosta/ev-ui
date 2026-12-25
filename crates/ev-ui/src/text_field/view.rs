//! A field's layout: its text shaped and wrapped by paragraph, and every
//! question geometry answers (where a caret is, which index a point is
//! over, where a visual line ends, what a selection covers).
//!
//! each hard line has an exact byte range. a cold draft can leave its
//! geometry absent until the line comes into view or a later pass
//! measures it. each measured line owns its glyphs and soft wraps.
//! the buffer tracks the unchanged ends of a batch of edits. only the
//! paragraphs intersecting the splice and changed composition are split
//! and shaped. a different style or mask invalidates all glyphs. a new
//! width reuses them.
//!
//! On resize, prepare the viewport and caret before offscreen heights.
//! Oversized paragraphs keep their previous complete layout for painting
//! and input while a new wrap is built in slices. Only the finished
//! result can replace that layout. A new width cancels unfinished work.
//!
//! Only the paragraphs in view are given to the toolkit as labels.
//! Shaping is contextual across a whole paragraph. Text is left to right.

mod paragraphs;
mod worker;

use std::ops::Range;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use ev_draw::geom::{Point, Rect};
use ev_draw::text::{
    Affinity, IndexedLines, IndexedWrapCursor, Shaped, Shaper, StyleRun, TextStyle, shape,
};

use unicode_segmentation::UnicodeSegmentation;

use super::buffer::{Buffer, Unchanged};
use super::{Cx, TextFieldStyle};
use crate::surface::Pool;
use paragraphs::{Entry, Paragraphs, Placed};

/// group small offscreen paragraphs. one larger paragraph can take an
/// entire pass, up to the same eager limit as the visible paragraphs.
const WRAP_PARAGRAPHS: usize = 256;
const WRAP_GLYPHS: usize = 16 * 1024;
/// a custom driver can also make progress without a worker.
const SHAPE_PARAGRAPHS: usize = 128;
const SHAPE_BYTES: usize = 8 * 1024;
/// keep the 65,536-glyph draft on the eager path. larger paragraphs
/// use the same break algorithm over multiple frames.
const EAGER_GLYPHS: usize = 64 * 1024;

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

/// one measured paragraph. estimated positions live in the index.
pub(crate) struct Para {
    pub shaped: Arc<Shaped>,
    pub lines: IndexedLines,
    wrapped_to: Option<f32>,
    /// Names these glyphs and lines: a new number whenever either changes.
    pub generation: u64,
    // plain drafts can have thousands of these descriptors.
    bullets: Option<Box<Bullets>>,
}

#[derive(Debug, PartialEq)]
struct Bullets {
    /// for a masked paragraph, the byte offset in
    /// the paragraph of each grapheme cluster and then of its end: entry
    /// `k` is where bullet `k` stands for. The shaped text is the bullets
    /// alone, so the offsets of its glyphs and lines are in bullets (three
    /// bytes each) and go through this table to reach the real text.
    map: Vec<u32>,
    /// the label used by the layout dump, also when revealed
    shown: String,
}

impl Para {
    pub fn shown(&self) -> &str {
        self.bullets.as_ref().map_or("", |b| &b.shown)
    }

    fn map(&self) -> &[u32] {
        self.bullets.as_ref().map_or(&[], |b| &b.map)
    }

    /// the first real width must establish a usable wrapped viewport.
    fn needs_steps(&self, width: Option<f32>) -> bool {
        width.is_some() && self.wrapped_to.is_some() && self.shaped.glyphs().len() > EAGER_GLYPHS
    }

    /// A byte offset of the paragraph's real text as an offset of its
    /// shaped text: the start of the bullet of the cluster it is in.
    fn shaped_at(&self, real: usize) -> u32 {
        let map = self.map();
        if map.is_empty() {
            return u32::try_from(real).unwrap_or(u32::MAX);
        }
        let k = map
            .partition_point(|&b| b as usize <= real)
            .saturating_sub(1);
        u32::try_from(k * BULLET_LEN).unwrap_or(u32::MAX)
    }

    /// The offset of the paragraph's real text that an offset of its
    /// shaped text stands for.
    fn real_at(&self, shaped: u32) -> usize {
        let map = self.map();
        if map.is_empty() {
            return shaped as usize;
        }
        let k = (shaped as usize / BULLET_LEN).min(map.len() - 1);
        map[k] as usize
    }
}

/// Writes one bullet per grapheme cluster of `body` into `shown` and the
/// cluster starts into `map` (see `Bullets`).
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

impl std::ops::AddAssign for Work {
    fn add_assign(&mut self, other: Self) {
        self.shaped += other.shaped;
        self.wrapped += other.wrapped;
    }
}

#[derive(Copy, Clone)]
pub(super) struct Source<'a> {
    pub buf: &'a Buffer,
    pub shaper: &'a dyn Shaper,
}

#[derive(Clone)]
struct Built {
    rev: u64,
    style: TextStyle,
    // a multiline field in a row can scroll before its width is known.
    single_line: bool,
    width: Option<f32>,
    mask: Mask,
    comp: Option<Range<usize>>,
}

impl Built {
    fn measure(&self, shaper: &dyn Shaper, text: &str, start: usize, generation: u64) -> Para {
        let rel = self.comp.as_ref().and_then(|c| {
            let (lo, hi) = (c.start.max(start), c.end.min(start + text.len()));
            (lo < hi).then(|| (lo - start, hi - start))
        });
        let (glyphs, map, shown) = Layout::shape_body(shaper, text, rel, &self.style, self.mask);
        let lines = IndexedLines::new(&glyphs, self.width);
        Para {
            shaped: Arc::new(glyphs),
            lines,
            wrapped_to: self.width,
            generation,
            bullets: (self.mask != Mask::Plain).then(|| Box::new(Bullets { map, shown })),
        }
    }
}

/// the first visible byte can land inside a different line after a
/// resize. keep that byte and its screen position across width changes.
#[derive(Copy, Clone)]
struct ResizeAnchor {
    at: usize,
    side: Affinity,
    screen_y: f32,
    last_full_y: f32,
}

impl ResizeAnchor {
    fn first_line((at, screen_y): (usize, f32)) -> Self {
        Self {
            at,
            side: Affinity::Downstream,
            screen_y,
            last_full_y: 0.0,
        }
    }

    // a shorter page or a taller line can leave less room for the caret.
    // keep a partly visible row at the original size.
    fn y(self, page: f32, line: f32) -> f32 {
        let last = (page - line).max(0.0);
        if last < self.last_full_y {
            self.screen_y.min(last)
        } else {
            self.screen_y
        }
    }
}

/// only one partial result per field. a splice can move the paragraph
/// while leaving its glyphs and complete lines intact.
struct LongWrap {
    index: usize,
    generation: u64,
    cursor: Option<Box<IndexedWrapCursor>>,
    /// let a job that displaced another finish even if the caret moves again.
    priority: bool,
}

impl LongWrap {
    fn new(index: usize, generation: u64) -> Self {
        Self {
            index,
            generation,
            cursor: None,
            priority: false,
        }
    }

    fn advance(&mut self, shaped: &Arc<Shaped>, width: Option<f32>) -> Option<IndexedLines> {
        // use a short first step while widths may still change on every
        // frame. on a stable width, check the clock between blocks of
        // glyph visits, counting line metrics and replay too.
        const STEP: usize = 64 * 1024;
        let start = Instant::now();
        let fresh = self.cursor.is_none();
        let cursor = self
            .cursor
            .get_or_insert_with(|| Box::new(IndexedWrapCursor::new(Arc::clone(shaped), width)));
        for _ in 0..16 {
            if let Some(lines) = cursor.advance(STEP) {
                return Some(lines);
            }
            if fresh || start.elapsed() >= Duration::from_millis(1) {
                break;
            }
        }
        None
    }
}

/// The paragraphs of a field's text.
#[derive(Default)]
pub(crate) struct Layout {
    paras: Paragraphs,
    pool: Option<Weak<Pool>>,
    batch: Option<worker::Batch>,
    waited: u32,
    failed: bool,
    built: Option<Built>,
    next_generation: u64,
    /// paragraphs before this cursor are measured at the target width
    next_wrap: Option<usize>,
    /// allow the first viewport to paint before doing offscreen work
    just_indexed: bool,
    long: Option<LongWrap>,
    anchor: Option<ResizeAnchor>,
    /// scratch for splicing at most two blocks into `paras`.
    fresh: Vec<Entry>,
}

impl Drop for Layout {
    fn drop(&mut self) {
        self.release_large_table();
    }
}

/// keep the insertion point through both halves of a blink so the
/// painter can keep the same slot and padding clip.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Caret {
    pub rect: Rect,
    pub visible: bool,
}

/// What a field gives the painter: where the selection and the caret go,
/// in the viewport's content coordinates.
#[derive(Clone, Debug)]
pub(crate) struct FieldOverlay {
    /// The viewport node, whose unit the rectangles live in.
    pub viewport: crate::Id,
    /// A range of the interaction's rectangle buffer.
    pub rects: Range<u32>,
    pub caret: Option<Caret>,
    pub selection: ev_draw::color::Paint,
    pub caret_paint: ev_draw::color::Paint,
    /// The width of the viewport that this frame went by, if it knew one.
    /// A different one asks for a frame.
    pub width: Option<f32>,
    /// A width that shows a single line whole: between wider ones nothing
    /// changes. Infinite for text that wraps.
    pub whole: f32,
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
        lines: IndexedLines,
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
    lines: &IndexedLines,
    nearby: Range<usize>,
    bytes: Range<u32>,
    top: f32,
    newline: Option<f32>,
    mut emit: impl FnMut(Rect),
) {
    for number in nearby.clone() {
        if let Some(mut rect) = lines.line_selection(shaped, number, bytes.clone()) {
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

impl Layout {
    fn same_pool(&self, pool: Option<&Arc<Pool>>) -> bool {
        match (&self.pool, pool) {
            (None, None) => true,
            (Some(old), Some(new)) => old.as_ptr() == Arc::as_ptr(new),
            _ => false,
        }
    }

    // queued hits and line motions still see the painted font. a font id
    // cannot cross to another pool, and masking always takes effect now.
    pub(super) fn input_style(&self, cx: &Cx, mask: Mask) -> Option<TextStyle> {
        let built = self.built.as_ref()?;
        (built.style != cx.style.text && built.mask == mask && self.same_pool(cx.pool))
            .then_some(built.style)
    }

    pub(super) fn ensure_current(
        &mut self,
        cx: &Cx,
        buf: &mut Buffer,
        rev: u64,
        mask: Mask,
        side: Affinity,
        (scroll, page): (&mut f32, f32),
    ) -> Work {
        let same_pool = self.same_pool(cx.pool);
        // changing the line limit can resize a scrolling page without
        // changing the width or invalidating any paragraph.
        let resized = page.to_bits() != cx.page.to_bits() && self.height() > page.min(cx.page);
        if !resized && same_pool && self.is_current(rev, cx.style, cx.width, mask) {
            return Work::default();
        }
        // edits can span the displayed row, even when its own text is
        // untouched. use the byte carried through the splices in that case.
        let edit = buf.unchanged;
        let saved = self
            .built
            .as_ref()
            .filter(|b| b.mask == mask && !b.single_line && !cx.style.single_line)
            .and_then(|b| {
                if edit.is_some() {
                    return buf.visible.take().map(ResizeAnchor::first_line);
                }
                (resized || !same_pool || b.style != cx.style.text || b.rev != rev).then(|| {
                    self.anchor
                        .unwrap_or_else(|| self.visible_anchor(buf.head, side, *scroll, cx.page))
                })
            });
        if !same_pool {
            // font ids and pending completions belong to one window.
            *self = Self::default();
            self.pool = cx.pool.map(Arc::downgrade);
        }
        let work = self.ensure(buf, rev, cx.style, cx.width, cx.shaper, mask);
        // even a one-byte edit above the page can replace a height
        // estimate. track the same row for queued input whether the
        // paragraph was already measured or its line count really changed.
        if let Some(saved) = saved
            && (self.just_indexed || edit.is_none_or(|e| e.prefix <= saved.at))
        {
            // keep the original row through a resize and its reversal.
            self.anchor.get_or_insert(saved);
            if !self.pending() {
                let (top, height) = self.line_metrics(saved.at, saved.side);
                *scroll = self.clamp_scroll(top - saved.y(page, height), page);
            }
        }
        work
    }

    fn release_large_table(&mut self) {
        if self.len() >= 1024
            && let Some(pool) = self.pool.as_ref().and_then(Weak::upgrade)
        {
            pool.release_draft(std::mem::take(&mut self.paras).release());
        }
    }

    pub fn len(&self) -> usize {
        self.paras.len()
    }

    pub fn para(&self, index: usize) -> Placed<&Para> {
        self.paras
            .get(index)
            .expect("prepared paragraph in the current layout")
    }

    /// The height of all the text.
    pub fn height(&self) -> f32 {
        self.paras.height()
    }

    /// the viewport can have its new size while it still shows the old
    /// breaks. route events against those breaks until the next build.
    pub fn input_width(&self, fallback: Option<f32>) -> Option<f32> {
        self.built.as_ref().map_or(fallback, |b| b.width)
    }

    /// Whether the paragraphs are those of `rev` at this width and style.
    fn is_current(&self, rev: u64, style: &TextFieldStyle, width: Option<f32>, mask: Mask) -> bool {
        self.built.as_ref().is_some_and(|b| {
            b.rev == rev
                && b.style == style.text
                && b.single_line == style.single_line
                && same_width(b.width, width)
                && b.mask == mask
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

    /// old paragraphs to replace and the corresponding bytes of the new
    /// text. an empty slice makes one blank line. None removes whole lines.
    fn changed(
        &self,
        buf: &mut Buffer,
        style: &TextStyle,
        mask: Mask,
    ) -> (Range<usize>, Option<Range<usize>>) {
        let edit = buf.unchanged.take();
        let all = (0..self.len(), Some(0..buf.len()));
        let Some(built) = &self.built else {
            return all;
        };
        if built.style != *style || built.mask != mask {
            return all;
        }
        let last = self.paras.entry(self.len() - 1);
        let old_len = last.start + last.len;
        let mut ends = match edit {
            Some(ends) => ends,
            // ending a composition can remove an underline without editing
            None if built.comp != buf.comp => Unchanged {
                prefix: old_len,
                suffix: old_len,
            },
            None => return all,
        };
        // a batch can move the old marked text and start a new mark
        // at the same offsets. exclude each mark in its own revision.
        if let Some(old) = &built.comp {
            ends.exclude(old, old_len);
        }
        if let Some(new) = &buf.comp {
            ends.exclude(new, buf.len());
        }
        // retire a replaced document as one table. keeping only a blank
        // boundary paragraph would free all the other rows on the UI.
        if old_len != 0 && ends.prefix == 0 && ends.suffix == 0 {
            return all;
        }
        let first = self.para_of(ends.prefix);
        let last = self.para_of(old_len - ends.suffix);
        let mut old = first..last + 1;
        let left = self.paras.entry(first);
        let right = self.paras.entry(last);
        let mut start = left.start;
        // keep a whole neighbor only if its hard break survives in the
        // new text. deleting just the separator joins both paragraphs.
        let bytes = buf.text.as_bytes();
        if left.start + left.len == ends.prefix
            && (ends.prefix == buf.len() || bytes[ends.prefix] == b'\n')
        {
            old.start += 1;
            start = ends.prefix + 1;
        }
        let suffix = buf.len() - ends.suffix;
        if !old.is_empty()
            && right.start == old_len - ends.suffix
            && start <= suffix
            && (suffix == 0 || bytes[suffix - 1] == b'\n')
        {
            old.end -= 1;
            return (old, (start < suffix).then(|| start..suffix - 1));
        }
        let end = buf.len() - (old_len - (right.start + right.len));
        (old, (start <= end).then_some(start..end))
    }

    /// brings the paragraphs up to date with the buffer
    fn ensure(
        &mut self,
        buf: &mut Buffer,
        rev: u64,
        field: &TextFieldStyle,
        width: Option<f32>,
        shaper: &dyn Shaper,
        mask: Mask,
    ) -> Work {
        let style = &field.text;
        let built = Built {
            rev,
            style: *style,
            single_line: field.single_line,
            width,
            mask,
            comp: buf.comp.clone(),
        };
        let mut work = Work::default();
        let rewrap = self
            .built
            .as_ref()
            .is_some_and(|b| !same_width(b.width, width));
        let reshape = self
            .built
            .as_ref()
            .is_none_or(|b| b.rev != rev || b.style != *style || b.mask != mask);
        if rewrap {
            self.cancel_batch();
            self.next_wrap = Some(0);
            self.long = None;
        }
        if reshape {
            // a style change can replace all the height estimates, but
            // the anchored byte still names the same text.
            if self
                .built
                .as_ref()
                .is_none_or(|b| b.rev != rev || b.mask != mask)
            {
                self.forget_anchor();
            }
            let (old, bytes) = self.changed(buf, style, mask);
            let replaced_all = old.len() == self.len();
            let replace = if replaced_all {
                self.cancel_batch();
                self.failed = false;
                self.release_large_table();
                0..self.len()
            } else {
                old.clone()
            };
            let mut start = bytes.as_ref().map_or(0, |range| range.start);
            let text = bytes.map(|range| buf.slice(range));
            // one row per hard line must already fill the capped field.
            // otherwise offscreen measurement could change the outer layout.
            let cap = field.max_lines.max(field.min_lines) as usize;
            let threshold = cap.max(WRAP_PARAGRAPHS);
            let defer = mask == Mask::Plain
                && !field.single_line
                && text.is_some_and(|s| {
                    s.len() >= threshold && s.split('\n').nth(threshold).is_some()
                });
            let fresh = text.into_iter().flat_map(|s| s.split('\n')).map(|body| {
                let len = body.len();
                let para = (!defer).then(|| {
                    self.next_generation += 1;
                    work.shaped += 1;
                    work.wrapped += 1;
                    built.measure(shaper, body, start, self.next_generation)
                });
                start += len + 1;
                Entry::new(len, style.line_height, para)
            });
            let added = self.paras.splice(replace, &mut self.fresh, fresh);
            if let Some(batch) = &mut self.batch
                && !batch.rebase(&old, added)
            {
                self.cancel_batch();
            }
            if let Some(long) = &mut self.long {
                if old.contains(&long.index) {
                    self.long = None;
                } else if long.index >= old.end {
                    long.index = long.index - old.len() + added;
                }
            }
            // keep the cursor on the first unchecked survivor unless
            // this edit inserted unmeasured rows before it.
            self.next_wrap = self.next_wrap.and_then(|k| {
                if replaced_all {
                    None
                } else if k < old.start {
                    Some(k)
                } else {
                    Some(old.start + added + k.saturating_sub(old.end))
                }
            });
            if defer {
                self.next_wrap = Some(self.next_wrap.unwrap_or(old.start).min(old.start));
                self.just_indexed = true;
            } else if replaced_all {
                self.just_indexed = false;
            }
        }
        self.built = Some(built);
        work
    }

    pub fn pending(&self) -> bool {
        self.next_wrap.is_some()
    }

    fn rewrap(&mut self, source: Source<'_>, range: Range<usize>) -> Work {
        let built = self.built.as_ref().expect("built layout");
        let width = built.width;
        let mut work = Work::default();
        self.paras.update(range, |k, start, entry| {
            let Some(p) = &mut entry.body else {
                self.next_generation += 1;
                let text = source.buf.slice(start..start + entry.len);
                entry.body = Some(built.measure(source.shaper, text, start, self.next_generation));
                work.shaped += 1;
                work.wrapped += 1;
                return true;
            };
            if same_width(width, p.wrapped_to) {
                return false;
            }
            if p.needs_steps(width) {
                self.long
                    .get_or_insert_with(|| LongWrap::new(k, p.generation));
                return false;
            }
            p.lines.wrap(&p.shaped, width);
            p.wrapped_to = width;
            self.next_generation += 1;
            p.generation = self.next_generation;
            work.wrapped += 1;
            true
        });
        work
    }

    pub fn forget_anchor(&mut self) {
        self.anchor = None;
    }

    // keep the byte at the start of the first visible line. a long
    // wheel jump can land on an unmeasured paragraph between events.
    fn first_line(&self, scroll: f32) -> (usize, f32) {
        let k = self
            .paras
            .partition_point(|p| p.top <= scroll)
            .saturating_sub(1);
        let p = self.paras.entry(k);
        let Some(body) = p.body else {
            return (p.start, p.top - scroll);
        };
        let lines = &body.lines.lines;
        let i = lines
            .partition_point(|l| l.top + l.height <= scroll - p.top)
            .min(lines.len() - 1);
        (
            p.start + body.real_at(lines[i].bytes.start),
            p.top + lines[i].top - scroll,
        )
    }

    pub(super) fn edit_anchor(&self, scroll: f32) -> Option<(usize, f32)> {
        let built = self.built.as_ref()?;
        (scroll > 0.0 && !built.single_line && built.mask == Mask::Plain)
            .then(|| self.first_line(scroll))
    }

    // prefer the caret when visible. a queued jump can put the head in
    // an unmeasured paragraph, so save the visible row before shaping it.
    fn visible_anchor(&self, head: usize, side: Affinity, scroll: f32, page: f32) -> ResizeAnchor {
        if let Some((y, h)) = self.measured_line(head, side)
            && y + h > scroll
            && y < scroll + page
        {
            ResizeAnchor {
                at: head,
                side,
                screen_y: y - scroll,
                last_full_y: (page - h).max(0.0),
            }
        } else {
            ResizeAnchor::first_line(self.first_line(scroll))
        }
    }

    /// keep a visible caret fixed, otherwise anchor the first visible
    /// line. only visit neighbors until the viewport is covered.
    pub fn prepare(
        &mut self,
        source: Source<'_>,
        side: Affinity,
        scroll: &mut f32,
        previous_page: f32,
        page: f32,
        reveal: bool,
    ) -> Work {
        let mut work = Work::default();
        if !self.pending() {
            return work;
        }
        let buf = source.buf;
        // restore the old page before revealing an edit or a new selection.
        // the old absolute scroll can now be past the end of the estimates.
        if reveal && let Some(saved) = self.anchor.take() {
            let k = self.para_of(saved.at);
            work += self.rewrap(source, k..k + 1);
            work += self.cover(source, saved, scroll, page);
        }
        let anchor = if let Some(anchor) = self.anchor {
            anchor
        } else if reveal {
            let head = self.para_of(buf.head);
            // a paragraph above the page can grow past the old scroll
            // offset. check its position before replacing the estimate.
            let cold = self.paras.get(head).is_none();
            let above = cold
                && *scroll > 0.0
                && head + 1 < self.len()
                && self.paras.entry(head + 1).top <= *scroll;
            if cold {
                work += self.rewrap(source, head..head + 1);
            }
            let (top, height) = self.line_metrics(buf.head, side);
            let last = (page - height).max(0.0);
            let screen_y = if above {
                0.0
            } else if self.just_indexed && *scroll == 0.0 {
                // measure back to the start before deciding whether a
                // restored head fits on the first page.
                last
            } else {
                (top - *scroll).clamp(0.0, last)
            };
            ResizeAnchor {
                at: buf.head,
                side,
                screen_y,
                last_full_y: last,
            }
        } else {
            let first = self.visible(*scroll, 0.0).start;
            if self.paras.get(first).is_none() {
                work += self.rewrap(source, first..first + 1);
            }
            // a cold caret inside the page can anchor a later resize.
            // measuring a row above the page must wait for the anchor.
            let head = self.para_of(buf.head);
            if head > first && self.paras.get(head).is_none() {
                work += self.rewrap(source, head..head + 1);
            }
            self.visible_anchor(buf.head, side, *scroll, previous_page)
        };
        self.anchor = Some(anchor);
        // even a short draft can scroll. save the old line's position
        // before the eager rewrap replaces its geometry.
        if self.len() <= WRAP_PARAGRAPHS && buf.len() <= WRAP_GLYPHS {
            work += self.rewrap(source, 0..self.len());
            if self.long.is_none() {
                self.next_wrap = None;
            }
            let (top, height) = self.line_metrics(anchor.at, anchor.side);
            *scroll = self.clamp_scroll(top - anchor.y(page, height), page);
            return work;
        }
        let first = self.para_of(anchor.at);
        work += self.rewrap(source, first..first + 1);
        // the scan will retry the displaced paragraph. let its replacement
        // finish so alternating the caret cannot keep restarting both jobs.
        if let Some(job) = &self.long
            && job.index != first
            && !job.priority
        {
            let width = self.built.as_ref().expect("built layout").width;
            let p = self.para(first);
            if !same_width(width, p.wrapped_to) && p.needs_steps(width) {
                self.long = Some(LongWrap {
                    priority: true,
                    ..LongWrap::new(first, p.generation)
                });
            }
        }
        for at in [buf.head, buf.anchor] {
            let k = self.para_of(at);
            if k != first {
                work += self.rewrap(source, k..k + 1);
            }
        }

        work += self.cover(source, anchor, scroll, page);
        // a restored caret can fit on the first page above the last row.
        // save its measured position once. later resizes must keep it
        // even when the new width clamps the scroll to zero again.
        if reveal && self.just_indexed && *scroll == 0.0 {
            self.anchor = Some(ResizeAnchor {
                screen_y: self.line_metrics(anchor.at, anchor.side).0,
                ..anchor
            });
        }
        work
    }

    // clamp the viewport for input just as for paint. retain the original
    // anchor offset so reversing a width change restores the same line.
    fn clamp_scroll(&self, y: f32, page: f32) -> f32 {
        y.clamp(0.0, (self.height() - page).max(0.0))
    }

    /// small wheel and drag moves traverse real rows relative to the
    /// previous page. a long jump can skip the middle, but a jump to
    /// the bottom must measure back from the actual end.
    pub fn scroll_by(
        &mut self,
        source: Source<'_>,
        scroll: &mut f32,
        delta: f32,
        page: f32,
    ) -> Work {
        self.forget_anchor();
        let mut work = Work::default();
        if delta.abs() <= 2.0 * page {
            let first = self.visible(*scroll, 0.0).start;
            let top = self.para(first).top;
            let mut y = *scroll + delta - top;
            if delta < 0.0 {
                for k in (0..first).rev() {
                    if y >= 0.0 {
                        break;
                    }
                    work += self.rewrap(source, k..k + 1);
                    y += self.para(k).height;
                }
                *scroll += self.para(first).top - top;
            } else {
                y += page;
                for k in first..self.len() {
                    if y <= 0.0 {
                        break;
                    }
                    work += self.rewrap(source, k..k + 1);
                    y -= self.para(k).height;
                }
            }
        } else if *scroll + delta >= self.height() - page {
            let last = self.len() - 1;
            work += self.rewrap(source, last..last + 1);
            let at = source.buf.len();
            let side = Affinity::Downstream;
            let screen_y = page - self.line_metrics(at, side).1;
            let anchor = ResizeAnchor {
                at,
                side,
                screen_y,
                last_full_y: screen_y.max(0.0),
            };
            work += self.cover(source, anchor, scroll, page);
            self.anchor = Some(anchor);
            return work;
        }
        *scroll = self.clamp_scroll(*scroll + delta, page);
        work
    }

    fn cover(
        &mut self,
        source: Source<'_>,
        anchor: ResizeAnchor,
        scroll: &mut f32,
        page: f32,
    ) -> Work {
        let (k, line) = self
            .locate(anchor.at, anchor.side)
            .expect("anchor in layout");
        let mut first = k;
        let mut end = first + 1;
        let mut work = Work::default();
        // a single hard line may already cover the whole viewport.
        // at either end, cover the rows exposed by clamping the scroll.
        let p = self.para(k);
        let line_top = p.lines.lines[line].top;
        let y = anchor.y(page, p.lines.lines[line].height);
        loop {
            // use the same absolute f32 edges as visible(). accumulating
            // local heights can miss a sliver of a row in a tall draft.
            *scroll = self.clamp_scroll(self.para(k).top + line_top - y, page);
            if first > 0 && self.para(first).top > *scroll {
                first -= 1;
                work += self.rewrap(source, first..first + 1);
            } else if end < self.len() && self.paras.entry(end).top < *scroll + page {
                work += self.rewrap(source, end..end + 1);
                end += 1;
            } else {
                break;
            }
        }
        work
    }

    /// snapping can put the last pointer position just past the logical
    /// page. include a row starting exactly at the hit without changing
    /// the logical scroll range.
    pub fn prepare_hit(&mut self, source: Source<'_>, bottom: f32, y: f32) -> Work {
        let mut work = Work::default();
        let mut k = self.paras.partition_point(|p| p.top < bottom);
        while k < self.len() && self.paras.entry(k).top <= y {
            work += self.rewrap(source, k..k + 1);
            k += 1;
        }
        work
    }

    /// a line or page motion can cross the edge of the prepared viewport.
    /// use the new line count only for the paragraphs that motion reaches.
    pub fn prepare_motion(
        &mut self,
        source: Source<'_>,
        side: Affinity,
        down: bool,
        rows: usize,
        scroll: &mut f32,
        page: f32,
    ) -> Work {
        let mut work = Work::default();
        if !self.pending() {
            return work;
        }
        let (mut k, line) = self.locate(source.buf.head, side).expect("caret in layout");
        let inside = if down {
            self.para(k).lines.lines.len() - line - 1
        } else {
            line
        };
        let mut left = rows.saturating_sub(inside);
        while left > 0 && if down { k + 1 < self.len() } else { k > 0 } {
            k = if down { k + 1 } else { k - 1 };
            work += self.rewrap(source, k..k + 1);
            left = left.saturating_sub(self.para(k).lines.lines.len());
        }
        if work.wrapped > 0
            && let Some(anchor) = self.anchor
        {
            let (top, height) = self.line_metrics(anchor.at, anchor.side);
            *scroll = self.clamp_scroll(top - anchor.y(page, height), page);
        }
        work
    }

    fn advance_long(&mut self, width: Option<f32>) -> bool {
        let Some(long) = &mut self.long else {
            return false;
        };
        let k = long.index;
        let p = self.paras.get(k).expect("pending paragraph");
        if p.generation != long.generation {
            self.long = None;
            return false;
        }
        let Some(mut lines) = long.advance(&p.shaped, width) else {
            return false;
        };
        self.long = None;
        let generation = self.generation();
        self.paras.update(k..k + 1, |_, _, entry| {
            let p = entry.body.as_mut().expect("pending wrap");
            std::mem::swap(&mut p.lines, &mut lines);
            p.wrapped_to = width;
            p.generation = generation;
            true
        });
        true
    }

    #[cfg(test)]
    fn refine(&mut self, source: Source<'_>, scroll: &mut f32, page: f32) -> Work {
        self.progress(source, scroll, page, None).0
    }

    /// called once per frame after input and before revealing the caret
    fn inline(&mut self, source: Source<'_>, scroll: &mut f32, page: f32, worker: bool) -> Work {
        let Some(start) = self.next_wrap else {
            return Work::default();
        };
        if std::mem::take(&mut self.just_indexed) {
            return Work::default();
        }
        let first = self.visible(*scroll, 0.0).start;
        let before = self.para(first).top;
        let width = self.built.as_ref().expect("built layout").width;
        let mut end = start;
        let mut glyphs = 0;
        let (mut shapes, mut bytes) = (0, 0);
        while end < self.len() && end - start < WRAP_PARAGRAPHS {
            let entry = self.paras.entry(end);
            let Some(p) = entry.body else {
                if worker && entry.len <= worker::BATCH_BYTES {
                    break;
                }
                shapes += 1;
                bytes += entry.len;
                if shapes > SHAPE_PARAGRAPHS || (end > start && bytes > SHAPE_BYTES) {
                    break;
                }
                end += 1;
                continue;
            };
            if !same_width(width, p.wrapped_to) {
                if p.needs_steps(width) {
                    // do not advance the background cursor past an
                    // unfinished paragraph, even if another has priority.
                    let generation = p.generation;
                    self.long
                        .get_or_insert_with(|| LongWrap::new(end, generation));
                    break;
                }
                glyphs += p.shaped.glyphs().len();
            }
            if end > start && glyphs > WRAP_GLYPHS {
                break;
            }
            end += 1;
        }
        let mut work = self.rewrap(source, start..end);
        let advanced = self.advance_long(width);
        work.wrapped += u32::from(advanced);
        work += self.restore_anchor(source, scroll, page, first, before, advanced);
        self.next_wrap = self.paras.next_wrap(end, width);
        work
    }

    fn restore_anchor(
        &mut self,
        source: Source<'_>,
        scroll: &mut f32,
        page: f32,
        first: usize,
        before: f32,
        advanced: bool,
    ) -> Work {
        let after = self.para(first).top;
        if (advanced || before.to_bits() != after.to_bits())
            && let Some(anchor) = self.anchor
        {
            // a different absolute position can expose a fractional
            // row. a long wrap can move the byte inside its paragraph.
            self.cover(source, anchor, scroll, page)
        } else {
            *scroll = self.clamp_scroll(*scroll + (after - before), page);
            Work::default()
        }
    }

    /// The paragraph that `at` belongs to: the one it is in or the end of.
    pub fn para_of(&self, at: usize) -> usize {
        self.paras
            .partition_point(|p| p.start <= at)
            .saturating_sub(1)
    }

    /// The paragraphs that touch the rows `from..from + height`.
    pub fn visible(&self, from: f32, height: f32) -> Range<usize> {
        let first = self
            .paras
            .partition_point(|p| p.top <= from)
            .saturating_sub(1);
        let last = self.paras.partition_point(|p| p.top < from + height);
        first..last.max(first + 1).min(self.paras.len())
    }

    /// The caret rectangle before `at`, in text coordinates (1 px wide).
    pub fn caret(&self, at: usize, affinity: Affinity) -> Rect {
        let p = self.para(self.para_of(at));
        Self::caret_in(&p, at, affinity)
    }

    /// model queries can arrive after a jump or edit but before build.
    pub fn current_caret(
        &self,
        rev: u64,
        mask: Mask,
        at: usize,
        affinity: Affinity,
    ) -> Option<Rect> {
        self.built
            .as_ref()
            .filter(|b| b.rev == rev && b.mask == mask)?;
        let p = self.paras.get(self.para_of(at))?;
        Some(Self::caret_in(&p, at, affinity))
    }

    fn caret_in(p: &Placed<&Para>, at: usize, affinity: Affinity) -> Rect {
        let local = p.shaped_at(at.saturating_sub(p.start));
        let r = p.lines.caret(&p.shaped, local, affinity);
        Rect::new(r.x, r.y + p.top, r.w, r.h)
    }

    /// The index nearest to a point in text coordinates.
    pub fn index_at(&self, point: Point) -> (usize, Affinity) {
        let k = self
            .paras
            .partition_point(|p| p.top <= point.y)
            .saturating_sub(1);
        let Some(p) = self.paras.get(k) else {
            return (0, Affinity::Downstream);
        };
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

    /// top and height in text coordinates. vertical scrolling needs no
    /// horizontal pen position, which may be far into a long line.
    pub(super) fn line_metrics(&self, at: usize, affinity: Affinity) -> (f32, f32) {
        self.measured_line(at, affinity).expect("caret in layout")
    }

    fn measured_line(&self, at: usize, affinity: Affinity) -> Option<(f32, f32)> {
        let (k, j) = self.locate(at, affinity)?;
        let p = self.para(k);
        let line = &p.lines.lines[j];
        Some((p.top + line.top, line.height))
    }

    /// The start or the end of the visual line holding `at`, and the
    /// affinity that keeps the caret on that line.
    pub fn line_edge(&self, at: usize, affinity: Affinity, end: bool) -> (usize, Affinity) {
        let Some((k, j)) = self.locate(at, affinity) else {
            return (at, affinity);
        };
        let p = self.para(k);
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
            if j + 1 < self.para(k).lines.lines.len() {
                (k, j + 1)
            } else if k + 1 < self.paras.len() {
                (k + 1, 0)
            } else {
                return None;
            }
        } else if j > 0 {
            (k, j - 1)
        } else if k > 0 {
            (k - 1, self.para(k - 1).lines.lines.len() - 1)
        } else {
            return None;
        };
        let p = self.para(k);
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
        for k in visible {
            let p = self.para(k);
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
    mod drafts;
    mod held;

    use ev_draw::color::Paint;
    use ev_draw::text::{FixedShaper, FontId, Lines};

    use super::*;

    fn source(buf: &Buffer) -> Source<'_> {
        Source {
            buf,
            shaper: &FixedShaper,
        }
    }

    // the splice and resize tests compare fully built layouts.
    fn style() -> TextFieldStyle {
        let text = TextStyle {
            font: FontId(0),
            size: 10.0,
            line_height: 14.0,
            paint: Paint::indexed(3),
            underline: false,
            strike: false,
            background: None,
        };
        TextFieldStyle {
            text,
            max_lines: u32::MAX,
            ..TextFieldStyle::from_theme(&crate::Theme::dark(&FixedShaper))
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
        let table = std::ptr::from_ref(&*layout.para(0));
        let shaped: Vec<_> = (0..layout.len())
            .map(|k| Arc::as_ptr(&layout.para(k).shaped))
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
        let starts: Vec<usize> = (0..layout.len()).map(|k| layout.para(k).start).collect();
        assert_eq!(starts, vec![0, 6, 12, 18]);
        assert_eq!(
            std::ptr::from_ref(&*layout.para(0)),
            table,
            "the vector was kept"
        );
        for k in [0, 2, 3] {
            let p = &layout.para(k);
            assert_eq!(Arc::as_ptr(&p.shaped), shaped[k], "paragraph {k}");
            assert_eq!(Arc::strong_count(&p.shaped), 1, "paragraph {k} not cloned");
        }
        assert_ne!(Arc::as_ptr(&layout.para(1).shaped), shaped[1]);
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
        assert_eq!(layout.len(), 5);
        let work = layout.ensure(
            &mut text,
            3,
            &style(),
            Some(20.0),
            &FixedShaper,
            Mask::Plain,
        );
        assert_eq!(work.shaped, 0);
        let wrapped = layout.prepare(
            source(&text),
            Affinity::Downstream,
            &mut 0.0,
            56.0,
            56.0,
            false,
        );
        assert_eq!(work.wrapped + wrapped.wrapped, 5);
        assert!(layout.height() > 5.0 * 14.0);
    }

    #[test]
    fn edits_at_hard_breaks_keep_a_large_neighbor_and_its_lines() {
        let len = 1 << 20;
        let mut text = buf(&format!("a\n{}", "x".repeat(len)));
        let mut layout = Layout::default();
        let mut rev = 1;
        resize(&mut layout, &mut text, rev, Some(480.0));
        let edits = [
            (1, 0..2, "", 0),
            (0, 0..0, "a\n", 1),
            (1, len + 2..len + 2, "\n", 1),
            (1, len + 2..len + 3, "", 1),
        ];
        let work = edits.map(|(before, range, insert, after)| {
            let shaped = Arc::clone(&layout.para(before).shaped);
            let lines = Arc::clone(layout.para(before).lines.shared());
            text.splice(range, insert);
            rev += 1;
            let work = resize(&mut layout, &mut text, rev, Some(480.0));
            let para = layout.para(after);
            assert_eq!(para.len, len);
            assert_eq!(layout.len(), text.text.split('\n').count());
            let reused =
                Arc::ptr_eq(&shaped, &para.shaped) && Arc::ptr_eq(&lines, para.lines.shared());
            (work.shaped, work.wrapped, reused)
        });
        assert_eq!(
            work,
            [(0, 0, true), (1, 1, true), (1, 1, true), (0, 0, true)]
        );
    }

    #[test]
    fn a_split_keeps_distant_paragraph_storage_in_place() {
        let mut text = buf(&"word\n".repeat(2048));
        let mut layout = Layout::default();
        layout.ensure(
            &mut text,
            1,
            &style(),
            Some(100.0),
            &FixedShaper,
            Mask::Plain,
        );
        let original = std::ptr::from_ref(&*layout.para(1024));
        text.splice(1..1, "\n");
        layout.ensure(
            &mut text,
            2,
            &style(),
            Some(100.0),
            &FixedShaper,
            Mask::Plain,
        );
        assert_eq!(original, std::ptr::from_ref(&*layout.para(1025)));
    }

    #[test]
    fn a_large_paste_bounds_staging_and_preserves_both_ends_of_its_block() {
        for line in [128, 136] {
            let mut text = buf(&"old\n".repeat(512));
            let mut layout = Layout::default();
            resize(&mut layout, &mut text, 1, Some(100.0));
            let left = Arc::clone(&layout.para(line - 1).shaped);
            let right = Arc::clone(&layout.para(line).shaped);
            let edit = line * 4;
            text.splice(edit..edit, &"new\n".repeat(4096));
            let work = resize(&mut layout, &mut text, 2, Some(100.0));
            assert_eq!(work.shaped, 4096);
            assert!(layout.fresh.capacity() <= WRAP_PARAGRAPHS);
            assert!(Arc::ptr_eq(&left, &layout.para(line - 1).shaped));
            assert!(Arc::ptr_eq(&right, &layout.para(4096 + line).shaped));
            assert_eq!(layout.para(4096 + line).start, (4096 + line) * 4);
            assert_eq!(layout.para(4096 + 512).start, text.len());
        }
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
        let second = Arc::clone(&layout.para(1).shaped);
        text.splice(0..0, "a\n");
        layout.ensure(
            &mut text,
            2,
            &style(),
            Some(100.0),
            &FixedShaper,
            Mask::Plain,
        );
        assert!(Arc::ptr_eq(&second, &layout.para(2).shaped));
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
        assert_eq!(layout.len(), fresh.len());
        for k in 0..layout.len() {
            let (p, q) = (layout.para(k), fresh.para(k));
            assert_eq!(
                (p.start, p.len, p.top, p.height),
                (q.start, q.len, q.top, q.height)
            );
            assert_eq!(p.shaped.glyphs(), q.shaped.glyphs());
            assert_eq!(p.lines.lines, q.lines.lines);
            assert_eq!(p.bullets, q.bullets);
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
    fn joins_and_empty_neighbors_match_a_rebuild() {
        use crate::text_field::edit::Kind;
        use ev_host::Time;

        for mask in [Mask::Plain, Mask::Bullets, Mask::Revealed] {
            for (original, range, replacement) in [
                ("a\nb", 1..2, ""),
                ("a\nb", 1..2, "x"),
                ("a\nb", 1..2, "\n\n"),
                ("a\nb", 0..2, "x"),
                ("a\n\nb", 1..3, "\n"),
                ("\nb", 0..1, ""),
                ("\n\n", 0..2, ""),
                ("", 0..0, "\n"),
            ] {
                let mut field = crate::TextFieldState::new();
                field.set_text(original);
                check_against_fresh(&mut field, mask);
                field.replace(range, replacement, Kind::Other, Time::default());
                check_against_fresh(&mut field, mask);
                field.undo(Time::default());
                check_against_fresh(&mut field, mask);
            }
        }
    }

    #[test]
    fn splices_across_blocks_match_a_rebuild() {
        use crate::text_field::edit::Kind;
        use ev_host::Time;
        let mut field = crate::TextFieldState::new();
        field.set_text(&"a\nbb\n".repeat(450));
        let now = Time::default();
        check_against_fresh(&mut field, Mask::Plain);
        for (range, text) in [
            (120..1640, "wide word\n".to_owned()),
            (0..0, "a\n".repeat(530)),
            (0..174, String::new()),
            (1300..1350, "new\n".repeat(200)),
        ] {
            field.replace(range, &text, Kind::Other, now);
            check_against_fresh(&mut field, Mask::Plain);
        }
        for _ in 0..4 {
            field.undo(now);
            check_against_fresh(&mut field, Mask::Plain);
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
    fn a_new_mark_at_the_same_offset_clears_the_shifted_mark() {
        use crate::text_field::edit::Kind;
        use ev_host::Time;

        let now = Time::default();
        for mask in [Mask::Plain, Mask::Bullets, Mask::Revealed] {
            let mut field = crate::TextFieldState::new();
            field.set_text(&"a\n".repeat(100));
            field.replace(100..101, "X", Kind::Other, now);
            field.buf.comp = Some(100..101);
            check_against_fresh(&mut field, mask);

            // commit X, insert two lines before it and mark Y in one frame.
            field.replace(0..0, "a\na\n", Kind::Other, now);
            field.replace(100..101, "Y", Kind::Other, now);
            field.buf.comp = Some(100..101);
            assert_eq!(&field.text()[104..105], "X");
            check_against_fresh(&mut field, mask);
        }
    }

    #[test]
    fn reversing_a_resize_during_edits_discards_stale_work() {
        use crate::text_field::edit::Kind;
        use ev_host::Time;

        for mask in [Mask::Plain, Mask::Bullets, Mask::Revealed] {
            let mut field = crate::TextFieldState::new();
            let paragraph = "aa bb cc dd e\u{301}\n";
            field.set_text(&paragraph.repeat(810));
            let at = paragraph.len() * 700 + 2;
            field.select(at, at);
            check_against_fresh(&mut field, mask);
            let side = Affinity::Downstream;
            let mut scroll = field.layout.caret(at, side).y - 14.0;
            for (i, width) in [18.0, 18.0, 36.0].into_iter().enumerate() {
                if i == 1 {
                    field.replace(1..2, "x\ny", Kind::Other, Time::default());
                    field.select(at + 2, at + 2);
                } else if i == 2 {
                    field.undo(Time::default());
                }
                let layout = &mut field.layout;
                let width = Some(width);
                layout.ensure(
                    &mut field.buf,
                    field.revision,
                    &style(),
                    width,
                    &FixedShaper,
                    mask,
                );
                assert!(layout.pending());
                layout.prepare(source(&field.buf), side, &mut scroll, 56.0, 56.0, false);
                let offset = layout.caret(field.buf.head, side).y - scroll;
                assert!(layout.refine(source(&field.buf), &mut scroll, 56.0).wrapped <= 256);
                assert_eq!(layout.caret(field.buf.head, side).y - scroll, offset);
                for k in layout.visible(scroll, 56.0) {
                    let p = layout.para(k);
                    let mut fresh = Lines::default();
                    p.shaped.wrap(width, &mut fresh);
                    assert_eq!(p.lines.lines, fresh.lines);
                }
            }
            for _ in 0..8 {
                field.layout.refine(source(&field.buf), &mut scroll, 56.0);
            }
            assert!(!field.layout.pending());
            check_against_fresh(&mut field, mask);
        }
    }

    #[test]
    fn a_narrow_resize_does_not_keep_a_line_per_glyph() {
        let paragraph = "alpha beta gamma delta epsilon ".repeat(2);
        let mut text = buf(&format!("{paragraph}\n").repeat(64));
        let mut layout = Layout::default();
        for (width, limit) in [(560.0, 8), (1.0, paragraph.len()), (560.0, 8)] {
            layout.ensure(
                &mut text,
                1,
                &style(),
                Some(width),
                &FixedShaper,
                Mask::Plain,
            );
            layout.prepare(
                source(&text),
                Affinity::Downstream,
                &mut 0.0,
                56.0,
                56.0,
                false,
            );
            assert!(!layout.pending());
            let capacity: usize = (0..64).map(|k| layout.para(k).lines.lines.capacity()).sum();
            assert!(capacity <= 64 * limit, "capacity {capacity} at {width}px");
        }
    }

    fn resize(layout: &mut Layout, text: &mut Buffer, rev: u64, width: Option<f32>) -> Work {
        layout.ensure(text, rev, &style(), width, &FixedShaper, Mask::Plain)
    }

    #[test]
    fn restyling_a_cold_field_keeps_the_same_byte_in_view() {
        let mut text = buf(&"a\n".repeat(512));
        text.head = 400 * 2;
        text.anchor = text.head;
        let mut layout = Layout::default();
        let mut field = style();
        field.max_lines = 4;
        let side = Affinity::Downstream;
        let mut scroll = 400.0 * 14.0 - 7.0;
        for height in [14.0, 23.0] {
            field.text.line_height = height;
            layout.ensure(&mut text, 1, &field, Some(100.0), &FixedShaper, Mask::Plain);
            layout.prepare(source(&text), side, &mut scroll, 56.0, 4.0 * height, false);
            assert_eq!(layout.caret(text.head, side).y - scroll, 7.0);
        }
    }

    #[test]
    fn releasing_a_draft_visits_one_block_per_step() {
        let mut text = buf(&"field\n".repeat(1024));
        let mut layout = Layout::default();
        resize(&mut layout, &mut text, 1, Some(200.0));
        let first = Arc::downgrade(&layout.para(0).shaped);
        let middle = Arc::downgrade(&layout.para(512).shaped);
        let last = Arc::downgrade(&layout.para(1024).shaped);
        let mut release = std::mem::take(&mut layout.paras).release();
        assert!(release());
        assert!(last.upgrade().is_none());
        assert!(middle.upgrade().is_some());
        assert!(first.upgrade().is_some());
        while release() {}
        assert!(middle.upgrade().is_none());
        assert!(first.upgrade().is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn anchoring_a_line_does_not_walk_its_hanging_spaces() {
        let len = EAGER_GLYPHS + 1;
        let mut text = buf(&" ".repeat(len));
        let mut layout = Layout::default();
        resize(&mut layout, &mut text, 1, Some(480.0));
        resize(&mut layout, &mut text, 1, Some(560.0));
        assert_eq!(layout.para(0).lines.lines.len(), 1);
        assert!(layout.pending());

        let mut instructions = |at| {
            text.head = at;
            text.anchor = at;
            layout.forget_anchor();
            let mut scroll = 0.0;
            let (_, sample) = ev_gauge::measure(|| {
                layout.prepare(
                    source(&text),
                    Affinity::Downstream,
                    &mut scroll,
                    56.0,
                    56.0,
                    false,
                )
            });
            sample.instructions
        };
        let start = instructions(0);
        let end = instructions(len);
        if start == 0 || end == 0 {
            eprintln!("per-thread instruction counts unavailable");
            return;
        }
        assert!(end < start * 4, "{start} vs {end} instructions");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn hitting_a_wrapped_line_does_not_walk_its_hanging_spaces() {
        fn instructions(prefix: usize, count: usize) -> u64 {
            let mut text = buf(&format!("{}{}", "x".repeat(prefix), " ".repeat(count)));
            let mut layout = Layout::default();
            resize(&mut layout, &mut text, 1, Some(480.0));
            let end = text.len();
            let mut rects = Vec::with_capacity(1);
            let ((), sample) = ev_gauge::measure(|| {
                let caret = layout.caret(end, Affinity::Downstream);
                assert_eq!(layout.index_at(Point::new(caret.x, caret.y)).0, end);
                layout.selection(end - 1..end, 0..1, 3.0, &mut rects);
                let mut right = None;
                rects[0].visit(caret.y..caret.y + caret.h, |rect| {
                    right = Some(rect.x + rect.w);
                });
                assert_eq!(right, Some(caret.x));
            });
            sample.instructions
        }
        // both the eager rectangles and those deferred to final clipping.
        for prefix in [143, 1103] {
            let short = instructions(prefix, 4096);
            let long = instructions(prefix, 131_072);
            if short == 0 || long == 0 {
                eprintln!("per-thread instruction counts unavailable");
                return;
            }
            assert!(long < short * 4, "{short} vs {long} instructions");
        }
    }

    #[test]
    fn a_visible_long_wrap_precedes_an_offscreen_one_and_reverses_cleanly() {
        let line = "a".repeat(EAGER_GLYPHS + 1);
        let mut text = buf(&format!("{line}\n{line}"));
        text.head = text.len() - 2;
        let mut layout = Layout::default();
        let side = Affinity::Downstream;
        let mut scroll = 0.0;
        resize(&mut layout, &mut text, 1, None);
        resize(&mut layout, &mut text, 1, Some(480.0));
        // the first actual width and both selection endpoints are eager.
        assert_eq!(
            layout
                .prepare(source(&text), side, &mut scroll, 56.0, 56.0, true)
                .wrapped,
            2
        );
        layout.refine(source(&text), &mut scroll, 56.0);
        assert!(!layout.pending());

        let old = Arc::clone(layout.para(1).lines.shared());
        for reverse in [true, false] {
            resize(&mut layout, &mut text, 1, Some(560.0));
            assert_eq!(
                layout
                    .prepare(source(&text), side, &mut scroll, 56.0, 56.0, false)
                    .wrapped,
                0
            );
            assert_eq!(layout.refine(source(&text), &mut scroll, 56.0).wrapped, 0);
            assert_eq!(layout.long.as_ref().unwrap().index, 1);
            if reverse {
                resize(&mut layout, &mut text, 1, Some(480.0));
                assert_eq!(layout.refine(source(&text), &mut scroll, 56.0).wrapped, 0);
                assert!(!layout.pending());
                assert!(layout.long.is_none());
                assert!(Arc::ptr_eq(&old, layout.para(1).lines.shared()));
            }
        }
        let mut wraps = 0;
        for _ in 0..12 {
            wraps += layout.refine(source(&text), &mut scroll, 56.0).wrapped;
        }
        assert_eq!(wraps, 2);
        assert!(!layout.pending());
        assert!(layout.para(1).generation < layout.para(0).generation);
        assert_eq!(layout.para(0).lines.lines, layout.para(1).lines.lines);
        // the caret is on the last row. clamp to the end of the draft.
        assert_eq!(scroll, layout.height() - 56.0);
        assert_eq!(layout.caret(text.head, side).y - scroll, 42.0);
    }

    #[test]
    fn a_new_caret_paragraph_can_pass_an_oversized_wrap_in_progress() {
        let mut text = buf(&format!(
            "{}\n{}",
            "x".repeat(4 * EAGER_GLYPHS),
            "y".repeat(EAGER_GLYPHS + 1)
        ));
        let mut layout = Layout::default();
        let side = Affinity::Downstream;
        let mut scroll = 0.0;
        resize(&mut layout, &mut text, 1, Some(480.0));
        resize(&mut layout, &mut text, 1, Some(560.0));
        layout.prepare(source(&text), side, &mut scroll, 56.0, 56.0, false);
        assert_eq!(layout.refine(source(&text), &mut scroll, 56.0).wrapped, 0);
        assert_eq!(layout.long.as_ref().unwrap().index, 0);

        // jump to the other paragraph while the first is still wrapping.
        // alternating after that must not restart both jobs indefinitely.
        for frame in 0..64 {
            text.head = if frame % 2 == 0 { text.len() - 2 } else { 0 };
            text.anchor = text.head;
            layout.forget_anchor();
            layout.prepare(source(&text), side, &mut scroll, 56.0, 56.0, true);
            layout.refine(source(&text), &mut scroll, 56.0);
            if frame == 0 {
                assert_eq!(layout.long.as_ref().unwrap().index, 1);
            }
            if !layout.pending() {
                break;
            }
        }
        assert!(!layout.pending());
        assert!(layout.para(1).generation < layout.para(0).generation);
        for k in 0..2 {
            let p = layout.para(k);
            let mut fresh = Lines::default();
            p.shaped.wrap(Some(560.0), &mut fresh);
            assert_eq!(p.lines.lines, fresh.lines);
        }
    }

    #[test]
    fn a_splice_moves_or_cancels_a_pending_wrap_with_its_paragraph() {
        let mut text = buf(&format!("a\n{}", "x".repeat(EAGER_GLYPHS + 1)));
        let mut layout = Layout::default();
        let mut scroll = 0.0;
        resize(&mut layout, &mut text, 1, Some(480.0));
        resize(&mut layout, &mut text, 1, Some(560.0));
        assert_eq!(layout.refine(source(&text), &mut scroll, 56.0).wrapped, 1);
        let cursor = |layout: &Layout| {
            let job = layout.long.as_ref().unwrap();
            std::ptr::from_ref(job.cursor.as_deref().unwrap())
        };
        let before = cursor(&layout);
        text.splice(0..0, "b\n");
        resize(&mut layout, &mut text, 2, Some(560.0));
        assert_eq!(layout.long.as_ref().unwrap().index, 2);
        assert_eq!(cursor(&layout), before);

        let old = Arc::downgrade(&layout.para(2).shaped);
        text.splice(10..11, "yy");
        resize(&mut layout, &mut text, 3, Some(560.0));
        assert!(old.upgrade().is_none());
        assert!(layout.long.is_none());
        assert_eq!(layout.refine(source(&text), &mut scroll, 56.0).wrapped, 0);
        assert!(!layout.pending());
        let mut fresh = Layout::default();
        resize(&mut fresh, &mut text, 3, Some(560.0));
        assert_eq!(fresh.para(2).lines.lines, layout.para(2).lines.lines);
    }

    #[test]
    fn restyling_masking_or_dropping_the_field_releases_the_pending_snapshot() {
        let mut text = buf(&"a".repeat(EAGER_GLYPHS + 1));
        let mut restyled = style();
        restyled.text.size += 1.0;
        for replacement in [
            Some((restyled, Mask::Plain)),
            Some((style(), Mask::Bullets)),
            None,
        ] {
            let mut layout = Layout::default();
            resize(&mut layout, &mut text, 1, Some(480.0));
            resize(&mut layout, &mut text, 1, Some(560.0));
            layout.refine(source(&text), &mut 0.0, 56.0);
            let old = Arc::downgrade(&layout.para(0).shaped);
            assert!(layout.long.is_some());
            if let Some((new_style, mask)) = replacement {
                layout.ensure(&mut text, 1, &new_style, Some(560.0), &FixedShaper, mask);
                assert!(!layout.pending());
                assert!(layout.long.is_none());
            } else {
                drop(layout);
            }
            assert!(old.upgrade().is_none());
        }
    }

    #[test]
    fn only_oversized_paragraphs_keep_their_old_wrap_during_resize() {
        let side = Affinity::Downstream;
        for len in [65536, 65537] {
            let mut text = buf(&"a".repeat(len));
            // leave room below the anchor at both widths.
            text.head = len - 200;
            text.anchor = text.head;
            let mut layout = Layout::default();
            resize(&mut layout, &mut text, 1, Some(480.0));
            let old = Arc::clone(layout.para(0).lines.shared());
            let generation = layout.para(0).generation;
            let mut scroll = layout.caret(text.head, side).y - 28.0;
            resize(&mut layout, &mut text, 1, Some(560.0));
            let eager = layout
                .prepare(source(&text), side, &mut scroll, 56.0, 56.0, false)
                .wrapped;
            assert_eq!(eager, u32::from(len == 65536));
            let mut wraps = eager + layout.refine(source(&text), &mut scroll, 56.0).wrapped;
            if len > 65536 {
                assert!(layout.pending());
                assert_eq!(wraps, 0);
                assert!(Arc::ptr_eq(layout.para(0).lines.shared(), &old));
                assert_eq!(layout.para(0).generation, generation);
                for _ in 0..8 {
                    wraps += layout.refine(source(&text), &mut scroll, 56.0).wrapped;
                }
            }
            assert!(!layout.pending());
            assert_eq!(wraps, 1);
            assert_ne!(layout.para(0).generation, generation);
            assert_eq!(layout.caret(text.head, side).y - scroll, 28.0);
            let mut fresh = Lines::default();
            layout.para(0).shaped.wrap(Some(560.0), &mut fresh);
            assert_eq!(layout.para(0).lines.lines, fresh.lines);
        }
    }

    #[test]
    fn long_paragraphs_bound_the_offscreen_work_by_glyphs_too() {
        let mut text = buf(&format!("{}\n", "abc ".repeat(2048)).repeat(12));
        text.head = 6 * 8193 + 4096;
        text.anchor = text.head;
        let mut layout = Layout::default();
        let side = Affinity::Downstream;
        for width in [480.0, 560.0] {
            layout.ensure(
                &mut text,
                1,
                &style(),
                Some(width),
                &FixedShaper,
                Mask::Plain,
            );
        }
        let mut scroll = layout.caret(text.head, side).y - 28.0;
        let visible = layout
            .prepare(source(&text), side, &mut scroll, 112.0, 112.0, false)
            .wrapped;
        let background = layout.refine(source(&text), &mut scroll, 112.0).wrapped;
        assert_eq!(layout.visible(scroll, 112.0), 6..7);
        assert_eq!((visible, background), (1, 2));
        assert!(layout.pending());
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
        assert_eq!(underlined(&layout.para(0)), vec![false, false]);
        assert_eq!(
            underlined(&layout.para(1)),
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
        assert!(underlined(&layout.para(1)).iter().all(|u| !u));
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
        assert_eq!(layout.line_metrics(5, Affinity::Upstream), (up.y, up.h));
        assert_eq!(
            layout.line_metrics(5, Affinity::Downstream),
            (down.y, down.h)
        );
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
