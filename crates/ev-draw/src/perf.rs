//! Perf cases for `ev-gauge`, under the `perf` feature. Run them with
//! `cargo run --release -p ev-draw --features perf --example perf_draw`.
//!
//! Every fixture is built once (or before the first sample), so a sample
//! measures only the work its name states.

// fixture arithmetic on counts far below any precision or width limit
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]

use std::sync::{Arc, OnceLock};

use ev_gauge::{Case, Run};

use crate::arena::{Arena, Completed, HeapBlocks};
use crate::atlas::{Atlas, GlyphKey, GlyphMiss};
use crate::chunk::{Chunk, ChunkBuilder};
use crate::color::{Paint, Palette, Rgba};
use crate::frame::{Frame, Slot};
use crate::geom::{Point, Rect, Scale, Size};
use crate::instance::Instance;
use crate::render::{NullRenderer, Renderer};
use crate::text::{FixedShaper, FontId, Lines, ShapeCache, Shaped, StyleRun, TextStyle, shape};

mod interests;

/// The cases of this crate, with p95 budgets in microseconds.
pub const CASES: &[Case] = &[
    Case::new("draw.frame.steady", 50, frame_steady).zero_alloc(),
    Case::new("draw.frame.scroll", 100, frame_scroll).zero_alloc(),
    Case::new("draw.chunk.build", 200, chunk_build),
    Case::new("draw.chunk.rebuild", 100, chunk_rebuild).zero_alloc(),
    Case::new("draw.chunk.clipped", 50, chunk_clipped::<false>).zero_alloc(),
    Case::new("draw.chunk.late_miss", 50, chunk_clipped::<true>).zero_alloc(),
    Case::new("draw.text.shape", 500, text_shape),
    Case::new("draw.text.styled_lines", 0, styled_lines).report_only(),
    #[cfg(all(target_os = "linux", feature = "linux-preview"))]
    Case::new("draw.text.linux_styled_lines_4096", 0, linux_styled_lines).report_only(),
    Case::new("draw.text.unicode", 0, unicode).report_only(),
    Case::new("draw.text.wrap", 100, text_wrap).zero_alloc(),
    Case::new("draw.atlas.hit", 20, atlas_hit::<false>).zero_alloc(),
    Case::new("draw.atlas.foreground.hit", 20, atlas_hit::<true>).zero_alloc(),
    Case::new("draw.atlas.foreground.pending", 40, atlas_pending).zero_alloc(),
    Case::new(
        "draw.atlas.foreground.register",
        0,
        interests::windows::<false, false>,
    )
    .report_only(),
    Case::new(
        "draw.atlas.foreground.shared",
        0,
        interests::windows::<true, false>,
    )
    .report_only(),
    Case::new(
        "draw.atlas.foreground.unrelated",
        0,
        interests::windows::<false, true>,
    )
    .report_only(),
    #[cfg(any(
        target_os = "macos",
        all(target_os = "linux", feature = "linux-preview")
    ))]
    Case::new("draw.atlas.foreground.cold", 0, native_text::atlas_cold).report_only(),
    Case::new("draw.atlas.hit_mt", 400, atlas_hit_mt),
    Case::new("draw.text.cache_hit", 1, text_cache_hit).zero_alloc(),
    Case::new("draw.arena.churn", 5, arena_churn),
    Case::new("draw.image.sweep.1k", 5, sweep_1k).zero_alloc(),
    Case::new("draw.image.sweep.10k", 5, sweep_10k).zero_alloc(),
    Case::new("draw.image.sweep.100k", 5, sweep_100k).zero_alloc(),
    Case::new("draw.image.expire.1k", 10, expire::<1_000>).zero_alloc(),
    Case::new("draw.image.expire.10k", 10, expire::<10_000>).zero_alloc(),
    Case::new("draw.image.expire.50k", 10, expire::<50_000>).zero_alloc(),
    #[cfg(target_os = "macos")]
    Case::new("draw.metal.steady", 150, crate::perf_metal::steady).zero_alloc(),
    #[cfg(target_os = "macos")]
    Case::new(
        "draw.metal.stacked",
        150,
        crate::perf_metal::stacked::<255, false>,
    )
    .zero_alloc(),
    #[cfg(target_os = "macos")]
    Case::new(
        "draw.metal.rounded",
        150,
        crate::perf_metal::stacked::<255, true>,
    )
    .zero_alloc(),
    #[cfg(target_os = "macos")]
    Case::new(
        "draw.metal.translucent",
        150,
        crate::perf_metal::stacked::<128, false>,
    )
    .zero_alloc(),
    #[cfg(target_os = "macos")]
    Case::new("draw.metal.layers", 150, crate::perf_metal::layers).zero_alloc(),
    #[cfg(target_os = "macos")]
    Case::new("draw.metal.transients", 150, crate::perf_metal::transients).zero_alloc(),
    #[cfg(target_os = "macos")]
    Case::new("draw.metal.scroll", 250, crate::perf_metal::scroll).zero_alloc(),
    #[cfg(target_os = "macos")]
    Case::new(
        "draw.metal.atlas_contention",
        250,
        crate::perf_metal::atlas_contention,
    ),
    #[cfg(target_os = "macos")]
    Case::new(
        "draw.metal.atlas_staging.1",
        0,
        crate::perf_metal::atlas_staging::<1>,
    )
    .report_only(),
    #[cfg(target_os = "macos")]
    Case::new(
        "draw.metal.atlas_staging.8",
        0,
        crate::perf_metal::atlas_staging::<8>,
    )
    .report_only(),
    #[cfg(target_os = "macos")]
    Case::new(
        "draw.metal.atlas_staging.64",
        0,
        crate::perf_metal::atlas_staging::<64>,
    )
    .report_only(),
    #[cfg(target_os = "macos")]
    Case::new("draw.metal.full", 400, crate::perf_metal::full).zero_alloc(),
    #[cfg(target_os = "macos")]
    Case::new("draw.image.steady", 150, crate::perf_metal::images).zero_alloc(),
    #[cfg(target_os = "macos")]
    Case::new("draw.metal.upload", 300, crate::perf_metal::upload),
    #[cfg(target_os = "macos")]
    Case::new("draw.metal.cards", 150, crate::perf_metal::cards).zero_alloc(),
    #[cfg(any(
        target_os = "macos",
        all(target_os = "linux", feature = "linux-preview")
    ))]
    Case::new("draw.numeric.shape", 0, native_text::numeric::<false>).report_only(),
    #[cfg(any(
        target_os = "macos",
        all(target_os = "linux", feature = "linux-preview")
    ))]
    Case::new("draw.numeric.table", 0, native_text::numeric::<true>)
        .report_only()
        .zero_alloc(),
    #[cfg(target_os = "macos")]
    Case::new("draw.coretext.shape", 1500, native_text::shape).zero_alloc(),
    #[cfg(target_os = "macos")]
    Case::new("draw.coretext.shape_short", 30, native_text::shape_short).zero_alloc(),
    #[cfg(target_os = "macos")]
    Case::new("draw.coretext.raster", 100, native_text::raster),
    #[cfg(target_os = "macos")]
    Case::new("draw.coretext.chunk", 300, native_text::chunk),
    #[cfg(all(target_os = "linux", feature = "linux-preview"))]
    Case::new("draw.linux.shape", 0, native_text::shape).report_only(),
    #[cfg(all(target_os = "linux", feature = "linux-preview"))]
    Case::new("draw.linux.shape_accents", 0, native_text::shape_accents).report_only(),
    #[cfg(all(target_os = "linux", feature = "linux-preview"))]
    Case::new("draw.linux.shape_short", 0, native_text::shape_short).report_only(),
    #[cfg(all(target_os = "linux", feature = "linux-preview"))]
    Case::new("draw.linux.raster", 0, native_text::raster).report_only(),
    #[cfg(all(target_os = "linux", feature = "linux-preview"))]
    Case::new("draw.linux.chunk", 0, native_text::chunk).report_only(),
];

