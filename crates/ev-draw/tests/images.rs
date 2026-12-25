//! Images through the headless renderer: resolved paint order, loading
//! off-thread, budgets and eviction, shared keys, frames in flight, and the
//! row helper.

// fixture positions from small counts
#![allow(clippy::cast_precision_loss)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::chunk::{Chunk, ChunkBuilder};
use ev_draw::color::{Paint, Palette, Rgba};
use ev_draw::frame::{Frame, Slot, SlotId};
use ev_draw::geom::{Point, Rect, Scale, Size};
use ev_draw::image::{
    Budgets, ImageDraw, ImageKey, ImageState, ImageStore, Pixels, Placed, place_image,
};
use ev_draw::instance::Instance;
use ev_draw::render::{Drawn, NullRenderer, Renderer};

const WAIT: Duration = Duration::from_secs(10);

fn solid(w: u32, h: u32, rgba: [u8; 4]) -> Pixels {
    let data = rgba.repeat(w as usize * h as usize);
    Pixels::from_straight(w, h, data).expect("pixels")
}

struct Rig {
    arena: Arena,
    renderer: NullRenderer,
    frame: Frame,
    store: ImageStore,
}

fn rig(budgets: Budgets) -> Rig {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 12);
    let store = ImageStore::with_budgets(budgets);
    let renderer =
        NullRenderer::new(arena.clone(), heap, Atlas::default()).with_images(store.clone());
    Rig {
        arena,
        renderer,
        frame: Frame::new(),
        store,
    }
}

impl Rig {
    fn chunk(&self, back: bool, images: &[ImageDraw], fore: bool) -> Chunk {
        let mut b = ChunkBuilder::new();
        let quad = |c: u8| Instance::quad(Rect::new(0.0, 0.0, 50.0, 50.0), Paint::indexed(c));
        if back {
            b.back(quad(1));
        }
        for draw in images {
            b.image(*draw);
        }
        if fore {
            b.fore(quad(2));
        }
        b.finish(Size::new(100.0, 100.0), &self.arena)
    }

    fn draw(&mut self, chunks: &[(&Chunk, Point)]) -> ev_draw::render::RenderStats {
        self.frame
            .begin(Size::new(400.0, 400.0), Scale(1.0), Rgba::hex(0xffff_ffff));
        for (chunk, at) in chunks {
            let slot = self.frame.slot(Slot::new(*at, Rect::default(), 1.0));
            self.frame.draw(chunk, slot);
        }
        self.renderer.render(&self.frame, &Palette::default())
    }

    fn clipped_counts(&mut self, chunk: &Chunk, offset: Point, clip: Rect) -> (u32, u32, u64) {
        self.frame
            .begin(Size::new(400.0, 400.0), Scale(1.0), Rgba::hex(0xffff_ffff));
        let slot = self.frame.slot(Slot::new(offset, clip, 1.0));
        self.frame.draw(chunk, slot);
        let stats = self.renderer.render(&self.frame, &Palette::default());
        assert!(self.store.wait_idle(WAIT));
        (stats.images, stats.images_missing, self.store.stats().loads)
    }
}

fn picture(key: ImageKey) -> ImageDraw {
    ImageDraw::new(Rect::new(10.0, 10.0, 60.0, 40.0), key)
}

