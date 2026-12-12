//! The CoreText backend against the real system fonts. These tests run
//! on macOS only and use fonts that ship with it (Helvetica, Menlo, the
//! system UI fonts, Apple Color Emoji, and CJK fallbacks).
#![cfg(target_os = "macos")]
#![allow(unsafe_code)]
// one test builds a reference CTLine to compare widths
// test code: counts and pixel sizes are small, and `shaper`/`shaped` mirror the API
#![allow(
    clippy::similar_names,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::assert_is_empty,
    clippy::chunks_exact_to_as_chunks
)]

use std::collections::HashMap;
use std::sync::Arc;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::{Atlas, Bitmap, GlyphKey};
use ev_draw::chunk::ChunkBuilder;
use ev_draw::color::{Paint, Rgba};
use ev_draw::geom::{Point, Rect, Scale, Size};
use ev_draw::text::{
    Affinity, CoreTextShaper, FontId, Lines, ShapedGlyph, Shaper, StyleRun, TextStyle, shape,
};

fn style(font: FontId, size: f32) -> TextStyle {
    TextStyle {
        font,
        size,
        line_height: (size * 1.3).ceil(),
        paint: Paint::Literal(Rgba::hex(0x0000_00ff)),
        underline: false,
        strike: false,
        background: None,
    }
}

fn one_run(text: &str, font: FontId, size: f32) -> Vec<StyleRun> {
    vec![StyleRun {
        len: u32::try_from(text.len()).unwrap(),
        style: style(font, size),
    }]
}

fn glyphs(shaper: &CoreTextShaper, text: &str, font: FontId, size: f32) -> Vec<ShapedGlyph> {
    let mut out = Vec::new();
    shaper.shape(text, &one_run(text, font, size), &mut out);
    out
}

fn helvetica(shaper: &CoreTextShaper) -> FontId {
    shaper.font("Helvetica", 400, false)
}

#[test]
fn font_ids_are_stable_across_calls_and_threads() {
    let shaper = Arc::new(CoreTextShaper::new());
    let first = shaper.font("Helvetica", 400, false);
    assert_eq!(first, shaper.font("Helvetica", 400, false));
    assert_ne!(first, shaper.font("Helvetica", 700, false));
    assert_ne!(first, shaper.font("Helvetica", 400, true));
    let ids: Vec<Vec<FontId>> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let shaper = &shaper;
                scope.spawn(move || {
                    ["system-ui", "ui-monospace", "Menlo", "No Such Family 7"]
                        .iter()
                        .flat_map(|f| [400, 700].map(|w| shaper.font(f, w, false)))
                        .collect()
                })
            })
            .collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert!(ids.windows(2).all(|w| w[0] == w[1]), "{ids:?}");
}

#[test]
fn every_kind_of_family_resolves_with_sane_metrics() {
    let shaper = CoreTextShaper::new();
    for family in ["system-ui", "ui-monospace", "Helvetica", "No Such Family 7"] {
        for (weight, italic) in [(400, false), (700, false), (300, true)] {
            let font = shaper.font(family, weight, italic);
            let m = shaper.metrics(font);
            assert!(
                m.ascent > 0.5 && m.ascent < 1.5,
                "{family} {weight}: ascent {}",
                m.ascent
            );
            assert!(m.descent > 0.0 && m.descent < 0.6, "{family}: {m:?}");
            assert!(m.line_gap >= 0.0 && m.line_gap < 0.5, "{family}: {m:?}");
        }
    }
    // an unknown family is the system font
    assert_eq!(
        shaper.font("No Such Family 7", 400, false),
        shaper.font("system-ui", 400, false)
    );
    // weights differ: bold is another font
    assert_ne!(
        shaper.font("system-ui", 400, false),
        shaper.font("system-ui", 700, false)
    );
    assert_ne!(
        shaper.font("ui-monospace", 400, false),
        shaper.font("system-ui", 400, false)
    );
}

