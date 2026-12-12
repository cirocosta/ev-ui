//! Layout when glyphs and characters do not pair one to one, with a test
//! shaper that makes ligatures, marks with their own clusters and several
//! glyphs per cluster on any platform. At size 10 an ordinary character is
//! 6 px wide, "fi" is one 10 px glyph and "ffi" one 15 px glyph, a
//! combining mark is a 0 px glyph in its own cluster, and "ß" is two 6 px
//! glyphs in one cluster.

use ev_draw::atlas::{Bitmap, GlyphKey};
use ev_draw::color::{Paint, Rgba};
use ev_draw::geom::{Point, Rect};
use ev_draw::text::{
    Affinity, FontId, FontMetrics, Lines, ShapedGlyph, Shaper, StyleRun, TextStyle, shape,
};

struct LigatureShaper;

impl Shaper for LigatureShaper {
    fn font(&self, _family: &str, _weight: u16, _italic: bool) -> FontId {
        FontId(0)
    }

    fn metrics(&self, _font: FontId) -> FontMetrics {
        FontMetrics {
            ascent: 0.8,
            descent: 0.2,
            line_gap: 0.0,
        }
    }

    fn shape(&self, text: &str, runs: &[StyleRun], out: &mut Vec<ShapedGlyph>) {
        let size = runs[0].style.size;
        let first = out.len();
        let glyph = |cluster: usize, advance: f32| ShapedGlyph {
            glyph: 1,
            font: FontId(0),
            cluster: u32::try_from(cluster).unwrap(),
            advance: advance * size,
            x_offset: 0.0,
            y_offset: 0.0,
            run: 0,
        };
        let mut at = 0;
        while at < text.len() {
            let rest = &text[at..];
            let c = rest.chars().next().unwrap();
            if rest.starts_with("ffi") {
                out.push(glyph(at, 1.5));
                at += 3;
            } else if rest.starts_with("fi") {
                out.push(glyph(at, 1.0));
                at += 2;
            } else if c == 'ß' {
                out.push(glyph(at, 0.6));
                out.push(glyph(at, 0.6));
                at += c.len_utf8();
            } else if c.is_ascii_alphabetic() && rest[1..].starts_with('\u{30a}') {
                // a base and its ring: two glyphs, one cluster, as
                // CoreText gives them
                out.push(glyph(at, 0.6));
                out.push(glyph(at, 0.0));
                at += 1 + '\u{30a}'.len_utf8();
            } else if ('\u{300}'..='\u{36f}').contains(&c) {
                out.push(glyph(at, 0.0));
                at += c.len_utf8();
            } else {
                out.push(glyph(at, 0.6));
                at += c.len_utf8();
            }
        }
        // right-to-left text keeps CoreText's visual order: reversed
        if text.chars().any(|c| ('\u{590}'..='\u{5ff}').contains(&c)) {
            out[first..].reverse();
        }
    }

    fn rasterize(&self, _key: GlyphKey, _out: &mut Bitmap) {}
}

fn shaped(text: &str) -> ev_draw::text::Shaped {
    shaped_at(text, 10.0)
}

fn shaped_at(text: &str, size: f32) -> ev_draw::text::Shaped {
    let runs = [StyleRun {
        len: u32::try_from(text.len()).unwrap(),
        style: TextStyle {
            font: FontId(0),
            size,
            line_height: 12.0,
            paint: Paint::Literal(Rgba::hex(0x0000_00ff)),
            underline: false,
            strike: false,
            background: None,
        },
    }];
    shape(&LigatureShaper, text, &runs)
}

fn wrap(s: &ev_draw::text::Shaped, width: Option<f32>) -> Lines {
    let mut lines = Lines::default();
    s.wrap(width, &mut lines);
    lines
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-3
}

#[track_caller]
fn assert_close(a: f32, b: f32) {
    assert!(close(a, b), "{a} != {b}");
}

fn at(x: f32) -> Point {
    Point::new(x, 1.0)
}

fn bytes(lines: &Lines) -> Vec<(u32, u32)> {
    lines
        .lines
        .iter()
        .map(|l| (l.bytes.start, l.bytes.end))
        .collect()
}

