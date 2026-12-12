//! Alignment, underlines, strikethroughs and run backgrounds in
//! `ChunkBuilder::text`, with exact rectangles from `FixedShaper`.
//!
//! The numbers: at size 20 `FixedShaper` advances 12 per character, has
//! ascent 16 and descent 4, and a 25 high line puts its baseline at 18.5.
//! Its line metrics are the derived ones: strokes 0.05 of the size (1),
//! the underline's top 0.1 of the size (2) below the baseline, the
//! strikethrough's center 0.24 of the size (4.8) above it.

#![allow(clippy::assert_is_empty)]

use std::sync::Arc;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::{Atlas, GlyphMiss};
use ev_draw::chunk::{ChunkBuilder, LineFragment, PaintLines};
use ev_draw::color::Paint;
use ev_draw::geom::{Point, Rect, Scale, Size};
use ev_draw::instance::Instance;
use ev_draw::text::{Affinity, Align, FixedShaper, FontId, Lines, StyleRun, TextStyle, shape};

const BODY: Paint = Paint::indexed(1);
const CODE: Paint = Paint::indexed(2);
const LINK: Paint = Paint::indexed(3);

fn style(paint: Paint) -> TextStyle {
    TextStyle {
        font: FontId(0),
        size: 20.0,
        line_height: 25.0,
        paint,
        underline: false,
        strike: false,
        background: None,
    }
}

struct Built {
    back: Vec<Instance>,
    fore: Vec<Instance>,
    lines: Arc<Lines>,
}

/// Lays out `parts` (text, style) as one paragraph, wrapped to `width`,
/// aligned, and places it at (`x`, `y`).
fn build(
    parts: &[(&str, TextStyle)],
    width: Option<f32>,
    align: Align,
    at: (f32, f32),
    scale: f32,
) -> Built {
    let text: String = parts.iter().map(|p| p.0).collect();
    let runs: Vec<StyleRun> = parts
        .iter()
        .map(|(t, style)| StyleRun {
            len: u32::try_from(t.len()).unwrap(),
            style: *style,
        })
        .collect();
    let shaped = Arc::new(shape(&FixedShaper, &text, &runs));
    let mut lines = Lines::default();
    shaped.wrap(width, &mut lines);
    lines.align(align, width.unwrap_or(0.0));
    let lines = Arc::new(lines);

    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 10);
    let atlas = Atlas::new(256);
    let mut builder = ChunkBuilder::new();
    builder.text(
        Point::new(at.0, at.1),
        &shaped,
        &lines,
        &FixedShaper,
        &atlas,
        Scale(scale),
    );
    let chunk = builder.finish(Size::new(400.0, 100.0), &arena);
    Built {
        back: chunk.back_ranges().flat_map(|r| heap.read(r)).collect(),
        fore: chunk.fore_ranges().flat_map(|r| heap.read(r)).collect(),
        lines,
    }
}

/// The plain rectangles (not glyphs) of a layer.
fn quads(instances: &[Instance]) -> Vec<(Rect, Paint)> {
    instances
        .iter()
        .filter(|i| i.glyph_slot().is_none())
        .map(|i| (i.rect(), i.fill_paint()))
        .collect()
}

fn glyph_xs(instances: &[Instance]) -> Vec<f32> {
    instances
        .iter()
        .filter(|i| i.glyph_slot().is_some())
        .map(|i| i.rect().x)
        .collect()
}

#[test]
fn start_center_and_end_place_each_line_in_the_width() {
    let plain = [("ab", style(BODY))];
    // glyphs are 12 wide, "ab" is 24; the block is 100 wide
    for (align, first) in [
        (Align::Start, 0.0),
        (Align::Center, 38.0),
        (Align::End, 76.0),
    ] {
        let built = build(&plain, Some(100.0), align, (0.0, 0.0), 1.0);
        assert_eq!(
            glyph_xs(&built.fore),
            vec![first, first + 12.0],
            "{align:?}"
        );
        assert_eq!(built.lines.lines[0].left, first);
    }
    // the origin adds to it
    let built = build(&plain, Some(100.0), Align::End, (10.0, 0.0), 1.0);
    assert_eq!(glyph_xs(&built.fore), vec![86.0, 98.0]);
}

