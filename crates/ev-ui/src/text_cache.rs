//! Shaped text kept by node id, so a steady frame shapes nothing.
//!
//! A label's entry holds its string (compared byte for byte each frame,
//! never hashed), the style it was shaped with, the shaped glyphs, and
//! the lines for the width it was last wrapped to. Shaping reruns only
//! when the string, the font, the size or the line height differs; the
//! paint fields (color, underline, strike, background) are not part of
//! that key, so an unmarked label updates the paint of its single run
//! and stamps a new revision, which changes the paint hash. Wrapping
//! reruns only when the width clamped to the natural width differs. A
//! label that has room for its whole text breaks no line however wide
//! its box gets.
//!
//! A node's entry is found through a hint (the slot the node at the same
//! index had last frame) before the id map, so a steady frame does no
//! hashing.
//!
//! A bounded queue keeps small, ordinary labels across short absences
//! such as switching menus. Other entries retire at the first omission.
//! Every shape or wrap stamps the entry with a fresh revision number, the
//! text identity that a paint unit's hash includes.
//!
//! A truncating label (`Truncate::End` or `Middle`) is one line: its text
//! up to the first newline, then `…`, is shaped once. The glyph advances
//! of that shaping give the legal cut points (glyph starts that are
//! grapheme boundaries) with their x positions, and the ellipsis's own
//! advance. For a width the entry builds `Lines` that draw pieces of the
//! one shaping side by side on the same baseline (the head, the ellipsis
//! glyphs, the tail), each line placed by `left`, so nothing is shaped
//! again when the width changes. The cut is redone only when the width
//! (clamped to the natural width) changes.
//!
//! Limits: text is left to right.

use std::collections::VecDeque;
use std::sync::Arc;

use ev_draw::geom::Size;
use ev_draw::text::{Line, Lines, Shaped, Shaper, StyleRun, TextStyle, shape};
use rustc_hash::FxHashMap;
#[cfg(test)]
use unicode_segmentation::UnicodeSegmentation;

use crate::id::Id;
use crate::style::Truncate;

/// Widths within this much of the natural width do not wrap.
const EPSILON: f32 = 1e-3;

/// A place where a truncated text may be cut: glyph `glyph` is the first
/// one after the cut, and `x` is the advance of everything before it.
#[derive(Copy, Clone)]
struct Cut {
    glyph: u32,
    x: f32,
}

/// What a truncating entry keeps from its shaping.
struct Cuts {
    /// The text's glyphs are `0..text_glyphs`; the ellipsis's follow.
    text_glyphs: u32,
    /// Legal cuts in order, the first at glyph 0 and the last after the
    /// text's last glyph.
    points: Vec<Cut>,
    /// None until a long end cut needs more than a short backward scan.
    /// Once checked, only nondecreasing points use binary search.
    end_indexed: Option<bool>,
    /// The advance of the ellipsis's glyphs.
    ellipsis: f32,
    /// The first line of the unwrapped shaping, whose vertical metrics
    /// every piece takes.
    proto: Line,
}

fn indexed_end_cuts(points: &[Cut]) -> bool {
    points.len() > 256 && points.is_sorted_by(|a, b| a.x <= b.x)
}

/// The last legal cut that fits the budget. A custom shaper may produce
/// negative or non-finite advances, so only search a verified monotone table.
fn end_cut(points: &[Cut], indexed: &mut Option<bool>, budget: f32) -> usize {
    // Certify only when a cut would otherwise scan far back. A short
    // scan needs no index, including on the first layout of a label.
    if *indexed != Some(false)
        && points[points.len().saturating_sub(8)].x > budget
        && *indexed.get_or_insert_with(|| indexed_end_cuts(points))
    {
        points
            .partition_point(|cut| cut.x <= budget)
            .saturating_sub(1)
    } else {
        points.iter().rposition(|cut| cut.x <= budget).unwrap_or(0)
    }
}

/// Grow both ends in turn, head first. Once one side stops fitting,
/// only the other can grow, even if later glyphs have negative advances.
fn middle_cut(points: &[Cut], budget: f32) -> (usize, usize) {
    let (mut head, mut tail) = (0, points.len() - 1);
    let total = points[tail].x;
    let fits = |h: usize, t: usize| h < t && points[h].x + (total - points[t].x) <= budget;
    while fits(head + 1, tail) {
        head += 1;
        if !fits(head, tail - 1) {
            while fits(head + 1, tail) {
                head += 1;
            }
            return (head, tail);
        }
        tail -= 1;
    }
    while fits(head, tail - 1) {
        tail -= 1;
    }
    (head, tail)
}

struct Entry {
    id: Id,
    text: String,
    style: TextStyle,
    wrap: bool,
    truncate: Truncate,
    /// Byte ranges of the text drawn in `mark` instead of `style`: the
    /// matches of a search, or the spans of inline Markdown.
    marks: Vec<std::ops::Range<usize>>,
    mark: TextStyle,
    /// The style of each mark, when they differ (inline Markdown); empty
    /// when every mark takes `mark`.
    mark_styles: Vec<TextStyle>,
    /// The text's first line and the ellipsis, as shaped for a truncating
    /// entry (`shaped` holds its glyphs); empty otherwise.
    shown: String,
    cuts: Option<Cuts>,
    shaped: Arc<Shaped>,
    lines: Arc<Lines>,
    natural: f32,
    min_content: f32,
    /// The width the lines were broken for; NaN when they are not.
    key: f32,
    rev: u64,
    // recoloring changes the paint revision but keeps the glyphs and lines.
    glyph_rev: u64,
    /// For an entry whose shaped text and lines come from the owner (a
    /// text field's paragraphs): the owner's number for them.
    external: Option<u64>,
}

// Bound the extra slots and their payloads independently. Age counts
// built frames, so an idle window holds at most the same bounded set.
const IDLE_LABELS: usize = 192;
const IDLE_FRAMES: u64 = 180;
const IDLE_BYTES: usize = 2048;

// keep ordinary width changes and edits allocation-free in these buffers.
// trim larger ones below a quarter full, leaving room for nearby sizes.
fn trim_excess<T>(buffer: &mut Vec<T>) {
    let capacity = buffer.capacity();
    if capacity * size_of::<T>() > IDLE_BYTES && capacity / 4 > buffer.len() {
        buffer.shrink_to_fit();
    }
}

impl Entry {
    fn small_label(&self) -> bool {
        if self.external.is_some()
            || self.truncate != Truncate::None
            || self.cuts.is_some()
            || self.marks.capacity() != 0
            || self.mark_styles.capacity() != 0
            || self.text.capacity() > 128
            || self.shaped.glyphs().len() > 128
        {
            return false;
        }
        self.text.capacity()
            + self.shown.capacity()
            + size_of::<Shaped>()
            + self.shaped.heap_bytes()
            + size_of::<Lines>()
            + self.lines.lines.capacity() * size_of::<Line>()
            + 4 * size_of::<usize>() // two Arc headers
            <= IDLE_BYTES
    }
}

/// What a label needs from its entry to take part in layout.
#[derive(Copy, Clone)]
pub(crate) struct TextSizes {
    pub slot: u32,
    pub natural: f32,
    pub min_content: f32,
    pub height: f32,
    pub rev: u64,
}

/// The matches of a text and the style they are drawn in.
pub(crate) struct Marked<'a> {
    pub ranges: &'a [std::ops::Range<usize>],
    pub style: &'a TextStyle,
    /// The style of each range, parallel to `ranges`; empty when every
    /// range takes `style`.
    pub styles: &'a [TextStyle],
}