const CHUNKS: usize = 5_000;
const IN_VIEW: usize = 200;
const SLOTS: usize = 50;

struct World {
    heap: Arc<HeapBlocks>,
    arena: Arena,
    atlas: Atlas,
    chunks: Vec<Chunk>,
}

fn world() -> &'static World {
    static WORLD: OnceLock<World> = OnceLock::new();
    WORLD.get_or_init(|| {
        let heap = Arc::new(HeapBlocks::new());
        let arena = Arena::new(heap.clone(), 1 << 16);
        let mut builder = ChunkBuilder::new();
        let chunks = (0..CHUNKS)
            .map(|c| {
                // a row: 20 backgrounds, and 60 glyph-like foreground instances
                for i in 0..20u16 {
                    let rect = Rect::new(f32::from(i) * 8.0, 0.0, 8.0, 20.0);
                    builder.back(Instance::quad(rect, Paint::indexed(1)));
                }
                for i in 0..60u16 {
                    let rect = Rect::new(f32::from(i) * 6.0, 4.0, 6.0, 10.0);
                    let slot = crate::atlas::GlyphSlot(u32::from(i) + (c as u32 & 7));
                    builder.fore(Instance::glyph(rect, slot, Paint::indexed(2)));
                }
                builder.finish(Size::new(480.0, 20.0), &arena)
            })
            .collect();
        World {
            heap,
            arena,
            atlas: Atlas::default(),
            chunks,
        }
    })
}

/// One steady frame: slots, `IN_VIEW` draws starting at `first`, transients,
/// and a render.
fn build_frame(
    frame: &mut Frame,
    renderer: &mut NullRenderer,
    chunks: &[Chunk],
    first: usize,
    tick: usize,
) -> u32 {
    frame.begin(Size::new(1280.0, 800.0), Scale(2.0), Rgba::hex(0xffff_ffff));
    let clip = Rect::new(0.0, 0.0, 1280.0, 800.0);
    let mut slots = [crate::frame::SlotId(0); SLOTS];
    for (i, slot) in slots.iter_mut().enumerate() {
        let y = (i * 20) as f32 - (tick % 20) as f32;
        *slot = frame.slot(Slot::new(Point::new(0.0, y), clip, 1.0));
    }
    for i in 0..IN_VIEW {
        frame.draw(&chunks[first + i], slots[i % SLOTS]);
    }
    let marker = Instance::quad(Rect::new(0.0, 0.0, 100.0, 20.0), Paint::indexed(3));
    for slot in &slots[..20] {
        frame.mid(marker, *slot);
        frame.over(marker, *slot);
    }
    renderer.render(frame, &Palette::default()).instances
}