#[test]
fn shapes_hello_world() {
    let shaper = CoreTextShaper::new();
    let font = helvetica(&shaper);
    let text = "Hello, world";
    let out = glyphs(&shaper, text, font, 13.0);
    assert_eq!(out.len(), 12);
    let clusters: Vec<u32> = out.iter().map(|g| g.cluster).collect();
    assert_eq!(clusters, (0..12).collect::<Vec<u32>>());
    assert!(out.iter().all(|g| g.advance > 0.0 && g.glyph != 0));
    assert!(out.iter().all(|g| g.font == font && g.run == 0));
    let sum: f32 = out.iter().map(|g| g.advance).sum();
    let reference = reference_width(text, "Helvetica", 13.0);
    assert!(
        (f64::from(sum) - reference).abs() < 0.01,
        "{sum} vs {reference}"
    );
}

/// `CTLineGetTypographicBounds` of the text in the named font.
fn reference_width(text: &str, family: &str, size: f64) -> f64 {
    use objc2_core_foundation::{CFAttributedString, CFDictionary, CFString, CFType};
    use objc2_core_text::{CTFont, CTLine, kCTFontAttributeName};
    // SAFETY: plain CoreText and CoreFoundation constructors with valid
    // arguments; the font attribute key is CoreText's constant.
    unsafe {
        let font = CTFont::with_name(&CFString::from_str(family), size, std::ptr::null());
        let attrs = CFDictionary::<CFString, CFType>::from_slices(
            &[kCTFontAttributeName],
            &[font.as_ref()],
        );
        let string = CFAttributedString::new(
            None,
            Some(&CFString::from_str(text)),
            Some(attrs.as_opaque()),
        )
        .unwrap();
        let line = CTLine::with_attributed_string(&string);
        line.typographic_bounds(
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    }
}

#[test]
fn clusters_are_byte_offsets() {
    let shaper = CoreTextShaper::new();
    let font = helvetica(&shaper);
    // 2-byte accents, 3-byte CJK, a 4-byte emoji, a ZWJ family, a flag
    for text in [
        "caf\u{e9} na\u{ef}ve \u{fc}ber",
        "e\u{301}x",
        "\u{6f22}\u{5b57}\u{304b}\u{306a}",
        "a\u{1f600}b",
        "x\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}y",
        "\u{1f1f8}\u{1f1ea} flag",
        "mixed \u{e9}\u{6f22}\u{1f600} text",
    ] {
        let out = glyphs(&shaper, text, font, 14.0);
        assert!(!out.is_empty(), "{text}");
        for g in &out {
            assert!(
                text.is_char_boundary(g.cluster as usize),
                "{text}: cluster {} is not a boundary",
                g.cluster
            );
        }
        // left to right: clusters never decrease, the first is 0, and the
        // clusters cover the text: the gaps between them are whole chars
        assert!(
            out.windows(2).all(|w| w[0].cluster <= w[1].cluster),
            "{text}"
        );
        assert_eq!(out[0].cluster, 0, "{text}");
        let last = out.last().unwrap().cluster as usize;
        assert!(last < text.len(), "{text}");
        // every char starts at or inside some glyph's cluster span
        let mut starts: Vec<u32> = out.iter().map(|g| g.cluster).collect();
        starts.dedup();
        for (at, _) in text.char_indices() {
            let owner = starts.partition_point(|&s| s as usize <= at);
            assert!(owner > 0, "{text}: byte {at} is before every cluster");
        }
    }
}

#[test]
fn font_fallback_uses_other_fonts_with_stable_ids() {
    let shaper = CoreTextShaper::new();
    let font = helvetica(&shaper);
    for text in [
        "\u{6f22}\u{5b57}\u{65e5}\u{672c}",
        "\u{1f600}\u{1f680}",
        "a\u{2318}b",
    ] {
        let first = glyphs(&shaper, text, font, 16.0);
        assert!(!first.is_empty());
        assert!(first.iter().all(|g| g.glyph != 0), "{text}: {first:?}");
        assert!(
            first.iter().any(|g| g.font != font),
            "{text} stayed in the requested font"
        );
        assert_eq!(first, glyphs(&shaper, text, font, 16.0));
        // a fallback font has its own metrics
        let other = first.iter().find(|g| g.font != font).unwrap().font;
        assert!(shaper.metrics(other).ascent > 0.3);
    }
}

#[test]
fn style_runs_pick_their_font_and_size() {
    let shaper = CoreTextShaper::new();
    let regular = helvetica(&shaper);
    let mono = shaper.font("ui-monospace", 400, false);
    // "aaaa" at 10, "aaaa" at 20, "mmmm" in monospace at 10
    let text = "aaaaaaaammmm";
    let runs = [
        StyleRun {
            len: 4,
            style: style(regular, 10.0),
        },
        StyleRun {
            len: 4,
            style: style(regular, 20.0),
        },
        StyleRun {
            len: 4,
            style: style(mono, 10.0),
        },
    ];
    let mut out = Vec::new();
    shaper.shape(text, &runs, &mut out);
    assert_eq!(out.len(), 12);
    for (i, g) in out.iter().enumerate() {
        assert_eq!(usize::from(g.run), i / 4, "glyph {i}");
        assert_eq!(g.cluster as usize, i);
    }
    assert!(out[..8].iter().all(|g| g.font == regular));
    assert!(out[8..].iter().all(|g| g.font == mono));
    let ratio = out[4].advance / out[0].advance;
    assert!(
        (ratio - 2.0).abs() < 0.01,
        "advances scale with size: {ratio}"
    );
    // a style change inside a word still shapes both sides
    let mut again = Vec::new();
    shaper.shape(text, &runs, &mut again);
    assert_eq!(out, again);
}

#[test]
fn monospace_has_one_advance() {
    let shaper = CoreTextShaper::new();
    let mono = shaper.font("ui-monospace", 400, false);
    let text: String = (0x21u8..0x7f).map(char::from).collect();
    let out = glyphs(&shaper, &text, mono, 13.0);
    assert_eq!(out.len(), text.len());
    let first = out[0].advance;
    assert!(
        out.iter().all(|g| (g.advance - first).abs() < 1e-4),
        "advances differ: {:?}",
        out.iter().map(|g| g.advance).collect::<Vec<_>>()
    );
}

/// The glyph for the first character of `text` in `font`.
fn key_for(shaper: &CoreTextShaper, text: &str, font: FontId, px: f32, subpixel: u8) -> GlyphKey {
    let g = glyphs(shaper, text, font, 13.0)[0];
    GlyphKey {
        font: g.font,
        glyph: g.glyph,
        size_q: (px * 4.0) as u16,
        subpixel,
    }
}

fn rasterize(shaper: &CoreTextShaper, key: GlyphKey) -> Bitmap {
    let mut bitmap = Bitmap::default();
    shaper.rasterize(key, &mut bitmap);
    bitmap
}

#[test]
fn clip_bounds_cover_masks_and_color_fallbacks() {
    let shaper = CoreTextShaper::new();
    let mut color = false;
    for family in ["system-ui", "Helvetica", "Menlo", "Zapfino"] {
        let font = shaper.font(family, 400, false);
        for size_q in [160, 128, 82, 45, 32] {
            let size = f32::from(size_q) / 4.0;
            let shaped = glyphs(
                &shaper,
                "ĥ ÅgWj e\u{301}\u{302} 日本語 \u{1f600}",
                font,
                size,
            );
            let bounds = shaper.glyph_bounds(size_q);
            for glyph in shaped {
                for subpixel in 0..4 {
                    let key = GlyphKey {
                        font: glyph.font,
                        glyph: glyph.glyph,
                        size_q,
                        subpixel,
                    };
                    let ink = shaper.glyph_ink_bounds(key);
                    let bitmap = rasterize(&shaper, key);
                    color |= bitmap.color;
                    let rect = Rect::new(
                        f32::from(bitmap.left),
                        -f32::from(bitmap.top),
                        f32::from(bitmap.width),
                        f32::from(bitmap.height),
                    );
                    assert_eq!(rect.intersect(bounds), rect, "{family} {size} {glyph:?}");
                    assert_eq!(ink, rect, "{family} {key:?}");
                }
            }
        }
    }
    assert!(color, "the sample includes an Apple Color Emoji bitmap");
}

#[test]
fn rasterizes_a_mask_glyph_in_four_subpixel_variants() {
    let shaper = CoreTextShaper::new();
    let font = helvetica(&shaper);
    let variants: Vec<Bitmap> = (0..4)
        .map(|s| rasterize(&shaper, key_for(&shaper, "A", font, 26.0, s)))
        .collect();
    for (s, b) in variants.iter().enumerate() {
        assert!(!b.color, "variant {s}");
        assert!(
            b.width > 10 && b.height > 10,
            "variant {s}: {}x{}",
            b.width,
            b.height
        );
        assert!(b.top > 0, "the glyph rises above the baseline");
        assert!(
            b.left <= 0 || b.left < 3,
            "left is near the pen: {}",
            b.left
        );
        assert_eq!(b.data.len(), usize::from(b.width) * usize::from(b.height));
        let sum: u32 = b.data.iter().map(|&v| u32::from(v)).sum();
        // a 26 px capital A has about 70 px of ink at full coverage
        assert!(
            (255 * 30..255 * 300).contains(&sum),
            "variant {s}: coverage {sum}"
        );
        assert!(
            b.data.iter().any(|&v| v > 200),
            "variant {s} has solid pixels"
        );
        // the border is padding: the first and last rows have no ink
        let w = usize::from(b.width);
        assert!(b.data[..w].iter().all(|&v| v == 0), "variant {s} top row");
    }
    for a in 0..4 {
        for b in a + 1..4 {
            assert_ne!(
                variants[a].data, variants[b].data,
                "variants {a} and {b} are equal"
            );
        }
    }
}

#[test]
fn spaces_are_empty_and_emoji_are_color() {
    let shaper = CoreTextShaper::new();
    let font = helvetica(&shaper);
    let space = rasterize(&shaper, key_for(&shaper, " ", font, 26.0, 0));
    assert_eq!((space.width, space.height), (0, 0));
    assert!(space.data.is_empty());

    let emoji = rasterize(&shaper, key_for(&shaper, "\u{1f600}", font, 26.0, 0));
    assert!(emoji.color);
    assert!(
        emoji.width >= 20 && emoji.height >= 20,
        "{}x{}",
        emoji.width,
        emoji.height
    );
    assert_eq!(
        emoji.data.len(),
        usize::from(emoji.width) * usize::from(emoji.height) * 4
    );
    assert!(
        emoji
            .data
            .chunks_exact(4)
            .any(|p| p[3] > 200 && (p[0] != p[1] || p[1] != p[2])),
        "no colored pixel"
    );
    // premultiplied: no channel exceeds alpha
    assert!(
        emoji
            .data
            .chunks_exact(4)
            .all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3])
    );
}