/// The fields of a style that decide the glyphs and their positions.
#[derive(PartialEq)]
struct ShapeFields {
    font: ev_draw::text::FontId,
    size: u32,
    line_height: u32,
}

/// The fields of a style that only change how the glyphs are drawn.
#[derive(PartialEq)]
struct PaintFields {
    paint: ev_draw::color::Paint,
    underline: bool,
    strike: bool,
    background: Option<ev_draw::color::Paint>,
}

/// Splits a style into what shapes and what paints. The destructuring is
/// exhaustive on purpose: a field added to `TextStyle` does not compile
/// until it is put on one side, so it cannot be forgotten by the cache.
fn split(style: &TextStyle) -> (ShapeFields, PaintFields) {
    let TextStyle {
        font,
        size,
        line_height,
        paint,
        underline,
        strike,
        background,
    } = *style;
    (
        ShapeFields {
            font,
            size: size.to_bits(),
            line_height: line_height.to_bits(),
        },
        PaintFields {
            paint,
            underline,
            strike,
            background,
        },
    )
}

/// All labels' shaped text.
pub(crate) struct TextCache {
    map: FxHashMap<Id, u32>,
    entries: Vec<Entry>,
    // one stamp per slot, zero for idle or vacant slots. copying a cached range
    // touches only these stamps, without loading each label's payload.
    seen: Vec<u64>,
    free: Vec<u32>,
    // still in the id map but invisible to slot hints and cached touches.
    // a return marks the slot live again. compact once before eviction.
    idle: VecDeque<(u32, u64)>,
    returned: usize,
    /// The payload of a slot that holds nothing, shared by all of them.
    empty: (Arc<Shaped>, Arc<Lines>),
    epoch: u64,
    // live at frame start and not yet touched. new entries start seen.
    unseen: usize,
    next_rev: u64,
    /// Counters for the frame being built.
    pub shaped: u32,
    pub wrapped: u32,
    /// The style runs of a marked label being shaped, reused.
    runs: Vec<StyleRun>,
}

impl TextCache {
    pub fn new() -> Self {
        Self {
            map: FxHashMap::default(),
            entries: Vec::new(),
            seen: Vec::new(),
            free: Vec::new(),
            idle: VecDeque::new(),
            returned: 0,
            empty: (
                Arc::new(shape(&NoShaper, "", &[])),
                Arc::new(Lines::default()),
            ),
            epoch: 1,
            unseen: 0,
            next_rev: 1,
            shaped: 0,
            wrapped: 0,
            runs: Vec::new(),
        }
    }

    /// Starts a frame: resets the counters.
    pub fn begin(&mut self) {
        self.epoch = self.epoch.checked_add(1).expect("text cache epoch");
        self.unseen = self.map.len() - self.idle.len() + self.returned;
        self.shaped = 0;
        self.wrapped = 0;
    }

    fn stamp(&mut self) -> u64 {
        self.next_rev += 1;
        self.next_rev
    }

    /// The entry of label `id`, shaped again only if `text` or the shape
    /// of `style` differs from what it holds. `hint` is a slot to try
    /// before the id map.
    #[cfg(test)]
    pub fn label(
        &mut self,
        shaper: &dyn Shaper,
        id: Id,
        hint: Option<u32>,
        text: &str,
        style: &TextStyle,
        wrap: bool,
    ) -> TextSizes {
        self.label_truncating(shaper, id, hint, text, style, wrap, Truncate::None)
    }

    /// Like [`TextCache::label`], for a label that is cut with an
    /// ellipsis when it has less room than its text (`wrap` is ignored
    /// then: a truncating label is one line).
    #[allow(clippy::too_many_arguments)] // one call site, each argument its own thing
    pub fn label_truncating(
        &mut self,
        shaper: &dyn Shaper,
        id: Id,
        hint: Option<u32>,
        text: &str,
        style: &TextStyle,
        wrap: bool,
        truncate: Truncate,
    ) -> TextSizes {
        let plain = Marked {
            ranges: &[],
            style,
            styles: &[],
        };
        self.label_cut(shaper, (id, hint), (text, style, wrap), truncate, &plain)
    }

    /// Like [`TextCache::label_truncating`], with the byte `ranges` of
    /// `text` in the marks' styles: they are part of the one shaping, so
    /// an ellipsis comes where the whole text is cut, and wrapped lines
    /// break where the whole text does.
    pub fn label_marked(
        &mut self,
        shaper: &dyn Shaper,
        (id, hint): (Id, Option<u32>),
        (text, style, wrap): (&str, &TextStyle, bool),
        truncate: Truncate,
        marked: &Marked<'_>,
    ) -> TextSizes {
        self.label_cut(shaper, (id, hint), (text, style, wrap), truncate, marked)
    }

    fn label_cut(
        &mut self,
        shaper: &dyn Shaper,
        (id, hint): (Id, Option<u32>),
        (text, style, wrap): (&str, &TextStyle, bool),
        truncate: Truncate,
        marked: &Marked<'_>,
    ) -> TextSizes {
        let wrap = wrap && truncate == Truncate::None;
        let slot = self.slot(id, hint);
        let e = self.mark(slot);
        let ((held_shape, held_paint), (shape_now, paint_now)) = (split(&e.style), split(style));
        // a marked text keeps its shape under any style change: the runs
        // are shaped together, so a paint change shapes again
        let marks_moved = e.marks != marked.ranges
            || (!marked.ranges.is_empty()
                && (e.mark != *marked.style
                    || e.mark_styles != marked.styles
                    || held_paint != paint_now));
        if e.rev == 0
            || e.external.is_some()
            || e.text != text
            || held_shape != shape_now
            || e.truncate != truncate
            || marks_moved
        {
            e.external = None;
            e.text.clear();
            e.text.push_str(text);
            e.style = *style;
            e.truncate = truncate;
            e.marks.clear();
            e.marks.extend_from_slice(marked.ranges);
            e.mark = *marked.style;
            e.mark_styles.clear();
            e.mark_styles.extend_from_slice(marked.styles);
            let rev = self.stamp();
            Self::reshape(
                shaper,
                &mut self.entries[slot as usize],
                (wrap, rev),
                &mut self.runs,
            );
            self.shaped += 1;
        } else {
            if held_paint != paint_now {
                e.style = *style;
                let rev = self.stamp();
                let e = &mut self.entries[slot as usize];
                // unmarked labels have one run, including any ellipsis.
                // preserve snapshots held by readers of an earlier frame.
                Arc::make_mut(&mut e.shaped).set_run_paint(0, style);
                e.rev = rev;
            }
            // a color change and a line rule change can come together
            if self.entries[slot as usize].wrap != wrap {
                self.entries[slot as usize].wrap = wrap;
                if wrap {
                    // the lines on hand are the natural ones
                    let e = &mut self.entries[slot as usize];
                    e.key = e.natural;
                } else {
                    let rev = self.stamp();
                    Self::break_lines(&mut self.entries[slot as usize], None, rev);
                    self.wrapped += 1;
                }
            }
        }
        let e = &self.entries[slot as usize];
        TextSizes {
            slot,
            natural: e.natural,
            min_content: if wrap || e.cuts.is_some() {
                e.min_content
            } else {
                e.natural
            },
            height: e.lines.size.h,
            rev: e.rev,
        }
    }

