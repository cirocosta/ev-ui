//! Foreground placement must match worker ink or roll back the whole block.

use std::sync::{Arc, Mutex};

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
struct BoundsProbe {
    sizes: Mutex<Vec<u16>>,
    left: Mutex<i16>,
}

// two fallback faces with ink extending farther left than the primary.
const CJK: FontId = FontId(100);
const GREEK: FontId = FontId(101);

fn bearing(font: FontId) -> i16 {
    match font {
        CJK => -8,
        GREEK => -16,
        _ => 0,
    }
}

impl Shaper for BoundsProbe {
    fn font(&self, family: &str, weight: u16, italic: bool) -> FontId {
        FixedShaper.font(family, weight, italic)
    }

    fn metrics(&self, font: FontId) -> FontMetrics {
        FixedShaper.metrics(font)
    }

    fn shape(&self, text: &str, runs: &[StyleRun], out: &mut Vec<ShapedGlyph>) {
        let start = out.len();
        FixedShaper.shape(text, runs, out);
        let mut left = self.left.lock().unwrap();
        for g in &mut out[start..] {
            g.font = match char::from_u32(g.glyph) {
                Some('界') => CJK,
                Some('Ω') => GREEK,
                _ => continue,
            };
            *left = (*left).min(bearing(g.font));
        }
    }

    fn glyph_bounds(&self, size: u16) -> Rect {
        self.sizes.lock().unwrap().push(size);
        let left = f32::from(*self.left.lock().unwrap());
        let bounds = FixedShaper.glyph_bounds(size);
        Rect::new(left, bounds.y, bounds.w - left, bounds.h)
    }

    fn glyph_ink_bounds(&self, key: GlyphKey) -> Rect {
        FixedShaper
            .glyph_ink_bounds(key)
            .translate(f32::from(bearing(key.font)), 0.0)
    }

    fn rasterize(&self, key: GlyphKey, out: &mut Bitmap) {
        FixedShaper.rasterize(key, out);
        out.left = bearing(key.font);
    }
}

#[test]
fn hidden_glyphs_share_bounds_by_size_but_keep_their_own_pens() {
    let mut runs = [run(4, 400), run(2, 400), run(1, 400), run(1, 400)];
    runs[1].style.size = 0.0;
    runs[2].style.size = 15.0;
    let probe = BoundsProbe::default();
    let shaped = shape(&probe, "a界cdef", &runs);
    let mut lines = Lines::default();
    shaped.wrap(None, &mut lines);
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
        (0, 18.0),
        (0, 18.0),
        (60, 18.0),
        (40, 27.0),
    ]
    .map(|(size, x)| {
        let bounds = FixedShaper.glyph_bounds(size);
        Rect::new(x - 8.0, y + bounds.y, bounds.w + 8.0, bounds.h)
    });
    assert_eq!(skipped, expected.repeat(2));
    assert_eq!(ink(&mut builder), (vec![], vec![], Some(0)));
    assert_eq!(probe.sizes.into_inner().unwrap(), [40, 0, 60, 40].repeat(2));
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
    assert_eq!(probe.sizes.into_inner().unwrap(), [60]);
}