#[test]
fn indexed_line_positions_match_sequential_units() {
    // place a two-glyph unit across a checkpoint, then mix ligatures,
    // shared and separate clusters, trailing spaces and reversed runs.
    for text in [
        format!(
            "{}{}   ",
            "x".repeat(127),
            "ß ffi e\u{301}o\u{30a}".repeat(48)
        ),
        "abc\u{5d0}fi ".repeat(64),
    ] {
        let plain = shaped_at(&text, 13.7);
        let indexed = shaped_at(&text, 13.7);
        let lines = wrap(&plain, None);
        let line = &lines.lines[0];
        assert!(indexed.index_positions());
        for offset in 0..=plain.len() {
            let expected = lines.caret(&plain, offset, Affinity::Downstream);
            assert_eq!(
                lines.caret(&indexed, offset, Affinity::Downstream),
                expected
            );
            assert_eq!(
                line.selection(&indexed, offset..plain.len()),
                line.selection(&plain, offset..plain.len())
            );
            for x in [
                expected.x.next_down(),
                expected.x,
                expected.x.next_up(),
                expected.x + 4.1,
            ] {
                assert_eq!(
                    lines.index_at(&indexed, at(x)),
                    lines.index_at(&plain, at(x))
                );
                assert_eq!(line.grapheme_at(&indexed, x), line.grapheme_at(&plain, x));
            }
        }
    }
}

#[test]
fn wrapped_checkpoints_match_sequential_caret_units() {
    use ev_draw::text::{IndexedLines, IndexedWrapCursor, Shaped};
    use std::sync::Arc;

    fn check(s: &Shaped, plain: &Lines, indexed: &IndexedLines) {
        assert_eq!(indexed.lines, plain.lines);
        for (i, line) in plain.lines.iter().enumerate() {
            // a click past a soft wrap must still find the first hanging
            // space, even if several checkpoints lie inside that run.
            let past = Point::new(f32::MAX, line.top);
            assert_eq!(indexed.index_at(s, past), plain.index_at(s, past));
            for byte in line.bytes.clone().step_by(31).chain([line.bytes.end]) {
                for side in [Affinity::Upstream, Affinity::Downstream] {
                    let caret = plain.caret(s, byte, side);
                    assert_eq!(indexed.caret(s, byte, side), caret);
                    for x in [caret.x.next_down(), caret.x, caret.x.next_up()] {
                        let point = Point::new(x, caret.y);
                        assert_eq!(indexed.index_at(s, point), plain.index_at(s, point));
                    }
                }
                let range = byte..line.bytes.end;
                assert_eq!(
                    indexed.line_selection(s, i, range.clone()),
                    line.selection(s, range)
                );
            }
        }
    }

    // a shared cluster straddles the first checkpoint of the second
    // line. mix ligatures and marks, then hang spaces across many more.
    let text = format!(
        "{} {}ß{}{}end\n{}",
        "a".repeat(460),
        "b".repeat(127),
        "ffie\u{301}o\u{30a}".repeat(63),
        " ".repeat(1027),
        "abc\u{5d0}fi ".repeat(128),
    );
    let s = Arc::new(shaped_at(&text, 13.7));
    let mut indexed = IndexedLines::default();
    for width in [Some(4500.0), None, Some(80.0)] {
        let plain = wrap(&s, width);
        indexed.wrap(&s, width);
        check(&s, &plain, &indexed);
        for budget in [1, 127, 128, 129, usize::MAX] {
            let mut cursor = IndexedWrapCursor::new(Arc::clone(&s), width);
            let stepped = (0..text.len() * 5)
                .find_map(|_| cursor.advance(budget))
                .expect("progress");
            check(&s, &plain, &stepped);
        }
    }
}

#[test]
fn a_caret_inside_a_ligature_is_proportional() {
    // a(0..1) fi(1..3) b(3..4): the ligature spans x = 6..16
    let s = shaped("afib");
    let lines = wrap(&s, None);
    assert_close(lines.caret(&s, 1, Affinity::Downstream).x, 6.0);
    assert_close(lines.caret(&s, 2, Affinity::Downstream).x, 11.0);
    assert_close(lines.caret(&s, 3, Affinity::Downstream).x, 16.0);
    // "ffi" spans 6..21 and covers three grapheme clusters
    let s = shaped("affic");
    let lines = wrap(&s, None);
    assert_close(lines.caret(&s, 2, Affinity::Downstream).x, 11.0);
    assert_close(lines.caret(&s, 3, Affinity::Downstream).x, 16.0);
    assert_close(lines.caret(&s, 4, Affinity::Downstream).x, 21.0);
}

