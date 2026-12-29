//! Shaping a whole text: the width-independent half of layout.

use std::ops::Range;
use std::sync::OnceLock;

use unicode_segmentation::UnicodeSegmentation;

use super::chars::is_cjk;
use super::positions::Positions;
use super::{ShapedGlyph, Shaper, StyleRun, TextStyle};

/// A line may break after this glyph.
pub(super) const BREAK_AFTER: u8 = 1;
/// The glyph is whitespace; at a line's end it hangs.
pub(super) const SPACE: u8 = 2;
/// The glyph shares its cluster with the glyph before it, or starts in
/// the middle of a grapheme cluster (a mark with its own cluster). A line
/// never breaks and a caret never sits before it, so the glyphs of one
/// unit stay together.
pub(super) const JOINED: u8 = 4;
/// The glyph starts a unit that covers several grapheme clusters (a
/// ligature): its entry in `Shaped::splits` has the inner boundaries.
pub(super) const SPLIT: u8 = 8;

/// A style run with the metrics of its font at its size, and where it
/// starts, so line breaking needs no shaper.
#[derive(Clone)]
pub(super) struct RunInfo {
    pub start: u32,
    pub len: u32,
    pub style: TextStyle,
    pub ascent: f32,
    pub descent: f32,
}

/// One `'\n'`-separated paragraph.
#[derive(Clone)]
pub(super) struct Paragraph {
    pub glyphs: Range<u32>,
    /// Without the newline.
    pub bytes: Range<u32>,
}

/// The byte offsets inside a unit, after its start, where a caret may sit
/// because a grapheme cluster starts there: a ligature of "ffi" has two.
#[derive(Clone)]
pub(super) struct Split {
    /// Index of the unit's first glyph.
    pub glyph: u32,
    pub bounds: Box<[u32]>,
}

/// The width-independent result of shaping a whole text. Share it with
/// `Arc` and break lines for any width with [`Shaped::wrap`]. Cloning a
/// `Shaped` copies its glyphs, runs and any cached positions.
#[derive(Clone)]
pub struct Shaped {
    pub(super) glyphs: Vec<ShapedGlyph>,
    /// Parallel to `glyphs`: `BREAK_AFTER`, `SPACE`, `JOINED` and `SPLIT`.
    pub(super) flags: Vec<u8>,
    /// Sorted by glyph index.
    pub(super) splits: Vec<Split>,
    pub(super) paragraphs: Vec<Paragraph>,
    pub(super) runs: Vec<RunInfo>,
    pub(super) source: Option<Box<str>>,
    pub(super) positions: OnceLock<Positions>,
    width: f32,
    left_overhang: f32,
    y_offsets: (f32, f32),
    len: u32,
}

impl Shaped {
    /// The glyphs of every paragraph, in order.
    pub fn glyphs(&self) -> &[ShapedGlyph] {
        &self.glyphs
    }

    /// Whether shaping classified the glyph as joined: it shares the
    /// preceding glyph's cluster or starts inside a grapheme cluster.
    /// Even the first glyph may be joined if the backend omitted its base.
    ///
    /// Panics if the index is outside the shaped glyph slice.
    pub fn glyph_is_joined(&self, glyph: usize) -> bool {
        self.flags[glyph] & JOINED != 0
    }

    /// minimum and maximum vertical glyph offsets in logical pixels,
    /// including zero. positive offsets shift ink down from its line.
    pub fn y_offsets(&self) -> (f32, f32) {
        self.y_offsets
    }

    /// an upper bound on how far any remaining glyph's pen can reach
    /// left of the current pen, including x offsets but excluding bitmap
    /// bearings. a negative advance gives an unbounded result.
    pub fn left_overhang(&self) -> f32 {
        self.left_overhang
    }

    /// The style of run `run` (a glyph's `run` field).
    pub fn style(&self, run: u16) -> &TextStyle {
        &self.runs[usize::from(run)].style
    }

