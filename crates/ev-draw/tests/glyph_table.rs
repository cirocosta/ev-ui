use std::sync::Arc;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::chunk::ChunkBuilder;
use ev_draw::color::Paint;
use ev_draw::geom::{Point, Scale, Size};
use ev_draw::instance::Instance;
use ev_draw::text::glyph_table::{GlyphTable, Quarter};
use ev_draw::text::{FixedShaper, FontId, Lines, Shaper, StyleRun, TextStyle, shape};
use ev_gauge::alloc::{Counting, thread_counts};

#[global_allocator]
static ALLOC: Counting = Counting;

fn style(font: FontId, size: f32) -> TextStyle {
    TextStyle {
        font,
        size,
        line_height: size * 1.3,
        paint: Paint::indexed(3),
        underline: false,
        strike: false,
        background: None,
    }
}

fn draw(
    table: &GlyphTable<Quarter>,
    text: &str,
    origin: Point,
    scale: f32,
) -> (f32, Vec<Instance>) {
    let mut instances = Vec::new();
    let end = table.ascii_run(origin, text, Paint::indexed(3), scale, |ink| {
        instances.push(ink);
    });
    (end, instances)
}

fn numeric_matches_chunk(shaper: Arc<impl Shaper + 'static>, font: FontId) {
    let shaper: Arc<dyn Shaper> = shaper;
    let atlas = Atlas::new(1024);
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 64);
    for size in [10.0, 11.0, 12.0, 13.0] {
        let style = style(font, size);
        let mut table = GlyphTable::quarters(shaper.clone(), atlas.clone(), style);
        let text = " 12,345.67 -8.90 +0.00% ";
        let glyphs = shape(
            &*shaper,
            text,
            &[StyleRun {
                len: u32::try_from(text.len()).unwrap(),
                style,
            }],
        );
        let mut lines = Lines::default();
        glyphs.wrap(None, &mut lines);
        for scale in [1.0, 1.25, 2.0, 1.0] {
            table.prewarm(scale);
            for phase in [-0.875, -0.625, -0.375, -0.125, 0.125, 0.375, 0.625, 0.875] {
                for top in [0.25, 21.625] {
                    let left = phase / scale;
                    let right =
                        200.0 - table.advance() * f32::from(u16::try_from(text.len()).unwrap());
                    for x in [left, right + left] {
                        let origin = Point::new(x, top);
                        let pen = Point::new(x, top + lines.lines[0].baseline);
                        let mut builder = ChunkBuilder::new();
                        builder.text_lines(
                            origin,
                            &glyphs,
                            &lines.lines,
                            &*shaper,
                            &atlas,
                            Scale(scale),
                        );
                        let chunk = builder.finish(Size::new(220.0, 40.0), &arena);
                        let reference: Vec<_> =
                            chunk.fore_ranges().flat_map(|r| heap.read(r)).collect();
                        assert_eq!(
                            draw(&table, text, pen, scale).1,
                            reference,
                            "scale {scale}, size {size}, phase {phase}, at {origin:?}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn quarter_batch_reuses_shape_scratch_and_matches_individual_tables() {
    let shaper: Arc<dyn Shaper> = Arc::new(FixedShaper);
    let atlas = Atlas::new(1024);
    let styles = [10.0, 11.0, 12.0, 13.0].map(|size| style(FontId(0), size));

    let before = thread_counts().0;
    let empty = GlyphTable::quarters_many(&shaper, &atlas, []);
    assert_eq!(thread_counts().0 - before, 0);
    assert_eq!(empty.len(), 0);

    let before = thread_counts().0;
    let mut batch = GlyphTable::quarters_many(&shaper, &atlas, styles);
    assert_eq!(
        thread_counts().0 - before,
        5,
        "four tables and one reused shaping buffer"
    );

    for (table, style) in batch.iter_mut().zip(styles) {
        let mut single = GlyphTable::quarters(shaper.clone(), atlas.clone(), style);
        assert_eq!(table.advance().to_bits(), single.advance().to_bits());
        for scale in [1.0, 1.25, 2.0, 1.0] {
            table.prewarm(scale);
            single.prewarm(scale);
            for phase in [-0.875, -0.625, -0.375, -0.125, 0.125, 0.375, 0.625, 0.875] {
                let pen = Point::new(phase / scale, 21.625);
                assert_eq!(
                    draw(table, " 12,345.67 -8.90 +0.00% ", pen, scale),
                    draw(&single, " 12,345.67 -8.90 +0.00% ", pen, scale),
                );
            }
        }
    }
}

#[test]
fn numeric_runs_match_chunk_at_every_phase_and_scale() {
    numeric_matches_chunk(Arc::new(FixedShaper), FontId(0));
}

#[cfg(target_os = "macos")]
#[test]
fn plex_numeric_runs_match_coretext_chunk_at_every_phase_and_scale() {
    let shaper = Arc::new(ev_draw::text::CoreTextShaper::new());
    for face in ev_fonts::all() {
        shaper.register(face.data).unwrap();
    }
    let font = shaper.font("IBM Plex Mono", 400, false);
    numeric_matches_chunk(shaper, font);
}

#[cfg(all(target_os = "linux", feature = "linux-preview"))]
#[test]
fn plex_numeric_runs_match_linux_chunk_at_every_phase_and_scale() {
    let shaper = Arc::new(ev_draw::text::LinuxShaper::new());
    for face in ev_fonts::all() {
        shaper.register(face.data).unwrap();
    }
    let font = shaper.font("IBM Plex Mono", 400, false);
    numeric_matches_chunk(shaper, font);
}

#[test]
fn warm_tables_keep_atlas_identity_and_slots_until_rollover() {
    let a = Atlas::with_page_limit(1024, 1);
    let b = Atlas::with_page_limit(1024, 1);
    let _ = b.image(1, 1, &[0; 4]);
    let shaper = Arc::new(FixedShaper);
    let style = style(FontId(0), 11.0);
    let plain_a = GlyphTable::quarters(shaper.clone(), a.clone(), style);
    let plain_b = GlyphTable::quarters(shaper, b.clone(), style);
    let mut left = plain_a.clone();
    let mut right = plain_b.clone();
    let text = " 12.3 -45?\n\u{e9}";
    let origin = Point::new(-0.125, 20.0);
    for scale in [1.0, 1.25, 2.0, 1.0] {
        left.prewarm(scale);
        right.prewarm(scale);
        assert_eq!(a.epoch(), b.epoch());
        assert_ne!(
            draw(&left, text, origin, scale),
            draw(&right, text, origin, scale)
        );
        for (plain, warm) in [(&plain_a, &left), (&plain_b, &right.clone())] {
            for s in [scale, 1.5] {
                assert_eq!(draw(plain, text, origin, s), draw(warm, text, origin, s));
            }
        }
    }
    let epoch = a.epoch();
    let page = vec![0; 1024 * 1024 * 4];
    let mut slots = Vec::new();
    left.ascii_run(
        Point::new(0.0, 20.0),
        "AAA",
        Paint::indexed(3),
        1.0,
        |ink| {
            slots.push(ink.glyph);
            if slots.len() == 1 {
                let _ = a.image(1024, 1024, &page);
                let _ = a.image(1024, 1024, &page);
            }
        },
    );
    assert_ne!(a.epoch(), epoch);
    // The new phase-zero glyph must not use the retired atlas slot.
    assert_ne!(slots[0], slots[1]);
    let fresh = draw(&plain_a, "AAA", Point::new(0.0, 20.0), 1.0).1;
    assert_eq!(
        slots[1..],
        fresh[1..].iter().map(|i| i.glyph).collect::<Vec<_>>()
    );
    let epoch = a.epoch();
    let before = a.stats().misses;
    left.prewarm(1.0);
    assert_eq!(a.epoch(), epoch);
    assert_eq!(a.stats().misses, before);
    assert_eq!(
        draw(&left, text, origin, 1.0),
        draw(&plain_a, text, origin, 1.0)
    );
}

#[test]
fn an_atlas_too_small_to_prewarm_is_not_refilled_each_frame() {
    let atlas = Atlas::with_page_limit(32, 1);
    let mut table =
        GlyphTable::quarters(Arc::new(FixedShaper), atlas.clone(), style(FontId(0), 11.0));
    table.prewarm(1.0);
    let epoch = atlas.epoch();
    assert!(epoch > 0);
    table.prewarm(1.0);
    assert_eq!(atlas.epoch(), epoch);
    assert_eq!(draw(&table, "12.", Point::new(0.0, 12.0), 1.0).1.len(), 3);
}

#[test]
fn changing_warm_digits_allocates_and_rasterizes_nothing() {
    let atlas = Atlas::new(1024);
    let mut table =
        GlyphTable::quarters(Arc::new(FixedShaper), atlas.clone(), style(FontId(0), 11.0));
    table.prewarm(2.0);
    let mut text = String::with_capacity(8);
    let mut instances = Vec::with_capacity(8);
    let misses = atlas.stats().misses;
    let before = thread_counts().0;
    for n in 0..100u8 {
        text.clear();
        text.push(char::from(b'0' + n / 10));
        text.push('.');
        text.push(char::from(b'0' + n % 10));
        instances.clear();
        let end = table.ascii_run(
            Point::new(0.125, 20.0),
            &text,
            Paint::indexed(3),
            2.0,
            |ink| instances.push(ink),
        );
        std::hint::black_box((&instances, end));
    }
    assert_eq!(thread_counts().0, before);
    assert_eq!(atlas.stats().misses, misses);
}

#[test]
fn snapped_cells_keep_legacy_placement_and_color_on_cold_and_warm_runs() {
    use ev_draw::atlas::GlyphKey;
    use ev_draw::color::Rgba;
    use ev_draw::geom::Rect;
    use ev_draw::text::ShapeCache;

    let shaper = Arc::new(FixedShaper);
    let atlas = Atlas::new(1024);
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 64);
    let style = style(FontId(0), 12.0);
    let color = Rgba::new(21, 43, 65, 255);
    let text = ["A", " ", "1", "A", "🙂"];
    for scale in [1.0f32, 1.25, 2.0] {
        let cell_width = (style.size * 0.6 * scale).round() / scale;
        let baseline = (style.size * 0.8 * scale).round() / scale;
        let mut table = GlyphTable::cells(
            shaper.clone(),
            Arc::new(ShapeCache::default()),
            atlas.clone(),
            style,
            scale,
            baseline,
        );
        let mut builder = ChunkBuilder::new();
        let mut expected = Vec::new();
        let left = -cell_width;
        for (i, cluster) in text.iter().enumerate() {
            if *cluster == " " {
                continue;
            }
            let x = left + f32::from(u16::try_from(i).unwrap()) * cell_width;
            let mut glyphs = Vec::new();
            shaper.shape(
                cluster,
                &[StyleRun {
                    len: u32::try_from(cluster.len()).unwrap(),
                    style,
                }],
                &mut glyphs,
            );
            for g in glyphs {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // fixture sizes
                let size_q = (style.size * scale * 4.0).round() as u16;
                let key = GlyphKey {
                    font: g.font,
                    glyph: g.glyph,
                    size_q,
                    subpixel: 0,
                };
                let (slot, entry) =
                    atlas.glyph_entry(key, &mut |bitmap| shaper.rasterize(key, bitmap));
                if entry.w == 0 || entry.h == 0 {
                    continue;
                }
                let pen_y = ((baseline + g.y_offset) * scale).round();
                let rect = Rect::new(
                    x + (g.x_offset + f32::from(entry.left) / scale),
                    (pen_y - f32::from(entry.top)) / scale,
                    f32::from(entry.w) / scale,
                    f32::from(entry.h) / scale,
                );
                let glyph = Instance::glyph(rect, slot, Paint::Literal(color));
                expected.push(if entry.kind == 1 {
                    glyph.color_bitmap()
                } else {
                    glyph
                });
            }
        }
        let misses = atlas.stats().misses;
        for _ in 0..2 {
            builder.use_atlas(table.atlas());
            table.ascii_cells(&mut builder, b"A 1A", left, cell_width, color);
            table.cell_cluster(&mut builder, "🙂", left + 4.0 * cell_width, color);
            let chunk = builder.finish(Size::new(64.0, 20.0), &arena);
            let actual: Vec<_> = chunk.fore_ranges().flat_map(|r| heap.read(r)).collect();
            assert_eq!(actual, expected);
            assert_eq!(table.shaped(), 3, "spaces do not fill the cache");
            assert_eq!(atlas.stats().misses, misses);
        }
        assert!(!table.stale());
    }
}

#[test]
fn cell_tables_reject_invalid_scale_at_construction() {
    use ev_draw::text::ShapeCache;
    for scale in [0.0, -1.0, f32::NAN, f32::INFINITY] {
        assert!(
            std::panic::catch_unwind(|| GlyphTable::cells(
                Arc::new(FixedShaper),
                Arc::new(ShapeCache::default()),
                Atlas::default(),
                style(FontId(0), 12.0),
                scale,
                10.0,
            ))
            .is_err()
        );
    }
}

#[test]
#[should_panic(expected = "index out of bounds")]
fn cell_ascii_runs_reject_bytes_outside_ascii() {
    use ev_draw::color::Rgba;
    use ev_draw::text::ShapeCache;
    let mut table = GlyphTable::cells(
        Arc::new(FixedShaper),
        Arc::new(ShapeCache::default()),
        Atlas::default(),
        style(FontId(0), 12.0),
        1.0,
        10.0,
    );
    let mut builder = ChunkBuilder::new();
    builder.use_atlas(table.atlas());
    table.ascii_cells(&mut builder, &[0x80], 0.0, 8.0, Rgba::TRANSPARENT);
}
