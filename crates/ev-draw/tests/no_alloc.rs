//! A steady frame allocates nothing. The counting allocator counts per
//! thread, so each test sees only its own allocations.

// fixture arithmetic on small counts
#![allow(clippy::cast_precision_loss)]

use std::sync::Arc;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::{Atlas, GlyphKey};
use ev_draw::chunk::{Chunk, ChunkBuilder};
use ev_draw::color::{Paint, Palette, Rgba};
use ev_draw::frame::{Frame, Slot, SlotId};
use ev_draw::geom::{Point, Rect, Scale, Size};
use ev_draw::image::{ImageDraw, ImageKey, ImageStore};
use ev_draw::instance::Instance;
use ev_draw::render::{NullRenderer, Renderer};
use ev_draw::text::{FixedShaper, FontId, Lines, Shaped, StyleRun, TextStyle, shape};
use ev_gauge::alloc::{Counting, thread_counts};

#[global_allocator]
static ALLOC: Counting = Counting;

fn allocations<R>(work: impl FnOnce() -> R) -> (u64, R) {
    let before = thread_counts().0;
    let value = work();
    (thread_counts().0 - before, value)
}

const CHUNKS: usize = 1_000;
const IN_VIEW: usize = 200;
const SLOTS: usize = 50;

fn chunks(arena: &Arena) -> Vec<Chunk> {
    let mut builder = ChunkBuilder::new();
    (0..CHUNKS)
        .map(|_| {
            for i in 0..20u16 {
                let rect = Rect::new(f32::from(i) * 8.0, 0.0, 8.0, 20.0);
                builder.back(Instance::quad(rect, Paint::indexed(1)));
            }
            for i in 0..60u16 {
                let rect = Rect::new(f32::from(i) * 6.0, 4.0, 6.0, 10.0);
                builder.fore(Instance::quad(rect, Paint::indexed(2)));
            }
            builder.finish(Size::new(480.0, 20.0), arena)
        })
        .collect()
}

fn build_frame(
    frame: &mut Frame,
    renderer: &mut NullRenderer,
    chunks: &[Chunk],
    first: usize,
    tick: usize,
) {
    frame.begin(Size::new(1280.0, 800.0), Scale(2.0), Rgba::hex(0xffff_ffff));
    let clip = Rect::new(0.0, 0.0, 1280.0, 800.0);
    let mut slots = [SlotId(0); SLOTS];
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
    renderer.render(frame, &Palette::default());
}

fn setup() -> (Vec<Chunk>, NullRenderer, Frame) {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 16);
    let renderer = NullRenderer::new(arena.clone(), heap, Atlas::default());
    (chunks(&arena), renderer, Frame::new())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn the_first_callers_do_not_initialize_arena_locks() {
    let arena = Arena::new(Arc::new(HeapBlocks::new()), 1024);
    let ready = std::sync::Barrier::new(2);
    let probe = || {
        ready.wait();
        let (count, ()) = allocations(|| {
            for _ in 0..4096 {
                std::hint::black_box(arena.stats());
            }
        });
        assert_eq!(count, 0);
    };
    std::thread::scope(|scope| {
        scope.spawn(probe);
        probe();
    });
}

#[test]
fn a_steady_frame_allocates_nothing() {
    let (chunks, mut renderer, mut frame) = setup();
    build_frame(&mut frame, &mut renderer, &chunks, 0, 0); // warm-up
    let (count, ()) = allocations(|| {
        for tick in 1..=50 {
            build_frame(&mut frame, &mut renderer, &chunks, 0, tick);
        }
    });
    assert_eq!(count, 0, "unchanged visible set");
    assert_eq!(renderer.resolved().count(), IN_VIEW * 80 + 40);
}

#[test]
fn replaying_a_frame_of_dropped_chunks_never_allocates() {
    let (chunks, mut renderer, mut frame) = setup();
    let slot = frame.slot(Slot::default());
    for chunk in &chunks {
        frame.draw(chunk, slot);
    }
    let palette = Palette::default();
    drop(chunks);
    assert!(!renderer.render(&frame, &palette).skipped);
    let (count, ()) = allocations(|| {
        for _ in 0..5 {
            assert!(!renderer.render(&frame, &palette).skipped);
        }
    });
    assert_eq!(count, 0);
}