    /// Copy the paint, background, underline and strike from `style`.
    /// The run keeps its font, size and line height, so existing line
    /// breaks and glyph positions remain valid.
    ///
    /// # Panics
    /// Panics if `run` is outside the original style runs.
    pub fn set_run_paint(&mut self, run: u16, style: &TextStyle) {
        let target = &mut self.runs[usize::from(run)].style;
        target.paint = style.paint;
        target.background = style.background;
        target.underline = style.underline;
        target.strike = style.strike;
    }

    /// The text's length in bytes.
    pub fn len(&self) -> u32 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The exact text retained by cached shaping. Direct shaping leaves
    /// ownership of the input text with its caller.
    pub fn source(&self) -> Option<&str> {
        self.source.as_deref()
    }

    /// The memory the shaped text holds on the heap, in bytes, for caches
    /// that bound their size.
    pub fn heap_bytes(&self) -> usize {
        self.source().map_or(0, str::len)
            + self.glyphs.capacity() * size_of::<ShapedGlyph>()
            + self.flags.capacity()
            + self.positions.get().map_or(0, |_| self.position_bytes())
            + self.splits.capacity() * size_of::<Split>()
            + self
                .splits
                .iter()
                .map(|s| s.bounds.len() * 4)
                .sum::<usize>()
            + self.paragraphs.capacity() * size_of::<Paragraph>()
            + self.runs.capacity() * size_of::<RunInfo>()
    }

    /// The narrowest width that [`Shaped::wrap`] fills without cutting a
    /// word: the widest run between two places where a line may break.
    /// Spaces that hang at a break do not count.
    pub fn min_width(&self) -> f32 {
        let mut widest = 0.0f32;
        for p in &self.paragraphs {
            let mut run = 0.0f32;
            for i in p.glyphs.start as usize..p.glyphs.end as usize {
                if self.flags[i] & SPACE == 0 {
                    run += self.glyphs[i].advance;
                }
                if self.flags[i] & BREAK_AFTER != 0 {
                    widest = widest.max(run);
                    run = 0.0;
                }
            }
            widest = widest.max(run);
        }
        widest
    }

    /// The width of the widest paragraph without wrapping.
    pub fn width(&self) -> f32 {
        self.width
    }
}

/// Shapes `text`, a whole text whose paragraphs end at `'\n'`, with `runs`
/// that cover it exactly.
#[allow(clippy::cast_possible_truncation)] // texts are below 4 GiB, runs below 65536
pub fn shape(shaper: &dyn Shaper, text: &str, runs: &[StyleRun]) -> Shaped {
    debug_assert_eq!(
        runs.iter().map(|r| r.len as usize).sum::<usize>(),
        text.len(),
        "style runs must cover the text exactly"
    );
    let mut start = 0;
    let infos: Vec<RunInfo> = runs
        .iter()
        .map(|run| {
            let metrics = shaper.metrics(run.style.font);
            let info = RunInfo {
                start,
                len: run.len,
                style: run.style,
                ascent: metrics.ascent * run.style.size,
                descent: metrics.descent * run.style.size,
            };
            start += run.len;
            info
        })
        .collect();

    // Most scalars produce one glyph. Reserving by byte can retain
    // three or four times the space on cached non-ASCII layouts.
    let mut glyphs = Vec::with_capacity(text.chars().count());
    let mut paragraphs = Vec::new();
    let mut next_run = 0;
    let mut clipped = Vec::new();
    let mut ids = Vec::new();
    let mut offset = 0;
    let mut left_overhang = 0.0_f32;
    let mut y_offsets = (0.0_f32, 0.0_f32);
    for paragraph in text.split('\n') {
        let end = offset + paragraph.len();
        let first = glyphs.len();
        if text.len() == paragraph.len() {
            shaper.shape(paragraph, runs, &mut glyphs);
            normalize(paragraph, &mut glyphs[first..]);
        } else {
            clip_runs(
                &infos,
                offset as u32..end as u32,
                &mut next_run,
                &mut clipped,
                &mut ids,
            );
            shaper.shape(paragraph, &clipped, &mut glyphs);
            normalize(paragraph, &mut glyphs[first..]);
            for glyph in &mut glyphs[first..] {
                glyph.cluster += offset as u32;
                glyph.run = ids
                    .get(usize::from(glyph.run))
                    .copied()
                    .unwrap_or(glyph.run);
            }
        }
        // a run index past the end would index out of bounds in layout
        let last_run = u16::try_from(infos.len().saturating_sub(1)).unwrap_or(u16::MAX);
        for glyph in &mut glyphs[first..] {
            glyph.run = glyph.run.min(last_run);
            left_overhang = if glyph.advance >= 0.0 {
                left_overhang.max(-glyph.x_offset)
            } else {
                f32::INFINITY
            };
            y_offsets.0 = y_offsets.0.min(glyph.y_offset);
            y_offsets.1 = y_offsets.1.max(glyph.y_offset);
        }
        paragraphs.push(Paragraph {
            glyphs: first as u32..glyphs.len() as u32,
            bytes: offset as u32..end as u32,
        });
        offset = end + 1;
    }

    let mut flags = Vec::with_capacity(glyphs.len());
    let mut splits = Vec::new();
    let mut starts = Vec::new();
    let mut width = 0.0f32;
    for p in &paragraphs {
        let line: f32 = glyphs[p.glyphs.start as usize..p.glyphs.end as usize]
            .iter()
            .map(|g| g.advance)
            .sum();
        width = width.max(line);
        classify(text, p, &glyphs, &mut flags, &mut splits, &mut starts);
    }
    Shaped {
        glyphs,
        flags,
        splits,
        paragraphs,
        runs: infos,
        source: None,
        positions: OnceLock::new(),
        width,
        left_overhang,
        y_offsets,
        len: text.len() as u32,
    }
}