#[test]
fn clicks_in_a_ligature_pick_the_nearest_grapheme_boundary() {
    let s = shaped("afib");
    let lines = wrap(&s, None);
    // stops at x = 6, 11, 16
    assert_eq!(lines.index_at(&s, at(8.0)).0, 1);
    assert_eq!(lines.index_at(&s, at(9.0)).0, 2);
    assert_eq!(lines.index_at(&s, at(12.0)).0, 2);
    assert_eq!(lines.index_at(&s, at(14.0)).0, 3);
    assert_eq!(lines.index_at(&s, at(100.0)).0, 4);
}

#[test]
fn selections_cut_a_ligature_between_graphemes() {
    let s = shaped("afib");
    let lines = wrap(&s, None);
    let mut out = Vec::new();
    lines.selection(&s, 2..3, &mut out);
    assert_eq!(out.len(), 1);
    assert_close(out[0].x, 11.0);
    assert_close(out[0].w, 5.0);
    lines.selection(&s, 1..4, &mut out);
    assert_close(out[0].x, 6.0);
    assert_close(out[0].w, 16.0);
}

#[test]
fn a_mark_with_its_own_cluster_is_not_a_stop() {
    // e(0) U+0301(1..3) x(3): the mark is a zero-advance glyph
    let s = shaped("e\u{301}x");
    assert_eq!(s.glyphs().len(), 3);
    let lines = wrap(&s, None);
    for x in [0.0, 2.9, 3.1, 5.0, 5.9] {
        let index = lines.index_at(&s, at(x)).0;
        assert!(index == 0 || index == 3, "index {index} at {x}");
    }
    assert_eq!(lines.index_at(&s, at(5.0)).0, 3);
    assert_close(lines.caret(&s, 1, Affinity::Downstream).x, 0.0);
    assert_close(lines.caret(&s, 3, Affinity::Downstream).x, 6.0);
    let mut out: Vec<Rect> = Vec::new();
    lines.selection(&s, 0..3, &mut out);
    assert_close(out[0].w, 6.0);
}

#[test]
fn glyphs_sharing_a_cluster_move_together() {
    // a(0) ß(1..3, two glyphs) b(3)
    let s = shaped("aßb");
    assert_eq!(s.glyphs().len(), 4);
    let lines = wrap(&s, None);
    assert_close(lines.caret(&s, 1, Affinity::Downstream).x, 6.0);
    assert_close(lines.caret(&s, 3, Affinity::Downstream).x, 18.0);
    // the unit is 12 px wide: its midpoint is x = 12
    assert_eq!(lines.index_at(&s, at(11.0)).0, 1);
    assert_eq!(lines.index_at(&s, at(13.0)).0, 3);
}

#[test]
fn lines_never_split_a_unit() {
    for text in ["aßbb", "e\u{301}e\u{301}e\u{301}", "afififfib", "ßßß"] {
        let s = shaped(text);
        for width in [1.0, 7.0, 13.0, 15.0, 20.0, 31.0] {
            let lines = wrap(&s, Some(width));
            for line in &lines.lines {
                // a line starts at a character that starts a unit: never
                // at a mark, and never in the second glyph of "ß"
                let first = &s.glyphs()[line.glyphs.start as usize];
                assert_eq!(first.cluster, line.bytes.start);
                if line.glyphs.start > 0 {
                    let before = &s.glyphs()[line.glyphs.start as usize - 1..][..2];
                    assert_ne!(before[0].cluster, before[1].cluster, "{text} at {width}");
                    let c = text[line.bytes.start as usize..].chars().next().unwrap();
                    assert!(!('\u{300}'..='\u{36f}').contains(&c), "{text} at {width}");
                }
            }
            // every glyph is on exactly one line
            let total: u32 = lines
                .lines
                .iter()
                .map(|l| l.glyphs.end - l.glyphs.start)
                .sum();
            assert_eq!(total as usize, s.glyphs().len());
        }
    }
}