#[test]
fn every_wrapped_line_aligns_by_its_own_width() {
    // "ab cd" in 36: "ab " (24 wide, one hanging space) then "cd"; a third
    // line is shorter still
    let built = build(
        &[("ab cd e", style(BODY))],
        Some(36.0),
        Align::Center,
        (0.0, 0.0),
        1.0,
    );
    let lefts: Vec<f32> = built.lines.lines.iter().map(|l| l.left).collect();
    assert_eq!(lefts, vec![6.0, 6.0, 12.0]);
    // the glyphs of line 2 start at its left
    assert_eq!(glyph_xs(&built.fore), vec![6.0, 18.0, 6.0, 18.0, 12.0]);
}

#[test]
fn a_line_wider_than_the_block_stays_at_the_start() {
    let built = build(
        &[("abcd", style(BODY))],
        Some(30.0),
        Align::End,
        (0.0, 0.0),
        1.0,
    );
    // wrapped to 2 glyphs per line (24 wide); the block is 30
    assert_eq!(built.lines.lines[0].left, 6.0);
    let mut lines = Lines::default();
    lines.lines.clone_from(&built.lines.lines);
    lines.align(Align::End, 10.0);
    assert!(lines.lines.iter().all(|l| l.left == 0.0));
}

#[test]
fn hit_testing_and_carets_follow_the_alignment() {
    let text = "ab";
    let runs = [StyleRun {
        len: 2,
        style: style(BODY),
    }];
    let shaped = shape(&FixedShaper, text, &runs);
    let mut lines = Lines::default();
    shaped.wrap(Some(100.0), &mut lines);
    lines.align(Align::Center, 100.0);
    // glyphs span x 38..62
    assert_eq!(lines.index_at(&shaped, Point::new(39.0, 5.0)).0, 0);
    assert_eq!(lines.index_at(&shaped, Point::new(51.0, 5.0)).0, 1);
    assert_eq!(lines.index_at(&shaped, Point::new(70.0, 5.0)).0, 2);
    assert_eq!(lines.caret(&shaped, 1, Affinity::Downstream).x, 50.0);
    let mut selection = Vec::new();
    lines.selection(&shaped, 1..2, &mut selection);
    assert_eq!(selection, vec![Rect::new(50.0, 0.0, 12.0, 25.0)]);
    // wrapping again starts over from the start
    shaped.wrap(Some(100.0), &mut lines);
    assert_eq!(lines.lines[0].left, 0.0);
}

#[test]
fn underline_and_strikethrough_are_rectangles_from_font_metrics() {
    let mut marked = style(LINK);
    marked.underline = true;
    marked.strike = true;
    let built = build(
        &[("ab", style(BODY)), ("cd", marked), ("ef", style(BODY))],
        None,
        Align::Start,
        (0.0, 0.0),
        1.0,
    );
    // baseline 18.5: the underline starts 2 below (20.5, snapped to 21)
    // and is 1 thick; the strike's center is 4.8 up (13.7), so 13..14
    assert_eq!(
        quads(&built.fore),
        vec![
            (Rect::new(24.0, 21.0, 24.0, 1.0), LINK),
            (Rect::new(24.0, 13.0, 24.0, 1.0), LINK),
        ]
    );
    assert!(built.back.is_empty());
    // the glyphs of every run are still there
    assert_eq!(glyph_xs(&built.fore).len(), 6);
}

#[test]
fn decorations_snap_to_device_pixels_at_scale_two() {
    let mut marked = style(LINK);
    marked.underline = true;
    marked.strike = true;
    let built = build(&[("ab", marked)], None, Align::Start, (0.0, 10.0), 2.0);
    // device: baseline (10 + 18.5) * 2 = 57; the underline top is 4 below
    // (61), 2 thick; the strike's center is 9.6 up (47.4), top 46.4 -> 46
    assert_eq!(
        quads(&built.fore),
        vec![
            (Rect::new(0.0, 30.5, 24.0, 1.0), LINK),
            (Rect::new(0.0, 23.0, 24.0, 1.0), LINK),
        ]
    );
}

#[test]
fn a_thin_stroke_is_one_device_pixel_at_least() {
    let mut thin = style(LINK);
    thin.size = 4.0;
    thin.line_height = 5.0;
    thin.underline = true;
    let built = build(&[("a", thin)], None, Align::Start, (0.0, 0.0), 1.0);
    // 0.05 * 4 = 0.2 rounds to 0: one pixel
    let strokes = quads(&built.fore);
    assert_eq!(strokes.len(), 1);
    assert!((strokes[0].0.h - 1.0).abs() < f32::EPSILON);
}