/// Holds a shaper to its contract where layout would otherwise panic:
/// every cluster is the offset of a character of the paragraph. A shaper
/// that breaks this fails a debug build; a release build moves the
/// cluster back to the start of the character it falls in.
#[allow(clippy::cast_possible_truncation)] // paragraphs are below 4 GiB
fn normalize(paragraph: &str, glyphs: &mut [ShapedGlyph]) {
    for glyph in glyphs {
        let at = glyph.cluster as usize;
        let ok = at < paragraph.len() && paragraph.is_char_boundary(at);
        debug_assert!(
            ok,
            "cluster {at} is not a character offset in a paragraph of {} bytes",
            paragraph.len()
        );
        if !ok {
            let at = at.min(paragraph.len().saturating_sub(1));
            glyph.cluster = paragraph.floor_char_boundary(at) as u32;
        }
    }
}

/// The part of each run inside `bytes`, with the global index of each.
fn clip_runs(
    runs: &[RunInfo],
    bytes: Range<u32>,
    next: &mut usize,
    out: &mut Vec<StyleRun>,
    ids: &mut Vec<u16>,
) {
    out.clear();
    ids.clear();
    // paragraphs arrive in byte order. revisit only a run that crosses
    // the paragraph end, and keep the original indices for the glyphs.
    for (i, run) in runs.iter().enumerate().skip(*next) {
        if run.start >= bytes.end {
            break;
        }
        let end = run.start + run.len;
        if end <= bytes.end {
            *next = i + 1;
        }
        let lo = run.start.max(bytes.start);
        let hi = end.min(bytes.end);
        if lo < hi {
            out.push(StyleRun {
                len: hi - lo,
                style: run.style,
            });
            ids.push(u16::try_from(i).unwrap_or(u16::MAX));
        }
    }
}

/// Spaces that keep their neighbors on one line: they are neither break
/// opportunities nor hanging spaces.
fn is_no_break_space(c: char) -> bool {
    matches!(c, '\u{a0}' | '\u{2007}' | '\u{202f}')
}

/// The flags of a unit from its first and last character.
fn breaks(first: char, last: char) -> u8 {
    if first.is_whitespace() && !is_no_break_space(first) {
        SPACE | BREAK_AFTER
    } else if last == '-' || first == '\u{200b}' || is_cjk(first) {
        BREAK_AFTER
    } else {
        0
    }
}