#[test]
fn images_paint_between_back_and_fore_and_around_transients() {
    let mut rig = rig(Budgets::default());
    let key = ImageKey::of(b"a");
    rig.store
        .insert_rgba(key, 4, 4, [255, 0, 0, 255].repeat(16))
        .unwrap();
    let chunk = rig.chunk(true, &[picture(key)], true);
    rig.frame
        .begin(Size::new(400.0, 400.0), Scale(1.0), Rgba::hex(0xffff_ffff));
    let slot = rig
        .frame
        .slot(Slot::new(Point::new(5.0, 6.0), Rect::default(), 1.0));
    rig.frame.draw(&chunk, slot);
    let marker = Instance::quad(Rect::new(0.0, 0.0, 9.0, 9.0), Paint::indexed(3));
    rig.frame.mid(marker, slot);
    rig.frame.over(marker, slot);
    // a second layer paints over everything of the first
    rig.frame.layer();
    rig.frame.draw(&chunk, slot);
    let stats = rig.renderer.render(&rig.frame, &Palette::default());
    assert_eq!((stats.images, stats.images_missing), (2, 0));

    let order: Vec<char> = rig
        .renderer
        .resolved_all()
        .iter()
        .map(|d| match d {
            Drawn::Instance(i, _) if (i.rect[2] - 9.0).abs() < 0.01 => 't',
            Drawn::Instance(i, _) => match i.fill_paint() {
                Paint::Indexed { index, .. } if index.0 == 1 => 'b',
                _ => 'f',
            },
            Drawn::Image(..) => 'i',
        })
        .collect();
    // layer 0: back, image, mid, fore, over; layer 1: back, image, fore
    assert_eq!(order.iter().collect::<String>(), "bitftbif");
    let first = rig.renderer.resolved_all();
    let Drawn::Image(draw, slot, resolved) = first[1] else {
        panic!("an image second")
    };
    assert!((draw.rect.w - 60.0).abs() < 0.01 && resolved == key);
    assert_eq!(slot.offset, [5.0, 6.0]);
}

#[test]
fn an_unknown_key_draws_nothing_and_asks_the_store() {
    let mut rig = rig(Budgets::default());
    let key = ImageKey::of(b"lazy");
    let loads = Arc::new(AtomicU32::new(0));
    let counter = loads.clone();
    rig.store.register(key, Some((8, 8)), move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
        Ok(solid(8, 8, [0, 255, 0, 255]))
    });
    // registered, never drawn: nothing loads
    assert!(rig.store.wait_idle(WAIT));
    assert_eq!(loads.load(Ordering::SeqCst), 0);

    let chunk = rig.chunk(false, &[picture(key)], false);
    let stats = rig.draw(&[(&chunk, Point::default())]);
    assert_eq!((stats.images, stats.images_missing), (0, 1));
    assert!(rig.store.wait_idle(WAIT));
    assert_eq!(loads.load(Ordering::SeqCst), 1);
    let stats = rig.draw(&[(&chunk, Point::default())]);
    assert_eq!((stats.images, stats.images_missing), (1, 0));
    assert_eq!(stats.draw_calls, 1);
}

#[test]
fn only_images_near_the_view_load() {
    let mut rig = rig(Budgets::default());
    let (near, far) = (ImageKey::of(b"near"), ImageKey::of(b"far"));
    for key in [near, far] {
        rig.store
            .register(key, Some((4, 4)), |_| Ok(solid(4, 4, [1, 2, 3, 255])));
    }
    let chunk_near = rig.chunk(false, &[picture(near)], false);
    let chunk_far = rig.chunk(false, &[picture(far)], false);
    // 400x400 window: one chunk just below it, one far below
    rig.draw(&[
        (&chunk_near, Point::new(0.0, 500.0)),
        (&chunk_far, Point::new(0.0, 5000.0)),
    ]);
    assert!(rig.store.wait_idle(WAIT));
    assert!(matches!(rig.store.get(near), ImageState::Ready(_)));
    assert_eq!(rig.store.size(far), Some((4, 4)));
    assert_eq!(rig.store.stats().loads, 1, "the far one stayed idle");
}