#[test]
fn an_overwide_unit_stays_on_one_line() {
    let s = shaped("aßb");
    let lines = wrap(&s, Some(1.0));
    assert_eq!(bytes(&lines), vec![(0, 1), (1, 3), (3, 4)]);
    assert_eq!(lines.lines[1].glyphs, 1..3);
}

#[test]
fn an_overwide_unit_preserves_breaks_on_both_sides() {
    // the shaper gives this grapheme five 6 px glyphs. the first
    // overflow takes the space, then the next must split after y.
    let s = shaped("x y\u{1f469}\u{200d}\u{1f469}\u{200d}\u{1f467}ab cde");
    let lines = wrap(&s, Some(24.0));
    assert_eq!(bytes(&lines), [(0, 2), (2, 3), (3, 21), (21, 24), (24, 27)]);
    assert_eq!(lines.lines[2].glyphs, 3..8);
    assert_close(lines.lines[2].width, 30.0);
}

#[cfg(target_os = "macos")]
#[test]
fn wrapping_an_overwide_unit_costs_linear_work() {
    fn instructions(glyphs: usize) -> u64 {
        // the base already overflows, even before its zero-width marks.
        let s = shaped(&format!("a{}", "\u{301}".repeat(glyphs - 1)));
        let mut lines = wrap(&s, Some(1.0));
        assert_eq!(s.glyphs().len(), glyphs);
        assert_eq!(lines.lines.len(), 1);
        let ((), sample) = ev_gauge::measure(|| {
            for _ in 0..4096 / glyphs {
                s.wrap(Some(1.0), &mut lines);
            }
        });
        sample.instructions
    }

    // both samples wrap 4096 glyphs. walking back on every overflow
    // costs about 16 times as much for the longer unit.
    let short = instructions(256);
    let long = instructions(4096);
    if short == 0 || long == 0 {
        eprintln!("per-thread instruction counts unavailable");
        return;
    }
    assert!(long < short * 4, "{short} vs {long} instructions");
}

#[test]
fn a_base_and_a_mark_sharing_a_cluster_stay_together() {
    // a + ring (0..3, two glyphs, one cluster) then b (3)
    let s = shaped("a\u{30a}b");
    assert_eq!(s.glyphs().len(), 3);
    assert_eq!(s.glyphs()[0].cluster, s.glyphs()[1].cluster);
    let lines = wrap(&s, None);
    // the cluster's text ends where b starts: x_at must not stop at the
    // mark glyph's cluster, which is the base's
    assert_close(lines.caret(&s, 3, Affinity::Downstream).x, 6.0);
    assert_close(lines.caret(&s, 1, Affinity::Downstream).x, 0.0);
    assert_eq!(lines.index_at(&s, at(2.0)).0, 0);
    assert_eq!(lines.index_at(&s, at(4.0)).0, 3);
    let mut out = Vec::new();
    lines.selection(&s, 0..3, &mut out);
    assert_close(out[0].w, 6.0);
    // no width splits the cluster, and a break never lands between them
    for width in [1.0, 5.0, 6.0, 7.0, 11.0] {
        let lines = wrap(&s, Some(width));
        let starts: Vec<u32> = lines.lines.iter().map(|l| l.bytes.start).collect();
        assert!(
            starts.iter().all(|&b| b == 0 || b == 3),
            "{width}: {starts:?}"
        );
        let total: u32 = lines
            .lines
            .iter()
            .map(|l| l.glyphs.end - l.glyphs.start)
            .sum();
        assert_eq!(total, 3);
    }
    // a space after the cluster is the break opportunity, not the mark
    let s = shaped("a\u{30a} b");
    let lines = wrap(&s, Some(6.0));
    assert_eq!(bytes(&lines), vec![(0, 4), (4, 5)]);
}

/// A shaper that breaks the contract: a cluster inside a character.
struct BadShaper;

impl Shaper for BadShaper {
    fn font(&self, _family: &str, _weight: u16, _italic: bool) -> FontId {
        FontId(0)
    }