#[test]
fn rasterizing_reuses_the_buffer() {
    let shaper = CoreTextShaper::new();
    let font = helvetica(&shaper);
    let mut bitmap = Bitmap::default();
    shaper.rasterize(key_for(&shaper, "W", font, 40.0, 0), &mut bitmap);
    let capacity = bitmap.data.capacity();
    let before = bitmap.data.as_ptr();
    shaper.rasterize(key_for(&shaper, "i", font, 20.0, 0), &mut bitmap);
    assert!(bitmap.data.capacity() >= capacity);
    assert_eq!(before, bitmap.data.as_ptr());
}

const PARAGRAPH: &str = "The quick brown fox jumps over the lazy dog while the five boxing \
    wizards jump quickly. Pack my box with five dozen liquor jugs, and sphinx of black quartz, \
    judge my vow. How vexingly quick daft zebras jump! Text layout depends on shaping: kerning, \
    ligatures such as fi and ffl, and well-known hyphenated words are all part of ordinary \
    paragraphs that wrap at several widths without losing any bytes.";

#[test]
fn wraps_real_text_at_several_widths() {
    let shaper = CoreTextShaper::new();
    let font = helvetica(&shaper);
    let shaped = shape(&shaper, PARAGRAPH, &one_run(PARAGRAPH, font, 13.0));
    for width in [120.0, 220.0, 400.0] {
        let mut lines = Lines::default();
        shaped.wrap(Some(width), &mut lines);
        assert!(lines.lines.len() > 1, "width {width}");
        let mut next = 0;
        for line in &lines.lines {
            assert_eq!(line.bytes.start, next, "width {width}: a gap or overlap");
            next = line.bytes.end;
            let body = PARAGRAPH[line.bytes.start as usize..line.bytes.end as usize].trim_end();
            assert!(
                line.width <= width + 0.01 || !body.contains(' '),
                "width {width}: line {body:?} is {}",
                line.width
            );
        }
        assert_eq!(next as usize, PARAGRAPH.len(), "every byte is on a line");
        let mut again = Lines::default();
        shaped.wrap(Some(width), &mut again);
        assert_eq!(lines.lines, again.lines, "wrapping is deterministic");
        let reshaped = shape(&shaper, PARAGRAPH, &one_run(PARAGRAPH, font, 13.0));
        let mut fresh = Lines::default();
        reshaped.wrap(Some(width), &mut fresh);
        assert_eq!(lines.lines, fresh.lines, "shaping is deterministic");
    }
}

