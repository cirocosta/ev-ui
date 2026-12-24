//! Perf cases for the Metal renderer (macOS only), listed in `perf::CASES`.
//!
//! A sample is one `render_to` into an offscreen 3024x1964 target, timed on
//! the calling thread: the CPU cost of encoding and committing. Frames are
//! built before the sample, and the GPU is awaited after it, outside the
//! timing, so the ring of frame buffers stays at its steady size. Notes
//! carry the GPU time, draw calls, and bytes uploaded per frame.
//!
//! Without a Metal device a case records one empty sample and says so.

// fixture arithmetic on counts far below any precision or width limit
#![allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ev_gauge::{Run, Sample};

use crate::arena::{Arena, Completed};
use crate::atlas::{Atlas, Bitmap, GlyphKey, GlyphSlot};
use crate::chunk::{Chunk, ChunkBuilder};
use crate::color::{Paint, Palette, PaletteIndex, Rgba};
use crate::frame::{Frame, Slot, SlotId};
use crate::geom::{Point, Rect, Scale, Size};
use crate::image::{ImageDraw, ImageKey, ImageStore};
use crate::instance::Instance;
use crate::metal::{MetalBlocks, MetalRenderer, OffscreenTarget, Present, Target};
use crate::perf_workers::Workers;
use crate::render::RenderStats;
use crate::text::{CoreTextShaper, FontId, Lines, Shaper, StyleRun, TextStyle, shape};

const WIDTH: usize = 3024;
const HEIGHT: usize = 1964;
const CHUNKS: usize = 5_000;
const IN_VIEW: usize = 200;
const FULL_IN_VIEW: usize = 750;
const SLOTS: usize = 50;
const FULL_SLOTS: usize = 196;
const SAMPLES: usize = 300;
const PICTURES: usize = 20;
/// Glyph bitmaps in the atlas: 12x20 device pixels, 1:1 at scale 2.
const GLYPHS: u32 = 128;

struct World {
    arena: Arena,
    atlas: Atlas,
    renderer: RefCell<MetalRenderer>,
    target: RefCell<OffscreenTarget>,
    glyphs: Vec<GlyphSlot>,
    chunks: Vec<Chunk>,
    /// Twenty rows that each draw a picture, for `draw.image.steady`.
    pictures: Vec<Chunk>,
    _store: ImageStore,
}

thread_local! {
    // the renderer holds Metal objects that stay on their thread, so the
    // world lives per thread; the cases all run on the main one
    static WORLD: Option<Rc<World>> = build_world().map(Rc::new);
}

