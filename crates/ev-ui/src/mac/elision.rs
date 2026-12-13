//! check the last submitted target without issuing a separate capture.

use super::*;
use crate::{PaintCx, Ui};
use ev_draw::chunk::{Chunk, ChunkBuilder};
use ev_draw::color::{Paint, Rgba};
use ev_draw::frame::Slot;
use ev_draw::geom::{Point, Rect, Size};
use ev_draw::image::{Budgets, ImageDraw, ImageKey, Pixels};
use ev_draw::instance::Instance;
use ev_draw::text::FixedShaper;
use ev_host::Script;

#[derive(Default)]
struct Content {
    chunk: Option<Chunk>,
    release: bool,
    image: Option<ImageDraw>,
    capture: bool,
}

impl App for Content {
    fn build(&mut self, _: &mut Ui) {}

    fn paint(&mut self, cx: &mut PaintCx) {
        let frame = cx.frame();
        let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
        if let Some(chunk) = &self.chunk {
            frame.draw(chunk, slot);
        }
        if self.release {
            self.chunk = None;
        }
        if let Some(draw) = self.image {
            frame.image(draw, slot);
        }
        if self.capture {
            cx.capture(7);
        }
    }
}

type Bench = Script<Driver<Content, MetalPresenter>>;

fn setup() -> Option<(Bench, Arena, ImageStore)> {
    setup_with_atlas(Atlas::default())
}

fn setup_with_atlas(atlas: Atlas) -> Option<(Bench, Arena, ImageStore)> {
    let Some(device) = MetalRenderer::system_device() else {
        eprintln!("skipped without a Metal device");
        return None;
    };
    let blocks = Arc::new(MetalBlocks::new(device.clone()));
    let arena = Arena::new(blocks.clone(), 64);
    let store = ImageStore::new();
    let mut renderer =
        MetalRenderer::new(device.clone(), arena.clone(), blocks, atlas.clone()).unwrap();
    renderer.set_images(&store);
    let presenter = MetalPresenter::offscreen(device, renderer, 16, 16).unwrap();
    let driver = Driver::new(
        Content::default(),
        presenter,
        Arc::new(FixedShaper),
        atlas,
        arena.clone(),
        WindowOptions {
            size: (8.0, 8.0),
            ..WindowOptions::default()
        },
        Theme::dark(&FixedShaper),
    );
    Some((Script::new(driver), arena, store))
}

fn tick(script: &mut Bench) -> u64 {
    let window = script.windows()[0];
    script.command(Command::Menu(1));
    assert!(script.frame(window));
    let presenter = script.handler().presenter();
    assert!(presenter.wait_idle());
    presenter.serial()
}

fn first_pixel(script: &mut Bench) -> [u8; 4] {
    let presenter = script.handler_mut().presenter_mut();
    let pixels = presenter.offscreen.as_mut().unwrap().read().unwrap();
    pixels[..4].try_into().unwrap()
}

#[test]
fn atlas_retries_keep_the_last_pixels_until_the_latest_scene_is_complete() {
    let atlas = Atlas::new(256);
    let Some((mut script, arena, _)) = setup_with_atlas(atlas.clone()) else {
        return;
    };
    let window = script.windows()[0];
    let size = Size::new(8.0, 8.0);
    let icon = |x, width, glyph| {
        Instance::image_glyph(Rect::new(x, 0.0, width, 8.0), glyph, Paint::indexed(1))
            .color_bitmap()
    };
    let read = |script: &mut Bench| {
        let presenter = script.handler_mut().presenter_mut();
        presenter.offscreen.as_mut().unwrap().read().unwrap()
    };

    // every earlier image needs a whole frame's budget. the last icon
    // must draw immediately even with background uploads enabled.
    let glyphs: Vec<_> = (0..8u8)
        .map(|i| atlas.image(256, 256, &[32 + i, 0, 0, 255].repeat(256 * 256)))
        .collect();
    let stripes = |reverse| {
        let mut builder = ChunkBuilder::new();
        for (i, &glyph) in (0u8..).zip(&glyphs) {
            let x = if reverse { 7 - i } else { i };
            builder.fore(icon(f32::from(x), 1.0, glyph));
        }
        builder.finish(size, &arena)
    };
    let mut first = ChunkBuilder::new();
    let blue = atlas.image(16, 16, &[0, 0, 255, 255].repeat(16 * 16));
    first.fore(icon(0.0, 8.0, blue));
    script.handler_mut().app_mut().chunk = Some(first.finish(size, &arena));
    assert!(script.frame(window));
    assert_eq!(script.handler().stats().render.atlas_bytes, 1024);
    assert_eq!(script.handler().presenter().serial(), 1);
    let previous = read(&mut script);
    assert_eq!(previous, [255, 0, 0, 255].repeat(16 * 16));
    assert!(!script.frame(window));

    // request the stripes once. change their order partway through the
    // upload without sending any more events or requesting a frame.
    script.handler_mut().app_mut().chunk = Some(stripes(false));
    script.command(Command::Menu(1));
    for attempt in 1..=8 {
        if attempt == 4 {
            script.handler_mut().app_mut().chunk = Some(stripes(true));
        }
        assert!(script.frame(window), "stranded at attempt {attempt}");
        let driver = script.handler();
        assert_eq!(driver.stats().render.atlas_bytes, 256 * 1024);
        if attempt < 8 {
            assert_eq!(driver.last_presentation(), Some(Presentation::Deferred));
            assert_eq!(driver.presenter().serial(), 1);
            assert_eq!(read(&mut script), previous);
        }
    }
    assert_eq!(
        script.handler().last_presentation(),
        Some(Presentation::Submitted)
    );
    assert_eq!(script.handler().presenter().serial(), 2);
    let row: Vec<_> = (0..8u8)
        .rev()
        .flat_map(|i| [0, 0, 32 + i, 255].repeat(2))
        .collect();
    assert_eq!(read(&mut script), row.repeat(16));
    assert!(!script.frame(window));
}

