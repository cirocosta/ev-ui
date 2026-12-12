//! Layout with `FixedShaper`: at size 10 a narrow character is 6 px wide
//! and a wide one 12 px, a line of size 10 text is 12 px high.

use std::ops::Range;

use ev_draw::color::{Paint, Rgba};
use ev_draw::geom::{Point, Rect};
use ev_draw::text::{Affinity, FixedShaper, FontId, Lines, Shaped, StyleRun, TextStyle, shape};

fn style(size: f32, line_height: f32) -> TextStyle {
    TextStyle {
        font: FontId(0),
        size,
        line_height,
        paint: Paint::Literal(Rgba::hex(0x0000_00ff)),
        underline: false,
        strike: false,
        background: None,
    }
}

fn run(len: usize, size: f32, line_height: f32) -> StyleRun {
    StyleRun {
        len: u32::try_from(len).unwrap(),
        style: style(size, line_height),
    }
}

fn shaped(text: &str) -> Shaped {
    shape(&FixedShaper, text, &[run(text.len(), 10.0, 12.0)])
}

fn wrap(s: &Shaped, width: Option<f32>) -> Lines {
    let mut lines = Lines::default();
    s.wrap(width, &mut lines);
    lines
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-3
}

/// (bytes, width) per line.
fn shape_of(lines: &Lines) -> Vec<(Range<u32>, f32)> {
    lines
        .lines
        .iter()
        .map(|l| (l.bytes.clone(), l.width))
        .collect()
}

#[track_caller]
fn assert_lines(lines: &Lines, expected: &[(Range<u32>, f32)]) {
    let got = shape_of(lines);
    assert_eq!(got.len(), expected.len(), "line count: {got:?}");
    for (g, e) in got.iter().zip(expected) {
        assert!(g.0 == e.0 && close(g.1, e.1), "{got:?} != {expected:?}");
    }
}

#[test]
fn optional_positions_cover_controls_alignment_and_rewrap() {
    use ev_draw::text::Align;

    let text = "ab\u{200b}c\t ".repeat(200);
    let s = shaped(&text);
    let plain = shaped(&text);
    let before = s.heap_bytes();
    assert!(s.index_positions());
    let after = s.heap_bytes();
    assert!(after > before && after - before < text.len());
    assert!(s.index_positions());
    assert_eq!(s.heap_bytes(), after);
    assert!(!shaped("tiny").index_positions());
    assert!(!shaped(&format!("{text}\n{text}")).index_positions());

    let mut lines = wrap(&s, None);
    for (width, align) in [
        (None, Align::Start),
        (None, Align::Center),
        (Some(120.0), Align::Start),
    ] {
        s.wrap(width, &mut lines);
        lines.align(align, s.width() + 19.0);
        for offset in (0..=s.len()).step_by(7) {
            let expected = lines.caret(&plain, offset, Affinity::Upstream);
            assert_eq!(lines.caret(&s, offset, Affinity::Upstream), expected);
            let at = Point::new(expected.x, expected.y);
            assert_eq!(lines.index_at(&s, at), lines.index_at(&plain, at));
        }
    }
}

#[test]
fn simple_wrap() {
    let s = shaped("hello world foo");
    let lines = wrap(&s, Some(66.0));
    assert_lines(&lines, &[(0..12, 66.0), (12..15, 18.0)]);
    assert!(close(lines.size.w, 66.0) && close(lines.size.h, 24.0));
}

#[test]
fn trailing_spaces_hang() {
    let s = shaped("aa   bb");
    // "aa" fills 12 px and the three spaces overhang it
    assert_lines(&wrap(&s, Some(12.0)), &[(0..5, 12.0), (5..7, 12.0)]);
}

#[test]
fn a_word_longer_than_the_width_breaks_inside() {
    let s = shaped("abcdefghij");
    assert_lines(
        &wrap(&s, Some(24.0)),
        &[(0..4, 24.0), (4..8, 24.0), (8..10, 12.0)],
    );
    // after a short word: the opportunity is used first, then the word splits
    let s = shaped("ab abcdefgh");
    assert_lines(
        &wrap(&s, Some(24.0)),
        &[(0..3, 12.0), (3..7, 24.0), (7..11, 24.0)],
    );
}

#[test]
fn a_line_always_has_a_glyph() {
    let s = shaped("世a");
    let lines = wrap(&s, Some(1.0));
    assert_eq!(lines.lines.len(), 2);
    assert_eq!(lines.lines[0].glyphs, 0..1);
}

