//! Foreground placement must match worker ink or roll back the whole block.

use std::sync::Arc;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::{Atlas, Bitmap, GlyphKey, GlyphMiss, GlyphSlot};
use ev_draw::chunk::{ChunkBuilder, PaintLines};
use ev_draw::color::Paint;
use ev_draw::geom::{Point, Rect, Scale, Size};
use ev_draw::instance::Instance;
use ev_draw::text::{
    FixedShaper, FontId, FontMetrics, Lines, Shaped, ShapedGlyph, Shaper, StyleRun, TextStyle,
    shape,
};

fn run(len: u32, weight: u16) -> StyleRun {
    let bold = weight == 700;
    StyleRun {
        len,
        style: TextStyle {
            font: FixedShaper.font("test", weight, false),
            size: if bold { 13.0 } else { 10.0 },
            line_height: 14.0,
            paint: Paint::indexed(if bold { 2 } else { 1 }),
            underline: bold,
            strike: false,
            background: bold.then_some(Paint::indexed(3)),
        },
    }
}

fn layout(text: &str, runs: &[StyleRun]) -> (Shaped, Lines) {
    let shaped = shape(&FixedShaper, text, runs);
    let mut lines = Lines::default();
    shaped.wrap(Some(128.0), &mut lines);
    (shaped, lines)
}

fn ink(builder: &mut ChunkBuilder) -> (Vec<Instance>, Vec<Instance>, Option<u64>) {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 32);
    let chunk = builder.finish(Size::new(128.0, 1024.0), &arena);
    (
        chunk.back_ranges().flat_map(|r| heap.read(r)).collect(),
        chunk.fore_ranges().flat_map(|r| heap.read(r)).collect(),
        chunk.atlas_epoch(),
    )
}

#[test]
fn cold_and_warm_labels_match_worker_instances_in_order() {
    let dense = "A bcd ef".repeat(128);
    let origin = Point::new(0.375, 1.625);
    let scale = Scale(1.25);
    for (text, runs) in [
        ("", &[][..]),
        ("ok", &[run(2, 400)]),
        ("a\u{1f600} b", &[run(1, 400), run(6, 700)]),
        (&dense, &[run(512, 400), run(512, 700)]),
    ] {
        let (shaped, lines) = layout(text, runs);
        let mut builder = ChunkBuilder::new();
        let atlas = Atlas::default();
        // the first pass starts cold. the warm edge clip must retain all ink.
        let full = Rect::new(0.0, 0.0, 256.0, 2048.0);
        let edge = Rect::new(1.0, 1.0, 2.0, 2.0);
        for (clip, mut budget) in [(Some(full), 128), (Some(edge), 0), (None, 0)] {
            let result = builder.try_text_lines_with_clip(
                origin,
                &shaped,
                &lines.lines,
                &FixedShaper,
                &atlas,
                scale,
                &mut budget,
                clip,
            );
            assert!(matches!(result, Ok(true)), "{result:?}");
            let foreground = ink(&mut builder);
            // reuse the same atlas so a different glyph key changes the slot.
            builder.text_lines(origin, &shaped, &lines.lines, &FixedShaper, &atlas, scale);
            assert_eq!(foreground, ink(&mut builder));
        }
    }
}

#[test]
fn a_visible_miss_keeps_only_the_ink_before_the_block() {
    let marker = Instance::quad(Rect::new(1.0, 1.0, 2.0, 2.0), Paint::indexed(8));
    let atlas = Atlas::default();
    let mut builder = ChunkBuilder::new();
    let runs = [run(1, 700), run(2, 400)];
    let (warm, lines) = layout("abc", &runs);
    builder.text_lines(
        Point::default(),
        &warm,
        &lines.lines,
        &FixedShaper,
        &atlas,
        Scale(1.0),
    );
    let _ = ink(&mut builder);
    for text in ["Xbc", "aXc", "abX"] {
        let (shaped, lines) = layout(text, &runs);
        for clip in [None, Some(Rect::new(0.0, 0.0, 128.0, 14.0))] {
            builder.back(marker);
            builder.fore(marker);
            let result = builder.try_text_lines_with_clip(
                Point::default(),
                &shaped,
                &lines.lines,
                &FixedShaper,
                &atlas,
                Scale(1.0),
                &mut 0,
                clip,
            );
            assert!(matches!(result, Err(GlyphMiss::Absent)), "{result:?}");
            assert_eq!(ink(&mut builder), (vec![marker], vec![marker], None));
        }
    }
}