/// Whether a grapheme cluster starts before and after `c` when its neighbors
/// stand alone too. No mark, joiner or half of a pair does. These are
/// Latin, Greek and Cyrillic letters, and blocks of punctuation and symbols.
fn stands_alone(c: char) -> bool {
    matches!(c,
        '\0'..='\u{2ff}'
        | '\u{370}'..='\u{482}'
        | '\u{48a}'..='\u{52f}'
        | '\u{1e00}'..='\u{200b}'
        | '\u{2010}'..='\u{205f}'
        | '\u{20a0}'..='\u{20bf}'
        | '\u{2100}'..='\u{2bff}')
}

/// Appends the flags of a paragraph's glyphs, and its splits.
///
/// A unit is a glyph followed by the glyphs joined to it. Its text runs
/// from its first cluster to the next unit's first cluster (or the
/// paragraph's end); break opportunities come from that text, not from one
/// character, so a ligature or a base with marks is never cut. When
/// clusters do not increase (right-to-left runs) a unit's text is its
/// first character only.
fn classify(
    text: &str,
    p: &Paragraph,
    glyphs: &[ShapedGlyph],
    flags: &mut Vec<u8>,
    splits: &mut Vec<Split>,
    starts: &mut Vec<u8>,
) {
    let base = p.glyphs.start as usize;
    let mine = &glyphs[base..p.glyphs.end as usize];
    let body = text
        .get(p.bytes.start as usize..p.bytes.end as usize)
        .unwrap_or("");
    if !flag_characters(body, p.bytes.start, mine, flags) {
        classify_units(text, p, glyphs, flags, splits, starts);
    }
}

/// Appends the flags of a paragraph where each unit is one character, or
/// appends nothing and returns false.
#[allow(clippy::cast_possible_truncation)] // text offsets fit u32
fn flag_characters(body: &str, start: u32, glyphs: &[ShapedGlyph], flags: &mut Vec<u8>) -> bool {
    // matching counts alone would miss ligatures and repeated clusters.
    if body.is_ascii() {
        let end = start + body.len() as u32;
        let single = glyphs.iter().map(|g| g.cluster).eq(start..end);
        if single {
            flags.extend(body.bytes().map(|byte| match byte {
                // char::is_whitespace includes vertical tab
                b' ' | b'\t'..=b'\r' => SPACE | BREAK_AFTER,
                b'-' => BREAK_AFTER,
                _ => 0,
            }));
        }
        return single;
    }
    let from = flags.len();
    let mut chars = body.char_indices();
    let single = glyphs.iter().all(|g| {
        chars.next().is_some_and(|(at, c)| {
            flags.push(breaks(c, c));
            stands_alone(c) && g.cluster == start + at as u32
        })
    }) && chars.next().is_none();
    if !single {
        flags.truncate(from);
    }
    single
}