#[test]
fn no_break_spaces_keep_words_together() {
    // with a plain space the second word wraps whole
    assert_lines(
        &wrap(&shaped("ab cd"), Some(24.0)),
        &[(0..3, 12.0), (3..5, 12.0)],
    );
    // a no-break space is not an opportunity: the word is too wide, so it
    // breaks inside, after four characters ('a', 'b', the space, 'c')
    for space in ['\u{a0}', '\u{2007}', '\u{202f}'] {
        let text = format!("ab{space}cd");
        let s = shaped(&text);
        let lines = wrap(&s, Some(24.0));
        let end = u32::try_from(2 + space.len_utf8() + 1).unwrap();
        assert_lines(&lines, &[(0..end, 24.0), (end..end + 1, 6.0)]);
    }
}

#[test]
fn a_zero_width_space_is_a_break_opportunity() {
    // "ab" + ZWSP + "cdefg" at 24 px: without the opportunity the lines
    // would be "abcd" and "efg"
    let s = shaped("ab\u{200b}cdefg");
    assert_lines(
        &wrap(&s, Some(24.0)),
        &[(0..5, 12.0), (5..9, 24.0), (9..10, 6.0)],
    );
}

#[test]
fn breaks_after_a_hyphen() {
    let s = shaped("well-known");
    // "well-" is 30 px; "known" would not fit after it in 36 px
    assert_lines(&wrap(&s, Some(36.0)), &[(0..5, 30.0), (5..10, 30.0)]);
}

#[test]
fn hard_newlines_start_lines() {
    let s = shaped("ab\ncd");
    let lines = wrap(&s, None);
    assert_lines(&lines, &[(0..2, 12.0), (3..5, 12.0)]);
    assert!(close(lines.lines[1].top, 12.0) && close(lines.size.h, 24.0));
}

#[test]
fn empty_text_is_one_empty_line() {
    let s = shape(&FixedShaper, "", &[run(0, 10.0, 12.0)]);
    let lines = wrap(&s, Some(100.0));
    assert_lines(&lines, &[(0..0, 0.0)]);
    assert!(close(lines.size.h, 12.0) && close(lines.size.w, 0.0));
    assert!(s.is_empty());
}

#[test]
fn empty_lines_keep_their_height() {
    let s = shaped("a\n\nb");
    let lines = wrap(&s, None);
    assert_lines(&lines, &[(0..1, 6.0), (2..2, 0.0), (3..4, 6.0)]);
    assert!(close(lines.lines[2].top, 24.0));
    let s = shaped("a\n");
    assert_lines(&wrap(&s, None), &[(0..1, 6.0), (2..2, 0.0)]);
}

#[test]
fn cjk_breaks_between_characters() {
    let s = shaped("世界你好");
    assert_lines(&wrap(&s, Some(24.0)), &[(0..6, 24.0), (6..12, 24.0)]);
    // a wide character is 12 px, so 30 px holds two
    assert_lines(&wrap(&s, Some(30.0)), &[(0..6, 24.0), (6..12, 24.0)]);
}

#[test]
fn combining_marks_and_emoji_clusters_stay_whole() {
    let text = "e\u{301}e\u{301}e\u{301}";
    let s = shaped(text);
    assert_eq!(s.glyphs().len(), 3, "a mark joins its base");
    assert_lines(&wrap(&s, Some(12.0)), &[(0..6, 12.0), (6..9, 6.0)]);

    let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
    let text = format!("a{family}b");
    let s = shaped(&text);
    assert_eq!(s.glyphs().len(), 3, "the family is one cluster");
    let lines = wrap(&s, Some(12.0));
    let family_end = u32::try_from(1 + family.len()).unwrap();
    assert_lines(
        &lines,
        &[
            (0..1, 6.0),
            (1..family_end, 12.0),
            (family_end..family_end + 1, 6.0),
        ],
    );
    assert_eq!(lines.lines[1].glyphs, 1..2);
}

#[test]
fn mixed_sizes_set_the_line_height() {
    let text = "aaaa BB bb";
    let runs = [run(5, 10.0, 12.0), run(5, 20.0, 30.0)];
    let s = shape(&FixedShaper, text, &runs);
    let one = wrap(&s, None);
    assert_eq!(one.lines.len(), 1);
    let line = &one.lines[0];
    assert!(close(line.height, 30.0));
    // ascent 16 and descent 4 of the big run; the 30 px line centers them
    assert!(close(line.baseline, (30.0 - 20.0) / 2.0 + 16.0));
    assert!(close(line.width, 6.0 * 5.0 + 12.0 * 4.0 + 12.0));

    let wrapped = wrap(&s, Some(50.0));
    let heights: Vec<f32> = wrapped.lines.iter().map(|l| l.height).collect();
    assert_eq!(heights.len(), 3);
    assert!(close(heights[0], 12.0), "only small text on the first line");
    assert!(close(heights[1], 30.0) && close(heights[2], 30.0));
    assert!(close(wrapped.lines[1].top, 12.0) && close(wrapped.lines[2].top, 42.0));
}