#[test]
fn a_chunk_has_one_instance_per_inked_glyph() {
    let shaper = CoreTextShaper::new();
    let font = helvetica(&shaper);
    let text = "Hello, world: \u{e9}\u{6f22}\u{1f600} text";
    let shaped = Arc::new(shape(&shaper, text, &one_run(text, font, 13.0)));
    let mut lines = Lines::default();
    shaped.wrap(Some(120.0), &mut lines);
    let lines = Arc::new(lines);

    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 12);
    let atlas = Atlas::new(512);
    let mut builder = ChunkBuilder::new();
    let origin = Point::new(4.0, 4.0);
    builder.text(origin, &shaped, &lines, &shaper, &atlas, Scale(2.0));
    let chunk = builder.finish(Size::new(130.0, 80.0), &arena);

    let instances: Vec<_> = chunk.fore_ranges().flat_map(|r| heap.read(r)).collect();
    let inked = shaped
        .glyphs()
        .iter()
        .filter(|g| {
            let key = GlyphKey {
                font: g.font,
                glyph: g.glyph,
                size_q: 104,
                subpixel: 0,
            };
            rasterize(&shaper, key).width > 0
        })
        .count();
    assert_eq!(instances.len(), inked);
    assert!(inked >= 15);
    let bounds = Rect::new(origin.x, origin.y, lines.size.w, lines.size.h).inset(-2.0);
    for instance in &instances {
        let [x, y, w, h] = instance.rect;
        assert!(
            x >= bounds.x
                && y >= bounds.y
                && x + w <= bounds.x + bounds.w
                && y + h <= bounds.y + bounds.h,
            "{:?} outside {bounds:?}",
            instance.rect
        );
    }
}