fn frame_case(run: &mut Run, step: usize) {
    let w = world();
    let mut renderer = NullRenderer::new(w.arena.clone(), w.heap.clone(), w.atlas.clone());
    let mut frame = Frame::new();
    let span = CHUNKS - IN_VIEW;
    // warm the buffers outside the samples
    build_frame(&mut frame, &mut renderer, &w.chunks, 0, 0);
    let mut first = 0;
    for tick in 1..=300 {
        first = (first + step) % span;
        run.sample(|| build_frame(&mut frame, &mut renderer, &w.chunks, first, tick));
    }
    run.note("instances", (IN_VIEW * 80 + 40) as f64);
}

fn frame_steady(run: &mut Run) {
    frame_case(run, 0);
}

fn frame_scroll(run: &mut Run) {
    frame_case(run, 3);
}

/// Deterministic mixed ASCII: words, punctuation, hyphens.
fn sample_text(bytes: usize) -> String {
    const WORDS: &[&str] = &[
        "lorem",
        "ipsum",
        "dolor",
        "sit",
        "amet,",
        "consectetur",
        "well-known",
        "adipiscing",
        "elit;",
        "sed",
        "do",
        "eiusmod",
        "tempor",
        "incididunt",
        "ut",
        "labore",
        "et",
        "dolore.",
    ];
    let mut text = String::with_capacity(bytes + 16);
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    while text.len() < bytes {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        text.push_str(WORDS[(state % (WORDS.len() as u64)) as usize]);
        text.push(' ');
    }
    text.truncate(bytes);
    text
}

fn style(size: f32) -> TextStyle {
    TextStyle {
        font: FontId(0),
        size,
        line_height: size * 1.25,
        paint: Paint::indexed(2),
        underline: false,
        strike: false,
        background: None,
    }
}

fn single_run(text: &str) -> Vec<StyleRun> {
    vec![StyleRun {
        len: u32::try_from(text.len()).unwrap_or(u32::MAX),
        style: style(10.0),
    }]
}

fn chunk_build(run: &mut Run) {
    let text = sample_text(900);
    let shaped = Arc::new(shape(&FixedShaper, &text, &single_run(&text)));
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap, 1 << 16);
    let atlas = Atlas::default();
    let mut builder = ChunkBuilder::new();
    let build = |builder: &mut ChunkBuilder| {
        let mut lines = Lines::default();
        shaped.wrap(Some(450.0), &mut lines);
        builder.text(
            Point::new(4.0, 4.0),
            &shaped,
            &Arc::new(lines),
            &FixedShaper,
            &atlas,
            Scale(2.0),
        );
        builder.finish(Size::new(460.0, 160.0), &arena)
    };
    drop(build(&mut builder)); // fills the atlas: samples are all hits
    for _ in 0..300 {
        let chunk = run.sample(|| build(&mut builder));
        drop(chunk);
        let serial = arena.begin_frame();
        arena.collect(Completed::new(serial));
    }
    run.note("glyphs", f64::from(shaped.glyphs().len() as u32));
}

// move retained labels and hit regions without shaping or wrapping again.
fn chunk_rebuild(run: &mut Run) {
    let text = "open";
    let shaped = Arc::new(shape(&FixedShaper, text, &single_run(text)));
    let mut lines = Lines::default();
    shaped.wrap(None, &mut lines);
    let lines = Arc::new(lines);
    let arena = Arena::new(Arc::new(HeapBlocks::new()), 1 << 12);
    let atlas = Atlas::default();
    let mut builder = ChunkBuilder::new();
    let mut build = |old, x| {
        for row in 0..64u16 {
            let y = f32::from(row) * 16.0;
            builder.hit(Rect::new(x, y, 48.0, 16.0), u64::from(row));
            builder.text(
                Point::new(x, y),
                &shaped,
                &lines,
                &FixedShaper,
                &atlas,
                Scale(2.0),
            );
        }
        builder.finish_reusing(Size::new(64.0, 1024.0), &arena, old)
    };
    let mut chunk = build(None, 0.0);
    for tick in 1..=1000u16 {
        chunk = run.sample(|| build(Some(chunk), f32::from(tick % 16)));
        let serial = arena.begin_frame();
        arena.collect(Completed::new(serial));
    }
    run.note("labels", chunk.texts().len() as f64);
}

// isolate foreground placement. with no raster budget the last glyph
// either completes the block or rolls back all its preceding ink.
fn chunk_clipped<const LATE_MISS: bool>(run: &mut Run) {
    let mut text = "0123456789abcdef".repeat(32);
    let layout = |text: &str| {
        let shaped = shape(&FixedShaper, text, &single_run(text));
        let mut lines = Lines::default();
        shaped.wrap(Some(384.0), &mut lines);
        (shaped, lines)
    };
    let (warm, rows) = layout(&text);
    let arena = Arena::new(Arc::new(HeapBlocks::new()), 1 << 12);
    let atlas = Atlas::default();
    let mut builder = ChunkBuilder::new();
    let origin = Point::new(0.0, 0.0);
    let scale = Scale(2.0);
    builder.text_lines(origin, &warm, &rows.lines, &FixedShaper, &atlas, scale);
    let mut chunk = builder.finish(rows.size, &arena);
    if LATE_MISS {
        text.replace_range(text.len() - 1.., "!");
    }
    let (shaped, rows) = layout(&text);
    let clip = Rect::new(0.0, 0.0, rows.size.w, rows.size.h);
    for _ in 0..300 {
        let result = run.sample(|| {
            builder.try_text_lines_with_clip(
                origin,
                &shaped,
                &rows.lines,
                &FixedShaper,
                &atlas,
                scale,
                &mut 0,
                Some(clip),
            )
        });
        if LATE_MISS {
            assert!(matches!(result, Err(GlyphMiss::Absent)));
        } else {
            assert!(matches!(result, Ok(true)));
        }
        chunk = builder.finish_reusing(rows.size, &arena, Some(chunk));
        let count = chunk.fore_ranges().map(|r| r.len as usize).sum::<usize>();
        assert_eq!(count, if LATE_MISS { 0 } else { text.len() });
        let serial = arena.begin_frame();
        arena.collect(Completed::new(serial));
    }
    run.note("glyphs", shaped.glyphs().len() as f64);
}

