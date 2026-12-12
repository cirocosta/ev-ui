//! Shaped text kept by node id, so a steady frame shapes nothing.
//!
//! A label's entry holds its string (compared byte for byte each frame,
//! without hashing), the style it was shaped with, the shaped glyphs, and
//! the lines for the width it was last wrapped to. Shaping reruns only
//! when the string, the font, the size or the line height differs; the
//! paint fields (color, underline, strike, background) are not part of
//! that key, so a change in any of them only rebuilds the shaped text
//! from the glyphs on hand (the backend is not asked again) and stamps a
//! new revision, which changes the paint hash. Wrapping reruns only when
//! the width, clamped to the natural width, differs: a
//! label that has room for its whole text breaks no line however wide its
//! box gets.
//!
//! A node's entry is found through a hint (the slot the node at the same
//! index had last frame) before the id map, so a steady frame does no
//! hashing.
//!
//! An entry that no label touched for a whole frame is dropped at commit.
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
//! (clamped to the natural width) changes. Newly shaped short titles can
//! reuse another node's glyphs, even after it left the view. The key is
//! the exact first line with its ellipsis and all its style runs.
//!
//! Limits: text is left to right; the minimum width is computed from the
//! same break rules as `ev_draw::text` (whitespace, hyphen, CJK).

use std::sync::Arc;

use ev_draw::geom::Size;
use ev_draw::text::{
    Line, Lines, ShapeCache, Shaped, ShapedGlyph, Shaper, StyleRun, TextStyle, shape,
};
use rustc_hash::FxHashMap;
use unicode_segmentation::UnicodeSegmentation;

use crate::id::Id;
use crate::style::Truncate;

/// Widths within this much of the natural width do not wrap.
const EPSILON: f32 = 1e-3;

// keep a few hundred recent titles per driver. bypass long lines before
// hashing or copying a cache key, so a large label cannot displace the list.
const TITLE_CACHE_BYTES: usize = 1 << 20;
const MAX_TITLE_BYTES: usize = 256;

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
    /// The advance of the ellipsis's glyphs.
    ellipsis: f32,
    /// The first line of the unwrapped shaping, whose vertical metrics
    /// every piece takes.
    proto: Line,
}

struct Entry {
    id: Id,
    live: bool,
    seen: u64,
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
    /// For an entry whose shaped text and lines come from the owner (a
    /// text field's paragraphs): the owner's number for them.
    external: Option<u64>,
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
    free: Vec<u32>,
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
    /// private to this driver's shaper, allocated on the first short title.
    titles: Option<Box<ShapeCache>>,
}

/// True when a line may break after `c`.
fn breaks_after(c: char) -> bool {
    c.is_whitespace()
        || c == '-'
        || matches!(u32::from(c),
            0x1100..=0x11FF | 0x2E80..=0x303E | 0x3041..=0xA4CF | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF | 0xFF00..=0xFF60 | 0x20000..=0x3FFFD)
}

/// The width of the longest run of glyphs between break opportunities;
/// spaces at a break hang and do not count.
fn min_content(text: &str, shaped: &Shaped) -> f32 {
    let (mut widest, mut run) = (0.0f32, 0.0f32);
    for g in shaped.glyphs() {
        let at = g.cluster as usize;
        // a newline between two glyphs ends the run
        if at > 0 && text.as_bytes().get(at - 1) == Some(&b'\n') {
            widest = widest.max(run);
            run = 0.0;
        }
        let c = text[at..].chars().next().unwrap_or(' ');
        if c.is_whitespace() {
            widest = widest.max(run);
            run = 0.0;
        } else {
            run += g.advance;
            if breaks_after(c) {
                widest = widest.max(run);
                run = 0.0;
            }
        }
    }
    widest.max(run)
}

impl TextCache {
    pub fn new() -> Self {
        Self {
            map: FxHashMap::default(),
            entries: Vec::new(),
            free: Vec::new(),
            empty: (
                Arc::new(shape(&NoShaper, "", &[])),
                Arc::new(Lines::default()),
            ),
            epoch: 0,
            unseen: 0,
            next_rev: 1,
            shaped: 0,
            wrapped: 0,
            runs: Vec::new(),
            titles: None,
        }
    }