#[test]
fn clipped_images_load_when_the_clip_enters_the_window() {
    let mut rig = rig(Budgets::default());
    let draws: Vec<_> = (1..=64)
        .map(|n| {
            let key = ImageKey(n);
            rig.store
                .register(key, Some((8, 8)), |_| Ok(solid(8, 8, [0, 255, 0, 255])));
            ImageDraw::new(Rect::new(0.0, 10.0, 1300.0, 40.0), key)
        })
        .collect();
    let chunk = rig.chunk(false, &draws, false);
    let mut frame =
        |x| rig.clipped_counts(&chunk, Point::default(), Rect::new(x, 0.0, 100.0, 100.0));
    // drawn, missing, cumulative loads on entry, after loading and on exit
    assert_eq!(
        [frame(1000.0), frame(380.0), frame(380.0), frame(1000.0)],
        [(0, 0, 0), (0, 64, 64), (64, 0, 64), (0, 0, 64)]
    );
}

#[test]
fn clipped_images_prefetch_without_painting_the_image_or_its_fallback() {
    let mut rig = rig(Budgets::default());
    let (lazy, missing, fallback) = (ImageKey(1), ImageKey(2), ImageKey(3));
    rig.store
        .register(lazy, Some((1, 1)), |_| Ok(solid(1, 1, [0, 255, 0, 255])));
    rig.store
        .insert_rgba(fallback, 1, 1, vec![255, 0, 0, 255])
        .unwrap();
    // only the draw moves with the slot. it spans both sides of the window.
    let rect = Rect::new(900.0, 900.0, 2200.0, 2200.0);
    let draws = [
        ImageDraw::new(rect, lazy),
        ImageDraw::new(rect, missing).fallback(fallback),
    ];
    let chunk = rig.chunk(false, &draws, false);
    let mut frame = |x, y| {
        rig.clipped_counts(
            &chunk,
            Point::new(-2000.0, -2000.0),
            Rect::new(x, y, 100.0, 100.0),
        )
    };
    // a gap of exactly 256 pixels in either axis excludes prefetch
    for (x, y) in [(-356.0, 0.0), (0.0, -356.0), (656.0, 0.0), (0.0, 656.0)] {
        assert_eq!(frame(x, y), (0, 0, 0), "clip at ({x}, {y})");
    }
    assert_eq!(frame(-355.0, 0.0), (0, 0, 1));
    assert_eq!(frame(0.0, -100.0), (0, 0, 1));
    assert_eq!(frame(400.0, 0.0), (0, 0, 1));
    assert_eq!(frame(0.0, -99.0), (2, 0, 1));
    assert!(matches!(rig.renderer.resolved_all()[1], Drawn::Image(_, _, key) if key == fallback));
}

#[test]
fn the_same_key_in_two_chunks_is_one_texture() {
    let mut rig = rig(Budgets::default());
    let key = ImageKey::of(b"shared");
    let loads = Arc::new(AtomicU32::new(0));
    let counter = loads.clone();
    rig.store.request(key, move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
        Ok(solid(16, 16, [9, 9, 9, 255]))
    });
    let again = counter_loader(&loads);
    rig.store.request(key, again);
    assert!(rig.store.wait_idle(WAIT));
    let (a, b) = (
        rig.chunk(false, &[picture(key)], false),
        rig.chunk(false, &[picture(key)], false),
    );
    let stats = rig.draw(&[(&a, Point::default()), (&b, Point::new(0.0, 100.0))]);
    assert_eq!(stats.images, 2);
    assert_eq!(loads.load(Ordering::SeqCst), 1);
    let drawn = rig.renderer.resolved_all();
    let images: Vec<&Drawn> = drawn
        .iter()
        .filter(|d| matches!(d, Drawn::Image(..)))
        .collect();
    assert_eq!(images.len(), 2);
    let s = rig.store.stats();
    assert_eq!((s.entries, s.live_images), (1, 1), "one entry, one texture");
}