/// `classify` for units of any number of characters and glyphs.
#[allow(clippy::cast_possible_truncation)] // text offsets fit u32
fn classify_units(
    text: &str,
    p: &Paragraph,
    glyphs: &[ShapedGlyph],
    flags: &mut Vec<u8>,
    splits: &mut Vec<Split>,
    starts: &mut Vec<u8>,
) {
    let base = p.glyphs.start as usize;
    let mine = &glyphs[base..p.glyphs.end as usize];
    let body = text
        .get(p.bytes.start as usize..p.bytes.end as usize)
        .unwrap_or("");
    // grapheme starts matter only where a mark can start its own cluster
    starts.clear();
    if !body.is_ascii() {
        // normalized clusters are character offsets, but may repeat or
        // run backwards. mark each boundary once for direct lookup.
        starts.resize(body.len(), 0);
        for (i, _) in body.grapheme_indices(true) {
            starts[i] = 1;
        }
    }
    for (k, g) in mine.iter().enumerate() {
        let same = k > 0 && mine[k - 1].cluster == g.cluster;
        let at = (g.cluster - p.bytes.start) as usize;
        let inside = !starts.is_empty() && starts[at] == 0;
        flags.push(if same || inside { JOINED } else { 0 });
    }
    let mut k = 0;
    while k < mine.len() {
        let mut j = k + 1;
        while j < mine.len() && flags[base + j] & JOINED != 0 {
            j += 1;
        }
        let start = mine[k].cluster as usize;
        let next = mine.get(j).map_or(p.bytes.end, |g| g.cluster) as usize;
        if let Some(first) = text.get(start..).and_then(|t| t.chars().next()) {
            let end = if next > start {
                next
            } else {
                start + first.len_utf8()
            };
            let unit = text.get(start..end).unwrap_or("");
            let last = unit.chars().next_back().unwrap_or(first);
            let f = breaks(first, last);
            for flag in &mut flags[base + k..base + j] {
                *flag |= f & SPACE;
            }
            flags[base + j - 1] |= f & BREAK_AFTER;
            if unit.len() > first.len_utf8() {
                let bounds: Box<[u32]> = unit
                    .grapheme_indices(true)
                    .skip(1)
                    .map(|(i, _)| (start + i) as u32)
                    .collect();
                if !bounds.is_empty() {
                    flags[base + k] |= SPLIT;
                    splits.push(Split {
                        glyph: (base + k) as u32,
                        bounds,
                    });
                }
            }
        }
        k = j;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::Paint;
    use crate::text::{FixedShaper, FontId};

    fn shaped(text: &str) -> Shaped {
        let style = TextStyle {
            font: FontId(0),
            size: 12.0,
            line_height: 16.0,
            paint: Paint::indexed(0),
            underline: false,
            strike: false,
            background: None,
        };
        let len = u32::try_from(text.len()).unwrap();
        let split = u32::try_from(text.find('\r').map_or(1, |at| at + 1)).unwrap();
        shape(
            &FixedShaper,
            text,
            &[
                StyleRun { len: split, style },
                StyleRun {
                    len: len - split,
                    style: TextStyle {
                        underline: true,
                        ..style
                    },
                },
            ],
        )
    }

    #[test]
    fn changing_run_paint_preserves_indexed_geometry_and_other_runs() {
        use crate::text::{Affinity, Lines};
        use std::sync::Arc;

        let original = Arc::new(shaped(&"a".repeat(1024)));
        let mut lines = Lines::default();
        original.wrap(None, &mut lines);
        assert!(original.index_positions());
        let byte = original.len() - 2;
        let caret = lines.caret(&original, byte, Affinity::Downstream);
        let mut copy = Arc::clone(&original);
        let first = *original.style(0);
        let ink = TextStyle {
            paint: Paint::indexed(2),
            underline: true,
            strike: true,
            background: Some(Paint::indexed(3)),
            ..first
        };
        Arc::make_mut(&mut copy).set_run_paint(
            0,
            &TextStyle {
                font: FontId(9),
                size: 54.,
                line_height: 68.,
                ..ink
            },
        );
        assert_eq!(original.style(0), &first);
        assert_eq!(copy.style(0), &ink);
        assert_eq!(copy.style(1), original.style(1));
        assert!(copy.positions.get().is_some());
        assert_eq!(lines.caret(&copy, byte, Affinity::Downstream), caret);
        assert_eq!(lines.index_at(&copy, caret.min()).0, byte);
    }

    #[test]
    fn paragraph_clips_keep_the_original_style_indices() {
        let base = *shaped("ab").style(0);
        let text = "\n\nαb\n\ncdef\ng\nh界\n";
        let bounds: Vec<_> = text
            .char_indices()
            .map(|(i, _)| i)
            .chain([text.len()])
            .collect();
        for &a in &bounds {
            for &b in bounds.iter().filter(|&&b| b >= a) {
                let runs = [a, b - a, text.len() - b].map(|bytes| StyleRun {
                    len: u32::try_from(bytes).unwrap(),
                    style: base,
                });
                let shaped = shape(&FixedShaper, text, &runs);
                let mut glyphs = shaped.glyphs().iter();
                for (at, c) in text.char_indices().filter(|&(_, c)| c != '\n') {
                    let g = glyphs.next().unwrap();
                    assert_eq!(g.glyph, u32::from(c));
                    assert_eq!(g.cluster as usize, at);
                    assert_eq!(
                        g.run,
                        u16::from(at >= a) + u16::from(at >= b),
                        "{a}, {b}, {at}"
                    );
                }
                assert!(glyphs.next().is_none());
            }
        }
    }

    #[test]
    fn clipping_saturates_global_indices_after_the_first_paragraph() {
        let style = *shaped("x").style(0);
        let mut runs = vec![StyleRun { len: 0, style }; usize::from(u16::MAX) + 2];
        runs[0].len = 2;
        runs.last_mut().unwrap().len = 1;
        let layout = shape(&FixedShaper, "x\ny", &runs);
        let [x, y] = layout.glyphs() else { panic!() };
        assert_eq!((x.run, y.run), (0, u16::MAX));
    }

    #[test]
    fn ascii_break_flags_match_the_grapheme_path() {
        // the non-ASCII prefix forces full grapheme classification on each
        // paragraph. the run boundary falls between CR and LF.
        let ascii: String = (0..=127u8).map(char::from).filter(|c| *c != '\n').collect();
        let ascii = format!("start\r\n{ascii}\nend - ");
        let unicode = format!("界{}", ascii.replace('\n', "\n界"));
        let plain = shaped(&ascii);
        let mixed = shaped(&unicode);
        assert_eq!(plain.paragraphs.len(), mixed.paragraphs.len());
        for (p, q) in plain.paragraphs.iter().zip(&mixed.paragraphs) {
            assert_eq!(
                &plain.flags[p.glyphs.start as usize..p.glyphs.end as usize],
                &mixed.flags[q.glyphs.start as usize + 1..q.glyphs.end as usize]
            );
        }
    }

    #[test]
    fn characters_that_stand_alone_never_join() {
        // a paragraph never holds a newline.
        let alone = || ('\0'..='\u{ffff}').filter(|&c| stands_alone(c) && c != '\n');
        // the rules join two characters by the class of each, or look at
        // what is around a joiner or a flag, which none of these is.
        let near: Vec<char> = alone().step_by(97).chain("\r-é©™ї".chars()).collect();
        let mut text = String::new();
        for c in alone() {
            text.clear();
            text.push(c);
            text.extend(near.iter().flat_map(|&d| [c, d]));
            assert_eq!(text.graphemes(true).count(), text.chars().count(), "{c:?}");
        }
    }

    #[test]
    fn one_unit_a_character_matches_the_full_rules() {
        let mut state = 11_u32;
        let mut random = |below: usize| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 16) as usize % below
        };
        let alone = "aé ñ-\u{a0}\r\t\u{b}\u{85}\u{2007}\u{2009}\u{200b}œЖβї—…“”€™©↔⚠─█";
        let joining = "e\u{301}\u{200d}\u{fe0f}👩💻🏽🇨🇦漢字가ᄀ\u{1161}नि\u{94d}ع";
        let alphabets = [
            alone.to_owned(),
            alone.repeat(4) + joining,
            alone.to_owned() + joining,
        ];
        let mut single = [0; 3];
        for i in 0..6000 {
            let alphabet: Vec<char> = alphabets[i % 3].chars().collect();
            let rest = (0..random(24)).map(|_| alphabet[random(alphabet.len())]);
            let text: String = std::iter::once('x').chain(rest).collect();
            let s = shaped(&text);
            let p = &s.paragraphs[0];
            let mut full = (Vec::new(), Vec::new());
            classify_units(
                &text,
                p,
                &s.glyphs,
                &mut full.0,
                &mut full.1,
                &mut Vec::new(),
            );
            let bounds = |splits: &[Split]| {
                let all = splits.iter().map(|s| (s.glyph, s.bounds.clone()));
                all.collect::<Vec<_>>()
            };
            assert_eq!(s.flags, full.0, "{text:?}");
            assert_eq!(bounds(&s.splits), bounds(&full.1), "{text:?}");
            single[i % 3] += usize::from(flag_characters(&text, 0, &s.glyphs, &mut Vec::new()));
        }
        // the alphabets take the short way always, sometimes and rarely.
        assert_eq!(single[0], 2000);
        assert!(single[1] > single[2] && single[2] > 0, "{single:?}");
    }

    #[test]
    fn the_minimum_width_is_the_least_that_cuts_no_word() {
        use crate::text::Lines;

        // whether every line fits and ends where a line may
        let fits = |s: &Shaped, width: f32| {
            let mut lines = Lines::default();
            s.wrap(Some(width), &mut lines);
            lines.lines.iter().all(|line| {
                let end = line.glyphs.end as usize;
                line.width <= width + 1e-3
                    && (s.paragraphs.iter().any(|p| p.glyphs.end as usize == end)
                        || s.flags[end - 1] & BREAK_AFTER != 0)
            })
        };
        for (text, grouped) in [
            ("ffi", 0),
            ("a ffi-bb c", 2),
            ("abc-", 1),
            ("one   two\t three", 6),
            ("\n\nab cde\n\nfghijk\n", 6),
            ("ab 漢字漢 10\u{a0}MB aaa\u{200b}bbbb", 13),
        ] {
            let mut s = shaped(text);
            // make one cluster of three glyphs, as a font can for a letter
            // or a ligature. only the last of them can end a line.
            let first = s.glyphs[grouped].cluster;
            s.glyphs[grouped + 1].cluster = first;
            s.glyphs[grouped + 2].cluster = first;
            s.flags.clear();
            let (mut splits, mut starts) = (Vec::new(), Vec::new());
            for p in &s.paragraphs {
                classify(text, p, &s.glyphs, &mut s.flags, &mut splits, &mut starts);
            }
            let width = s.min_width();
            assert!(fits(&s, width), "{text:?} at {width}");
            assert!(!fits(&s, width - 1.0), "{text:?} below {width}");
        }
    }

    #[test]
    fn join_flag_can_mark_the_first_glyph_inside_a_grapheme() {
        let text = "a\u{301}";
        let mut s = shaped(text);
        assert_eq!(s.glyphs.len(), 1);
        assert!(!s.glyph_is_joined(0));
        // Model a backend which emitted only the positioned mark.
        s.glyphs[0].cluster = 1;
        s.flags.clear();
        classify(
            text,
            &s.paragraphs[0],
            &s.glyphs,
            &mut s.flags,
            &mut Vec::new(),
            &mut Vec::new(),
        );
        assert!(s.glyph_is_joined(0));
    }

    #[test]
    fn grapheme_joins_follow_clusters_in_any_order() {
        let text = "l’école\nab\u{301}c\nאבג\n👩‍💻🇨🇦e\u{301}\nffi\n\nabcde\nx\u{301}y";
        let mut s = shaped(text);
        let mut starts = Vec::new();
        for backwards in [false, true] {
            let mut flags = Vec::new();
            let mut splits = Vec::new();
            for p in &s.paragraphs {
                let base = p.glyphs.start as usize;
                let end = p.glyphs.end as usize;
                if backwards {
                    s.glyphs[base..end].reverse();
                }
                if end - base >= 3 {
                    s.glyphs[base + 1].cluster = s.glyphs[base].cluster;
                }
                classify(text, p, &s.glyphs, &mut flags, &mut splits, &mut starts);
                let body = &text[p.bytes.start as usize..p.bytes.end as usize];
                for (i, flag) in flags.iter().enumerate().skip(base) {
                    let cluster = s.glyphs[i].cluster;
                    let offset = (cluster - p.bytes.start) as usize;
                    let same = i > base && s.glyphs[i - 1].cluster == cluster;
                    let inside = body.grapheme_indices(true).all(|(b, _)| b != offset);
                    assert_eq!(flag & JOINED != 0, same || inside, "{body} at {offset}");
                }
            }
        }
    }

    #[test]
    fn equal_byte_and_glyph_counts_can_still_have_ligatures() {
        let text = "ffi- ";
        let mut s = shaped(text);
        s.glyphs[1].cluster = 0;
        s.glyphs[2].cluster = 0;
        let mut flags = Vec::new();
        let mut splits = Vec::new();
        let mut starts = Vec::new();
        classify(
            text,
            &s.paragraphs[0],
            &s.glyphs,
            &mut flags,
            &mut splits,
            &mut starts,
        );
        assert_eq!(
            flags,
            [SPLIT, JOINED, JOINED, BREAK_AFTER, SPACE | BREAK_AFTER]
        );
        assert_eq!(*splits[0].bounds, [1, 2]);
    }
}