#[test]
fn an_empty_paragraph_takes_the_style_at_its_offset() {
    let text = "a\n\nB";
    let runs = [run(2, 10.0, 12.0), run(2, 20.0, 30.0)];
    let s = shape(&FixedShaper, text, &runs);
    let lines = wrap(&s, None);
    // the empty line sits at byte 2, inside the second run
    assert!(close(lines.lines[1].height, 30.0));
    // glyph runs map back to global run indices across paragraphs
    assert_eq!(s.glyphs()[1].run, 1);
}

#[test]
fn empty_paragraphs_find_their_run_among_many() {
    // 40 one-byte runs, each with a height of its own, and a zero-length
    // run in the middle that must not capture the offset after it
    let mut runs: Vec<StyleRun> = (0..40u8)
        .map(|i| run(1, 10.0, 12.0 + f32::from(i)))
        .collect();
    runs.insert(20, run(0, 10.0, 99.0));
    // 40 newlines: 41 empty paragraphs, the one at byte i in run i
    let text = "\n".repeat(40);
    let s = shape(&FixedShaper, &text, &runs);
    let lines = wrap(&s, None);
    assert_eq!(lines.lines.len(), 41);
    for (i, line) in lines.lines.iter().enumerate() {
        // the last paragraph sits at the end of the text: the last run
        let expected = 12.0 + f32::from(u8::try_from(i.min(39)).unwrap());
        assert!(close(line.height, expected), "line {i}: {}", line.height);
    }
    // an empty paragraph after the zero-length run takes the run that
    // starts there, not the empty one
    let s = shape(
        &FixedShaper,
        "\n",
        &[run(0, 10.0, 99.0), run(1, 10.0, 12.0)],
    );
    assert!(close(wrap(&s, None).lines[0].height, 12.0));
}

#[test]
fn no_wrapping_keeps_one_line_per_paragraph() {
    let s = shaped("a very long line that never wraps when the width is none");
    let lines = wrap(&s, None);
    assert_eq!(lines.lines.len(), 1);
    assert!(close(lines.size.w, s.width()));
}

#[test]
fn caret_and_index_round_trip_across_lines() {
    for text in [
        "hello world foo\nbar baz qux",
        "a世e\u{301}b 界c",
        "abcdefghijkl mno",
    ] {
        let s = shaped(text);
        for width in [Some(30.0), Some(50.0), Some(1000.0), None] {
            let lines = wrap(&s, width);
            let boundaries = text
                .char_indices()
                .map(|(i, _)| u32::try_from(i).unwrap())
                .chain([u32::try_from(text.len()).unwrap()])
                // inside a combining sequence only the cluster start counts
                .filter(|i| {
                    let g = s.glyphs();
                    *i == u32::try_from(text.len()).unwrap() || g.iter().any(|g| g.cluster == *i)
                });
            for index in boundaries {
                let caret = lines.caret(&s, index, Affinity::Downstream);
                let point = Point::new(caret.x + 0.5, caret.y + caret.h / 2.0);
                assert_eq!(
                    lines.index_at(&s, point).0,
                    index,
                    "{text:?} at width {width:?}, caret {caret:?}"
                );
            }
        }
    }
}

#[test]
fn caret_snaps_into_a_cluster_start() {
    let s = shaped("e\u{301}x");
    let lines = wrap(&s, None);
    // byte 1 is inside the first cluster
    assert_eq!(
        lines.caret(&s, 1, Affinity::Downstream),
        lines.caret(&s, 0, Affinity::Downstream)
    );
    assert!(close(lines.caret(&s, 3, Affinity::Downstream).x, 6.0));
}

#[test]
fn clicking_past_a_line_wrapped_inside_a_word_goes_to_its_end() {
    // each of these wraps without a space: the line's end is the next
    // line's start, and the click belongs to the upper line
    for (text, width, end) in [
        ("abcdefghij", 30.0, 5),
        ("well-known", 36.0, 5),
        ("世界你好", 24.0, 6),
    ] {
        let s = shaped(text);
        let lines = wrap(&s, Some(width));
        let (index, affinity) = lines.index_at(&s, Point::new(500.0, 5.0));
        assert_eq!((index, affinity), (end, Affinity::Upstream), "{text}");
        let up = lines.caret(&s, index, Affinity::Upstream);
        let down = lines.caret(&s, index, Affinity::Downstream);
        assert!(
            close(up.y, 0.0) && close(up.x, lines.lines[0].width),
            "{text}: {up:?}"
        );
        assert!(
            close(down.y, 12.0) && close(down.x, 0.0),
            "{text}: {down:?}"
        );
        // the last line ends the text: downstream, at its width
        let (index, affinity) = lines.index_at(&s, Point::new(500.0, 15.0));
        assert_eq!(
            (index, affinity),
            (u32::try_from(text.len()).unwrap(), Affinity::Downstream)
        );
    }
}