    fn metrics(&self, _font: FontId) -> FontMetrics {
        FontMetrics {
            ascent: 0.8,
            descent: 0.2,
            line_gap: 0.0,
        }
    }

    fn shape(&self, text: &str, runs: &[StyleRun], out: &mut Vec<ShapedGlyph>) {
        // one glyph per byte, so clusters fall inside multi-byte characters
        // and, for the last, past the end
        for at in 0..=text.len() {
            out.push(ShapedGlyph {
                glyph: 1,
                font: FontId(0),
                cluster: u32::try_from(at).unwrap(),
                advance: 6.0,
                x_offset: 0.0,
                y_offset: 0.0,
                run: u16::try_from(runs.len()).unwrap(),
            });
        }
    }

    fn rasterize(&self, _key: GlyphKey, _out: &mut Bitmap) {}
}

fn shape_bad(text: &str) -> ev_draw::text::Shaped {
    let runs = [StyleRun {
        len: u32::try_from(text.len()).unwrap(),
        style: TextStyle {
            font: FontId(0),
            size: 10.0,
            line_height: 12.0,
            paint: Paint::Literal(Rgba::hex(0x0000_00ff)),
            underline: false,
            strike: false,
            background: None,
        },
    }];
    shape(&BadShaper, text, &runs)
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "is not a character offset")]
fn a_debug_build_rejects_a_cluster_inside_a_character() {
    shape_bad("a\u{e9}\u{6f22}");
}

#[test]
#[cfg(not(debug_assertions))]
fn a_release_build_moves_a_bad_cluster_to_its_character() {
    // 'é' is 2 bytes and '漢' is 3: byte 2, 4, 5 are inside characters
    // and the offset past the end is the last character's
    let text = "a\u{e9}\u{6f22}";
    let s = shape_bad(text);
    let clusters: Vec<_> = s.glyphs().iter().map(|g| g.cluster).collect();
    assert_eq!(clusters, [0, 1, 1, 3, 3, 3, 3]);
    // layout does not panic on it, nor on the out of range run index
    for width in [None, Some(6.0)] {
        let lines = wrap(&s, width);
        let _ = lines.caret(&s, 2, Affinity::Upstream);
        let _ = lines.index_at(&s, at(9.0));
    }
}

#[test]
fn right_to_left_order_does_not_panic() {
    // Hebrew letters (2 bytes each) come out reversed: clusters decrease
    let text = "\u{5d0}\u{5d1}\u{5d2} ab \u{5d3}fi";
    let s = shaped(text);
    let clusters: Vec<u32> = s.glyphs().iter().map(|g| g.cluster).collect();
    assert!(clusters.windows(2).any(|w| w[0] > w[1]));
    for width in [None, Some(1.0), Some(20.0), Some(40.0)] {
        let lines = wrap(&s, width);
        let mut out = Vec::new();
        for i in 0..=s.len() + 2 {
            let _ = lines.caret(&s, i, Affinity::Downstream);
            lines.selection(&s, 0..i, &mut out);
            lines.selection(&s, i..s.len(), &mut out);
        }
        for x in [-5.0, 0.0, 7.0, 25.0, 1000.0] {
            let _ = lines.index_at(&s, at(x)).0;
        }
    }
}

#[test]
fn stepped_wrap_preserves_joined_units_and_ligatures() {
    use ev_draw::text::WrapCursor;
    use std::sync::Arc;

    let text = format!(
        "x y{} ffi ß \u{1f469}\u{200d}\u{1f469}\u{200d}\u{1f467}z",
        "\u{301}".repeat(8192)
    );
    let s = Arc::new(shaped(&text));
    for width in [None, Some(1.0), Some(24.0), Some(42.0)] {
        let expected = wrap(&s, width);
        for visits in [1, 2, 7, 8191, 8192, 8193] {
            let mut cursor = WrapCursor::new(s.clone(), width);
            let lines = (0..text.len() * 5)
                .find_map(|_| cursor.advance(visits))
                .expect("joined unit eventually completes");
            assert_eq!(lines.lines, expected.lines);
            assert_eq!(lines.size, expected.size);
        }
    }
}