fn text_shape(run: &mut Run) {
    let text = sample_text(4096);
    let runs: Vec<StyleRun> = (0..8)
        .map(|i| StyleRun {
            len: 512,
            style: style(if i % 2 == 0 { 10.0 } else { 14.0 }),
        })
        .collect();
    for _ in 0..200 {
        run.sample(|| shape(&FixedShaper, &text, &runs));
    }
    run.note("glyphs", 4096.0);
}

fn log_lines(lines: usize, field_style: impl Fn(usize) -> TextStyle) -> (String, Vec<StyleRun>) {
    let mut text = String::new();
    let mut runs = Vec::new();
    for _ in 0..lines {
        for field in ["info: ", "Loading ", "src/main.rs", "...\n"] {
            text.push_str(field);
            runs.push(StyleRun {
                len: field.len() as u32,
                style: field_style(runs.len()),
            });
        }
    }
    (text, runs)
}

// a styled log with one run per field. keep backend work fixed so
// clipping the styles to each paragraph shows up in the measurement.
fn styled_lines(run: &mut Run) {
    const LINES: usize = 1024;
    let (text, runs) = log_lines(LINES, |i| style([10.0, 12.0, 14.0, 10.0][i % 4]));
    for _ in 0..100 {
        run.sample(|| shape(&FixedShaper, &text, &runs));
    }
    run.note("lines", LINES as f64);
    run.note("runs", runs.len() as f64);
}

// the Linux log probe rotates fonts across lines as well as fields.
// warm the backend once and time complete shapes, including clipping.
#[cfg(all(target_os = "linux", feature = "linux-preview"))]
fn linux_styled_lines(run: &mut Run) {
    const LINES: usize = 4096;
    let (text, runs) = log_lines(LINES, |i| TextStyle {
        font: FontId((i % 6) as u16),
        line_height: 20.0,
        paint: Paint::indexed((i % 20) as u8),
        ..style(12.0 + (i % 4) as f32)
    });
    let shaper = crate::text::LinuxShaper::new();
    let glyphs = shape(&shaper, &text, &runs).glyphs().len();
    assert_eq!(glyphs, 114_688);
    for _ in 0..10 {
        let result = run.sample(|| shape(&shaper, &text, &runs));
        assert_eq!(result.glyphs().len(), glyphs);
    }
    run.note("lines", LINES as f64);
    run.note("runs", runs.len() as f64);
    run.note("glyphs", glyphs as f64);
}

fn unicode(run: &mut Run) {
    let text = "Cafe\u{301} ありがとう。Привет 🧑‍💻 ".repeat(512);
    let runs = single_run(&text);
    for _ in 0..100 {
        run.sample(|| shape(&FixedShaper, &text, &runs));
    }
    run.note("bytes", text.len() as f64);
}

fn text_wrap(run: &mut Run) {
    static SHAPED: OnceLock<Shaped> = OnceLock::new();
    let shaped = SHAPED.get_or_init(|| {
        let text = sample_text(4096);
        let runs: Vec<StyleRun> = (0..8)
            .map(|i| StyleRun {
                len: 512,
                style: style(if i % 2 == 0 { 10.0 } else { 14.0 }),
            })
            .collect();
        shape(&FixedShaper, &text, &runs)
    });
    let mut lines = Lines::default();
    let widths: Vec<f32> = (0..300u16)
        .map(|n| 200.0 + f32::from(n * 37 % 600))
        .collect();
    // `Lines` grows for each new maximum of lines or paragraphs: break at
    // every width once first, so that a sample never grows it
    for width in &widths {
        shaped.wrap(Some(*width), &mut lines);
    }
    for width in &widths {
        run.sample(|| shaped.wrap(Some(*width), &mut lines));
    }
}

/// 10 lookups of 40 character labels that the cache already holds: what a
/// feed pays to shape a screenful of labels again.
fn text_cache_hit(run: &mut Run) {
    let cache = ShapeCache::default();
    let body = sample_text(128);
    let labels: Vec<String> = (0..64)
        .map(|i| format!("{i:02} {}", &body[i..i + 37]))
        .collect();
    let runs: Vec<Vec<StyleRun>> = labels.iter().map(|l| single_run(l)).collect();
    for (label, runs) in labels.iter().zip(&runs) {
        cache.shape(&FixedShaper, label, runs);
    }
    for n in 0..2000usize {
        let first = n * 10 % labels.len();
        run.sample(|| {
            let mut glyphs = 0;
            for k in 0..10 {
                let i = (first + k) % labels.len();
                glyphs += cache
                    .shape(&FixedShaper, &labels[i], &runs[i])
                    .glyphs()
                    .len();
            }
            std::hint::black_box(glyphs)
        });
    }
    run.note("hits", cache.stats().hits as f64);
}