    /// The entry of a text whose glyphs and lines the owner made, such as
    /// a paragraph of a text field: nothing is shaped or wrapped here. The
    /// entry takes a new revision when the parts change. generations are
    /// local to an owner, so a new field state under the same id must
    /// also match the retained allocations. layout never wraps this text.
    pub fn external(
        &mut self,
        id: Id,
        hint: Option<u32>,
        shaped: &Arc<Shaped>,
        lines: &Arc<Lines>,
        generation: u64,
    ) -> TextSizes {
        let slot = self.slot(id, hint);
        let held = &self.entries[slot as usize];
        let rev = if held.external == Some(generation)
            && Arc::ptr_eq(&held.shaped, shaped)
            && Arc::ptr_eq(&held.lines, lines)
        {
            None
        } else {
            Some(self.stamp())
        };
        let e = self.mark(slot);
        if let Some(rev) = rev {
            e.external = Some(generation);
            e.text.clear();
            e.wrap = false;
            e.truncate = Truncate::None;
            e.cuts = None;
            e.shaped = Arc::clone(shaped);
            e.lines = Arc::clone(lines);
            e.natural = shaped.width();
            e.min_content = e.natural;
            e.key = f32::NAN;
            e.rev = rev;
            e.glyph_rev = rev;
        }
        TextSizes {
            slot,
            natural: e.natural,
            min_content: e.natural,
            height: e.lines.size.h,
            rev: e.rev,
        }
    }

    #[inline]
    fn slot(&mut self, id: Id, hint: Option<u32>) -> u32 {
        if let Some(slot) = hint
            && self
                .seen
                .get(slot as usize)
                .is_some_and(|&stamp| stamp != 0)
            && self.entries[slot as usize].id == id
        {
            return slot;
        }
        let Some(&slot) = self.map.get(&id) else {
            return self.insert(id);
        };
        if self.seen[slot as usize] == 0 {
            // only a map lookup can reactivate an omitted label.
            // it did not count toward unseen at the start of the frame.
            self.seen[slot as usize] = self.epoch;
            self.returned += 1;
        }
        slot
    }

    #[inline(never)]
    fn insert(&mut self, id: Id) -> u32 {
        let fresh = Entry {
            id,
            text: String::new(),
            // revision zero forces the first label call to shape.
            style: TextStyle {
                font: ev_draw::text::FontId(u16::MAX),
                size: f32::NAN,
                line_height: f32::NAN,
                paint: ev_draw::color::Paint::indexed(0),
                underline: false,
                strike: false,
                background: None,
            },
            wrap: false,
            truncate: Truncate::None,
            marks: Vec::new(),
            mark_styles: Vec::new(),
            mark: TextStyle {
                font: ev_draw::text::FontId(u16::MAX),
                size: f32::NAN,
                line_height: f32::NAN,
                paint: ev_draw::color::Paint::indexed(0),
                underline: false,
                strike: false,
                background: None,
            },
            shown: String::new(),
            cuts: None,
            shaped: Arc::clone(&self.empty.0),
            lines: Arc::clone(&self.empty.1),
            natural: 0.0,
            min_content: 0.0,
            key: f32::NAN,
            rev: 0,
            glyph_rev: 0,
            external: None,
        };
        let slot = if let Some(slot) = self.free.pop() {
            self.entries[slot as usize] = fresh;
            self.seen[slot as usize] = self.epoch;
            slot
        } else {
            self.entries.push(fresh);
            self.seen.push(self.epoch);
            // Grow the queues with the slots. Otherwise an unchanged
            // frame can allocate just because an idle label expires.
            // The free list is empty whenever we add a slot.
            self.free.reserve(self.entries.len());
            let idle = self.entries.len().min(IDLE_LABELS);
            self.idle.reserve(idle - self.idle.len());
            u32::try_from(self.entries.len() - 1).unwrap_or(u32::MAX)
        };
        self.map.insert(id, slot);
        slot
    }

    // keep shaping and truncation setup out of the warm label path.
    #[inline(never)]
    fn reshape(
        shaper: &dyn Shaper,
        e: &mut Entry,
        (wrap, rev): (bool, u64),
        scratch: &mut Vec<StyleRun>,
    ) {
        if e.truncate != Truncate::None {
            Self::reshape_truncating(shaper, e, rev, scratch);
            return;
        }
        e.cuts = None;
        e.shown = String::new();
        let single;
        let runs: &[StyleRun] = if e.marks.is_empty() {
            single = [StyleRun {
                len: u32::try_from(e.text.len()).unwrap_or(u32::MAX),
                style: e.style,
            }];
            &single
        } else {
            Self::marked_runs(e, e.text.len(), e.text.len(), scratch);
            scratch
        };
        let glyphs = shape(shaper, &e.text, runs);
        e.natural = glyphs.width();
        e.min_content = glyphs.min_width();
        e.shaped = Arc::new(glyphs);
        e.wrap = wrap;
        // the natural lines; a narrower width wraps in the layout pass
        e.key = e.natural;
        Self::break_lines(e, None, rev);
    }

    /// The style runs of the first `line_len` bytes of an entry's text
    /// and what follows them up to `total` bytes (a truncating entry's
    /// ellipsis): the marks in their styles, the rest in the base one.
    fn marked_runs(e: &Entry, line_len: usize, total: usize, runs: &mut Vec<StyleRun>) {
        let len = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        runs.clear();
        let mut at = 0;
        for (index, mark) in e.marks.iter().enumerate() {
            let (start, end) = (mark.start.max(at), mark.end.min(line_len));
            if start >= end || !e.text.is_char_boundary(start) || !e.text.is_char_boundary(end) {
                continue;
            }
            if start > at {
                runs.push(StyleRun {
                    len: len(start - at),
                    style: e.style,
                });
            }
            runs.push(StyleRun {
                len: len(end - start),
                style: e.mark_styles.get(index).copied().unwrap_or(e.mark),
            });
            at = end;
        }
        // the rest of the line and the ellipsis
        if total > at {
            runs.push(StyleRun {
                len: len(total - at),
                style: e.style,
            });
        }
    }