    /// Starts a frame: resets the counters.
    pub fn begin(&mut self) {
        self.epoch += 1;
        self.unseen = self.map.len();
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
        let hinted = hint.filter(|&h| {
            self.entries
                .get(h as usize)
                .is_some_and(|e| e.live && e.id == id)
        });
        let slot = match hinted {
            Some(slot) => slot,
            None => match self.map.get(&id) {
                Some(&slot) => slot,
                None => self.insert(id),
            },
        };
        let e = self.mark(slot);
        let ((held_shape, held_paint), (shape_now, paint_now)) = (split(&e.style), split(style));
        // a marked text keeps its shape under any style change: the runs
        // are shaped together, so a paint change shapes again
        let marks_moved = e.marks != marked.ranges
            || (!marked.ranges.is_empty()
                && (e.mark != *marked.style
                    || e.mark_styles != marked.styles
                    || held_paint != paint_now));
        if e.text != text || held_shape != shape_now || e.truncate != truncate || marks_moved {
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
            self.reshape(shaper, slot, wrap, rev);
            self.shaped += 1;
        } else {
            if held_paint != paint_now {
                e.style = *style;
                let rev = self.stamp();
                let e = &mut self.entries[slot as usize];
                // the glyphs do not change: the lines on hand stay valid
                // a truncating entry shaped its first line and the ellipsis
                let shown = if e.cuts.is_some() { &e.shown } else { &e.text };
                e.shaped = Arc::new(recolored(shaper, shown, &e.shaped, style));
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
        let hinted = hint.filter(|&h| {
            self.entries
                .get(h as usize)
                .is_some_and(|e| e.live && e.id == id)
        });
        let slot = match hinted {
            Some(slot) => slot,
            None => match self.map.get(&id) {
                Some(&slot) => slot,
                None => self.insert(id),
            },
        };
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
        }
        TextSizes {
            slot,
            natural: e.natural,
            min_content: e.natural,
            height: e.lines.size.h,
            rev: e.rev,
        }
    }

    fn insert(&mut self, id: Id) -> u32 {
        let fresh = Entry {
            id,
            live: true,
            seen: self.epoch,
            text: String::new(),
            // never equal to a real style: the first label call shapes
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
            external: None,
        };
        let slot = if let Some(slot) = self.free.pop() {
            self.entries[slot as usize] = fresh;
            slot
        } else {
            self.entries.push(fresh);
            u32::try_from(self.entries.len() - 1).unwrap_or(u32::MAX)
        };
        self.map.insert(id, slot);
        slot
    }

    // keep the aligned ShapeCache constructor off the steady label path's stack.
    #[inline(never)]
    fn reshape(&mut self, shaper: &dyn Shaper, slot: u32, wrap: bool, rev: u64) {
        let e = &mut self.entries[slot as usize];
        let scratch = &mut self.runs;
        if e.truncate != Truncate::None {
            Self::reshape_truncating(shaper, e, rev, scratch, &mut self.titles);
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
        e.min_content = min_content(&e.text, &glyphs);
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
        titles: &mut Option<Box<ShapeCache>>,
    ) {
        const ELLIPSIS: char = '\u{2026}';
        let line = e.text.split('\n').next().unwrap_or("");
        let line_len = line.len();
        e.shown.clear();
        e.shown.reserve(line_len + ELLIPSIS.len_utf8());
        e.shown.push_str(line);
        e.shown.push(ELLIPSIS);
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
        let whole = if line_len <= MAX_TITLE_BYTES {
            titles
                .get_or_insert_with(|| Box::new(ShapeCache::new(TITLE_CACHE_BYTES)))
                .shape(shaper, &e.shown, runs)
        } else {
            Arc::new(shape(shaper, &e.shown, runs))
        };
        let glyphs = whole.glyphs();
        let text_glyphs = glyphs
            .iter()
            .position(|g| g.cluster as usize >= line_len)
            .unwrap_or(glyphs.len());
        // a glyph that starts a new cluster on a grapheme boundary is a
        // legal place to cut: marks with a cluster of their own, and the
        // inside of a ligature, are not
        let mut cuts = Vec::with_capacity(text_glyphs.min(MAX_TITLE_BYTES) + 2);
        cuts.push(Cut { glyph: 0, x: 0.0 });
        // every byte of an ASCII line starts a grapheme: splitting at
        // the first newline has already excluded CRLF pairs.
        let ascii = line.is_ascii();
        let mut bounds = line.grapheme_indices(true).map(|(at, _)| at).peekable();
        let mut x = 0.0f32;
        for (k, g) in glyphs[..text_glyphs].iter().enumerate() {
            if k > 0 && g.cluster != glyphs[k - 1].cluster {
                let boundary = if ascii {
                    true
                } else {
                    let at = g.cluster as usize;
                    while bounds.next_if(|&b| b < at).is_some() {}
                    bounds.peek() == Some(&at)
                };
                if boundary {
                    cuts.push(Cut { glyph: k as u32, x });
                }
            }
            x += g.advance;
        }
        cuts.push(Cut {
            glyph: text_glyphs as u32,
            x,
        });
        let ellipsis: f32 = glyphs[text_glyphs..].iter().map(|g| g.advance).sum();
        let mut unwrapped = Lines::default();
        whole.wrap(None, &mut unwrapped);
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
        e.shaped = whole;
        e.cuts = Some(Cuts {
            text_glyphs: text_glyphs as u32,
            points: cuts,
            ellipsis,
            proto,
        });
        e.key = e.natural;
        e.lines = Arc::new(Self::cut_lines(e, None));
        e.rev = rev;
    }

    /// The lines of a truncating entry for `width`: the whole text when it
    /// fits (`None`), else pieces of the shaping around the ellipsis.
    #[allow(clippy::cast_possible_truncation)] // glyph counts are below 4 GiB
    fn cut_lines(e: &Entry, width: Option<f32>) -> Lines {
        let Some(c) = &e.cuts else {
            return Lines::default();
        };
        let glyphs = e.shaped.glyphs();
        let total = c.points.last().map_or(0.0, |cut| cut.x);
        let end = glyphs.len() as u32;
        // (first glyph, glyph after the last) of each piece in order: at
        // most three, kept on the stack beside the lines that are kept
        let mut pieces = Pieces::default();
        match width {
            None => pieces.push((0, c.text_glyphs)),
            Some(width) => {
                let budget = width - c.ellipsis + EPSILON;
                let last = c.points.len() - 1;
                if e.truncate == Truncate::Middle {
                    // grow the head and the tail in turn, head first,
                    // while both and the ellipsis fit
                    let (mut head, mut tail) = (0, last);
                    let (mut head_open, mut tail_open) = (true, true);
                    while (head_open || tail_open) && head + 1 < tail {
                        if head_open {
                            let span = c.points[head + 1].x + (total - c.points[tail].x);
                            if span <= budget && head + 1 < tail {
                                head += 1;
                            } else {
                                head_open = false;
                            }
                        }
                        if tail_open && head + 1 < tail {
                            let span = c.points[head].x + (total - c.points[tail - 1].x);
                            if span <= budget {
                                tail -= 1;
                            } else {
                                tail_open = false;
                            }
                        }
                    }
                    if head > 0 {
                        pieces.push((0, c.points[head].glyph));
                    }
                    pieces.push((c.text_glyphs, end));
                    if tail < last {
                        pieces.push((c.points[tail].glyph, c.text_glyphs));
                    }
                } else {
                    let keep = c
                        .points
                        .iter()
                        .rposition(|cut| cut.x <= budget)
                        .unwrap_or(0);
                    if keep > 0 {
                        pieces.push((0, c.points[keep].glyph));
                    }
                    pieces.push((c.text_glyphs, end));
                }
            }
        }
        let advance = |range: (u32, u32)| -> f32 {
            glyphs[range.0 as usize..range.1 as usize]
                .iter()
                .map(|g| g.advance)
                .sum()
        };
        let at = |glyph: u32| glyphs.get(glyph as usize).map_or(u32::MAX, |g| g.cluster);
        let mut lines = Vec::with_capacity(pieces.len);
        let mut left = 0.0f32;
        for &(from, to) in pieces.as_slice() {
            let w = advance((from, to));
            let bytes_end = at(to).min(e.shown.len() as u32);
            lines.push(Line {
                glyphs: from..to,
                bytes: at(from).min(bytes_end)..bytes_end,
                width: w,
                left,
                ..c.proto.clone()
            });
            left += w;
        }
        Lines {
            lines,
            size: Size::new(left, c.proto.height),
        }
    }

    /// Breaks into a fresh `Lines` (the old one may sit in a retained
    /// chunk) and stamps the entry.
    fn break_lines(e: &mut Entry, width: Option<f32>, rev: u64) {
        let mut lines = Lines::default();
        e.shaped.wrap(width, &mut lines);
        e.lines = Arc::new(lines);
        e.rev = rev;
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
                e.lines = Arc::new(Self::cut_lines(e, if fits { None } else { Some(key) }));
                e.rev = rev;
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

    /// The shaped text and its lines, for painting.
    pub fn parts(&self, slot: u32) -> (&Arc<Shaped>, &Arc<Lines>) {
        let e = &self.entries[slot as usize];
        (&e.shaped, &e.lines)
    }

    /// Marks an entry as used this frame, for a label that was copied
    /// rather than declared.
    pub fn touch(&mut self, slot: u32) {
        if self.entries.get(slot as usize).is_some_and(|e| e.live) {
            self.mark(slot);
        }
    }

    fn mark(&mut self, slot: u32) -> &mut Entry {
        let e = &mut self.entries[slot as usize];
        if e.seen != self.epoch {
            e.seen = self.epoch;
            self.unseen -= 1;
        }
        e
    }

    /// Weak references to the payloads of the live entries.
    pub fn payloads(&self) -> Vec<(std::sync::Weak<Shaped>, std::sync::Weak<Lines>)> {
        self.entries
            .iter()
            .filter(|e| e.live)
            .map(|e| (Arc::downgrade(&e.shaped), Arc::downgrade(&e.lines)))
            .collect()
    }

    /// Drops the entries no label touched this frame. A freed slot keeps
    /// its place in the table but not its payload: the glyphs and lines
    /// of a large label go as soon as the retained chunks that draw them
    /// do, not when another label takes the slot.
    pub fn sweep(&mut self) {
        // stable frames need no pass over the cache's high-water mark.
        if self.unseen == 0 {
            return;
        }
        let epoch = self.epoch;
        for (slot, e) in self.entries.iter_mut().enumerate() {
            if e.live && e.seen != epoch {
                e.live = false;
                e.text = String::new();
                e.shown = String::new();
                e.cuts = None;
                e.shaped = Arc::clone(&self.empty.0);
                e.lines = Arc::clone(&self.empty.1);
                e.external = None;
                self.free.push(u32::try_from(slot).unwrap_or(u32::MAX));
            }
        }
        self.unseen = 0;
        let entries = &self.entries;
        self.map.retain(|_, &mut slot| entries[slot as usize].live);
    }
}

/// A shaper that hands back glyphs it was given instead of shaping, to
/// rebuild a `Shaped` under another paint. It serves the calls that
/// `ev_draw::text::shape` makes for each paragraph of one text.
struct Replay<'a> {
    inner: &'a dyn Shaper,
    glyphs: &'a [ShapedGlyph],
    /// Where the whole text starts in memory: a paragraph is a slice of
    /// it, so the difference of addresses is its byte offset.
    base: usize,
}

impl Shaper for Replay<'_> {
    fn font(&self, family: &str, weight: u16, italic: bool) -> ev_draw::text::FontId {
        self.inner.font(family, weight, italic)
    }

    fn metrics(&self, font: ev_draw::text::FontId) -> ev_draw::text::FontMetrics {
        self.inner.metrics(font)
    }

    #[allow(clippy::cast_possible_truncation)] // texts are below 4 GiB
    fn shape(&self, text: &str, _runs: &[StyleRun], out: &mut Vec<ShapedGlyph>) {
        let start = text.as_ptr() as usize - self.base;
        let range = start as u32..(start + text.len()) as u32;
        out.extend(
            self.glyphs
                .iter()
                .filter(|g| range.contains(&g.cluster))
                .map(|g| ShapedGlyph {
                    cluster: g.cluster - range.start,
                    // one style run covers a label: the run is the first
                    run: 0,
                    ..*g
                }),
        );
    }

    fn rasterize(&self, key: ev_draw::atlas::GlyphKey, out: &mut ev_draw::atlas::Bitmap) {
        self.inner.rasterize(key, out);
    }
}

/// `old` with `style`'s paint: the same glyphs, no shaping.
fn recolored(shaper: &dyn Shaper, text: &str, old: &Shaped, style: &TextStyle) -> Shaped {
    let replay = Replay {
        inner: shaper,
        glyphs: old.glyphs(),
        base: text.as_ptr() as usize,
    };
    let runs = [StyleRun {
        len: u32::try_from(text.len()).unwrap_or(u32::MAX),
        style: *style,
    }];
    shape(&replay, text, &runs)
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

/// The pieces of a cut label, in order: at most a head, the ellipsis and
/// a tail.
#[derive(Default)]
struct Pieces {
    at: [(u32, u32); 3],
    len: usize,
}

impl Pieces {
    fn push(&mut self, piece: (u32, u32)) {
        self.at[self.len] = piece;
        self.len += 1;
    }

    fn as_slice(&self) -> &[(u32, u32)] {
        &self.at[..self.len]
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
            line_height: 12.0,
            paint: Paint::indexed(3),
            underline: false,
            strike: false,
            background: None,
        }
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
    fn untouched_entries_are_swept_and_their_slots_reused() {
        let mut cache = TextCache::new();
        cache.begin();
        let a = cache
            .label(&FixedShaper, Id::new("a"), None, "x", &style(), false)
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
    fn truncating_labels_share_only_the_same_visible_text_and_runs() {
        let shaper = Counting(std::sync::atomic::AtomicU32::new(0));
        let calls = || shaper.0.load(std::sync::atomic::Ordering::Relaxed);
        let mut cache = TextCache::new();
        let hit = style().with_paint(Paint::indexed(5));
        let add = |cache: &mut TextCache, id, text: &str, ranges: &[_], mark: &TextStyle| {
            cache
                .label_marked(
                    &shaper,
                    (Id::new("title").with(id), None),
                    (text, &style(), false),
                    Truncate::End,
                    &Marked {
                        ranges,
                        style: mark,
                        styles: &[],
                    },
                )
                .slot
        };
        cache.begin();
        let a = add(&mut cache, 1, "a日bc\ndetail", &[1..4, 5..6], &hit);
        let glyphs = Arc::clone(cache.parts(a).0);
        cache.sweep();
        cache.begin();
        cache.sweep();
        cache.begin();
        let b = add(&mut cache, 2, "a日bc\nother", &[1..4, 5..6], &hit);
        assert_eq!(calls(), 1);
        assert!(Arc::ptr_eq(&glyphs, cache.parts(b).0));

        add(&mut cache, 3, "a日bc", &[1..4, 4..5], &hit);
        add(&mut cache, 4, "a日bc", &[1..4, 5..6], &style());
        add(&mut cache, 5, "a日bd", &[1..4, 5..6], &hit);
        assert_eq!(calls(), 4, "range, paint and text all matter");
    }

    #[test]
    fn long_titles_and_plain_captions_leave_no_glyphs_after_a_sweep() {
        let mut cache = TextCache::new();
        let long = "ü".repeat(MAX_TITLE_BYTES / 2 + 1);
        cache.begin();
        cache.label_truncating(
            &FixedShaper,
            Id::new("long"),
            None,
            &long,
            &style(),
            false,
            Truncate::Middle,
        );
        cache.label(
            &FixedShaper,
            Id::new("caption"),
            None,
            "short",
            &style(),
            false,
        );
        let payloads = cache.payloads();
        cache.sweep();
        cache.begin();
        cache.sweep();
        assert!(cache.titles.is_none());
        for (glyphs, lines) in payloads {
            assert!(glyphs.upgrade().is_none() && lines.upgrade().is_none());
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