#[cfg(feature = "perf")]
#[test]
fn a_draw_trace_measures_identical_frames_only_while_active() {
    use crate::selection_measure;

    let Some((mut script, _, _)) = setup() else {
        return;
    };
    let window = script.windows()[0];
    assert_eq!(tick(&mut script), 1);
    assert_eq!(tick(&mut script), 1);
    selection_measure::start_draws(window);
    tick(&mut script);
    tick(&mut script);
    let report = selection_measure::stop().unwrap();
    assert_eq!(report.draws.len(), 2);
    for (draw, serial) in report.draws.iter().zip([2, 3]) {
        assert!(!draw.skipped);
        assert_eq!(draw.serial, Some(serial));
        assert!(draw.render_timing.unwrap().commit.is_some());
    }
    assert!(!script.frame(window));
    assert_eq!(tick(&mut script), 3);
    assert_eq!(script.handler().elided_frames(), 2);
}

#[test]
fn capture_serials_do_not_replace_the_last_window_submission() {
    let Some((mut script, _, _)) = setup() else {
        return;
    };
    assert_eq!(tick(&mut script), 1);
    script.handler_mut().app_mut().capture = true;
    // each request submits both the window frame and the readback.
    assert_eq!(tick(&mut script), 3);
    assert_eq!(tick(&mut script), 5);
    script.handler_mut().app_mut().capture = false;
    assert_eq!(tick(&mut script), 6);
    assert_eq!(tick(&mut script), 6);
    assert_eq!(script.handler().elided_frames(), 1);
}

#[test]
fn an_elided_frame_releases_ranges_and_replacement_pixels_reach_the_target() {
    let Some((mut script, arena, _)) = setup() else {
        return;
    };
    let chunk = |color| {
        let mut builder = ChunkBuilder::new();
        let quad = Instance::quad(Rect::new(0.0, 0.0, 8.0, 8.0), Paint::Literal(color));
        for _ in 0..65 {
            builder.back(quad);
        }
        builder.finish(Size::new(8.0, 8.0), &arena)
    };
    let old = chunk(Rgba::hex(0xff00_00ff));
    let ranges: Vec<_> = old.back_ranges().collect();
    assert_eq!(ranges.len(), 2);
    // keep the final block partially occupied to reproduce both ranges.
    let _guard = arena.upload(&[Instance::default(); 63]);
    script.handler_mut().app_mut().chunk = Some(old);
    assert_eq!(tick(&mut script), 1);
    script.handler_mut().app_mut().release = true;
    assert_eq!(tick(&mut script), 1);
    assert_eq!(arena.stats().pending, 0);

    let new = chunk(Rgba::hex(0x00ff_00ff));
    assert!(new.back_ranges().eq(ranges));
    script.handler_mut().app_mut().chunk = Some(new);
    assert_eq!(tick(&mut script), 2);
    assert_eq!(script.handler().stats().layers_rebuilt, 0);
    assert!(script.handler().stats().render.index_list_reused);
    assert_eq!(first_pixel(&mut script), [0, 255, 0, 255]);
}