    /// Shapes the first line and an ellipsis in one call, and derives the
    /// cut points from the glyph advances.
    #[allow(clippy::cast_possible_truncation)] // glyph counts are below 4 GiB
    fn reshape_truncating(
        shaper: &dyn Shaper,
        e: &mut Entry,
        rev: u64,
        scratch: &mut Vec<StyleRun>,
    ) {
        let line = e.text.split('\n').next().unwrap_or("");
        let line_len = line.len();
        e.shown.clear();
        e.shown.push_str(line);
        e.shown.push('\u{2026}');
        // no marks: the one run lives on the stack, as it always did
        let single;
        let runs: &[StyleRun] = if e.marks.is_empty() {
            single = [StyleRun {
                len: u32::try_from(e.shown.len()).unwrap_or(u32::MAX),
                style: e.style,
            }];
            &single
        } else {
            Self::marked_runs(e, line_len, e.shown.len(), scratch);
            scratch
        };
        let whole = shape(shaper, &e.shown, runs);
        let glyphs = whole.glyphs();
        let text_glyphs = glyphs
            .iter()
            .position(|g| g.cluster as usize >= line_len)
            .unwrap_or(glyphs.len());
        // one possible cut per glyph, plus the end. even empty text has both
        // endpoints. edits reuse the buffer and recheck monotonicity.
        let mut cuts = e
            .cuts
            .take()
            .map_or_else(|| Vec::with_capacity(text_glyphs.max(1) + 1), |c| c.points);
        cuts.clear();
        cuts.push(Cut { glyph: 0, x: 0.0 });
        // cut only at cluster starts on grapheme boundaries. shaping
        // already recorded which glyphs join the prior text unit. keep
        // the furthest cluster so backward glyphs cannot reopen a cut.
        let mut furthest = 0;
        let mut x = 0.0f32;
        for (k, g) in glyphs[..text_glyphs].iter().enumerate() {
            if k > 0 && g.cluster != glyphs[k - 1].cluster {
                if g.cluster >= furthest && !whole.glyph_is_joined(k) {
                    cuts.push(Cut { glyph: k as u32, x });
                }
                furthest = furthest.max(g.cluster);
            }
            x += g.advance;
        }
        cuts.push(Cut {
            glyph: text_glyphs as u32,
            x,
        });
        trim_excess(&mut cuts);
        let ellipsis: f32 = glyphs[text_glyphs..].iter().map(|g| g.advance).sum();
        // take vertical metrics from the uncut line before filling in the pieces.
        let mut temporary = Lines::default();
        let unwrapped = Arc::get_mut(&mut e.lines).unwrap_or(&mut temporary);
        whole.wrap(None, unwrapped);
        let proto = unwrapped.lines.first().cloned().unwrap_or(Line {
            glyphs: 0..0,
            bytes: 0..0,
            width: 0.0,
            left: 0.0,
            top: 0.0,
            baseline: 0.0,
            height: 0.0,
        });
        e.wrap = false;
        e.natural = x;
        // it can always shrink to the ellipsis
        e.min_content = ellipsis.min(x);
        e.shaped = Arc::new(whole);
        let end_indexed = (e.truncate != Truncate::End || cuts.len() <= 256).then_some(false);
        e.cuts = Some(Cuts {
            text_glyphs: text_glyphs as u32,
            points: cuts,
            end_indexed,
            ellipsis,
            proto,
        });
        e.key = e.natural;
        Self::cut_lines(e, None);
        e.rev = rev;
        e.glyph_rev = rev;
    }

    /// Writes the whole text if it fits (`None`), or pieces around the ellipsis.
    #[allow(clippy::cast_possible_truncation)] // glyph counts are below 4 GiB
    fn cut_lines(e: &mut Entry, width: Option<f32>) {
        let Some(c) = &mut e.cuts else {
            e.lines = Arc::default();
            return;
        };
        let glyphs = e.shaped.glyphs();
        let last = c.points.len() - 1;
        let (head, tail) = match width {
            None => (last, last),
            Some(width) => {
                let budget = width - c.ellipsis + EPSILON;
                if e.truncate == Truncate::Middle {
                    middle_cut(&c.points, budget)
                } else {
                    (end_cut(&c.points, &mut c.end_indexed, budget), last)
                }
            }
        };

        let at = |glyph: u32| glyphs.get(glyph as usize).map_or(u32::MAX, |g| g.cluster);
        Self::write_lines(&mut e.lines, |lines| {
            let count =
                usize::from(head > 0) + usize::from(width.is_some()) + usize::from(tail < last);
            lines.lines.clear();
            lines.lines.reserve_exact(count);
            let mut left = 0.0f32;
            let mut push = |from: u32, to: u32, width: f32| {
                let bytes_end = at(to).min(e.shown.len() as u32);
                lines.lines.push(Line {
                    glyphs: from..to,
                    bytes: at(from).min(bytes_end)..bytes_end,
                    width,
                    left,
                    ..c.proto.clone()
                });
                left += width;
            };
            // shaping accumulated each prefix and the ellipsis in glyph order.
            if head > 0 {
                push(0, c.points[head].glyph, c.points[head].x);
            }
            if width.is_some() {
                push(c.text_glyphs, glyphs.len() as u32, c.ellipsis);
            }
            if tail < last {
                // subtracting two rounded prefixes would change the tail's width.
                let start = c.points[tail].glyph;
                let advance = glyphs[start as usize..c.text_glyphs as usize]
                    .iter()
                    .map(|g| g.advance)
                    .sum();
                push(start, c.text_glyphs, advance);
            }
            lines.size = Size::new(left, c.proto.height);
            trim_excess(&mut lines.lines);
        });
    }

    /// A retained chunk may still read these lines. Replace shared storage
    /// from scratch so we never clone a layout we are about to overwrite.
    fn write_lines(slot: &mut Arc<Lines>, write: impl FnOnce(&mut Lines)) {
        if let Some(lines) = Arc::get_mut(slot) {
            write(lines);
        } else {
            let mut lines = Lines::default();
            write(&mut lines);
            *slot = Arc::new(lines);
        }
    }

    fn break_lines(e: &mut Entry, width: Option<f32>, rev: u64) {
        Self::write_lines(&mut e.lines, |lines| {
            let previous = lines.lines.len();
            e.shaped.wrap(width, lines);
            // hanging spaces inflate the reservation. trim it only when the
            // text fits again or the actual line count also drops sharply.
            if width.is_none() || lines.lines.len() < previous / 4 {
                trim_excess(&mut lines.lines);
            }
        });
        e.rev = rev;
        e.glyph_rev = rev;
    }

    /// Breaks a wrapping label for `width` and returns the text's height.
    /// Does nothing when the effective width is the one already used.
    pub fn wrap_to(&mut self, slot: u32, width: f32) -> f32 {
        let e = &self.entries[slot as usize];
        if e.cuts.is_some() {
            let width = if width.is_nan() { 0.0 } else { width.max(0.0) };
            let fits = width >= e.natural - EPSILON;
            let key = if fits { e.natural } else { width };
            if e.key.is_nan() || (e.key - key).abs() > f32::EPSILON {
                let rev = self.stamp();
                let e = &mut self.entries[slot as usize];
                e.key = key;
                Self::cut_lines(e, if fits { None } else { Some(key) });
                e.rev = rev;
                e.glyph_rev = rev;
                self.wrapped += 1;
            }
        } else if e.wrap {
            let width = if width.is_nan() { 0.0 } else { width.max(0.0) };
            let fits = width >= e.natural - EPSILON;
            let key = if fits { e.natural } else { width };
            if e.key.is_nan() || (e.key - key).abs() > f32::EPSILON {
                let rev = self.stamp();
                let e = &mut self.entries[slot as usize];
                e.key = key;
                Self::break_lines(e, if fits { None } else { Some(key) }, rev);
                self.wrapped += 1;
            }
        }
        self.entries[slot as usize].lines.size.h
    }

    /// The revision that identifies this entry's glyphs and lines.
    pub fn rev(&self, slot: u32) -> u64 {
        self.entries[slot as usize].rev
    }

    /// the last shape or line break, excluding paint-only recolors.
    pub fn glyph_rev(&self, slot: u32) -> u64 {
        self.entries[slot as usize].glyph_rev
    }

    /// The shaped text and its lines, for painting.
    pub fn parts(&self, slot: u32) -> (&Arc<Shaped>, &Arc<Lines>) {
        let e = &self.entries[slot as usize];
        (&e.shaped, &e.lines)
    }

    /// Marks an entry as used this frame, for a label that was copied
    /// rather than declared.
    #[inline]
    pub fn touch(&mut self, slot: u32) {
        if let Some(stamp) = self.seen.get_mut(slot as usize)
            && *stamp != 0
            && *stamp != self.epoch
        {
            *stamp = self.epoch;
            self.unseen -= 1;
        }
    }

    fn mark(&mut self, slot: u32) -> &mut Entry {
        self.touch(slot);
        &mut self.entries[slot as usize]
    }