fn build_world() -> Option<World> {
    let device = MetalRenderer::system_device()?;
    let blocks = Arc::new(MetalBlocks::new(device.clone()));
    let arena = Arena::new(blocks.clone(), 1 << 19);
    let atlas = Atlas::default();
    let glyphs: Vec<GlyphSlot> = (0..GLYPHS)
        .map(|glyph| {
            let key = GlyphKey {
                font: FontId(0),
                glyph,
                size_q: 80,
                subpixel: 0,
            };
            atlas.glyph(key, &mut |bitmap: &mut Bitmap| {
                bitmap.width = 12;
                bitmap.height = 20;
                bitmap.top = 16;
                bitmap.data.resize(12 * 20, 0xC0);
            })
        })
        .collect();
    let mut renderer = MetalRenderer::new(device, arena.clone(), blocks, atlas.clone()).ok()?;
    let store = ImageStore::new();
    renderer.set_images(&store);
    let target = renderer.create_offscreen(WIDTH, HEIGHT).ok()?;
    let mut builder = ChunkBuilder::new();
    let chunks = (0..CHUNKS)
        .map(|c| row(&mut builder, &glyphs, c, &arena))
        .collect();
    // twenty screenshots of 256x160, four of them distinct
    let pictures = (0..20u8)
        .map(|n| {
            let key = ImageKey::of(&[n % 4, 42]);
            let shade = (n % 4) * 60;
            let rgba: Vec<u8> = (0..256 * 160u32)
                .flat_map(|i| [shade, (i % 256) as u8, (i / 256) as u8, 255])
                .collect();
            store.insert_rgba(key, 256, 160, rgba).ok()?;
            builder.back(Instance::quad(
                Rect::new(0.0, 0.0, 130.0, 70.0),
                Paint::indexed(1),
            ));
            builder.image(ImageDraw::new(Rect::new(4.0, 4.0, 122.0, 62.0), key).radius(6.0));
            Some(builder.finish(Size::new(130.0, 70.0), &arena))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(World {
        pictures,
        _store: store,
        arena,
        atlas,
        renderer: RefCell::new(renderer),
        target: RefCell::new(target),
        glyphs,
        chunks,
    })
}

/// A row: 20 backgrounds and 60 glyphs, as in `draw.frame.steady`.
fn row(builder: &mut ChunkBuilder, glyphs: &[GlyphSlot], c: usize, arena: &Arena) -> Chunk {
    for i in 0..20u16 {
        let rect = Rect::new(f32::from(i) * 8.0, 0.0, 8.0, 20.0);
        builder.back(Instance::quad(rect, Paint::indexed(1 + (i % 3) as u8)).radius(2.0));
    }
    for i in 0..60usize {
        let rect = Rect::new(i as f32 * 6.0, 2.0, 6.0, 10.0);
        let slot = glyphs[(i + (c & 7)) % glyphs.len()];
        builder.fore(Instance::glyph(rect, slot, Paint::indexed(4)));
    }
    builder.finish(Size::new(480.0, 20.0), arena)
}

fn palette() -> Palette {
    let mut palette = Palette::default();
    palette.set(PaletteIndex(1), Rgba::hex(0x2030_40ff));
    palette.set(PaletteIndex(2), Rgba::hex(0x3040_50ff));
    palette.set(PaletteIndex(3), Rgba::hex(0x5060_70ff));
    palette.set(PaletteIndex(4), Rgba::hex(0xe0e0_e0ff));
    palette
}

/// What one case varies.
struct Scene {
    in_view: usize,
    slots: usize,
    /// Chunks the window advances by each frame.
    step: usize,
    /// Layers the chunks are split over, evenly.
    layers: usize,
    /// Draw the picture rows instead of the text rows.
    pictures: bool,
}

fn fill(frame: &mut Frame, chunks: &[Chunk], scene: &Scene, first: usize, tick: usize) {
    frame.begin(Size::new(1512.0, 982.0), Scale(2.0), Rgba::hex(0x1010_10ff));
    let clip = Rect::new(0.0, 0.0, 1512.0, 982.0);
    let mut ids = [SlotId(0); FULL_SLOTS];
    for (i, id) in ids.iter_mut().take(scene.slots).enumerate() {
        // four tab columns, and a row offset that changes every frame
        let x = (i / SLOTS % 4) as f32 * 378.0;
        let y = (i % SLOTS) as f32 * 20.0 - (tick % 20) as f32;
        *id = frame.slot(Slot::new(Point::new(x, y), clip, 1.0));
    }
    let per_layer = scene.in_view / scene.layers;
    for i in 0..scene.in_view {
        if i > 0 && i % per_layer == 0 && i / per_layer < scene.layers {
            frame.layer();
        }
        frame.draw(&chunks[first + i], ids[i % scene.slots]);
    }
    let marker = Instance::quad(Rect::new(0.0, 0.0, 100.0, 20.0), Paint::indexed(3));
    frame.mid(marker, ids[0]);
    frame.over(marker, ids[1]);
}

/// a skipped or unfinished frame would report the previous GPU interval.
fn wait_renderer(renderer: &MetalRenderer, before: u64) {
    let serial = renderer.submitted_serial();
    // the upload case can advance the shared arena between render cases.
    assert!(serial > before, "Metal sample did not submit a frame");
    let start = Instant::now();
    while renderer.completed_serial() < serial {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the GPU did not finish frame {serial}"
        );
        std::hint::spin_loop();
    }
}

fn sample_gpu_time(time: Option<Duration>) -> Duration {
    // a completion serial can advance even when Metal reports no interval.
    time.filter(|duration| !duration.is_zero())
        .expect("Metal sample has no positive GPU time")
}

/// The same 64 cold CJK glyphs at 2x, changing only how many accumulate
/// before the next required atlas drain. Each frame has zero extra quota.
pub fn atlas_staging<const COHORT: usize>(run: &mut Run) {
    let Some(device) = MetalRenderer::system_device() else {
        println!("draw.metal: skipped, no Metal device");
        run.record(Sample::default());
        return;
    };
    let blocks = Arc::new(MetalBlocks::new(device.clone()));
    let arena = Arena::new(blocks.clone(), 1 << 12);
    let atlas = Atlas::default();
    let mut renderer = MetalRenderer::new(device, arena.clone(), blocks, atlas.clone())
        .expect("atlas staging renderer");
    renderer.set_atlas_quota(0);
    let mut target = renderer
        .create_offscreen(2048, 64)
        .expect("atlas staging target");
    let shaper = CoreTextShaper::new();
    let style = TextStyle {
        font: shaper.font("system-ui", 400, false),
        size: 14.0,
        line_height: 17.5,
        paint: Paint::indexed(4),
        underline: false,
        strike: false,
        background: None,
    };
    let palette = palette();
    let size = Size::new(1024.0, 32.0);
    let scale = Scale(2.0);
    let mut builder = ChunkBuilder::new();
    let mut frame = Frame::new();
    let mut waits = Vec::new();
    let mut apply = Vec::new();
    let (mut prefix, mut visible, mut batches) = (0, 0, 0);
    let (mut staged, mut uploaded, mut regions) = (0, 0, 0);
    for first in (0x4e00..0x4e40).step_by(COHORT) {
        let text = (first..first + COHORT as u32)
            .filter_map(char::from_u32)
            .collect::<String>();
        let layout = Arc::new(shape(
            &shaper,
            &text,
            &[StyleRun {
                len: text.len() as u32,
                style,
            }],
        ));
        let mut lines = Lines::default();
        layout.wrap(None, &mut lines);
        builder.text(
            Point::new(2.0, 2.0),
            &layout,
            &Arc::new(lines),
            &shaper,
            &atlas,
            scale,
        );
        let chunk = builder.finish(size, &arena);
        frame.begin(size, scale, Rgba::hex(0x1010_10ff));
        let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
        frame.draw(&chunk, slot);
        let before = renderer.submitted_serial();
        run.sample(|| {
            renderer.render_to(
                &frame,
                &palette,
                Target::Offscreen(&mut target),
                Present::Now,
            )
        });
        let cost = renderer.last_atlas_cost();
        prefix += cost.prefix_bytes;
        visible += cost.visible_bytes;
        batches += cost.batches;
        apply.push(cost.apply_time.as_secs_f64() * 1e6);
        staged += cost.staged_bytes;
        uploaded += cost.uploaded_bytes;
        regions += cost.uploaded_regions;
        waits.push(cost.lock_wait.as_secs_f64() * 1e6);
        wait_renderer(&renderer, before);

        check_warm_atlas(&mut renderer, &frame, &palette, &mut target);
    }
    assert_eq!(atlas.stats().misses, 64);
    assert!(uploaded > 0);
    let (_, wait_p99, _) = spread(&mut waits);
    let (_, apply_p99, _) = spread(&mut apply);
    run.note("prefix_bytes", prefix as f64);
    run.note("visible_bytes", visible as f64);
    run.note("batches", batches as f64);
    run.note("apply_p99_us", apply_p99);
    run.note("staged_bytes", staged as f64);
    run.note("uploaded_bytes", uploaded as f64);
    run.note("uploaded_regions", regions as f64);
    run.note("lock_wait_p99_us", wait_p99);
}

fn check_warm_atlas(
    renderer: &mut MetalRenderer,
    frame: &Frame,
    palette: &Palette,
    target: &mut OffscreenTarget,
) {
    let before = renderer.submitted_serial();
    let stats = renderer.render_to(frame, palette, Target::Offscreen(target), Present::Now);
    assert!(!stats.skipped);
    let warm = renderer.last_atlas_cost();
    assert_eq!(warm.staged_bytes, 0);
    assert_eq!(warm.uploaded_bytes, 0);
    assert_eq!(warm.uploaded_regions, 0);
    assert_eq!(warm.batches, 0);
    assert_eq!(warm.apply_time, Duration::ZERO);
    wait_renderer(renderer, before);
}

/// Fills and renders one frame of `scene`, then waits for the GPU. With
/// `run` the `render_to` is a timed sample.
fn render_one(
    world: &World,
    (frame, palette): (&mut Frame, &Palette),
    scene: &Scene,
    (first, tick): (usize, usize),
    run: Option<&mut Run>,
) -> RenderStats {
    let chunks = if scene.pictures {
        &world.pictures
    } else {
        &world.chunks
    };
    fill(frame, chunks, scene, first, tick);
    submit(world, run, |renderer, target| {
        renderer.render_to(frame, palette, target, Present::Now)
    })
}

fn submit<T>(
    world: &World,
    run: Option<&mut Run>,
    draw: impl FnOnce(&mut MetalRenderer, Target<'_>) -> T,
) -> T {
    let mut renderer = world.renderer.borrow_mut();
    let mut offscreen = world.target.borrow_mut();
    let before = renderer.submitted_serial();
    let draw = || draw(&mut renderer, Target::Offscreen(&mut offscreen));
    let stats = if let Some(run) = run {
        run.sample(draw)
    } else {
        draw()
    };
    wait_renderer(&renderer, before);
    stats
}

/// Four moving full-window back fills. Both the translucent and rounded
/// controls must blend every layer.
pub fn stacked<const ALPHA: u8, const ROUNDED: bool>(run: &mut Run) {
    let Some(world) = WORLD.with(Clone::clone) else {
        println!("draw.metal: skipped, no Metal device");
        run.record(Sample::default());
        return;
    };
    let size = Size::new(1512.0, 982.0);
    let mut builder = ChunkBuilder::new();
    for index in 1..=4 {
        let fill = Paint::Indexed {
            index: PaletteIndex(index),
            alpha: ALPHA,
        };
        let quad = Instance::quad(Rect::new(0.0, 0.0, size.w, size.h), fill);
        builder.back(if ROUNDED { quad.radius(8.0) } else { quad });
    }
    let chunk = builder.finish(size, &world.arena);
    let palette = palette();
    let mut frame = Frame::new();
    frame.begin(size, Scale(2.0), Rgba::TRANSPARENT);
    let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
    frame.draw(&chunk, slot);
    for _ in 0..8 {
        submit(&world, None, |renderer, target| {
            renderer.render_to(&frame, &palette, target, Present::Now)
        });
    }
    let mut gpu = [Duration::ZERO; SAMPLES];
    let mut encode = [Duration::ZERO; SAMPLES];
    let mut stats = RenderStats::default();
    for tick in 0..SAMPLES {
        frame.slot_mut(slot).offset[0] = ((tick + 1) % 8) as f32;
        let timing;
        (stats, timing) = submit(&world, Some(run), |renderer, target| {
            renderer.render_measured(&frame, &palette, target, Present::Now)
        });
        let renderer = world.renderer.borrow();
        assert_eq!(stats.instances, 4);
        let interval = timing.encode.expect("encoded frame");
        encode[tick] = interval.end.saturating_sub(interval.begin);
        gpu[tick] = sample_gpu_time(renderer.last_gpu_time());
    }
    let p95 = |samples: &mut [Duration; SAMPLES]| {
        samples.sort_unstable();
        samples[(SAMPLES * 95).div_ceil(100) - 1].as_secs_f64() * 1e6
    };
    let total: Duration = gpu.iter().sum();
    run.note("gpu_us", total.as_secs_f64() * 1e6 / SAMPLES as f64);
    run.note("gpu_p95_us", p95(&mut gpu));
    run.note("encode_p95_us", p95(&mut encode));
    run.note("draw_calls", f64::from(stats.draw_calls));
    run.note("instances", f64::from(stats.instances));
}

/// Runs `SAMPLES` frames of `scene`, timing each `render_to`.
fn render_case(run: &mut Run, scene: &Scene) {
    let Some(world) = WORLD.with(Clone::clone) else {
        println!("draw.metal: skipped, no Metal device");
        run.record(Sample::default());
        return;
    };
    let palette = palette();
    let mut frame = Frame::new();
    let span = CHUNKS - scene.in_view;
    // warm the buffers, the first index list and the atlas outside the samples
    for tick in 0..8 {
        render_one(&world, (&mut frame, &palette), scene, (0, tick), None);
    }
    let (mut gpu, mut bytes, mut draws, mut first) = (0.0, 0.0, 0.0, 0usize);
    for tick in 8..8 + SAMPLES {
        first = (first + scene.step) % span;
        let at = (first, tick);
        let stats = render_one(&world, (&mut frame, &palette), scene, at, Some(run));
        draws = f64::from(stats.draw_calls);
        bytes += f64::from(stats.slot_bytes + stats.index_bytes + stats.atlas_bytes);
        gpu += sample_gpu_time(world.renderer.borrow().last_gpu_time()).as_secs_f64() * 1e6;
    }
    run.note("gpu_us", gpu / SAMPLES as f64);
    run.note("draw_calls", draws);
    run.note("upload_bytes", bytes / SAMPLES as f64);
    run.note("instances", frame_instances(scene));
}

fn frame_instances(scene: &Scene) -> f64 {
    if scene.pictures {
        return (scene.in_view * 2 + 2) as f64;
    }
    (scene.in_view * 80 + 2) as f64
}

/// Eight rounded cards over a full window, one quad per card.
pub fn cards(run: &mut Run) {
    let Some(world) = WORLD.with(Clone::clone) else {
        println!("draw.metal: skipped, no Metal device");
        run.record(Sample::default());
        return;
    };
    let size = Size::new(1512.0, 982.0);
    let scale = Scale(2.0);
    let mut builder = ChunkBuilder::new();
    builder.back(Instance::quad(
        Rect::new(0.0, 0.0, size.w, size.h),
        Paint::indexed(1),
    ));
    for row in 0..8u8 {
        let rect = Rect::new(156.0, 16.0 + f32::from(row) * 120.0, 1200.0, 110.0);
        builder.back(Instance::quad(rect, Paint::indexed(2)).radius(6.0));
    }
    let chunk = builder.finish(size, &world.arena);
    let mut frame = Frame::new();
    frame.begin(size, scale, Rgba::TRANSPARENT);
    let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
    frame.draw(&chunk, slot);
    render_static(run, &world, &frame, 9);
}

/// 60,000 retained instances with a chart's 20 mid and 706 over entries.
pub fn transients(run: &mut Run) {
    let Some(world) = WORLD.with(Clone::clone) else {
        println!("draw.metal: skipped, no Metal device");
        run.record(Sample::default());
        return;
    };
    let mut frame = Frame::new();
    frame.begin(Size::new(1512.0, 982.0), Scale(2.0), Rgba::TRANSPARENT);
    let slots: [SlotId; 25] = std::array::from_fn(|row| {
        let offset = Point::new(0.0, row as f32 * 38.0);
        frame.slot(Slot::new(offset, Rect::default(), 1.0))
    });
    for (i, chunk) in world.chunks[..FULL_IN_VIEW].iter().enumerate() {
        frame.draw(chunk, slots[i % slots.len()]);
    }
    for &slot in &slots[..20] {
        let marker = Rect::new(400.0, 0.0, 1100.0, 18.0);
        frame.mid(Instance::quad(marker, Paint::indexed(2)), slot);
    }
    for i in 0..706 {
        let x = 410.0 + (i / slots.len()) as f32 * 38.0;
        let label = Rect::new(x, 4.0, 6.0, 10.0);
        let glyph = world.glyphs[i % world.glyphs.len()];
        frame.over(
            Instance::glyph(label, glyph, Paint::indexed(4)),
            slots[i % slots.len()],
        );
    }
    render_static(run, &world, &frame, FULL_IN_VIEW as u32 * 80 + 726);
}

fn render_static(run: &mut Run, world: &World, frame: &Frame, instances: u32) {
    let palette = palette();
    for _ in 0..8 {
        submit(world, None, |renderer, target| {
            renderer.render_to(frame, &palette, target, Present::Now)
        });
    }
    let mut gpu = [0.0; SAMPLES];
    let mut stats = RenderStats::default();
    for time in &mut gpu {
        stats = submit(world, Some(run), |renderer, target| {
            renderer.render_to(frame, &palette, target, Present::Now)
        });
        assert_eq!(stats.instances, instances);
        *time = sample_gpu_time(world.renderer.borrow().last_gpu_time()).as_secs_f64() * 1e6;
    }
    run.note("gpu_us", gpu.iter().sum::<f64>() / SAMPLES as f64);
    run.note("gpu_p50_us", spread(&mut gpu).0);
    run.note("draw_calls", f64::from(stats.draw_calls));
    run.note("instances", f64::from(stats.instances));
}

/// 200 chunks in view, unchanged spans, slot offsets that change.
pub fn steady(run: &mut Run) {
    render_case(
        run,
        &Scene {
            in_view: IN_VIEW,
            slots: SLOTS,
            step: 0,
            layers: 1,
            pictures: false,
        },
    );
}

/// The steady scene split over 4 layers: the same instances and index
/// list reuse, with each layer's draws issued in turn.
pub fn layers(run: &mut Run) {
    render_case(
        run,
        &Scene {
            in_view: IN_VIEW,
            slots: SLOTS,
            step: 0,
            layers: 4,
            pictures: false,
        },
    );
}

/// The window advances by 3 chunks per frame.
pub fn scroll(run: &mut Run) {
    render_case(
        run,
        &Scene {
            in_view: IN_VIEW,
            slots: SLOTS,
            step: 3,
            layers: 1,
            pictures: false,
        },
    );
}

/// Twenty rows in view that each draw a rounded picture of a texture: the
/// frame of a feed full of screenshots. One draw call per picture.
pub fn images(run: &mut Run) {
    render_case(
        run,
        &Scene {
            in_view: PICTURES,
            slots: PICTURES,
            step: 0,
            layers: 1,
            pictures: true,
        },
    );
}

/// 60,000 instances in view: a dense screen of text on four tabs.
pub fn full(run: &mut Run) {
    render_case(
        run,
        &Scene {
            in_view: FULL_IN_VIEW,
            slots: FULL_SLOTS,
            step: 0,
            layers: 1,
            pictures: false,
        },
    );
}

/// Building 20 chunks of 500 glyph instances and writing them into the
/// arena: what a prepare thread pays, without drawing.
pub fn upload(run: &mut Run) {
    let Some(world) = WORLD.with(Clone::clone) else {
        println!("draw.metal: skipped, no Metal device");
        run.record(Sample::default());
        return;
    };
    let mut builder = ChunkBuilder::new();
    let mut held: Vec<Chunk> = Vec::with_capacity(20);
    let build = |builder: &mut ChunkBuilder, held: &mut Vec<Chunk>, n: usize| {
        for c in 0..20usize {
            for i in 0..500usize {
                let rect = Rect::new((i % 80) as f32 * 6.0, (i / 80) as f32 * 12.0, 6.0, 10.0);
                let slot = world.glyphs[(i + c + n) % world.glyphs.len()];
                builder.fore(Instance::glyph(rect, slot, Paint::indexed(4)));
            }
            held.push(builder.finish(Size::new(480.0, 80.0), &world.arena));
        }
    };
    let recycle = |held: &mut Vec<Chunk>| {
        // outside the sample: recycle the ranges
        held.clear();
        let serial = world.arena.begin_frame();
        world.arena.collect(Completed::new(serial));
    };
    // the builder's buffer and the arena's tables grow to their steady
    // size here, not in a sample
    for n in 0..8 {
        build(&mut builder, &mut held, n);
        recycle(&mut held);
    }
    for n in 0..SAMPLES {
        run.sample(|| build(&mut builder, &mut held, n));
        recycle(&mut held);
    }
    run.note("instances", 10_000.0);
}

/// The `scroll` scene rendered each sample while four threads rasterize a
/// cold corpus (Latin at sixty sizes, CJK, emoji) through CoreText into
/// the same atlas: what background prepares cost a visible frame whose
/// chunks do not change. The reported sample is the frame with busy
/// workers; the notes also give the same frames with idle workers (the
/// `idle_*` notes), the render thread's wait for the atlas lock, and the
/// bytes it copied and uploaded per frame.
pub fn atlas_contention(run: &mut Run) {
    // its own world: the corpus must be cold, and it fills the atlas
    let Some(world) = build_world().map(Rc::new) else {
        println!("draw.metal: skipped, no Metal device");
        run.record(Sample::default());
        return;
    };
    let scene = Scene {
        in_view: IN_VIEW,
        slots: SLOTS,
        step: 3,
        layers: 1,
        pictures: false,
    };
    let palette = palette();
    let mut frame = Frame::new();
    let span = CHUNKS - scene.in_view;
    for tick in 0..8 {
        render_one(&world, (&mut frame, &palette), &scene, (0, tick), None);
    }

    // the same scene with idle workers: none are running
    let mut idle = Vec::with_capacity(SAMPLES);
    let mut first = 0usize;
    for tick in 8..8 + SAMPLES {
        first = (first + scene.step) % span;
        fill(&mut frame, &world.chunks, &scene, first, tick);
        render_timed(&world, &frame, &palette, &mut idle);
    }

    // busy workers: four threads rasterizing while the frames render
    let shaper = Arc::new(CoreTextShaper::new());
    let misses = world.atlas.stats().misses;
    let workers = Workers::start(4, &shaper, &world.atlas, &world.arena);
    // let them get going, so the first sample is not a quiet one
    std::thread::sleep(Duration::from_millis(50));
    let (mut waits, mut copied, mut uploaded) = (Vec::new(), Vec::new(), Vec::new());
    let (mut staged, mut regions) = (0, 0);
    for tick in 8 + SAMPLES..8 + 2 * SAMPLES {
        first = (first + scene.step) % span;
        render_one(
            &world,
            (&mut frame, &palette),
            &scene,
            (first, tick),
            Some(run),
        );
        let cost = world.renderer.borrow().last_atlas_cost();
        waits.push(cost.lock_wait.as_secs_f64() * 1e6);
        copied.push(cost.copied_bytes as f64);
        uploaded.push(cost.uploaded_bytes as f64);
        staged += cost.staged_bytes;
        regions += cost.uploaded_regions;
    }
    let rasterized = world.atlas.stats().misses - misses;
    workers.stop();

    let (wait_p50, wait_p99, wait_max) = spread(&mut waits);
    let (copy_p50, _, copy_max) = spread(&mut copied);
    let (up_p50, _, up_max) = spread(&mut uploaded);
    let (idle_p50, idle_p99, idle_max) = spread(&mut idle);
    run.note("idle_p50_us", idle_p50);
    run.note("idle_p99_us", idle_p99);
    run.note("idle_max_us", idle_max);
    run.note("lock_wait_p50_us", wait_p50);
    run.note("lock_wait_p99_us", wait_p99);
    run.note("lock_wait_max_us", wait_max);
    run.note("copied_kib_p50", copy_p50 / 1024.0);
    run.note("copied_kib_max", copy_max / 1024.0);
    run.note("uploaded_kib_p50", up_p50 / 1024.0);
    run.note("uploaded_kib_max", up_max / 1024.0);
    run.note("staged_kib_total", staged as f64 / 1024.0);
    run.note("uploaded_regions", regions as f64);
    run.note("glyphs_rasterized", rasterized as f64);
    run.note("epoch", world.atlas.epoch() as f64);
}

/// One timed `render_to` of the already filled `frame`, in microseconds,
/// then a wait.
fn render_timed(world: &World, frame: &Frame, palette: &Palette, times: &mut Vec<f64>) {
    let elapsed = submit(world, None, |renderer, target| {
        let begun = Instant::now();
        renderer.render_to(frame, palette, target, Present::Now);
        begun.elapsed()
    });
    times.push(elapsed.as_secs_f64() * 1e6);
}

/// The median, 99th percentile and maximum of `values`.
fn spread(values: &mut [f64]) -> (f64, f64, f64) {
    if values.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    values.sort_by(f64::total_cmp);
    let last = values.len() - 1;
    (values[last / 2], values[last * 99 / 100], values[last])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "positive GPU time")]
    fn a_completed_frame_without_a_gpu_interval_is_rejected() {
        sample_gpu_time(Some(Duration::ZERO));
    }

    #[test]
    fn the_shortest_positive_gpu_interval_is_preserved() {
        let time = Duration::from_nanos(1);
        assert_eq!(sample_gpu_time(Some(time)), time);
    }
}