fn counter_loader(
    loads: &Arc<AtomicU32>,
) -> impl Fn(&ev_draw::image::LoadCtx<'_>) -> Result<Pixels, String> + Send + Sync + 'static {
    let loads = loads.clone();
    move |_| {
        loads.fetch_add(1, Ordering::SeqCst);
        Ok(solid(16, 16, [9, 9, 9, 255]))
    }
}

#[test]
fn eviction_under_a_tiny_budget_then_redraw_loads_again_off_thread() {
    // 32x32 is 4096 bytes; the budget holds two
    let mut rig = rig(Budgets {
        decoded: 4096,
        textures: 8192,
    });
    let keys: Vec<ImageKey> = (0..4u8).map(|n| ImageKey::of(&[n])).collect();
    let loads = Arc::new(AtomicU32::new(0));
    for &key in &keys {
        let counter = loads.clone();
        rig.store.request(key, move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(solid(32, 32, [200, 100, 50, 255]))
        });
    }
    assert!(rig.store.wait_idle(WAIT));
    assert_eq!(loads.load(Ordering::SeqCst), 4);
    // frames pass with nothing drawn: everything is old enough to go
    let empty = rig.chunk(false, &[], false);
    for _ in 0..3 {
        rig.draw(&[(&empty, Point::default())]);
    }
    let s = rig.store.stats();
    assert!(s.texture_bytes <= 8192 && s.decoded_bytes <= 4096, "{s:?}");
    assert!(s.evictions >= 2);

    // draw them all: the missing ones draw nothing now and load again
    let chunks: Vec<Chunk> = keys
        .iter()
        .map(|&k| rig.chunk(false, &[picture(k)], false))
        .collect();
    let at = |n: usize| (&chunks[n], Point::new(0.0, n as f32 * 100.0));
    let stats = rig.draw(&[at(0), at(1), at(2), at(3)]);
    assert!(stats.images < 4 && stats.images_missing >= 1, "{stats:?}");
    assert!(rig.store.wait_idle(WAIT));
    assert!(
        loads.load(Ordering::SeqCst) > 4,
        "an evicted image loads again"
    );
}

#[test]
fn what_the_frame_draws_is_never_evicted() {
    let mut rig = rig(Budgets::default());
    let keys: Vec<ImageKey> = (0..3u8).map(|n| ImageKey::of(&[n, 7])).collect();
    for &key in &keys {
        rig.store
            .request(key, |_| Ok(solid(32, 32, [1, 1, 1, 255])));
    }
    assert!(rig.store.wait_idle(WAIT));
    let chunks: Vec<Chunk> = keys
        .iter()
        .map(|&k| rig.chunk(false, &[picture(k)], false))
        .collect();
    // three images of 4096 bytes are in view; the budget will hold one
    let view = |rig: &mut Rig| {
        rig.draw(&[
            (&chunks[0], Point::new(0.0, 0.0)),
            (&chunks[1], Point::new(0.0, 100.0)),
            (&chunks[2], Point::new(0.0, 200.0)),
        ])
    };
    view(&mut rig);
    rig.store.set_budgets(Budgets {
        decoded: 1 << 20,
        textures: 4096,
    });
    for _ in 0..4 {
        let stats = view(&mut rig);
        assert_eq!(stats.images, 3, "every image in view draws, over budget");
    }
    assert!(rig.store.stats().texture_bytes > 4096);
    // out of view for good, they go
    let empty = rig.chunk(false, &[], false);
    for _ in 0..3 {
        rig.draw(&[(&empty, Point::default())]);
    }
    assert!(rig.store.wait_idle(WAIT));
    assert!(rig.store.stats().texture_bytes <= 4096);
}

#[test]
fn an_image_dropped_mid_flight_stays_alive_until_its_frame_is_done() {
    let mut rig = rig(Budgets::default());
    let key = ImageKey::of(b"flight");
    let image = rig
        .store
        .insert_rgba(key, 8, 8, [5, 5, 5, 255].repeat(64))
        .unwrap();
    let chunk = rig.chunk(false, &[picture(key)], false);
    rig.draw(&[(&chunk, Point::default())]);
    assert_eq!(rig.renderer.images_in_flight(), 1);
    // the application forgets the image: the store and the handle let go
    rig.store.remove(key);
    drop(image);
    assert_eq!(rig.store.stats().live_images, 1, "the frame still holds it");
    // the resolved draw still reads valid pixels
    let drawn = rig.renderer.resolved_all();
    assert!(drawn.iter().any(|d| matches!(d, Drawn::Image(..))));
    // the next frame draws nothing for the key, and the old frame is done
    let stats = rig.draw(&[(&chunk, Point::default())]);
    assert_eq!((stats.images, stats.images_missing), (0, 1));
    assert_eq!(rig.store.stats().live_images, 0);
    assert_eq!(rig.renderer.images_in_flight(), 0);
}