    /// Weak references to the payloads of the live entries.
    pub fn payloads(&self) -> Vec<(std::sync::Weak<Shaped>, std::sync::Weak<Lines>)> {
        self.entries
            .iter()
            .zip(&self.seen)
            .filter_map(|(e, &stamp)| (stamp != 0).then_some(e))
            .map(|e| (Arc::downgrade(&e.shaped), Arc::downgrade(&e.lines)))
            .collect()
    }

    fn retire(&mut self, slot: u32) {
        let e = &mut self.entries[slot as usize];
        self.map.remove(&e.id);
        e.text = String::new();
        e.shown = String::new();
        e.cuts = None;
        e.marks = Vec::new();
        e.mark_styles = Vec::new();
        e.shaped = Arc::clone(&self.empty.0);
        e.lines = Arc::clone(&self.empty.1);
        e.external = None;
        self.free.push(slot);
    }

    // reclaim stale reservations before evicting the oldest absences.
    // expiration must run even if every live label was seen.
    pub fn sweep(&mut self) {
        if std::mem::take(&mut self.returned) != 0 {
            self.idle.retain(|&(slot, _)| self.seen[slot as usize] == 0);
        }
        while let Some(&(slot, last)) = self.idle.front() {
            if self.epoch - last < IDLE_FRAMES {
                break;
            }
            self.idle.pop_front();
            self.retire(slot);
        }
        // stable frames need no pass over the cache's high-water mark.
        if self.unseen == 0 {
            return;
        }
        for index in 0..self.seen.len() {
            let last = self.seen[index];
            if last != 0 && last != self.epoch {
                self.seen[index] = 0;
                let slot = u32::try_from(index).unwrap_or(u32::MAX);
                if self.entries[index].small_label() {
                    if self.idle.len() == IDLE_LABELS {
                        let (oldest, _) = self.idle.pop_front().unwrap();
                        self.retire(oldest);
                    }
                    self.idle.push_back((slot, last));
                } else {
                    self.retire(slot);
                }
            }
        }
        self.unseen = 0;
    }
}

/// A shaper for the empty placeholder text only.
struct NoShaper;

impl Shaper for NoShaper {
    fn font(&self, _family: &str, _weight: u16, _italic: bool) -> ev_draw::text::FontId {
        ev_draw::text::FontId(0)
    }

    fn metrics(&self, _font: ev_draw::text::FontId) -> ev_draw::text::FontMetrics {
        ev_draw::text::FontMetrics {
            ascent: 0.0,
            descent: 0.0,
            line_gap: 0.0,
        }
    }

    fn shape(&self, _text: &str, _runs: &[StyleRun], _out: &mut Vec<ev_draw::text::ShapedGlyph>) {}

    fn rasterize(&self, _key: ev_draw::atlas::GlyphKey, _out: &mut ev_draw::atlas::Bitmap) {}
}

#[cfg(test)]
mod tests {
    use ev_draw::color::Paint;
    use ev_draw::text::{FixedShaper, FontId, ShapedGlyph};

    use super::*;

    fn style() -> TextStyle {
        TextStyle {
            font: FontId(0),
            size: 10.0,
            line_height: 12.0,
            paint: Paint::indexed(3),
            underline: false,
            strike: false,
            background: None,
        }
    }

    #[test]
    fn end_cut_index_matches_the_last_fitting_point() {
        let mut points: Vec<_> = (0_u16..512)
            .map(|n| Cut {
                glyph: u32::from(n),
                x: f32::from(n / 2),
            })
            .collect();
        assert!(indexed_end_cuts(&points));
        let check = |points: &[Cut]| {
            let mut indexed = (points.len() <= 256).then_some(false);
            for budget in [-1.0, f32::NAN, f32::INFINITY]
                .into_iter()
                .chain((0_u16..520).map(|n| f32::from(n) * 0.5))
            {
                assert_eq!(
                    end_cut(points, &mut indexed, budget),
                    points.iter().rposition(|cut| cut.x <= budget).unwrap_or(0)
                );
            }
            assert_eq!(indexed, Some(indexed_end_cuts(points)));
        };
        check(&points);
        // Negative advances can make the cut positions decrease; preserve
        // the last fitting point, not just the first prefix that fits.
        points[350].x = 4.0;
        assert!(!indexed_end_cuts(&points));
        check(&points);
        points[350].x = f32::NAN;
        assert!(!indexed_end_cuts(&points));
        check(&points);
        assert!(!indexed_end_cuts(&points[..128]));
        check(&points[..128]);
    }

    #[test]
    fn shaped_unit_cuts_match_the_previous_grapheme_walk() {
        struct Reordered;
        impl Shaper for Reordered {
            fn font(&self, family: &str, weight: u16, italic: bool) -> FontId {
                FixedShaper.font(family, weight, italic)
            }
            fn metrics(&self, font: FontId) -> ev_draw::text::FontMetrics {
                FixedShaper.metrics(font)
            }
            fn shape(&self, text: &str, runs: &[StyleRun], out: &mut Vec<ShapedGlyph>) {
                let start = out.len();
                FixedShaper.shape(text, runs, out);
                if out.len() >= start + 7 {
                    out[start + 1].cluster = out[start].cluster;
                    out.swap(start + 2, start + 4);
                    if let Some(mark) = text.find('\u{301}') {
                        out[start + 3].cluster = u32::try_from(mark).unwrap();
                    }
                }
            }
            fn rasterize(&self, key: ev_draw::atlas::GlyphKey, out: &mut ev_draw::atlas::Bitmap) {
                FixedShaper.rasterize(key, out);
            }
        }
        for shaper in [&FixedShaper as &dyn Shaper, &Reordered] {
            let mut cache = TextCache::new();
            cache.begin();
            for (number, line) in [
                "",
                "plain ASCII",
                "a\u{301}e\u{301}日本",
                "👩‍👩‍👧‍👦🇨🇦🫶🏽 hello",
                "\r\t spaces",
                "देवनागरी 한국어 العربية",
            ]
            .iter()
            .enumerate()
            {
                let text = line.repeat(100);
                let slot = cache
                    .label_truncating(
                        shaper,
                        Id::new("cuts").with(number as u64),
                        None,
                        &text,
                        &style(),
                        false,
                        Truncate::End,
                    )
                    .slot;
                let entry = &cache.entries[slot as usize];
                let cuts = entry.cuts.as_ref().unwrap();
                let glyphs = &entry.shaped.glyphs()[..cuts.text_glyphs as usize];
                let mut expected = vec![(0, 0.0f32.to_bits())];
                let mut previous = text.grapheme_indices(true).map(|(at, _)| at).peekable();
                let mut x = 0.0f32;
                for (k, glyph) in glyphs.iter().enumerate() {
                    if k > 0 && glyph.cluster != glyphs[k - 1].cluster {
                        let at = glyph.cluster as usize;
                        while previous.next_if(|&b| b < at).is_some() {}
                        if previous.peek() == Some(&at) {
                            expected.push((u32::try_from(k).unwrap(), x.to_bits()));
                        }
                    }
                    x += glyph.advance;
                }
                expected.push((cuts.text_glyphs, x.to_bits()));
                assert_eq!(
                    cuts.points
                        .iter()
                        .map(|cut| (cut.glyph, cut.x.to_bits()))
                        .collect::<Vec<_>>(),
                    expected,
                    "{line:?}"
                );
            }
        }
    }