fn glyph(x: f32, slot: u32) -> Instance {
    Instance::glyph(
        Rect::new(x, 2.0, 6.0, 10.0),
        GlyphSlot(slot),
        Paint::indexed(1),
    )
}

#[test]
fn one_visible_pixel_turns_a_cold_omission_into_a_miss() {
    let (shaped, lines) = layout("abc", &[run(3, 400)]);
    let atlas = Atlas::default();
    let mut builder = ChunkBuilder::new();
    let mut budget = 2;
    for (width, hidden) in [(12.0, true), (13.0, false)] {
        let mut skipped = Vec::new();
        let result = builder.try_text_block_with_omissions(
            Point::default(),
            &shaped,
            [PaintLines::Whole(&lines.lines)],
            &FixedShaper,
            &atlas,
            Scale(1.0),
            &mut budget,
            Some(Rect::new(0.0, 0.0, width, 14.0)),
            |bounds| skipped.push(bounds),
        );
        assert_eq!(budget, 0);
        if hidden {
            assert!(matches!(result, Ok(false)), "{result:?}");
            assert_eq!(skipped, [Rect::new(12.0, 2.0, 12.0, 10.0)]);
            assert_eq!(
                ink(&mut builder),
                (vec![], vec![glyph(0.0, 0), glyph(6.0, 1)], Some(0))
            );
        } else {
            assert!(matches!(result, Err(GlyphMiss::Absent)), "{result:?}");
            assert_eq!(skipped, []);
            assert_eq!(ink(&mut builder), (vec![], vec![], None));
        }
    }
}

#[test]
fn after_an_omission_the_broad_clip_still_retains_ready_ink() {
    let (shaped, lines) = layout("abc", &[run(3, 400)]);
    let atlas = Atlas::default();
    let mut builder = ChunkBuilder::new();
    // warm only b. at x=13 the clip misses a entirely, overlaps b's
    // conservative bounds but misses its pixels, and cuts through c.
    let (b, row) = layout("b", &[run(1, 400)]);
    builder.text_lines(
        Point::default(),
        &b,
        &row.lines,
        &FixedShaper,
        &atlas,
        Scale(1.0),
    );
    let _ = ink(&mut builder);
    let mut budget = 1;
    let result = builder.try_text_lines_with_clip(
        Point::default(),
        &shaped,
        &lines.lines,
        &FixedShaper,
        &atlas,
        Scale(1.0),
        &mut budget,
        Some(Rect::new(13.0, 0.0, 1.0, 14.0)),
    );
    assert!(matches!(result, Ok(false)), "{result:?}");
    assert_eq!(budget, 0);
    assert_eq!(
        ink(&mut builder),
        (vec![], vec![glyph(6.0, 0), glyph(12.0, 1)], Some(0))
    );
}

#[test]
fn a_full_atlas_retains_the_starting_epoch_through_a_reset() {
    let (shaped, lines) = layout("abc", &[run(3, 400)]);
    let mut builder = ChunkBuilder::new();
    let worker = Atlas::with_page_limit(16, 1);
    builder.text_lines(
        Point::default(),
        &shaped,
        &lines.lines,
        &FixedShaper,
        &worker,
        Scale(1.0),
    );
    let expected = ink(&mut builder);
    let atlas = Atlas::with_page_limit(16, 1);
    let mut budget = 3;
    let result = builder.try_text_lines_with_clip(
        Point::default(),
        &shaped,
        &lines.lines,
        &FixedShaper,
        &atlas,
        Scale(1.0),
        &mut budget,
        Some(Rect::new(0.0, 0.0, 128.0, 14.0)),
    );
    assert!(matches!(result, Ok(true)), "{result:?}");
    assert_eq!(budget, 0);
    assert!(atlas.epoch() > 0);
    assert_eq!(expected.2, Some(0));
    assert_eq!(ink(&mut builder), expected);
}