#[test]
fn a_run_background_goes_behind_the_run_in_back() {
    let mut code = style(BODY);
    code.background = Some(CODE);
    let built = build(
        &[("ab", style(BODY)), ("cd", code), ("ef", style(BODY))],
        None,
        Align::Start,
        (5.0, 3.0),
        1.0,
    );
    // the run's 24 wide span, as tall as the 25 high line
    assert_eq!(
        quads(&built.back),
        vec![(Rect::new(5.0 + 24.0, 3.0, 24.0, 25.0), CODE)]
    );
    assert!(quads(&built.fore).is_empty(), "no decoration asked for");
}

#[test]
fn a_background_follows_wraps_and_leaves_hanging_spaces_out() {
    let mut mark = style(BODY);
    mark.background = Some(CODE);
    // "ab cd": line 1 is "ab " with its space hanging, line 2 "cd"
    let built = build(
        &[("ab cd", mark)],
        Some(36.0),
        Align::Start,
        (0.0, 0.0),
        1.0,
    );
    assert_eq!(
        quads(&built.back),
        vec![
            (Rect::new(0.0, 0.0, 24.0, 25.0), CODE),
            (Rect::new(0.0, 25.0, 24.0, 25.0), CODE),
        ]
    );
}

#[test]
fn a_background_inside_a_line_includes_its_inner_spaces() {
    let mut mark = style(BODY);
    mark.background = Some(CODE);
    let built = build(
        &[("a", style(BODY)), (" b ", mark), ("c", style(BODY))],
        None,
        Align::Start,
        (0.0, 0.0),
        1.0,
    );
    assert_eq!(
        quads(&built.back),
        vec![(Rect::new(12.0, 0.0, 36.0, 25.0), CODE)]
    );
}

#[test]
fn alignment_moves_decorations_and_backgrounds_with_the_text() {
    let mut deco = style(LINK);
    deco.underline = true;
    deco.background = Some(CODE);
    let built = build(&[("ab", deco)], Some(100.0), Align::End, (0.0, 0.0), 1.0);
    assert_eq!(
        quads(&built.back),
        vec![(Rect::new(76.0, 0.0, 24.0, 25.0), CODE)]
    );
    assert_eq!(
        quads(&built.fore),
        vec![(Rect::new(76.0, 21.0, 24.0, 1.0), LINK)]
    );
}

#[test]
fn plain_text_emits_no_quads() {
    let built = build(&[("abc", style(BODY))], None, Align::Start, (0.0, 0.0), 1.0);
    assert!(built.back.is_empty());
    assert!(quads(&built.fore).is_empty());
}

#[test]
fn painting_line_slices_keeps_positions_and_decorations_without_retaining_text() {
    let mut ink = style(LINK);
    ink.background = Some(CODE);
    ink.underline = true;
    ink.strike = true;
    let shaped = Arc::new(shape(
        &FixedShaper,
        "ab cd ef",
        &[StyleRun { len: 8, style: ink }],
    ));
    let mut lines = Lines::default();
    shaped.wrap(Some(36.0), &mut lines);
    lines.align(Align::End, 36.0);
    let lines = Arc::new(lines);
    assert_eq!(lines.lines.len(), 3);

    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 256);
    let atlas = Atlas::new(256);
    let mut builder = ChunkBuilder::new();
    let at = Point::new(0.25, 1.75);
    builder.shift(12.0);
    builder.text(at, &shaped, &lines, &FixedShaper, &atlas, Scale(2.0));
    let full = builder.finish(lines.size, &arena);
    assert_eq!(full.texts()[0].origin, Point::new(0.25, 13.75));
    let mut back = Vec::new();
    let mut fore = Vec::new();
    for slice in lines.lines.chunks(2) {
        builder.shift(12.0);
        builder.text_lines(at, &shaped, slice, &FixedShaper, &atlas, Scale(2.0));
        let part = builder.finish(lines.size, &arena);
        assert!(part.texts().is_empty());
        assert_eq!(part.atlas_epoch(), full.atlas_epoch());
        back.extend(part.back_ranges().flat_map(|r| heap.read(r)));
        fore.extend(part.fore_ranges().flat_map(|r| heap.read(r)));
    }
    assert_eq!(
        back,
        full.back_ranges()
            .flat_map(|r| heap.read(r))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        fore,
        full.fore_ranges()
            .flat_map(|r| heap.read(r))
            .collect::<Vec<_>>()
    );
}