fn atlas_hit<const FOREGROUND: bool>(run: &mut Run) {
    let atlas = Atlas::default();
    let keys: Vec<GlyphKey> = (0..1000u32)
        .map(|i| GlyphKey {
            font: FontId(0),
            glyph: 0x21 + i % 250,
            size_q: 40 + u16::try_from(i / 250).unwrap_or(0) * 8,
            subpixel: u8::try_from(i % 4).unwrap_or(0),
        })
        .collect();
    let mut rasterize = |bitmap: &mut crate::atlas::Bitmap| {
        crate::text::Shaper::rasterize(&FixedShaper, keys[0], bitmap);
    };
    for key in &keys {
        atlas.glyph(*key, &mut rasterize);
    }
    for _ in 0..300 {
        run.sample(|| {
            let mut sum = 0u32;
            for key in &keys {
                let slot = if FOREGROUND {
                    let Ok((slot, _)) = atlas.try_glyph_entry(*key, &mut 0, &mut rasterize) else {
                        unreachable!("warm key");
                    };
                    slot
                } else {
                    atlas.glyph(*key, &mut rasterize)
                };
                sum = sum.wrapping_add(slot.0);
            }
            std::hint::black_box(sum)
        });
    }
}

/// 1,000 foreground probes while the worker owns the same key.
fn atlas_pending(run: &mut Run) {
    let atlas = Atlas::default();
    let key = GlyphKey {
        font: FontId(0),
        glyph: 65,
        size_q: 40,
        subpixel: 0,
    };
    let (entered, ready) = std::sync::mpsc::channel();
    let (release, resume) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let worker = &atlas;
        scope.spawn(move || {
            worker.glyph(key, &mut |_| {
                entered.send(()).unwrap();
                resume
                    .recv_timeout(std::time::Duration::from_secs(10))
                    .unwrap();
            })
        });
        ready.recv().unwrap();
        for _ in 0..300 {
            run.sample(|| {
                for _ in 0..1000 {
                    let result = atlas.try_glyph_entry(key, &mut 1, &mut |_| unreachable!());
                    assert!(matches!(result, Err(crate::atlas::GlyphMiss::Pending(_))));
                }
            });
        }
        release.send(()).unwrap();
    });
}

/// 1,000 hits on the sample thread while 8 other threads hit the same
/// atlas as fast as they can: what shared cache lines between the shards
/// cost.
fn atlas_hit_mt(run: &mut Run) {
    use std::sync::atomic::{AtomicBool, Ordering};

    const THREADS: usize = 8;
    let atlas = Atlas::default();
    let keys: Arc<Vec<GlyphKey>> = Arc::new(
        (0..1000u32)
            .map(|i| GlyphKey {
                font: FontId(0),
                glyph: 0x21 + i % 250,
                size_q: 40 + u16::try_from(i / 250).unwrap_or(0) * 8,
                subpixel: u8::try_from(i % 4).unwrap_or(0),
            })
            .collect(),
    );
    let mut rasterize = |bitmap: &mut crate::atlas::Bitmap| {
        crate::text::Shaper::rasterize(&FixedShaper, keys[0], bitmap);
    };
    for key in keys.iter() {
        atlas.glyph(*key, &mut rasterize);
    }
    let stop = Arc::new(AtomicBool::new(false));
    let workers: Vec<_> = (0..THREADS)
        .map(|t| {
            let (atlas, keys, stop) = (atlas.clone(), Arc::clone(&keys), Arc::clone(&stop));
            std::thread::spawn(move || {
                let mut sum = 0u32;
                let mut at = t * 97;
                while !stop.load(Ordering::Relaxed) {
                    for _ in 0..256 {
                        at = (at + 1) % keys.len();
                        let slot = atlas.glyph(keys[at], &mut |_| unreachable!("a hit"));
                        sum = sum.wrapping_add(slot.0);
                    }
                }
                sum
            })
        })
        .collect();
    for _ in 0..300 {
        run.sample(|| {
            let mut sum = 0u32;
            for key in keys.iter() {
                sum = sum.wrapping_add(atlas.glyph(*key, &mut rasterize).0);
            }
            std::hint::black_box(sum)
        });
    }
    stop.store(true, Ordering::Relaxed);
    for worker in workers {
        std::hint::black_box(worker.join().ok());
    }
    run.note("threads", THREADS as f64);
}

/// Blocks that keep nothing, so a fixture can hold 100,000 chunks of
/// thousands of instances without the memory they would take.
struct NullBlocks;

struct NullBlock(u32);

impl crate::arena::Block for NullBlock {
    fn capacity(&self) -> u32 {
        self.0
    }

    fn write(&self, _: crate::arena::Grant, _: &[Instance]) {}
}

impl crate::arena::Blocks for NullBlocks {
    fn new_block(&self, _: u16, capacity: u32) -> Box<dyn crate::arena::Block> {
        Box::new(NullBlock(capacity))
    }
}

struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// A chunk size in 2..=4000, skewed to small: many small chunks and a few
    /// big ones, as rows and tables are.
    fn chunk_len(&mut self) -> usize {
        let unit = (self.next() >> 11) as f64 / (1u64 << 53) as f64;
        (2.0 * 2000.0f64.powf(unit.powf(1.5))) as usize
    }
}