#[test]
fn a_same_size_fallback_can_reach_left_of_both_pens() {
    let probe = BoundsProbe::default();
    let shaped = shape(&probe, "a界", &[run(4, 400)]);
    let mut lines = Lines::default();
    shaped.wrap(None, &mut lines);
    assert_eq!(shaped.glyphs()[1].font, CJK);
    let atlas = Atlas::default();
    let mut builder = ChunkBuilder::new();
    let at = Point::default();
    let scale = Scale(1.0);
    let (prefix, row) = layout("p", &[run(1, 400)]);
    // only the fallback at x=6 reaches [-2, -1). the first attempt
    // must roll back to the prefix, including its retained epoch.
    for available in [0, 1] {
        builder.text_lines(at, &prefix, &row.lines, &probe, &atlas, scale);
        let mut budget = available;
        let result = builder.try_text_lines_with_clip(
            at,
            &shaped,
            &lines.lines,
            &probe,
            &atlas,
            scale,
            &mut budget,
            Some(Rect::new(-2.0, 0.0, 1.0, 14.0)),
        );
        let mut expected = vec![glyph(0.0, 0)];
        if available == 0 {
            assert!(matches!(result, Err(GlyphMiss::Absent)), "{result:?}");
        } else {
            assert!(matches!(result, Ok(false)), "{result:?}");
            expected.push(Instance::glyph(
                Rect::new(-2.0, 2.0, 12.0, 10.0),
                GlyphSlot(1),
                Paint::indexed(1),
            ));
        }
        assert_eq!(budget, 0);
        assert_eq!(ink(&mut builder), (vec![], expected, Some(0)));
    }
    // warm both keys. even an empty clip must retain the full label.
    builder.text_lines(at, &shaped, &lines.lines, &probe, &atlas, scale);
    let full = ink(&mut builder);
    let result = builder.try_text_lines_with_clip(
        at,
        &shaped,
        &lines.lines,
        &probe,
        &atlas,
        scale,
        &mut 0,
        Some(Rect::default()),
    );
    assert!(matches!(result, Ok(true)), "{result:?}");
    assert_eq!(ink(&mut builder), full);
    assert_eq!(probe.sizes.into_inner().unwrap(), [40, 40]);
}

#[test]
fn each_group_and_retry_observes_faces_discovered_since_the_last() {
    let probe = BoundsProbe::default();
    let (shaped, lines) = layout("aab", &[run(3, 400)]);
    let atlas = Atlas::default();
    let mut builder = ChunkBuilder::new();
    let mut skipped = Vec::new();
    let mut budget = 1;
    // the second a warms the first. b stays hidden on both passes.
    // shape unrelated text at the end of each group in the first pass.
    let result = builder.try_text_block_with_omissions(
        Point::default(),
        &shaped,
        [PaintLines::Whole(&lines.lines); 2],
        &probe,
        &atlas,
        Scale(1.0),
        &mut budget,
        Some(Rect::new(10.0, 0.0, 1.0, 14.0)),
        |rect| {
            skipped.push(rect);
            match skipped.len() {
                2 => probe.shape("界", &[run(3, 400)], &mut Vec::new()),
                3 => probe.shape("Ω", &[run(2, 400)], &mut Vec::new()),
                _ => {}
            }
        },
    );
    assert!(matches!(result, Ok(false)), "{result:?}");
    assert_eq!(budget, 0);
    assert_eq!(
        skipped,
        [
            Rect::new(0.0, 2.0, 12.0, 10.0),
            Rect::new(12.0, 2.0, 12.0, 10.0),
            Rect::new(4.0, 2.0, 20.0, 10.0),
            Rect::new(-4.0, 2.0, 28.0, 10.0),
            Rect::new(-4.0, 2.0, 28.0, 10.0),
        ]
    );
    let pair = [glyph(0.0, 0), glyph(6.0, 0)];
    assert_eq!(ink(&mut builder), (vec![], pair.repeat(2), Some(0)));
}

#[test]
fn touching_edges_and_empty_clips_skip_cold_ink() {
    let (shaped, lines) = layout("界", &[run(3, 400)]);
    let atlas = Atlas::default();
    let mut builder = ChunkBuilder::new();
    for clip in [
        Rect::new(-1.0, 2.0, 1.0, 10.0),
        Rect::new(12.0, 2.0, 1.0, 10.0),
        Rect::new(0.0, 1.0, 12.0, 1.0),
        Rect::new(0.0, 12.0, 12.0, 1.0),
        Rect::new(3.0, 4.0, 0.0, 1.0),
        Rect::new(3.0, 4.0, 1.0, 0.0),
    ] {
        let mut skipped = Vec::new();
        let result = builder.try_text_block_with_omissions(
            Point::default(),
            &shaped,
            [PaintLines::Whole(&lines.lines)],
            &FixedShaper,
            &atlas,
            Scale(1.0),
            &mut 0,
            Some(clip),
            |rect| skipped.push(rect),
        );
        assert!(matches!(result, Ok(false)), "{clip:?}: {result:?}");
        assert_eq!(skipped, [Rect::new(0.0, 2.0, 12.0, 10.0)]);
        assert_eq!(ink(&mut builder), (vec![], vec![], Some(0)));
    }
}