#[test]
fn sparse_fragments_keep_run_boundaries_and_the_original_hanging_edge() {
    let mut ink = style(LINK);
    ink.underline = true;
    ink.background = Some(CODE);
    let shaped = shape(
        &FixedShaper,
        "a\u{200b}b  cde   ",
        &[
            StyleRun { len: 5, style: ink },
            StyleRun {
                len: 2,
                style: style(BODY),
            },
            StyleRun { len: 6, style: ink },
        ],
    );
    let mut lines = Lines::default();
    shaped.wrap(Some(100.0), &mut lines);
    lines.align(Align::End, 100.0);
    let line = &lines.lines[0];
    assert_eq!(line.glyphs, 0..11);
    assert_eq!(line.width, 84.0);
    let at = Point::new(0.25, 1.75);
    let x = at.x + line.left;
    let part = |glyphs, dx, start, end| LineFragment {
        glyphs,
        pen: x + dx,
        run_start: x + start,
        run_end: x + end,
    };
    // omit a zero advance, a whole unstyled run and two trailing spaces.
    // the last fragment still contains one hanging space.
    let parts = [
        part(0..1, 0.0, 0.0, 24.0),
        part(2..3, 12.0, 0.0, 24.0),
        part(5..9, 48.0, 48.0, 120.0),
    ];
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 256);
    let atlas = Atlas::new(256);
    let mut builder = ChunkBuilder::new();
    let scale = Scale(1.5);
    builder.text_lines(at, &shaped, &lines.lines, &FixedShaper, &atlas, scale);
    let full = builder.finish(lines.size, &arena);
    builder.text_fragments(at, &shaped, line, &parts, &FixedShaper, &atlas, scale);
    let sparse = builder.finish(lines.size, &arena);
    assert!(sparse.texts().is_empty());
    assert_eq!(sparse.atlas_epoch(), full.atlas_epoch());
    assert!(
        sparse
            .fore_ranges()
            .flat_map(|r| heap.read(r))
            .eq(full.fore_ranges().flat_map(|r| heap.read(r)))
    );
    assert!(
        sparse
            .back_ranges()
            .flat_map(|r| heap.read(r))
            .eq(full.back_ranges().flat_map(|r| heap.read(r)))
    );

    // text_lines still treats coincident lines as independent placements.
    let placed = [&parts[0], &parts[1]].map(|part| ev_draw::text::Line {
        glyphs: part.glyphs.clone(),
        left: part.pen,
        ..line.clone()
    });
    builder.text_lines(
        Point::new(0.0, at.y),
        &shaped,
        &placed,
        &FixedShaper,
        &atlas,
        scale,
    );
    let separate = builder.finish(lines.size, &arena);
    let fore: Vec<_> = separate.fore_ranges().flat_map(|r| heap.read(r)).collect();
    assert_eq!(quads(&fore).len(), 2);
}

#[test]
fn a_deferred_slice_rolls_back_its_ink_decorations_and_epoch() {
    let mut ink = style(LINK);
    ink.background = Some(CODE);
    ink.underline = true;
    let shaped = shape(&FixedShaper, "ab", &[StyleRun { len: 2, style: ink }]);
    let mut lines = Lines::default();
    shaped.wrap(Some(12.0), &mut lines);
    assert_eq!(lines.lines.len(), 2);
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 256);
    let atlas = Atlas::new(256);
    let mut builder = ChunkBuilder::new();
    let before = Instance::quad(Rect::new(1.0, 2.0, 3.0, 4.0), BODY);
    builder.fore(before);
    let paint = |builder: &mut ChunkBuilder| {
        builder.try_text_lines(
            Point::default(),
            &shaped,
            &lines.lines,
            &FixedShaper,
            &atlas,
            Scale(1.0),
            &mut 1,
        )
    };
    assert!(matches!(paint(&mut builder), Err(GlyphMiss::Absent)));
    let first = builder.finish(lines.size, &arena);
    assert_eq!(first.atlas_epoch(), None);
    assert_eq!(first.back_ranges().len(), 0);
    assert!(first.fore_ranges().flat_map(|r| heap.read(r)).eq([before]));

    paint(&mut builder).unwrap();
    let complete = builder.finish(lines.size, &arena);
    assert_eq!(complete.atlas_epoch(), Some(0));
    assert_eq!(complete.back_ranges().flat_map(|r| heap.read(r)).count(), 2);
    assert_eq!(complete.fore_ranges().flat_map(|r| heap.read(r)).count(), 4);
    assert_eq!(atlas.stats().misses, 2);
}