    #[test]
    fn a_shorter_title_releases_excess_cut_points() {
        let mut cache = TextCache::new();
        let long = "x".repeat(4096);
        for text in [long.as_str(), "abc", ""] {
            cache.begin();
            let slot = cache
                .label_truncating(
                    &FixedShaper,
                    Id::new("title"),
                    None,
                    text,
                    &style(),
                    false,
                    Truncate::End,
                )
                .slot;
            let cuts = &cache.entries[slot as usize].cuts.as_ref().unwrap().points;
            assert_eq!(cuts.len(), text.len().max(1) + 1);
            assert!(cuts.capacity() <= cuts.len() * 2);
        }
    }

    #[test]
    fn middle_truncation_never_reopens_a_side() {
        // negative advances on the other side can make an earlier cut fit again.
        let cuts = |xs: [f32; 5]| xs.map(|x| Cut { glyph: 0, x });
        assert_eq!(middle_cut(&cuts([0.0, 3.0, 1.0, 6.0, 4.0]), 2.0), (0, 3));
        assert_eq!(middle_cut(&cuts([0.0, 1.0, -1.0, 3.0, 5.0]), 2.0), (2, 4));
    }

    #[test]
    fn each_ellipsis_piece_uses_its_own_glyph_advances() {
        let text = "ae\u{301}日本".repeat(96);
        let style = TextStyle {
            size: 12.0,
            ..style()
        };
        for mode in [Truncate::End, Truncate::Middle] {
            let mut cache = TextCache::new();
            cache.begin();
            let sizes = cache.label_truncating(
                &FixedShaper,
                Id::new("title"),
                None,
                &text,
                &style,
                false,
                mode,
            );
            for width in [0.0, 65.0, 739.0, sizes.natural - 1.0, sizes.natural] {
                cache.wrap_to(sizes.slot, width);
                let (shaped, lines) = cache.parts(sizes.slot);
                let mut left = 0.0_f32;
                for piece in &lines.lines {
                    let glyphs =
                        &shaped.glyphs()[piece.glyphs.start as usize..piece.glyphs.end as usize];
                    let advance: f32 = glyphs.iter().map(|g| g.advance).sum();
                    assert_eq!(piece.left.to_bits(), left.to_bits());
                    assert_eq!(piece.width.to_bits(), advance.to_bits());
                    left += advance;
                }
                assert_eq!(lines.size.w.to_bits(), left.to_bits());
            }
        }
    }

    #[test]
    fn indexed_end_truncation_keeps_the_same_lines_and_grapheme_cuts() {
        let mut cache = TextCache::new();
        cache.begin();
        let text = "ae\u{301}日本".repeat(240);
        let slot = cache
            .label_truncating(
                &FixedShaper,
                Id::new("long"),
                None,
                &text,
                &style(),
                false,
                Truncate::End,
            )
            .slot;
        let entry = &mut cache.entries[slot as usize];
        assert_eq!(entry.cuts.as_ref().unwrap().end_indexed, None);
        TextCache::cut_lines(entry, Some(entry.natural - 1.0));
        assert_eq!(entry.cuts.as_ref().unwrap().end_indexed, None);
        TextCache::cut_lines(entry, Some(0.0));
        assert_eq!(entry.cuts.as_ref().unwrap().end_indexed, Some(true));
        for width in (0_u16..300)
            .map(|n| f32::from(n) * 20.0)
            .chain([entry.natural - 1.0, entry.natural - 30.0])
        {
            TextCache::cut_lines(entry, Some(width));
            let indexed = Arc::clone(&entry.lines);
            entry.cuts.as_mut().unwrap().end_indexed = Some(false);
            TextCache::cut_lines(entry, Some(width));
            let linear = &entry.lines;
            entry.cuts.as_mut().unwrap().end_indexed = Some(true);
            assert_eq!(indexed.lines, linear.lines);
            assert_eq!(indexed.size, linear.size);
        }
        let text = format!("{text}x");
        cache.begin();
        let changed = cache
            .label_truncating(
                &FixedShaper,
                Id::new("long"),
                None,
                &text,
                &style(),
                false,
                Truncate::End,
            )
            .slot;
        assert_eq!(changed, slot);
        assert_eq!(
            cache.entries[slot as usize]
                .cuts
                .as_ref()
                .unwrap()
                .end_indexed,
            None
        );
    }

    #[test]
    fn a_label_is_shaped_once_until_its_text_or_style_changes() {
        let mut cache = TextCache::new();
        let id = Id::new("a");
        cache.begin();
        cache.label(&FixedShaper, id, None, "hello", &style(), false);
        assert_eq!(cache.shaped, 1);
        cache.begin();
        let sizes = cache.label(&FixedShaper, id, None, "hello", &style(), false);
        assert_eq!((cache.shaped, cache.wrapped), (0, 0));
        assert!((sizes.natural - 30.0).abs() < 1e-3 && (sizes.height - 12.0).abs() < 1e-3);
        cache.begin();
        cache.label(&FixedShaper, id, None, "hello!", &style(), false);
        assert_eq!(cache.shaped, 1);
        cache.begin();
        let bigger = TextStyle {
            size: 20.0,
            ..style()
        };
        cache.label(&FixedShaper, id, None, "hello!", &bigger, false);
        assert_eq!(cache.shaped, 1);
    }

    #[test]
    fn the_minimum_width_is_the_longest_unbreakable_segment() {
        let mut cache = TextCache::new();
        let sizes = cache.label(
            &FixedShaper,
            Id::new("a"),
            None,
            "aa bbbb-cc ddd",
            &style(),
            true,
        );
        // "bbbb-" is the longest segment: 5 glyphs of 6
        assert!(
            (sizes.min_content - 30.0).abs() < 1e-3,
            "{}",
            sizes.min_content
        );
        assert!((sizes.natural - 84.0).abs() < 1e-3);
        // the breaks are the ones wrapping makes: none at a no-break
        // space, one after a zero-width space
        for (text, longest, lines) in [
            ("aa 10\u{a0}MB", "10\u{a0}MB", 2),
            ("aaa\u{200b}bbbb", "bbbb", 2),
        ] {
            let sizes = cache.label(&FixedShaper, Id::new(text), None, text, &style(), true);
            let held = cache.label(
                &FixedShaper,
                Id::new(longest),
                None,
                longest,
                &style(),
                false,
            );
            assert!(
                (sizes.min_content - held.natural).abs() < 1e-3,
                "{text:?}: {} for {}",
                sizes.min_content,
                held.natural
            );
            cache.wrap_to(sizes.slot, sizes.min_content);
            assert_eq!(cache.parts(sizes.slot).1.lines.len(), lines, "{text:?}");
        }
        let across_lines =
            cache.label(&FixedShaper, Id::new("b"), None, "abcd\nef", &style(), true);
        assert!((across_lines.min_content - 24.0).abs() < 1e-3);
        let fixed = cache.label(&FixedShaper, Id::new("c"), None, "aa bb", &style(), false);
        assert!(
            (fixed.min_content - fixed.natural).abs() < 1e-3,
            "no wrap, no shrinking"
        );
    }