#[test]
fn an_elided_frame_reclaims_at_most_one_batch() {
    use ev_draw::arena::COLLECT_BATCH;
    let Some((mut script, arena, _)) = setup() else {
        return;
    };
    assert_eq!(tick(&mut script), 1);
    for _ in 0..=COLLECT_BATCH {
        drop(arena.upload(&[Instance::default()]));
    }
    assert_eq!(tick(&mut script), 1);
    assert_eq!(arena.reclaim_stats().frame_reclaims, COLLECT_BATCH);
}

#[test]
fn unrelated_worker_uploads_do_not_redraw_the_visible_chunk() {
    let Some((mut script, arena, _)) = setup() else {
        return;
    };
    let chunk = |arena: &Arena| {
        let mut builder = ChunkBuilder::new();
        let quad = Instance::quad(Rect::new(0.0, 0.0, 1.0, 1.0), Paint::indexed(1));
        builder.back(quad);
        builder.fore(quad);
        builder.finish(Size::new(1.0, 1.0), arena)
    };
    script.handler_mut().app_mut().chunk = Some(chunk(&arena));
    assert_eq!(tick(&mut script), 1);
    let prefetched = std::thread::spawn(move || chunk(&arena)).join().unwrap();
    assert_eq!(tick(&mut script), 1);
    script.handler_mut().app_mut().chunk = Some(prefetched);
    assert_eq!(tick(&mut script), 2);
}

#[test]
fn fallback_resolution_replacement_and_renderer_changes_redraw() {
    let Some((mut script, _, store)) = setup() else {
        return;
    };
    let (primary, fallback) = (ImageKey(1), ImageKey(2));
    store
        .insert_rgba(fallback, 1, 1, vec![0, 0, 255, 255])
        .unwrap();
    let draw = ImageDraw::new(Rect::new(0.0, 0.0, 8.0, 8.0), primary).fallback(fallback);
    script.handler_mut().app_mut().image = Some(draw);
    assert_eq!(tick(&mut script), 1);
    // unresolved primary draws must retry demand, even with a good fallback.
    assert_eq!(tick(&mut script), 2);
    store
        .insert_rgba(primary, 1, 1, vec![255, 0, 0, 255])
        .unwrap();
    assert_eq!(tick(&mut script), 3);
    assert_eq!(tick(&mut script), 3);
    store
        .insert_rgba(primary, 1, 1, vec![0, 255, 0, 255])
        .unwrap();
    assert_eq!(tick(&mut script), 4);
    assert_eq!(tick(&mut script), 4);
    script
        .handler_mut()
        .presenter_mut()
        .renderer_mut()
        .set_text_contrast(0.0);
    assert_eq!(tick(&mut script), 5);
    store.remove(primary);
    assert_eq!(tick(&mut script), 6);
    assert_eq!(first_pixel(&mut script), [255, 0, 0, 255]);
    // each of the eight ticks advances the clock once, including a reuse
    // miss that falls through to a regular draw.
    assert_eq!(store.advance_frame(), 9);
}

#[test]
fn reused_frames_keep_visible_images_and_age_unused_images() {
    let Some((mut script, _, store)) = setup() else {
        return;
    };
    let key = ImageKey(1);
    store.request(key, |_| Pixels::from_straight(1, 1, vec![255; 4]));
    assert!(store.wait_idle(CAPTURE_WAIT));
    script.handler_mut().app_mut().image = Some(ImageDraw::new(Rect::new(0.0, 0.0, 8.0, 8.0), key));
    assert_eq!(tick(&mut script), 1);
    let image = store.resolve(key).unwrap();
    let submitted = image.handles();
    store.set_budgets(Budgets {
        decoded: 0,
        textures: 0,
    });
    for _ in 0..3 {
        assert_eq!(tick(&mut script), 1);
        assert!(store.wait_idle(CAPTURE_WAIT));
        assert_eq!(store.stats().ready, 1);
    }
    // keep the previous resolution but retire the completed submission.
    assert_eq!(image.handles(), submitted - 1);
    drop(image);

    script.handler_mut().app_mut().image = None;
    assert_eq!(tick(&mut script), 2);
    assert!(store.wait_idle(CAPTURE_WAIT));
    assert_eq!(store.stats().ready, 1, "protected through the next frame");
    for _ in 0..3 {
        assert_eq!(tick(&mut script), 2);
    }
    assert!(store.wait_idle(CAPTURE_WAIT));
    let stats = store.stats();
    assert!(store.contains(key));
    assert_eq!(stats.texture_bytes, 0);
    assert_eq!(stats.decoded_bytes, 0);
    assert_eq!(stats.live_bytes, 0);
    assert_eq!(store.advance_frame(), 9);
}