#[test]
fn a_fallback_draws_until_the_new_image_is_ready() {
    let mut rig = rig(Budgets::default());
    let (old, new) = (ImageKey::of(b"light"), ImageKey::of(b"dark"));
    rig.store
        .insert_rgba(old, 2, 2, [255, 255, 255, 255].repeat(4))
        .unwrap();
    let (tx, rx) = mpsc::channel::<()>();
    let rx = std::sync::Mutex::new(rx);
    rig.store.request(new, move |_| {
        rx.lock().unwrap().recv().ok();
        Ok(solid(2, 2, [0, 0, 0, 255]))
    });
    let chunk = rig.chunk(false, &[picture(new).fallback(old)], false);
    rig.draw(&[(&chunk, Point::default())]);
    let drawn = rig.renderer.resolved_all();
    assert!(matches!(drawn[0], Drawn::Image(_, _, k) if k == old));
    tx.send(()).unwrap();
    assert!(rig.store.wait_idle(WAIT));
    rig.draw(&[(&chunk, Point::default())]);
    assert!(matches!(rig.renderer.resolved_all()[0], Drawn::Image(_, _, k) if k == new));
}

#[test]
fn the_size_is_known_before_the_pixels() {
    let store = ImageStore::new();
    let key = ImageKey::of(b"sized");
    let (probed_tx, probed_rx) = mpsc::channel::<()>();
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let go_rx = std::sync::Mutex::new(go_rx);
    let probed_tx = std::sync::Mutex::new(probed_tx);
    store.request(key, move |ctx| {
        ctx.set_size(640, 480);
        probed_tx.lock().unwrap().send(()).unwrap();
        go_rx.lock().unwrap().recv().ok();
        Ok(solid(640, 480, [1, 2, 3, 255]))
    });
    probed_rx.recv_timeout(WAIT).unwrap();
    assert!(matches!(
        store.get(key),
        ImageState::Pending {
            size: Some((640, 480))
        }
    ));
    go_tx.send(()).unwrap();
    assert!(store.wait_idle(WAIT));
    assert!(matches!(store.get(key), ImageState::Ready(i) if i.size() == (640, 480)));
}

#[test]
fn failures_and_panics_become_a_state_with_a_reason() {
    let store = ImageStore::new();
    let (bad, boom) = (ImageKey::of(b"bad"), ImageKey::of(b"boom"));
    store.request(bad, |_| Err("Could not read the image".into()));
    store.request(boom, |_| panic!("decoder bug"));
    assert!(store.wait_idle(WAIT));
    assert!(matches!(store.get(bad), ImageState::Failed(r) if &*r == "Could not read the image"));
    assert!(matches!(store.get(boom), ImageState::Failed(_)));
    assert!(matches!(
        store.get(ImageKey::of(b"never")),
        ImageState::Failed(_)
    ));
    // a failed key is not retried by asking again
    store.request(bad, |_| Ok(solid(1, 1, [0; 4])));
    assert!(store.wait_idle(WAIT));
    assert!(matches!(store.get(bad), ImageState::Failed(_)));
    store.remove(bad);
    store.request(bad, |_| Ok(solid(1, 1, [0, 0, 0, 255])));
    assert!(store.wait_idle(WAIT));
    assert!(matches!(store.get(bad), ImageState::Ready(_)));
}