    #[test]
    fn wrapping_reruns_only_when_the_effective_width_changes() {
        let mut cache = TextCache::new();
        cache.begin();
        let slot = cache
            .label(
                &FixedShaper,
                Id::new("a"),
                None,
                "aaaa bbbb cccc",
                &style(),
                true,
            )
            .slot;
        assert!(
            (cache.wrap_to(slot, 200.0) - 12.0).abs() < 1e-3,
            "room for one line"
        );
        assert_eq!(cache.wrapped, 0, "the natural lines were already there");
        assert!((cache.wrap_to(slot, 60.0) - 24.0).abs() < 1e-3);
        assert_eq!(cache.wrapped, 1);
        cache.wrap_to(slot, 60.0);
        assert_eq!(cache.wrapped, 1, "same width");
        let rev = cache.rev(slot);
        cache.wrap_to(slot, 300.0);
        cache.wrap_to(slot, 400.0);
        assert_eq!(cache.wrapped, 2, "wider than the text: the same one line");
        assert_ne!(cache.rev(slot), rev);
        let before = cache.rev(slot);
        cache.wrap_to(slot, 1000.0);
        assert_eq!(cache.rev(slot), before);
    }

    #[test]
    fn widening_a_large_label_releases_the_excess_lines() {
        let mut cache = TextCache::new();
        cache.begin();
        let text = "x".repeat(32_400);
        let sizes = cache.label(&FixedShaper, Id::new("body"), None, &text, &style(), true);
        cache.wrap_to(sizes.slot, 6.0);
        assert_eq!(cache.parts(sizes.slot).1.lines.len(), text.len());

        cache.wrap_to(sizes.slot, 1200.0);
        let lines = &cache.parts(sizes.slot).1.lines;
        assert!(lines.len() > 1);
        assert!(lines.capacity() <= lines.len() * 4);

        cache.wrap_to(sizes.slot, sizes.natural);
        let lines = &cache.parts(sizes.slot).1.lines;
        assert_eq!(lines.len(), 1);
        assert!(
            lines.capacity() * size_of::<Line>() <= IDLE_BYTES,
            "one line still holds {} slots",
            lines.capacity()
        );
    }

    #[test]
    fn changing_width_preserves_retained_lines_and_replaces_observed_ones() {
        for mode in [Truncate::None, Truncate::End, Truncate::Middle] {
            let mut cache = TextCache::new();
            cache.begin();
            let slot = cache
                .label_truncating(
                    &FixedShaper,
                    Id::new("title"),
                    None,
                    "aaaa bbbb cccc",
                    &style(),
                    mode == Truncate::None,
                    mode,
                )
                .slot;
            cache.wrap_to(slot, 36.0);
            let held = Arc::clone(cache.parts(slot).1);
            let saved = (*held).clone();
            assert_eq!(held.lines.len(), if mode == Truncate::End { 2 } else { 3 });
            let rev = cache.glyph_rev(slot);

            cache.wrap_to(slot, 200.0);
            let full = cache.parts(slot).1;
            assert_eq!(full.lines.len(), 1);
            assert!(!Arc::ptr_eq(&held, full));
            assert_ne!(cache.glyph_rev(slot), rev);
            assert_eq!(held.lines, saved.lines);
            assert_eq!(held.size, saved.size);

            // a weak observer of a previous layout must not see later lines.
            let observed = Arc::downgrade(full);
            cache.wrap_to(slot, 0.0);
            assert!(observed.upgrade().is_none());
            if mode != Truncate::None {
                assert_eq!(cache.parts(slot).1.lines.len(), 1, "ellipsis only");
            }
            cache.wrap_to(slot, 36.0);
            let current = cache.parts(slot).1;
            assert_eq!(current.lines, saved.lines);
            assert_eq!(current.size, saved.size);
            assert_eq!(cache.wrapped, 4);
            assert_eq!(cache.shaped, 1);
        }
    }

    #[test]
    fn an_idle_label_can_return_then_expire_without_a_table_sweep() {
        let mut cache = TextCache::new();
        let id = Id::new("return");
        cache.begin();
        let original = cache.label(&FixedShaper, id, None, "menu", &style(), false);
        let (shaped, lines) = cache.payloads().pop().unwrap();
        cache.sweep();
        cache.begin();
        cache.sweep();
        cache.begin();
        cache.touch(original.slot);
        assert_eq!(cache.unseen, 0);
        assert!(cache.payloads().is_empty());
        let again = cache.label(
            &FixedShaper,
            id,
            Some(original.slot),
            "menu",
            &style(),
            false,
        );
        assert_eq!(again.rev, original.rev);
        assert_eq!(cache.shaped, 0);
        cache.sweep();
        assert!(cache.idle.is_empty());
        for _ in 1..IDLE_FRAMES {
            cache.begin();
            cache.sweep();
        }
        assert!(shaped.upgrade().is_some() && lines.upgrade().is_some());
        cache.begin();
        cache.sweep();
        assert!(shaped.upgrade().is_none() && lines.upgrade().is_none());
        assert!(cache.map.is_empty());
    }

    #[test]
    fn pressure_evicts_the_oldest_absent_label_and_reuses_only_its_slot() {
        let mut cache = TextCache::new();
        let label = |cache: &mut TextCache, index| {
            cache.label(
                &FixedShaper,
                Id::new("item").with(index),
                None,
                "item",
                &style(),
                false,
            )
        };
        cache.begin();
        let first = label(&mut cache, 0);
        let second = label(&mut cache, 1);
        cache.sweep();
        cache.begin();
        for i in 0..IDLE_LABELS {
            label(&mut cache, i as u64 + 2);
        }
        cache.sweep();
        cache.begin();
        assert_eq!(label(&mut cache, 0).rev, first.rev);
        cache.sweep();
        assert_eq!(cache.idle.len(), IDLE_LABELS);
        assert!(!cache.map.contains_key(&Id::new("item").with(1)));
        cache.begin();
        assert_eq!(label(&mut cache, u64::MAX).slot, second.slot);
        cache.touch(first.slot);
        cache.sweep();
        assert_eq!(cache.free.len(), 0);
        assert_eq!(cache.entries.len(), IDLE_LABELS + 2);
    }

    #[test]
    fn marked_truncated_and_external_text_retire_on_the_first_omission() {
        let mut cache = TextCache::new();
        cache.begin();
        let truncated = cache.label_truncating(
            &FixedShaper,
            Id::new("cut"),
            None,
            "file",
            &style(),
            false,
            Truncate::End,
        );
        let mark = Marked {
            ranges: &[0..1, 2..3],
            style: &style(),
            styles: &[],
        };
        cache.label_marked(
            &FixedShaper,
            (Id::new("marked"), None),
            ("file", &style(), false),
            Truncate::None,
            &mark,
        );
        let (shaped, lines) = cache.parts(truncated.slot);
        let parts = (shaped.clone(), lines.clone());
        cache.external(Id::new("field"), None, &parts.0, &parts.1, 1);
        drop(parts);
        let weak = cache.payloads();
        cache.sweep();
        cache.begin();
        cache.sweep();
        assert!(cache.map.is_empty());
        assert!(
            weak.iter()
                .all(|(s, l)| s.strong_count() == 0 && l.strong_count() == 0)
        );
    }

    #[test]
    fn an_empty_label_cannot_reuse_an_external_paragraph() {
        let mut cache = TextCache::new();
        let id = Id::new("same");
        cache.begin();
        cache.label(&FixedShaper, id, None, "label", &style(), false);
        let slot = cache
            .label(
                &FixedShaper,
                Id::new("owner"),
                None,
                "paragraph",
                &style(),
                false,
            )
            .slot;
        let (shaped, lines) = cache.parts(slot);
        let parts = (shaped.clone(), lines.clone());
        cache.sweep();
        cache.begin();
        cache.external(id, None, &parts.0, &parts.1, 1);
        cache.sweep();
        cache.begin();
        let empty = cache.label(&FixedShaper, id, None, "", &style(), false);
        assert_eq!(cache.parts(empty.slot).0.glyphs(), []);
    }