#[test]
fn a_deferred_fragment_rolls_back_the_whole_mixed_block() {
    let mut ink = style(LINK);
    ink.background = Some(CODE);
    ink.underline = true;
    let shaped = shape(&FixedShaper, "abc", &[StyleRun { len: 3, style: ink }]);
    let mut lines = Lines::default();
    shaped.wrap(Some(12.0), &mut lines);
    let parts = [LineFragment {
        glyphs: 2..3,
        pen: 0.0,
        run_start: 0.0,
        run_end: 12.0,
    }];
    let rows = [
        PaintLines::Whole(&lines.lines[..1]),
        PaintLines::Prefix(&lines.lines[1], 2),
        PaintLines::Fragments(&lines.lines[2], &parts),
    ];
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 2);
    let atlas = Atlas::new(256);
    let mut builder = ChunkBuilder::new();
    let paint = |builder: &mut ChunkBuilder, mut budget| {
        builder.try_text_block(
            Point::default(),
            &shaped,
            rows,
            &FixedShaper,
            &atlas,
            Scale(1.0),
            &mut budget,
            Some(Rect::new(0.0, 0.0, 12.0, 75.0)),
        )
    };
    assert!(matches!(paint(&mut builder, 2), Err(GlyphMiss::Absent)));
    let missing = builder.finish(lines.size, &arena);
    assert_eq!(missing.instance_count(), 0);
    assert_eq!(missing.atlas_epoch(), None);

    assert!(paint(&mut builder, 1).unwrap());
    let ready = builder.finish(lines.size, &arena);
    assert_eq!(ready.back_ranges().flat_map(|r| heap.read(r)).count(), 3);
    assert_eq!(ready.fore_ranges().flat_map(|r| heap.read(r)).count(), 6);
    assert_eq!(atlas.stats().misses, 3);
}

#[test]
fn an_empty_bitmap_at_a_clip_edge_preserves_full_reuse() {
    let shaped = shape(
        &FixedShaper,
        " x",
        &[StyleRun {
            len: 2,
            style: style(BODY),
        }],
    );
    let mut lines = Lines::default();
    shaped.wrap(None, &mut lines);
    let atlas = Atlas::default();
    let complete = ChunkBuilder::new()
        .try_text_lines_with_clip(
            Point::default(),
            &shaped,
            &lines.lines,
            &FixedShaper,
            &atlas,
            Scale(1.0),
            &mut 2,
            Some(Rect::new(12.0, 0.0, 12.0, 25.0)),
        )
        .unwrap();
    assert!(complete);
    assert_eq!(atlas.stats().misses, 2);
}

#[test]
fn a_clip_keeps_visible_ink_after_an_omission_and_reuses_warm_ink() {
    let shaped = shape(
        &FixedShaper,
        "ab",
        &[StyleRun {
            len: 2,
            style: style(BODY),
        }],
    );
    let mut lines = Lines::default();
    shaped.wrap(Some(12.0), &mut lines);
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 256);
    let atlas = Atlas::new(256);
    let mut builder = ChunkBuilder::new();
    let clip = Some(Rect::new(0.0, 50.0, 10.0, 10.0));
    let mut paint = |clip, mut budget| {
        builder.shift(12.5);
        let complete = builder
            .try_text_lines_with_clip(
                Point::default(),
                &shaped,
                &lines.lines,
                &FixedShaper,
                &atlas,
                Scale(1.5),
                &mut budget,
                clip,
            )
            .unwrap();
        let chunk = builder.finish(lines.size, &arena);
        (
            complete,
            chunk
                .fore_ranges()
                .flat_map(|r| heap.read(r))
                .collect::<Vec<_>>(),
        )
    };
    let (complete, second_line) = paint(clip, 1);
    assert!(!complete);
    assert_eq!(second_line.len(), 1);
    let (complete, all) = paint(None, 1);
    assert!(complete);
    assert_eq!(second_line, all[1..]);
    assert_eq!(paint(clip, 0), (true, all));
    assert_eq!(atlas.stats().misses, 2);
}