/// 100 mixed uploads and releases and a collect, on an arena that holds
/// 100,000 live chunks and a fragmented free list.
fn arena_churn(run: &mut Run) {
    const LIVE: usize = 100_000;
    let arena = Arena::new(Arc::new(NullBlocks), 1 << 22);
    let data = vec![Instance::default(); 4000];
    let mut rng = XorShift(0x2545_F491_4F6C_DD1D);
    // sizes and victims come from tables, so a sample times the arena and
    // not the random numbers
    let sizes: Vec<usize> = (0..4096).map(|_| rng.chunk_len()).collect();
    let victims: Vec<u64> = (0..4096).map(|_| rng.next()).collect();
    let mut live: Vec<crate::arena::Lease> = Vec::with_capacity(LIVE + 100);
    let mut doomed = Vec::new();
    for i in 0..LIVE * 2 {
        let range = arena.upload(&data[..sizes[i % sizes.len()]]);
        if i % 2 == 0 {
            live.push(range);
        } else {
            doomed.push(range);
        }
    }
    drop(doomed);
    let serial = arena.begin_frame();
    arena.collect(Completed::new(serial));
    arena.wait_for_reclaims();
    let holes = arena.stats().free_ranges;
    let mut step = 0;
    let mut churn = || {
        for _ in 0..50 {
            step = (step + 1) % sizes.len();
            live.push(arena.upload(&data[..sizes[step]]));
            let at = (victims[step] % live.len() as u64) as usize;
            drop(live.swap_remove(at));
        }
        let serial = arena.begin_frame();
        arena.collect(Completed::new(serial));
    };
    // reach a steady state first: until big holes reappear, big uploads
    // come from the end of the arena, which touches memory for the first time
    for _ in 0..3000 {
        churn();
    }
    for _ in 0..300 {
        run.sample(&mut churn);
    }
    run.note("free_ranges", holes as f64);
}

/// The same inputs exercise the platform shaper on macOS and Linux.
#[cfg(any(
    target_os = "macos",
    all(target_os = "linux", feature = "linux-preview")
))]
mod native_text {
    use std::sync::Arc;
    use std::time::Instant;

    use ev_gauge::Run;

    use super::{sample_text, style};
    use crate::arena::{Arena, HeapBlocks};
    use crate::atlas::{Atlas, Bitmap, GlyphKey};
    use crate::chunk::ChunkBuilder;
    use crate::geom::{Point, Scale, Size};
    #[cfg(target_os = "macos")]
    use crate::text::CoreTextShaper as NativeShaper;
    #[cfg(target_os = "linux")]
    use crate::text::LinuxShaper as NativeShaper;
    use crate::text::{Lines, Shaper, StyleRun, shape as shape_text};

    const WORDS: &[&str] = &["session", "branch", "running", "tool", "output", "waiting"];

    fn runs_of(shaper: &NativeShaper, total: usize, parts: usize) -> Vec<StyleRun> {
        let font = shaper.font("system-ui", 400, false);
        let bold = shaper.font("system-ui", 700, false);
        (0..parts)
            .map(|i| {
                let mut s = style(if i % 2 == 0 { 13.0 } else { 15.0 });
                s.font = if i % 4 == 3 { bold } else { font };
                StyleRun {
                    len: u32::try_from(total / parts).unwrap_or(u32::MAX),
                    style: s,
                }
            })
            .collect()
    }

    /// `shape` of a 4 KiB paragraph in 8 style runs.
    pub fn shape(run: &mut Run) {
        paragraph(run, &sample_text(4096));
    }

    /// The same with accents and typographic marks in each run.
    #[cfg(target_os = "linux")]
    pub fn shape_accents(run: &mut Run) {
        let mut part = "L’élève a terminé « l’exercice » — déjà vérifié… ".repeat(7);
        while part.len() < 512 {
            part.push('x');
        }
        assert_eq!(part.len(), 512);
        paragraph(run, &part.repeat(8));
    }

    fn paragraph(run: &mut Run, text: &str) {
        let shaper = NativeShaper::new();
        let runs = runs_of(&shaper, 4096, 8);
        let mut out = Vec::with_capacity(4096);
        shaper.shape(text, &runs, &mut out); // fonts and caches
        let glyphs = out.len();
        for _ in 0..200 {
            out.clear();
            run.sample(|| shaper.shape(text, &runs, &mut out));
        }
        // the per-glyph cost, over a batch so the clock does not matter
        let start = Instant::now();
        for _ in 0..50 {
            out.clear();
            shaper.shape(text, &runs, &mut out);
        }
        let nanos = start.elapsed().as_nanos() as f64 / 50.0;
        run.note("glyphs", glyphs as f64);
        run.note("ns_per_glyph", nanos / glyphs as f64);
    }

    /// `shape` of a 40-character label: chrome and tool lines.
    pub fn shape_short(run: &mut Run) {
        let shaper = NativeShaper::new();
        let font = shaper.font("system-ui", 400, false);
        let labels: Vec<String> = (0..64usize)
            .map(|i| {
                let mut label = String::new();
                let mut k = i;
                while label.len() < 40 {
                    label.push_str(WORDS[k % WORDS.len()]);
                    label.push(' ');
                    k = k * 7 + 3;
                }
                label.truncate(40);
                label
            })
            .collect();
        let runs: Vec<[StyleRun; 1]> = labels
            .iter()
            .map(|l| {
                let mut s = style(13.0);
                s.font = font;
                [StyleRun {
                    len: u32::try_from(l.len()).unwrap_or(0),
                    style: s,
                }]
            })
            .collect();
        let mut out = Vec::with_capacity(64);
        for (l, r) in labels.iter().zip(&runs) {
            out.clear();
            shaper.shape(l, r, &mut out);
        }
        for n in 0..2000 {
            out.clear();
            let i = n % labels.len();
            run.sample(|| shaper.shape(&labels[i], &runs[i], &mut out));
        }
        run.note("glyphs", out.len() as f64);
    }