    #[test]
    fn oversized_entries_are_swept_and_their_slots_reused() {
        let mut cache = TextCache::new();
        cache.begin();
        let a = cache
            .label(
                &FixedShaper,
                Id::new("a"),
                None,
                &"x".repeat(512),
                &style(),
                false,
            )
            .slot;
        cache.label(&FixedShaper, Id::new("b"), None, "y", &style(), false);
        cache.sweep();
        cache.begin();
        let b = cache
            .label(&FixedShaper, Id::new("b"), None, "y", &style(), false)
            .slot;
        cache.touch(b);
        cache.touch(b);
        assert_eq!(cache.shaped, 0);
        cache.sweep();
        cache.begin();
        let c = cache
            .label(&FixedShaper, Id::new("c"), None, "z", &style(), false)
            .slot;
        assert_eq!(c, a, "the freed slot is reused");
        assert_eq!(cache.shaped, 1);
    }

    #[test]
    fn only_live_slots_can_be_touched_or_hinted() {
        let mut cache = TextCache::new();
        let id = Id::new("label");
        cache.begin();
        let slot = cache
            .label(&FixedShaper, id, None, &"x".repeat(512), &style(), false)
            .slot;
        let (shaped, lines) = cache.parts(slot);
        let (shaped, lines) = (shaped.clone(), lines.clone());
        cache.begin();
        cache.touch(slot);
        cache.touch(slot);
        cache.sweep();
        assert_eq!(cache.map.get(&id), Some(&slot));

        cache.begin();
        cache.sweep();
        assert!(cache.payloads().is_empty());
        cache.begin();
        cache.touch(slot);
        cache.touch(u32::MAX);
        let other = Id::new("external");
        let reused = cache.external(other, None, &shaped, &lines, 1);
        assert_eq!(reused.slot, slot);
        let new = cache.label(&FixedShaper, id, Some(slot), "y", &style(), false);
        assert_ne!(new.slot, slot);

        cache.begin();
        let retained = cache.external(other, Some(new.slot), &shaped, &lines, 1);
        assert_eq!(retained.rev, reused.rev);
        cache.sweep();
        assert_eq!(cache.payloads().len(), 1);
        assert_eq!(cache.map.get(&other), Some(&slot));
    }

    /// Counts how often the backend shapes.
    struct Counting(std::sync::atomic::AtomicU32);

    impl Shaper for Counting {
        fn font(&self, family: &str, weight: u16, italic: bool) -> FontId {
            FixedShaper.font(family, weight, italic)
        }

        fn metrics(&self, font: FontId) -> ev_draw::text::FontMetrics {
            FixedShaper.metrics(font)
        }

        fn shape(&self, text: &str, runs: &[StyleRun], out: &mut Vec<ShapedGlyph>) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            FixedShaper.shape(text, runs, out);
        }

        fn rasterize(&self, key: ev_draw::atlas::GlyphKey, out: &mut ev_draw::atlas::Bitmap) {
            FixedShaper.rasterize(key, out);
        }
    }

    #[test]
    fn a_color_change_does_not_ask_the_backend_to_shape_again() {
        let shaper = Counting(std::sync::atomic::AtomicU32::new(0));
        let calls = || shaper.0.load(std::sync::atomic::Ordering::Relaxed);
        let mut cache = TextCache::new();
        let id = Id::new("a");
        let text = "one two\n\nthree";
        cache.begin();
        let first = cache.label(&shaper, id, None, text, &style(), true);
        let (shaped_calls, rev) = (calls(), first.rev);
        assert!(shaped_calls > 0);
        let before: Vec<_> = cache.parts(first.slot).0.glyphs().to_vec();

        let red = (style()).with_paint(Paint::indexed(7));
        cache.begin();
        let again = cache.label(&shaper, id, None, text, &red, true);
        assert_eq!(calls(), shaped_calls, "the backend was not asked");
        assert_eq!(cache.shaped, 0, "not counted as a shaping");
        assert_ne!(again.rev, rev, "the paint hash must change");
        let (glyphs, _) = cache.parts(again.slot);
        assert_eq!(glyphs.glyphs(), &before[..], "the same glyphs");
        assert_eq!(glyphs.style(0).paint, Paint::indexed(7));
        assert!((again.natural - first.natural).abs() < 1e-6);
        assert!((again.height - first.height).abs() < 1e-6);

        // a different size is a different shape
        let bigger = TextStyle { size: 12.0, ..red };
        cache.begin();
        cache.label(&shaper, id, None, text, &bigger, true);
        assert!(calls() > shaped_calls);
        assert_eq!(cache.shaped, 1);
    }

    #[test]
    fn recoloring_preserves_a_shared_snapshot_and_reuses_the_lines() {
        let mut cache = TextCache::new();
        let id = Id::new("title");
        let text = "one two three";
        cache.begin();
        let slot = cache
            .label_truncating(&FixedShaper, id, None, text, &style(), false, Truncate::End)
            .slot;
        cache.wrap_to(slot, 23.);
        let (old, lines) = cache.parts(slot);
        let (old, lines) = (Arc::clone(old), Arc::clone(lines));
        let glyph_rev = cache.glyph_rev(slot);
        let red = style().with_paint(Paint::indexed(7));
        cache.begin();
        cache.label_truncating(&FixedShaper, id, None, text, &red, false, Truncate::End);
        cache.wrap_to(slot, 23.);
        let (new, current) = cache.parts(slot);
        assert_eq!(old.style(0), &style());
        assert_eq!(new.style(0), &red);
        assert_eq!(old.glyphs(), new.glyphs());
        assert!(Arc::ptr_eq(&lines, current));
        assert_eq!(cache.glyph_rev(slot), glyph_rev);

        let weak = Arc::downgrade(new);
        cache.begin();
        cache.label_truncating(&FixedShaper, id, None, text, &style(), false, Truncate::End);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn a_color_and_a_line_rule_change_together_both_apply() {
        let mut cache = TextCache::new();
        let id = Id::new("a");
        cache.begin();
        let text = "aaaa bbbb cccc";
        let slot = cache
            .label(&FixedShaper, id, None, text, &style(), false)
            .slot;
        cache.begin();
        let red = (style()).with_paint(Paint::indexed(7));
        let sizes = cache.label(&FixedShaper, id, None, text, &red, true);
        assert!((sizes.min_content - 24.0).abs() < 1e-3, "it wraps now");
        assert!((cache.wrap_to(slot, 60.0) - 24.0).abs() < 1e-3);
    }

    #[test]
    fn a_hint_skips_the_map_when_it_names_the_label() {
        let mut cache = TextCache::new();
        let (a, b) = (Id::new("a"), Id::new("b"));
        cache.begin();
        let sa = cache
            .label(&FixedShaper, a, None, "x", &style(), false)
            .slot;
        let sb = cache
            .label(&FixedShaper, b, None, "y", &style(), false)
            .slot;
        cache.begin();
        let again = cache.label(&FixedShaper, b, Some(sb), "y", &style(), false);
        assert_eq!(again.slot, sb);
        assert_eq!(cache.shaped, 0);
        // a hint for another label is ignored
        let other = cache.label(&FixedShaper, a, Some(sb), "x", &style(), false);
        assert_eq!(other.slot, sa);
    }
}