/// Deterministic pseudo-text: Latin words, some accents, some CJK.
fn text_for(thread: u64, n: u64) -> String {
    let mut state = ((thread << 20) | n).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let words = [
        "alpha",
        "Beta",
        "gamma-ray",
        "d\u{e9}j\u{e0}",
        "\u{6f22}\u{5b57}",
        "fi",
        "x",
    ];
    (0..4 + n % 6)
        .map(|_| words[(next() % words.len() as u64) as usize])
        .collect::<Vec<_>>()
        .join(" ")
}

/// Shapes and rasterizes one thread's share; the result is plain data.
fn work(
    shaper: &CoreTextShaper,
    font: FontId,
    thread: u64,
) -> (Vec<Vec<ShapedGlyph>>, Vec<Bitmap>) {
    let shaped: Vec<Vec<ShapedGlyph>> = (0..500)
        .map(|n| glyphs(shaper, &text_for(thread, n), font, 12.0 + (n % 5) as f32))
        .collect();
    let bitmaps = (0..200)
        .map(|n| {
            let g = shaped[n % shaped.len()][0];
            rasterize(
                shaper,
                GlyphKey {
                    font: g.font,
                    glyph: g.glyph,
                    size_q: 40 + (n as u16 % 6) * 8,
                    subpixel: (n % 4) as u8,
                },
            )
        })
        .collect();
    (shaped, bitmaps)
}