#[test]
fn a_caret_before_hanging_spaces_stays_on_the_upper_line() {
    let s = shaped("ab  cd");
    let lines = wrap(&s, Some(12.0));
    // "ab" and two hanging spaces, then "cd"
    assert_lines(&lines, &[(0..4, 12.0), (4..6, 12.0)]);
    assert_eq!(
        lines.index_at(&s, Point::new(500.0, 5.0)),
        (2, Affinity::Downstream)
    );
    // upstream at the wrap point stops at the width, not after the spaces
    let up = lines.caret(&s, 4, Affinity::Upstream);
    assert!(close(up.x, 12.0) && close(up.y, 0.0), "{up:?}");
    let down = lines.caret(&s, 4, Affinity::Downstream);
    assert!(close(down.x, 0.0) && close(down.y, 12.0), "{down:?}");
    // away from a wrap point the affinity changes nothing
    assert_eq!(
        lines.caret(&s, 1, Affinity::Upstream),
        lines.caret(&s, 1, Affinity::Downstream)
    );
    assert_eq!(
        lines.caret(&s, 0, Affinity::Upstream),
        lines.caret(&s, 0, Affinity::Downstream)
    );
}

#[test]
fn selections_across_a_wrap_need_no_affinity() {
    let s = shaped("abcdefghij");
    let lines = wrap(&s, Some(30.0));
    let mut out = Vec::new();
    lines.selection(&s, 2..5, &mut out);
    assert_eq!(out.len(), 1, "ends at the wrap: no rectangle below");
    assert!(close(out[0].x, 12.0) && close(out[0].w, 18.0));
    lines.selection(&s, 5..7, &mut out);
    assert_eq!(out.len(), 1, "starts at the wrap: none above");
    assert!(close(out[0].y, 12.0) && close(out[0].x, 0.0) && close(out[0].w, 12.0));
}

#[test]
fn clicking_past_a_wrapped_line_stays_on_it() {
    let s = shaped("ab cd");
    let lines = wrap(&s, Some(12.0));
    assert_eq!(lines.index_at(&s, Point::new(100.0, 5.0)).0, 2);
    // on the last line it goes to the end; outside vertically it clamps
    assert_eq!(lines.index_at(&s, Point::new(100.0, 15.0)).0, 5);
    assert_eq!(lines.index_at(&s, Point::new(100.0, 500.0)).0, 5);
    assert_eq!(lines.index_at(&s, Point::new(-5.0, -5.0)).0, 0);
}

#[test]
fn selection_gives_one_rect_per_line() {
    let s = shaped("hello world foo");
    let lines = wrap(&s, Some(66.0));
    let mut rects = vec![Rect::default()];
    lines.selection(&s, 3..14, &mut rects);
    assert_eq!(rects.len(), 2);
    assert!(close(rects[0].x, 18.0) && close(rects[0].w, 54.0) && close(rects[0].y, 0.0));
    assert!(close(rects[1].x, 0.0) && close(rects[1].w, 12.0) && close(rects[1].y, 12.0));

    lines.selection(&s, 2..2, &mut rects);
    assert_eq!(rects.len(), 0);
    lines.selection(&s, 12..99, &mut rects);
    assert_eq!(
        rects.len(),
        1,
        "a range that starts at a wrap point skips the line before"
    );
    assert!(close(rects[0].w, 18.0));

    let s = shaped("a\n\nb");
    let lines = wrap(&s, None);
    lines.selection(&s, 0..4, &mut rects);
    assert_eq!(rects.len(), 3);
    assert!(close(rects[1].w, 0.0) && close(rects[1].y, 12.0));
}