#[test]
fn place_image_tells_the_row_when_to_prepare_again() {
    let backgrounds = |c: &Chunk| c.back_ranges().map(|r| r.len).sum::<u32>();
    let store = ImageStore::new();
    let arena = Arena::new(Arc::new(HeapBlocks::new()), 1 << 10);
    let mut builder = ChunkBuilder::new();
    let rect = Rect::new(0.0, 0.0, 100.0, 50.0);

    // unknown size: placeholder and draw, and the row asks to be told
    let key = ImageKey::of(b"row");
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let (probed_tx, probed_rx) = mpsc::channel::<()>();
    let go_rx = std::sync::Mutex::new(go_rx);
    let probed_tx = std::sync::Mutex::new(probed_tx);
    store.request(key, move |ctx| {
        go_rx.lock().unwrap().recv().ok();
        ctx.set_size(100, 50);
        probed_tx.lock().unwrap().send(()).unwrap();
        go_rx.lock().unwrap().recv().ok();
        Ok(solid(100, 50, [1, 1, 1, 255]))
    });
    let placed = place_image(&mut builder, rect, key, &store);
    assert_eq!(placed, Placed::Pending { reprepare: true });
    assert!(placed.needs_prepare());
    let chunk = builder.finish(Size::new(100.0, 50.0), &arena);
    assert_eq!((chunk.images().len(), backgrounds(&chunk)), (1, 1));

    let mut changed = Vec::new();
    assert_eq!(store.drain_changed(&mut changed), 0);
    let before = store.generation();
    go_tx.send(()).unwrap();
    probed_rx.recv_timeout(WAIT).unwrap();
    assert_eq!(store.drain_changed(&mut changed), 1);
    assert_eq!(changed, [key]);
    assert!(store.generation() > before);
    // the size is known now: no more re-prepare for this row
    let placed = place_image(&mut builder, rect, key, &store);
    assert_eq!(placed, Placed::Pending { reprepare: false });
    drop(builder.finish(Size::new(100.0, 50.0), &arena));
    go_tx.send(()).unwrap();
    assert!(store.wait_idle(WAIT));
    assert_eq!(place_image(&mut builder, rect, key, &store), Placed::Ready);
    let ready = builder.finish(Size::new(100.0, 50.0), &arena);
    assert_eq!(
        (ready.images().len(), backgrounds(&ready)),
        (1, 0),
        "no placeholder once ready"
    );

    // a failure is a state the row shows
    let bad = ImageKey::of(b"row-bad");
    store.request(bad, |_| Err("Image exceeds 8 MiB".into()));
    assert!(store.wait_idle(WAIT));
    let placed = place_image(&mut builder, rect, bad, &store);
    assert!(matches!(placed, Placed::Failed(r) if &*r == "Image exceeds 8 MiB"));
    let failed = builder.finish(Size::new(100.0, 50.0), &arena);
    assert_eq!((failed.images().len(), backgrounds(&failed)), (0, 0));
    let _: SlotId = SlotId(0);
}

#[test]
fn a_load_that_ends_during_placement_is_reported() {
    let store = ImageStore::new();
    let rect = Rect::new(0.0, 0.0, 100.0, 50.0);
    let mut changed = Vec::new();
    // vary the pause so that some loads end while the image is placed
    for n in 1..=4000_u64 {
        let key = ImageKey(n);
        store.request(key, move |_| {
            if n % 2 == 0 {
                Err("bad".into())
            } else {
                Ok(solid(1, 1, [0; 4]))
            }
        });
        for _ in 0..n % 400 {
            std::hint::spin_loop();
        }
        let placed = place_image(&mut ChunkBuilder::new(), rect, key, &store);
        assert!(store.wait_idle(WAIT));
        changed.clear();
        store.drain_changed(&mut changed);
        assert!(
            !placed.needs_prepare() || changed == [key],
            "placement {n} was never told that its load ended"
        );
        store.remove(key);
    }
}