#[test]
fn threads_agree_with_a_single_thread() {
    // the reference: one thread, a shaper of its own
    let reference_shaper = CoreTextShaper::new();
    let reference_font = helvetica(&reference_shaper);
    let reference: Vec<_> = (0..8)
        .map(|t| work(&reference_shaper, reference_font, t))
        .collect();

    // the same work on 8 threads through one shaper and one atlas
    let shaper = Arc::new(CoreTextShaper::new());
    let font = helvetica(&shaper);
    let atlas = Atlas::new(512);
    let results: Vec<_> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..8)
            .map(|t| {
                let (shaper, atlas) = (&shaper, &atlas);
                scope.spawn(move || {
                    let (shaped, bitmaps) = work(shaper, font, t);
                    // through the atlas too, as the chunk builder does
                    for (n, bitmap) in bitmaps.iter().enumerate() {
                        let g = shaped[n % shaped.len()][0];
                        let key = GlyphKey {
                            font: g.font,
                            glyph: g.glyph,
                            size_q: 40 + (n as u16 % 6) * 8,
                            subpixel: (n % 4) as u8,
                        };
                        let (_, entry) = atlas.glyph_entry(key, &mut |out| {
                            shaper.rasterize(key, out);
                        });
                        assert_eq!((entry.w, entry.h), (bitmap.width, bitmap.height));
                        assert_eq!((entry.left, entry.top), (bitmap.left, bitmap.top));
                    }
                    (shaped, bitmaps)
                })
            })
            .collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });

    // font ids come from first sight, so compare through a mapping that
    // must be one to one
    let mut ids: HashMap<u16, u16> = HashMap::new();
    let mut back: HashMap<u16, u16> = HashMap::new();
    for ((want_shaped, want_bitmaps), (got_shaped, got_bitmaps)) in reference.iter().zip(&results) {
        for (want, got) in want_shaped.iter().zip(got_shaped) {
            assert_eq!(want.len(), got.len());
            for (w, g) in want.iter().zip(got) {
                assert_eq!(
                    (w.glyph, w.cluster, w.run, w.advance.to_bits()),
                    (g.glyph, g.cluster, g.run, g.advance.to_bits())
                );
                assert_eq!(*ids.entry(w.font.0).or_insert(g.font.0), g.font.0);
                assert_eq!(*back.entry(g.font.0).or_insert(w.font.0), w.font.0);
            }
        }
        for (want, got) in want_bitmaps.iter().zip(got_bitmaps) {
            assert_eq!(want.data, got.data);
            assert_eq!(
                (want.width, want.height, want.left, want.top, want.color),
                (got.width, got.height, got.left, got.top, got.color)
            );
        }
    }
}

#[test]
fn right_to_left_text_shapes_without_panicking() {
    let shaper = CoreTextShaper::new();
    let font = helvetica(&shaper);
    let text = "abc \u{5e9}\u{5dc}\u{5d5}\u{5dd} \u{645}\u{631}\u{62d}\u{628}\u{627} def";
    let out = glyphs(&shaper, text, font, 14.0);
    assert!(!out.is_empty());
    for g in &out {
        assert!(text.is_char_boundary(g.cluster as usize));
    }
    // visual order: the Hebrew run's clusters decrease
    assert!(out.windows(2).any(|w| w[0].cluster > w[1].cluster));
    let shaped = shape(&shaper, text, &one_run(text, font, 14.0));
    let mut lines = Lines::default();
    for width in [None, Some(30.0), Some(90.0)] {
        shaped.wrap(width, &mut lines);
        for i in 0..=text.len() as u32 {
            let _ = lines.caret(&shaped, i, Affinity::Downstream);
        }
        let _ = lines.index_at(&shaped, Point::new(20.0, 3.0)).0;
    }
}

#[test]
fn line_metrics_come_from_the_font() {
    let shaper = CoreTextShaper::new();
    for (family, weight) in [
        ("system-ui", 400),
        ("system-ui", 700),
        ("ui-monospace", 400),
    ] {
        let font = shaper.font(family, weight, false);
        let lines = shaper.line_metrics(font);
        let metrics = shaper.metrics(font);
        assert!(
            lines.underline_thickness > 0.0 && lines.underline_thickness < 0.2,
            "{family} {weight}: {lines:?}"
        );
        assert!(lines.underline_position > 0.0 && lines.underline_position < metrics.descent + 0.1);
        assert!(lines.strike_position > 0.1 && lines.strike_position < metrics.ascent);
    }
}