    // Match one changed numeric pane: 60 rows of 12 printable bytes,
    // same native monospace font, atlas, chunk builder and retained storage.
    // Precompute the incoming strings outside the timed region.
    pub fn numeric<const TABLE: bool>(run: &mut Run) {
        use crate::text::glyph_table::GlyphTable;
        const ROWS: usize = 60;
        const FRAMES: usize = 300;
        let shaper = Arc::new(NativeShaper::new());
        let atlas = Atlas::new(1024);
        let mut style = style(13.0);
        style.font = shaper.font("ui-monospace", 400, false);
        let shape = |text: &str| {
            shape_text(
                &*shaper,
                text,
                &[StyleRun {
                    len: text.len() as u32,
                    style,
                }],
            )
        };
        let rows: Vec<_> = (0..ROWS * FRAMES)
            .map(|n| format!("{:06}.{:02} +%", n / 100, n % 100))
            .collect();
        let mut table = GlyphTable::quarters(shaper.clone(), atlas.clone(), style);
        table.prewarm(2.0);
        let mut lines = Lines::default();
        shape(&rows[0]).wrap(None, &mut lines);
        let baseline = lines.lines[0].baseline;
        let arena = Arena::new(Arc::new(HeapBlocks::new()), 4096);
        let mut builder = ChunkBuilder::new();
        let mut chunk = None;
        let mut paint = |frame: usize| {
            builder.use_atlas(&atlas);
            for (row, text) in rows[frame * ROWS..][..ROWS].iter().enumerate() {
                let origin = Point::new(0.125, row as f32 * 18.0);
                if TABLE {
                    table.ascii_run(
                        Point::new(origin.x, origin.y + baseline),
                        text,
                        style.paint,
                        2.0,
                        |ink| builder.fore(ink),
                    );
                } else {
                    let glyphs = shape(text);
                    glyphs.wrap(None, &mut lines);
                    builder.text_lines(origin, &glyphs, &lines.lines, &*shaper, &atlas, Scale(2.0));
                }
            }
            chunk = Some(builder.finish_reusing(
                Size::new(180.0, ROWS as f32 * 18.0),
                &arena,
                chunk.take(),
            ));
            std::hint::black_box(chunk.as_ref().unwrap().instance_count())
        };
        paint(0);
        paint(1);
        for frame in 0..FRAMES {
            let count = run.sample(|| paint(frame));
            assert_eq!(count, (ROWS * 11) as u32);
        }
        run.note("rows", ROWS as f64);
        run.note("glyphs", (ROWS * 11) as f64);
    }

    // Glyph IDs are local to a face. Shape the same printable ASCII on
    // both platforms, then visit each quarter-pixel placement once.
    fn raster_keys(shaper: &NativeShaper) -> Vec<GlyphKey> {
        let text: String = ('!'..='~').collect();
        let mut s = style(26.0);
        s.font = shaper.font("system-ui", 400, false);
        let runs = [StyleRun {
            len: u32::try_from(text.len()).unwrap(),
            style: s,
        }];
        let mut glyphs = Vec::new();
        shaper.shape(&text, &runs, &mut glyphs);
        assert_eq!(glyphs.len(), text.len());
        let mut seen = std::collections::HashSet::new();
        let mut keys = Vec::new();
        for g in glyphs {
            assert_ne!(g.glyph, 0, "missing glyph at byte {}", g.cluster);
            for subpixel in 0..4 {
                let key = GlyphKey {
                    font: g.font,
                    glyph: g.glyph,
                    size_q: 104,
                    subpixel,
                };
                if seen.insert(key) {
                    keys.push(key);
                }
            }
        }
        keys
    }

    /// Rasterizing one glyph at 26 px with a warm output buffer.
    pub fn raster(run: &mut Run) {
        let shaper = NativeShaper::new();
        let keys = raster_keys(&shaper);
        let mut bitmap = Bitmap::default();
        bitmap.data.reserve(4096);
        let (warm, keys) = keys.split_first().expect("printable ASCII");
        shaper.rasterize(*warm, &mut bitmap);
        let mut pixels = 0.0;
        for &key in keys {
            run.sample(|| shaper.rasterize(key, &mut bitmap));
            assert!(bitmap.width > 0 && bitmap.height > 0);
            assert!(bitmap.data.iter().any(|&v| v != 0));
            pixels += f64::from(bitmap.width) * f64::from(bitmap.height);
        }
        run.note("bitmaps", keys.len() as f64);
        run.note("pixels", pixels);
    }

    /// One admitted 26 px glyph, including atlas placement.
    pub fn atlas_cold(run: &mut Run) {
        let atlas = Atlas::default();
        let shaper = NativeShaper::new();
        let keys = raster_keys(&shaper);
        let mut pixels = 0.0;
        for &key in &keys {
            let mut remaining = 1;
            let result = run.sample(|| {
                atlas.try_glyph_entry(key, &mut remaining, &mut |bitmap| {
                    shaper.rasterize(key, bitmap);
                })
            });
            let Ok((_, entry)) = result else {
                panic!("cold glyph admission failed")
            };
            assert_eq!(remaining, 0, "expected a cold key");
            assert!(entry.w > 0 && entry.h > 0);
            pixels += f64::from(entry.w) * f64::from(entry.h);
        }
        run.note("bitmaps", keys.len() as f64);
        run.note("pixels", pixels);
    }