#[test]
fn publishing_a_release_burst_allocates_nothing_on_the_frame_thread() {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1024);
    let mut renderer = NullRenderer::new(arena.clone(), heap, Atlas::default());
    let mut frame = Frame::new();
    let palette = Palette::default();
    renderer.render(&frame, &palette);
    let leases: Vec<_> = (0..1024)
        .map(|_| arena.upload(&[Instance::default()]))
        .collect();
    let (count, ()) = allocations(|| {
        drop(leases);
        for _ in 0..2 {
            frame.begin(Size::new(1.0, 1.0), Scale(1.0), Rgba::TRANSPARENT);
            renderer.render(&frame, &palette);
        }
    });
    assert_eq!(count, 0);
    assert_eq!(
        arena.reclaim_stats().frame_reclaims,
        ev_draw::arena::COLLECT_BATCH
    );
}

#[test]
fn a_scrolling_frame_allocates_nothing() {
    let (chunks, mut renderer, mut frame) = setup();
    build_frame(&mut frame, &mut renderer, &chunks, 0, 0); // warm-up
    let (count, ()) = allocations(|| {
        // three chunks per frame, so the index list is rebuilt every time
        for tick in 1..=200 {
            build_frame(&mut frame, &mut renderer, &chunks, tick * 3, tick);
        }
    });
    assert_eq!(count, 0, "visible set shifts by 3 chunks per frame");
}

#[test]
fn repeated_demand_for_a_resident_image_allocates_nothing() {
    let store = ImageStore::new();
    let key = ImageKey(1);
    store.insert_rgba(key, 1, 1, vec![255; 4]).unwrap();
    let (count, ()) = allocations(|| {
        for _ in 0..1_000 {
            store.demand(key);
        }
    });
    assert_eq!(count, 0);
}

#[test]
fn a_steady_frame_that_draws_images_allocates_nothing() {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 12);
    let store = ImageStore::new();
    let mut renderer =
        NullRenderer::new(arena.clone(), heap, Atlas::default()).with_images(store.clone());
    // 20 pictures in view, a shared key among them, and a missing one
    let keys: Vec<ImageKey> = (0..10u8).map(|n| ImageKey::of(&[n])).collect();
    for key in &keys {
        store
            .insert_rgba(*key, 16, 16, vec![200; 16 * 16 * 4])
            .unwrap();
    }
    let mut builder = ChunkBuilder::new();
    let chunks: Vec<Chunk> = (0..20usize)
        .map(|n| {
            builder.back(Instance::quad(
                Rect::new(0.0, 0.0, 100.0, 20.0),
                Paint::indexed(1),
            ));
            builder
                .image(ImageDraw::new(Rect::new(2.0, 2.0, 16.0, 16.0), keys[n % 10]).radius(4.0));
            builder.finish(Size::new(100.0, 20.0), &arena)
        })
        .collect();
    let mut frame = Frame::new();
    let mut run = |tick: usize, frame: &mut Frame| {
        frame.begin(Size::new(1280.0, 800.0), Scale(2.0), Rgba::hex(0xffff_ffff));
        let clip = Rect::new(0.0, 0.0, 1280.0, 800.0);
        for (n, chunk) in chunks.iter().enumerate() {
            let y = (n * 30 + 30) as f32 - (tick % 20) as f32;
            let slot = frame.slot(Slot::new(Point::new(0.0, y), clip, 1.0));
            frame.draw(chunk, slot);
        }
        renderer.render(frame, &Palette::default())
    };
    for tick in 0..4 {
        run(tick, &mut frame); // warm-up: the in-flight lists reach their size
    }
    let (count, ()) = allocations(|| {
        for tick in 4..60 {
            let stats = run(tick, &mut frame);
            assert_eq!(stats.images, 20);
        }
    });
    assert_eq!(count, 0, "twenty images in view, steady");
}