#[derive(Default)]
struct BoundsProbe(std::sync::Mutex<Vec<u16>>);

impl Shaper for BoundsProbe {
    fn font(&self, family: &str, weight: u16, italic: bool) -> FontId {
        FixedShaper.font(family, weight, italic)
    }

    fn metrics(&self, font: FontId) -> FontMetrics {
        FixedShaper.metrics(font)
    }

    fn shape(&self, text: &str, runs: &[StyleRun], out: &mut Vec<ShapedGlyph>) {
        FixedShaper.shape(text, runs, out);
    }

    fn glyph_bounds(&self, size: u16) -> Rect {
        self.0.lock().unwrap().push(size);
        FixedShaper.glyph_bounds(size)
    }

    fn glyph_ink_bounds(&self, key: GlyphKey) -> Rect {
        FixedShaper.glyph_ink_bounds(key)
    }

    fn rasterize(&self, key: GlyphKey, out: &mut Bitmap) {
        FixedShaper.rasterize(key, out);
    }
}

#[test]
fn hidden_glyphs_share_bounds_by_size_but_keep_their_own_pens() {
    let mut runs = [run(2, 400), run(2, 400), run(1, 400), run(1, 400)];
    runs[1].style.size = 0.0;
    runs[2].style.size = 15.0;
    let (shaped, lines) = layout("abcdef", &runs);
    let probe = BoundsProbe::default();
    let mut skipped = Vec::new();
    let mut builder = ChunkBuilder::new();
    let result = builder.try_text_block_with_omissions(
        Point::default(),
        &shaped,
        [PaintLines::Whole(&lines.lines); 2],
        &probe,
        &Atlas::default(),
        Scale(1.0),
        &mut 0,
        Some(Rect::new(-32.0, 0.0, 8.0, 16.0)),
        |rect| skipped.push(rect),
    );
    assert!(matches!(result, Ok(false)), "{result:?}");
    let y = lines.lines[0].baseline.round();
    let expected = [
        (40, 0.0),
        (40, 6.0),
        (0, 12.0),
        (0, 12.0),
        (60, 12.0),
        (40, 21.0),
    ]
    .map(|(size, x)| FixedShaper.glyph_bounds(size).translate(x, y));
    assert_eq!(skipped, expected.repeat(2));
    assert_eq!(probe.0.into_inner().unwrap(), [40, 0, 60, 40].repeat(2));
}

#[test]
fn a_visible_copy_warms_an_omitted_key_without_rechecking_bounds() {
    let (shaped, lines) = layout("aa", &[run(2, 400)]);
    // both pens have the same subpixel phase. only the second reaches x=10.
    let origin = Point::new(0.125, 0.375);
    let scale = Scale(1.5);
    let probe = BoundsProbe::default();
    let atlas = Atlas::default();
    let mut builder = ChunkBuilder::new();
    let mut budget = 1;
    let result = builder.try_text_block_device_clip(
        origin,
        &shaped,
        [PaintLines::Whole(&lines.lines)],
        &probe,
        &atlas,
        scale,
        &mut budget,
        Some(Rect::new(10.0, 0.0, 1.0, 32.0)),
    );
    assert!(matches!(result, Ok(true)), "{result:?}");
    assert_eq!(budget, 0);
    assert_eq!(atlas.stats().misses, 1);
    let foreground = ink(&mut builder);
    builder.text_lines(origin, &shaped, &lines.lines, &FixedShaper, &atlas, scale);
    assert_eq!(foreground, ink(&mut builder));
    assert_eq!(probe.0.into_inner().unwrap(), [60]);
}