    /// `wrap`, `ChunkBuilder::text` and `finish` for a 12-line paragraph.
    pub fn chunk(run: &mut Run) {
        let shaper = NativeShaper::new();
        let text = sample_text(900);
        let runs = runs_of(&shaper, text.len(), 1);
        let layout = Arc::new(shape_text(&shaper, &text, &runs));
        let heap = Arc::new(HeapBlocks::new());
        let arena = Arena::new(heap, 1 << 16);
        let atlas = Atlas::default();
        let mut builder = ChunkBuilder::new();
        let build = |builder: &mut ChunkBuilder| {
            let mut lines = Lines::default();
            layout.wrap(Some(450.0), &mut lines);
            let lines = Arc::new(lines);
            builder.text(
                Point::new(4.0, 4.0),
                &layout,
                &lines,
                &shaper,
                &atlas,
                Scale(2.0),
            );
            (builder.finish(Size::new(460.0, 240.0), &arena), lines)
        };
        let (warm, lines) = build(&mut builder); // fills the atlas
        drop(warm);
        for _ in 0..300 {
            let (chunk, _) = run.sample(|| build(&mut builder));
            drop(chunk);
            let serial = arena.begin_frame();
            arena.collect(crate::arena::Completed::new(serial));
        }
        run.note("lines", lines.lines.len() as f64);
        run.note("glyphs", layout.glyphs().len() as f64);
    }
}

/// `advance_frame` over budget: a visible set that alone exceeds both
/// budgets (so nothing is reclaimable), and `offscreen` registered keys
/// that hold no bytes. sample only `advance_frame` and touch the visible
/// images between samples, as a renderer's resolves would.
fn sweep(run: &mut Run, offscreen: u64) {
    use crate::image::{Budgets, ImageKey, ImageStore, LoadCtx, Pixels};
    const VISIBLE: u64 = 32;
    let store = ImageStore::with_budgets(Budgets {
        decoded: 64 << 10,
        textures: 64 << 10,
    });
    let loader = |_: &LoadCtx<'_>| Pixels::from_straight(64, 64, vec![9; 64 * 64 * 4]);
    // the clock must run before the loads, or nothing is protected
    store.advance_frame();
    let visible: Vec<ImageKey> = (0..VISIBLE)
        .map(|n| ImageKey::of(format!("visible:{n}").as_bytes()))
        .collect();
    for key in &visible {
        store.request(*key, loader);
    }
    assert!(store.wait_idle(std::time::Duration::from_secs(30)), "loads");
    for n in 0..offscreen {
        store.register(ImageKey::of(format!("off:{n}").as_bytes()), None, |_| {
            Err("never loaded".into())
        });
    }
    let touch = |store: &ImageStore| {
        for key in &visible {
            std::hint::black_box(store.resolve(*key));
        }
    };
    // warm the worker wake path outside the samples
    for _ in 0..3 {
        store.advance_frame();
        touch(&store);
    }
    for _ in 0..300 {
        run.sample(|| store.advance_frame());
        touch(&store);
    }
    let stats = store.stats();
    assert_eq!(
        stats.ready as u64, VISIBLE,
        "the visible set stays resident"
    );
    assert!(
        stats.texture_bytes > store.budgets().textures,
        "over budget"
    );
    assert_eq!(stats.entries as u64, VISIBLE + offscreen);
    run.note("registered", offscreen as f64);
}

fn sweep_1k(run: &mut Run) {
    sweep(run, 1_000);
}

fn sweep_10k(run: &mut Run) {
    sweep(run, 10_000);
}

fn sweep_100k(run: &mut Run) {
    sweep(run, 100_000);
}

/// time just the frame where N protected images become eligible. each budget
/// is one pixel short. the same key must lose both parts before the next run.
fn expire<const N: usize>(run: &mut Run) {
    use std::time::Duration;

    use crate::image::{Budgets, ImageKey, ImageStore, Pixels};

    const WAIT: Duration = Duration::from_secs(30);
    let store = ImageStore::with_threads(Budgets::default(), 1);
    store.advance_frame();
    for n in 1..=N {
        store.request(ImageKey(n as u64), |_| {
            Pixels::from_premultiplied(1, 1, vec![9; 4])
        });
        if n.is_multiple_of(32) {
            assert!(store.wait_idle(WAIT));
        }
    }
    let bytes = (N - 1) * 4;
    for round in 1..=20 {
        assert!(store.wait_idle(WAIT));
        for n in 1..=N {
            assert!(store.resolve(ImageKey(n as u64)).is_some());
        }
        store.set_budgets(Budgets {
            textures: bytes,
            decoded: bytes,
        });
        store.advance_frame();
        assert_eq!(store.stats().ready, N);
        run.sample(|| store.advance_frame());
        assert!(store.wait_idle(WAIT));
        let stats = store.stats();
        assert_eq!((stats.ready, stats.evictions), (N - 1, round * 2));
        assert_eq!((stats.texture_bytes, stats.decoded_bytes), (bytes, bytes));
        assert!(store.resolve(ImageKey(1)).is_none());
        if round < 20 {
            store.set_budgets(Budgets::default());
            store.demand(ImageKey(1));
        }
    }
    run.note("candidates", N as f64);
}