#[cfg(all(target_os = "linux", feature = "linux-preview"))]
#[test]
fn warm_linux_labels_shape_without_allocating() {
    use ev_draw::text::{LinuxShaper, Shaper};

    let shaper = LinuxShaper::new();
    let style = *sample_text().0.style(0);
    let mut glyphs = Vec::with_capacity(64);
    let mut labels = || {
        for label in ["New window", "12:34:56", "Open file", "98.76%"] {
            glyphs.clear();
            let run = StyleRun {
                len: u32::try_from(label.len()).unwrap(),
                style,
            };
            shaper.shape(label, &[run], &mut glyphs);
            assert_eq!(glyphs[0].cluster, 0);
        }
    };
    labels();
    assert_eq!(allocations(labels).0, 0);
}

fn sample_text() -> (Arc<Shaped>, String) {
    let text = "the quick brown fox jumps over the lazy dog, well-known for it ".repeat(12);
    let style = TextStyle {
        font: FontId(0),
        size: 10.0,
        line_height: 12.0,
        paint: Paint::indexed(2),
        underline: false,
        strike: false,
        background: None,
    };
    let runs = [StyleRun {
        len: u32::try_from(text.len()).unwrap(),
        style,
    }];
    (Arc::new(shape(&FixedShaper, &text, &runs)), text)
}

#[test]
fn chunk_builder_reuse_allocates_only_the_boxed_slices() {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 12);
    let atlas = Atlas::default();
    // frames free what chunks dropped: only a renderer can say a frame is done
    let mut renderer = NullRenderer::new(arena.clone(), heap, atlas.clone());
    let mut frame = Frame::new();
    let (shaped, _) = sample_text();
    let mut lines = Lines::default();
    shaped.wrap(Some(300.0), &mut lines);
    let lines = Arc::new(lines);
    let mut builder = ChunkBuilder::new();
    let build = |builder: &mut ChunkBuilder, with_extras: bool| {
        builder.back(Instance::quad(
            Rect::new(0.0, 0.0, 10.0, 10.0),
            Paint::indexed(1),
        ));
        if with_extras {
            builder.hit(Rect::new(0.0, 0.0, 10.0, 10.0), 7);
            builder.text(
                Point::new(2.0, 2.0),
                &shaped,
                &lines,
                &FixedShaper,
                &atlas,
                Scale(2.0),
            );
        }
        builder.finish(Size::new(300.0, 100.0), &arena)
    };

    // warm-up: fills the atlas, the builder's buffers, and the arena's
    // pending list, then lets the arena free what was dropped
    for _ in 0..3 {
        drop(build(&mut builder, true));
        drop(build(&mut builder, false));
        // a released range waits for the frame after next to be complete
        for _ in 0..2 {
            frame.begin(Size::new(10.0, 10.0), Scale(1.0), Rgba::TRANSPARENT);
            renderer.render(&frame, &Palette::default());
        }
    }

    // a chunk with a hit and a text keeps two boxed slices: the hits and
    // the texts. The instances go to the arena, whose blocks exist.
    let (count, chunk) = allocations(|| build(&mut builder, true));
    assert_eq!(count, 2, "one box for hits and one for texts");
    assert!(chunk.instance_count() > 100);
    drop(chunk);

    // an empty box does not allocate
    let (count, chunk) = allocations(|| build(&mut builder, false));
    assert_eq!(count, 0, "a chunk without hits or texts allocates nothing");
    drop(chunk);
}