#[test]
fn rewrapping_equals_shaping_fresh() {
    let text = "The quick brown fox, well-known for jumping over lazy dogs;\nthen 世界你好 and e\u{301}moji \u{1F600}\u{1F600} again.\n\nEnd";
    let reused = shaped(text);
    let mut into = Lines::default();
    for step in 0..50u8 {
        let width = 8.0 + f32::from(step) * 7.5;
        reused.wrap(Some(width), &mut into);
        let fresh = wrap(&shaped(text), Some(width));
        assert_eq!(into.lines, fresh.lines, "width {width}");
        assert_eq!(into.size, fresh.size);
        for line in &fresh.lines {
            // every line fits, unless one glyph is too wide; hanging spaces
            // do not count
            let range = line.glyphs.start as usize..line.glyphs.end as usize;
            let visible = reused.glyphs()[range].iter().filter(|g| g.glyph != 32);
            assert!(
                line.width <= width + 1e-3 || visible.count() == 1,
                "{line:?}"
            );
        }
    }
}

#[test]
fn stepped_wrap_preserves_floating_point_order_and_empty_paragraphs() {
    use ev_draw::text::WrapCursor;
    use std::sync::Arc;

    let text = format!(
        "\n\nab {}   界a-b  \n\n{}\n",
        "a".repeat(133),
        " ".repeat(512)
    );
    let runs = [
        run(21, 13.3, 16.5),
        run(33, 8.4, 15.9),
        run(text.len() - 54, 11.1, 13.75),
    ];
    let s = Arc::new(shape(&FixedShaper, &text, &runs));
    for width in [None, Some(0.0), Some(36.0), Some(488.2), Some(2400.0)] {
        let expected = wrap(&s, width);
        for visits in [1, 2, 7, 132, 133, 134, usize::MAX] {
            let mut cursor = WrapCursor::new(s.clone(), width);
            assert!(cursor.advance(0).is_none());
            let lines = (0..text.len() * 5)
                .find_map(|_| cursor.advance(visits))
                .expect("every positive budget makes progress");
            assert_eq!(lines.size, expected.size);
            assert_eq!(lines.lines, expected.lines);
            assert!(cursor.advance(visits).is_none());
        }
    }
}

#[test]
fn retaining_a_wrap_preserves_its_caret_positions_when_a_line_disappears() {
    use ev_draw::text::{IndexedLines, IndexedWrapCursor};
    use std::sync::Arc;

    let text = format!("{}{}", "a".repeat(60), " ".repeat(131_072));
    let s = Arc::new(shaped(&text));
    let narrow = Some(300.0);
    let wide = Some(400.0);
    let mut layout = IndexedLines::new(&s, narrow);
    let old = layout.clone();
    assert!(Arc::ptr_eq(layout.shared(), old.shared()));
    layout.wrap(&s, wide);
    assert_eq!(old.lines.len(), 2);
    assert_eq!(layout.lines.len(), 1);
    let mut cursor = IndexedWrapCursor::new(Arc::clone(&s), wide);
    let stepped = (0..10).find_map(|_| cursor.advance(65_536)).unwrap();
    for (width, indexed) in [(narrow, old), (wide, layout), (wide, stepped)] {
        let plain = wrap(&s, width);
        let expected = plain.caret(&s, s.len(), Affinity::Downstream);
        assert_eq!(indexed.caret(&s, s.len(), Affinity::Downstream), expected);
        let at = Point::new(expected.x - 6.0, expected.y);
        assert_eq!(indexed.index_at(&s, at), plain.index_at(&s, at));
        let last = plain.lines.len() - 1;
        let range = s.len() - 10..s.len();
        assert_eq!(
            indexed.line_selection(&s, last, range.clone()),
            plain.lines[last].selection(&s, range)
        );
    }
}

#[test]
fn stepped_wrap_charges_for_long_lines_and_empty_paragraphs() {
    use ev_draw::text::WrapCursor;
    use std::sync::Arc;

    let s = Arc::new(shaped(&format!("{}\n\n", " ".repeat(128))));
    let mut cursor = WrapCursor::new(s, Some(1.0));
    assert!(cursor.advance(128).is_none(), "break scan");
    assert!(cursor.advance(128).is_none(), "line metrics");
    assert!(cursor.advance(1).is_none(), "first empty paragraph");
    assert_eq!(cursor.advance(1).unwrap().lines.len(), 3);
}

#[test]
fn stepped_wrap_caps_the_last_growth_at_the_remaining_lines() {
    use ev_draw::text::WrapCursor;
    use std::sync::Arc;

    // enough lines to outgrow the allocation hint. trailing empty
    // paragraphs also need one line each without any glyphs.
    for suffix in ["", "\n\n"] {
        let text = format!("{}{suffix}", "a".repeat(100_000));
        let s = Arc::new(shaped(&text));
        let mut cursor = WrapCursor::new(s, Some(1.0));
        let lines = cursor.advance(usize::MAX).unwrap();
        assert_eq!(lines.lines.len(), 100_000 + suffix.len());
        assert_eq!(lines.lines.capacity(), lines.lines.len());
    }
}