#[test]
fn rebuilding_a_text_chunk_allocates_nothing_after_the_first_frame() {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 12);
    let atlas = Atlas::default();
    let mut renderer = NullRenderer::new(arena.clone(), heap, atlas.clone());
    let mut frame = Frame::new();
    let size = Size::new(300.0, 240.0);
    // prime the arena for the current upload and two frames in flight.
    // the builder, its chunk and the glyph atlas are still cold.
    drop([(); 3].map(|()| arena.upload(&[Instance::default()])));
    for _ in 0..2 {
        renderer.render(&frame, &Palette::default());
    }
    let (shaped, _) = sample_text();
    let mut lines = Lines::default();
    shaped.wrap(Some(size.w), &mut lines);
    let lines = Arc::new(lines);
    let mut builder = ChunkBuilder::new();
    let place = |builder: &mut ChunkBuilder, y| {
        builder.text(
            Point::new(0.0, y),
            &shaped,
            &lines,
            &FixedShaper,
            &atlas,
            Scale(2.0),
        );
    };
    let mut draw = |chunk: &Chunk| {
        frame.begin(size, Scale(2.0), Rgba::TRANSPARENT);
        let slot = frame.slot(Slot::default());
        frame.draw(chunk, slot);
        let stats = renderer.render(&frame, &Palette::default());
        assert_eq!(stats.instances, chunk.instance_count());
    };
    place(&mut builder, 0.0);
    builder.select_last_text(17);
    let mut chunk = builder.finish(size, &arena);
    assert!(chunk.atlas_slot_limit() > 0);
    draw(&chunk);
    for tick in 1..=32u8 {
        let y = f32::from(tick);
        let (count, rebuilt) = allocations(|| {
            place(&mut builder, y);
            let next = builder.finish_reusing(size, &arena, Some(chunk));
            draw(&next);
            next
        });
        chunk = rebuilt;
        assert_eq!(chunk.texts()[0].origin, Point::new(0.0, y));
        assert_eq!(chunk.texts()[0].selection_start, None);
        assert_eq!(count, 0, "rebuild {tick}");
    }
    let empty = builder.finish_reusing(size, &arena, Some(chunk));
    assert_eq!(empty.texts().len(), 0);
    assert_eq!(empty.atlas_epoch(), None);
    assert_eq!(empty.atlas_slot_limit(), 0);
    assert_eq!(Arc::strong_count(&shaped), 1);
    assert_eq!(Arc::strong_count(&lines), 1);
}

#[test]
fn a_wrap_of_short_lines_keeps_no_position_table() {
    use ev_draw::text::IndexedLines;

    let (shaped, _) = sample_text();
    let mut lines = IndexedLines::new(&shaped, Some(120.0));
    let (count, ()) = allocations(|| {
        for width in [150.0, 180.0, 300.0, 120.0] {
            lines.wrap(&shaped, Some(width));
        }
    });
    assert_eq!(count, 0);
}

#[test]
fn wrapping_into_reused_lines_allocates_nothing() {
    let (shaped, _) = sample_text();
    let mut lines = Lines::default();
    shaped.wrap(Some(40.0), &mut lines); // the narrowest width makes the most lines
    let (count, ()) = allocations(|| {
        for step in 0..60u8 {
            shaped.wrap(Some(40.0 + f32::from(step) * 9.0), &mut lines);
        }
        shaped.wrap(None, &mut lines);
    });
    assert_eq!(count, 0);
}

/// A fresh `Lines` takes its room in one allocation: the buffer does not
/// grow by doubling while the lines are pushed.
#[test]
fn wrapping_into_fresh_lines_allocates_once() {
    let (shaped, _) = sample_text();
    for width in [120.0, 300.0, 800.0] {
        let mut lines = Lines::default();
        let (count, ()) = allocations(|| shaped.wrap(Some(width), &mut lines));
        assert!(lines.lines.len() > 1);
        assert_eq!(count, 1, "{} lines at {width}", lines.lines.len());
    }
}

#[test]
fn an_atlas_hit_allocates_nothing() {
    let atlas = Atlas::default();
    let key = GlyphKey {
        font: FontId(0),
        glyph: 65,
        size_q: 40,
        subpixel: 0,
    };
    let mut rasterize = |bitmap: &mut ev_draw::atlas::Bitmap| {
        ev_draw::text::Shaper::rasterize(&FixedShaper, key, bitmap);
    };
    atlas.glyph(key, &mut rasterize);
    let (count, ()) = allocations(|| {
        for _ in 0..1000 {
            atlas.glyph(key, &mut rasterize);
            atlas.try_glyph_entry(key, &mut 0, &mut rasterize).unwrap();
        }
    });
    assert_eq!(count, 0);
}
