//! prove the replacement frame has exactly the pixels of a fresh render.

use std::sync::Arc;
use std::time::Duration;

use ev_draw::arena::Arena;
use ev_draw::atlas::{Atlas, GlyphKey, GlyphSlot};
use ev_draw::color::Paint;
use ev_draw::frame::Slot;
use ev_draw::geom::{Point, Rect};
use ev_draw::instance::Instance;
use ev_draw::metal::{MetalBlocks, MetalRenderer};
use ev_draw::text::{CoreTextShaper, FixedShaper, Shaper, StyleRun, TextStyle, shape};
use ev_host::{Host, Script, WindowOptions};
use ev_ui::{
    App, Capture, Driver, Id, MetalPresenter, PaintCx, Presentation, Sizing, Style, Theme, Ui,
};

use super::{hold_key, resized};
use crate::surface_support::{TestSurface, TextPrepare, VIEW, everything, rows};

const LABEL: &str = "Worker glyph is ready";
const CLIPPED: &str = "jÅfî yJ gpy xyz 0123456789Z";

enum Pressure {
    Label,
    Repack(Atlas, Vec<u8>),
    Alternate(Atlas, Vec<u8>, Option<GlyphSlot>),
    Ready(GlyphSlot),
}

impl App for Pressure {
    fn build(&mut self, ui: &mut Ui) {
        if matches!(self, Self::Label) {
            let style = TextStyle {
                size: 700.0,
                line_height: 700.0,
                ..super::text()
            };
            ui.label(Id::new("label"), "xy", &style, false);
        }
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        let glyph = match self {
            Self::Label => return,
            Self::Repack(atlas, pixels) => atlas.image(512, 512, pixels),
            Self::Alternate(atlas, pixels, saved) => saved.take().unwrap_or_else(|| {
                let slot = atlas.image(512, 512, pixels);
                *saved = Some(slot);
                slot
            }),
            Self::Ready(glyph) => *glyph,
        };
        let frame = cx.frame();
        let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
        let icon = Instance::image_glyph(Rect::new(0., 0., 16., 16.), glyph, Paint::indexed(1));
        frame.over(icon.color_bitmap(), slot);
    }
}

fn pressure_script<A: App>(
    atlas: &Atlas,
    app: A,
    size: (u16, u16),
) -> Option<Script<Driver<A, MetalPresenter>>> {
    with_arena(atlas, size, |_| app)
}

fn with_arena<A: App>(
    atlas: &Atlas,
    (width, height): (u16, u16),
    app: impl FnOnce(&Arena) -> A,
) -> Option<Script<Driver<A, MetalPresenter>>> {
    let Some(device) = MetalRenderer::system_device() else {
        eprintln!("no Metal device");
        return None;
    };
    let blocks = Arc::new(MetalBlocks::new(device.clone()));
    let arena = Arena::new(blocks.clone(), 256);
    let renderer =
        MetalRenderer::new(device.clone(), arena.clone(), blocks, atlas.clone()).unwrap();
    let presenter =
        MetalPresenter::offscreen(device, renderer, usize::from(width), usize::from(height))
            .unwrap();
    let mut script = Script::new(Driver::new(
        app(&arena),
        presenter,
        Arc::new(FixedShaper),
        atlas.clone(),
        arena,
        WindowOptions::default(),
        Theme::dark(&FixedShaper),
    ));
    let window = script.windows()[0];
    script.send(window, resized(f32::from(width), f32::from(height), 1.));
    Some(script)
}

fn check_pressure(atlas: &Atlas, app: Pressure, limit: usize) {
    let Some(mut script) = pressure_script(atlas, app, (960, 800)) else {
        return;
    };
    let window = script.windows()[0];
    let mut attempts = 0;
    while attempts < limit && script.frame(window) {
        assert_eq!(
            script.handler().last_presentation(),
            Some(Presentation::Deferred)
        );
        attempts += 1;
    }
    assert!(
        (1..limit).contains(&attempts),
        "still uploading after {attempts} attempts"
    );
    assert!(!script.frame(window));
    assert!(script.next_timer_delay().is_none());

    // The owner can request a new scene without a driver event or a
    // second request coalescing with the frame.
    let latest = atlas.image(512, 512, &vec![255; 512 * 512 * 4]);
    *script.handler_mut().app_mut() = Pressure::Ready(latest);
    script.host_mut().window(window).unwrap().request_frame();
    for _ in 0..4 {
        assert!(script.frame(window));
    }
    assert_eq!(
        script.handler().last_presentation(),
        Some(Presentation::Submitted)
    );
    assert!(!script.frame(window));
}

#[test]
fn an_unfit_label_cannot_restart_an_upload_forever() {
    check_pressure(&Atlas::with_page_limit(700, 1), Pressure::Label, 16);
}

#[test]
fn appending_a_large_icon_each_paint_cannot_restart_an_upload_forever() {
    for pages in [1, 16] {
        let atlas = Atlas::with_page_limit(512, pages);
        let app = Pressure::Repack(atlas.clone(), vec![255; 512 * 512 * 4]);
        check_pressure(&atlas, app, 16);
    }
}

#[test]
fn alternating_replacement_with_a_quiet_tick_still_parks() {
    let atlas = Atlas::with_page_limit(512, 1);
    let app = Pressure::Alternate(atlas.clone(), vec![255; 512 * 512 * 4], None);
    check_pressure(&atlas, app, 32);
}

struct Cold {
    lines: Vec<String>,
    style: TextStyle,
    icons: Vec<GlyphSlot>,
    floating: bool,
    publish: Option<Box<dyn FnOnce()>>,
    row: Option<TestSurface>,
}

impl App for Cold {
    fn build(&mut self, ui: &mut Ui) {
        if let Some(publish) = self.publish.take() {
            publish();
        }
        let labels = |ui: &mut Ui| {
            for line in &self.lines {
                ui.label(Id::new(line), line, &self.style, false);
            }
        };
        let id = Id::new("labels");
        if self.floating {
            ui.floating(
                id,
                super::Anchor::Point(Point::default()),
                &Style::column(),
                labels,
            );
        } else {
            ui.container(id, &Style::column().grow(), labels);
        }
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        if let Some(surface) = &mut self.row {
            surface.layout_in(cx, VIEW, Duration::ZERO);
            surface.paint(cx.frame());
        }
        let frame = cx.frame();
        let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
        for (i, &glyph) in (0u8..).zip(&self.icons) {
            let rect = Rect::new(f32::from(i) * 16., 128., 16., 16.);
            frame.over(
                Instance::image_glyph(rect, glyph, Paint::indexed(1)).color_bitmap(),
                slot,
            );
        }
    }
}

fn cold_lines(width: u32) -> Vec<String> {
    (0..1280 / width)
        .map(|i| {
            let start = 0x4e00 + width * i;
            (start..start + width).filter_map(char::from_u32).collect()
        })
        .collect()
}

#[test]
fn publishing_a_held_label_during_the_last_retry_keeps_uploading() {
    let atlas = Atlas::with_page_limit(512, 16);
    let app = Cold {
        lines: vec!["kk".into()],
        style: super::text(),
        icons: Vec::new(),
        floating: false,
        publish: None,
        row: None,
    };
    let Some(script) = pressure_script(&atlas, app, (320, 160)) else {
        return;
    };
    let release = super::hold(&atlas, 'k', 40);
    publish_on_last_retry(&atlas, script, move || {
        release();
    });
}

#[test]
fn adopting_a_prepared_row_during_the_last_retry_keeps_uploading() {
    use ev_ui::surface::Pool;

    let atlas = Atlas::with_page_limit(512, 16);
    let mut worker = None;
    let Some(script) = with_arena(&atlas, (400, 160), |arena| {
        let pool = Pool::inline(Arc::new(FixedShaper), atlas.clone(), arena.clone());
        let mut row = TestSurface::new(Arc::new(TextPrepare::new()), &pool);
        let list = rows(1);
        row.set_rows(list.clone(), &everything(&list));
        worker = Some(pool);
        Cold {
            lines: Vec::new(),
            style: super::text(),
            icons: Vec::new(),
            floating: false,
            publish: None,
            row: Some(row),
        }
    }) else {
        return;
    };
    let worker = worker.unwrap();
    publish_on_last_retry(&atlas, script, move || {
        assert_eq!(worker.run_pending(1), 1);
    });
}

fn publish_on_last_retry(
    atlas: &Atlas,
    mut script: Script<Driver<Cold, MetalPresenter>>,
    publish: impl FnOnce() + 'static,
) {
    let window = script.windows()[0];
    let pixels = vec![255; 256 * 512 * 4];
    // Spend the eight restarts on new icons. Then keep the scene fixed.
    for _ in 0..9 {
        let icon = atlas.image(256, 512, &pixels);
        script.handler_mut().app_mut().icons.push(icon);
        assert!(script.frame(window));
        assert_eq!(
            script.handler().last_presentation(),
            Some(Presentation::Deferred)
        );
    }
    // The previous worker ticket has retired before build. No independent
    // wake remains to rescue a mistaken restart at this point.
    script.handler_mut().app_mut().publish = Some(Box::new(publish));
    assert!(script.frame(window));
    assert!(!script.wake_pending());
    assert_eq!(atlas.epoch(), 0);
    for _ in 0..16 {
        if !script.frame(window) {
            break;
        }
    }
    assert_eq!(
        script.handler().last_presentation(),
        Some(Presentation::Submitted)
    );
    assert!(!script.frame(window));
}

#[test]
fn finishing_cold_labels_keeps_the_last_mask_upload_scheduled() {
    for floating in [false, true] {
        let atlas = Atlas::new(256);
        let app = Cold {
            lines: cold_lines(128),
            style: super::text(),
            icons: (0..10)
                .map(|_| atlas.image(256, 256, &vec![255; 256 * 256 * 4]))
                .collect(),
            floating,
            publish: None,
            row: None,
        };
        let Some(mut script) = pressure_script(&atlas, app, (1600, 160)) else {
            return;
        };
        let window = script.windows()[0];
        for attempt in 1..=10 {
            assert!(script.frame(window), "stalled at {attempt}");
            assert_eq!(atlas.epoch(), 0);
            assert_eq!(atlas.submissions().0, 128 * attempt);
            assert_eq!(script.handler().stats().render.atlas_bytes, 256 * 1024);
            assert_eq!(
                script.handler().last_presentation(),
                Some(Presentation::Deferred)
            );
        }
        assert!(script.frame(window), "stranded the completed labels");
        assert_eq!(
            script.handler().last_presentation(),
            Some(Presentation::Submitted)
        );
        assert!(!script.frame(window));
    }
}

#[test]
fn forty_cold_labels_continue_uploading_after_the_last_glyph_is_packed() {
    let atlas = Atlas::default();
    let app = Cold {
        lines: cold_lines(32),
        style: TextStyle {
            size: 50.,
            line_height: 50.,
            ..super::text()
        },
        icons: Vec::new(),
        floating: false,
        publish: None,
        row: None,
    };
    let Some(mut script) = pressure_script(&atlas, app, (2048, 2100)) else {
        return;
    };
    let window = script.windows()[0];
    for attempt in 1..=32 {
        assert!(script.frame(window), "stalled at {attempt}");
        assert_eq!(atlas.epoch(), 0);
        assert_eq!(atlas.submissions().0, 128 * attempt.min(10));
        if script.handler().last_presentation() == Some(Presentation::Submitted) {
            assert!(attempt > 10);
            assert!(!script.frame(window));
            return;
        }
        assert_eq!(
            script.handler().last_presentation(),
            Some(Presentation::Deferred)
        );
    }
    panic!("still uploading after 32 attempts");
}

struct Labels {
    style: TextStyle,
    clipped: bool,
    pixels: Vec<u8>,
}

impl App for Labels {
    fn build(&mut self, ui: &mut Ui) {
        if self.clipped {
            let panel = Style::column().grow().pad(4.5);
            let row = Style::row()
                .size(Sizing::Fixed(42.5), Sizing::Fixed(14.25))
                .clip();
            ui.container(Id::new("panel"), &panel, |ui| {
                ui.container(Id::new("clip"), &row, |ui| {
                    ui.label(Id::new("label"), CLIPPED, &self.style, false);
                });
            });
            ui.capture(1);
            return;
        }
        let panel = Style::column().grow().pad(20.0).gap(6.0);
        ui.container(Id::new("panel"), &panel, |ui| {
            let mut heading = ui.theme().body;
            heading.paint = ui.theme().accent;
            ui.label(Id::new("heading"), "Shared atlas", &heading, false);
            ui.label(Id::new("label"), LABEL, &self.style, false);
        });
        ui.capture(1);
    }

    fn captured(&mut self, _: u64, frame: &Capture) {
        assert_eq!((frame.width, frame.height), (640, 192));
        self.pixels.clone_from(&frame.bgra);
    }
}

fn render(
    shaper: Arc<CoreTextShaper>,
    style: TextStyle,
    atlas: Atlas,
    scale: f32,
    clipped: bool,
) -> Script<Driver<Labels, MetalPresenter>> {
    let device = MetalRenderer::system_device().unwrap();
    let blocks = Arc::new(MetalBlocks::new(device.clone()));
    let arena = Arena::new(blocks.clone(), 4096);
    let renderer =
        MetalRenderer::new(device.clone(), arena.clone(), blocks, atlas.clone()).unwrap();
    let presenter = MetalPresenter::offscreen(device, renderer, 640, 192).unwrap();
    let theme = Theme::dark(&*shaper);
    let app = Labels {
        style,
        clipped,
        pixels: Vec::new(),
    };
    let driver = Driver::new(
        app,
        presenter,
        shaper,
        atlas,
        arena,
        WindowOptions::default(),
        theme,
    );
    let mut script = Script::new(driver);
    let window = script.windows()[0];
    script.send(window, resized(640.0 / scale, 192.0 / scale, scale));
    assert!(script.frame(window));
    assert!(!script.frame(window));
    script
}

#[test]
fn a_worker_completion_matches_a_fresh_coretext_render() {
    if MetalRenderer::system_device().is_none() {
        eprintln!("no Metal device");
        return;
    }
    let shaper = Arc::new(CoreTextShaper::new());
    let style = TextStyle {
        font: shaper.font("system-ui", 500, false),
        size: 20.0,
        line_height: 26.0,
        ..super::text()
    };
    let run = StyleRun {
        len: u32::try_from(LABEL.len()).unwrap(),
        style,
    };
    let layout = shape(&*shaper, LABEL, &[run]);
    let first = &layout.glyphs()[0];
    let key = GlyphKey {
        font: first.font,
        glyph: first.glyph,
        size_q: 160,
        subpixel: 0,
    };
    let reference = render(shaper.clone(), style, Atlas::default(), 2.0, false);
    let expected = &reference.handler().app().pixels;
    assert_eq!(expected.len(), 640 * 192 * 4);
    let atlas = Atlas::default();
    let release = hold_key(atlas.clone(), key, shaper.clone());
    let mut script = render(shaper, style, atlas, 2.0, false);
    let window = script.windows()[0];
    let pending = &script.handler().app().pixels;
    assert_eq!(pending.len(), expected.len());
    assert!(pending.iter().zip(expected).any(|(a, b)| a != b));
    release();
    assert!(script.wake_pending());
    assert!(script.frame(window));
    assert!(!script.frame(window));
    let ready = &script.handler().app().pixels;
    assert_eq!(ready.len(), expected.len());
    assert_eq!(ready.iter().zip(expected).position(|(a, b)| a != b), None);
}

#[test]
fn a_cold_clip_matches_warm_italic_ink_at_fractional_edges() {
    if MetalRenderer::system_device().is_none() {
        eprintln!("no Metal device");
        return;
    }
    let shaper = Arc::new(CoreTextShaper::new());
    let style = TextStyle {
        font: shaper.font("system-ui", 500, true),
        size: 13.75,
        line_height: 16.25,
        ..super::text()
    };
    let run = StyleRun {
        len: u32::try_from(CLIPPED.len()).unwrap(),
        style,
    };
    let layout = shape(&*shaper, CLIPPED, &[run]);
    for (scale, size_q) in [(1.0, 55), (1.5, 83), (2.0, 110)] {
        let warm = Atlas::default();
        let mut bearing = false;
        for g in layout.glyphs() {
            for subpixel in 0..4 {
                let key = GlyphKey {
                    font: g.font,
                    glyph: g.glyph,
                    size_q,
                    subpixel,
                };
                let slot = warm.glyph(key, &mut |bitmap| shaper.rasterize(key, bitmap));
                bearing |= warm.entry(slot).left != 0;
            }
        }
        assert!(bearing);
        let warmed = warm.stats().misses;
        let reference = render(shaper.clone(), style, warm.clone(), scale, true);
        assert_eq!(warm.stats().misses, warmed);
        let cold = Atlas::default();
        let frame = render(shaper.clone(), style, cold.clone(), scale, true);
        let expected = &reference.handler().app().pixels;
        let actual = &frame.handler().app().pixels;
        assert_eq!(actual.len(), 640 * 192 * 4);
        let (pixels, _) = actual.as_chunks::<4>();
        assert!(pixels.iter().any(|p| *p != pixels[0]));
        assert_eq!(actual.len(), expected.len());
        assert_eq!(
            actual.iter().zip(expected).position(|(a, b)| a != b),
            None,
            "{scale}x"
        );
        let last = layout.glyphs().last().unwrap();
        assert!((0..4).all(|subpixel| {
            cold.glyph_if_ready(GlyphKey {
                font: last.font,
                glyph: last.glyph,
                size_q,
                subpixel,
            })
            .is_none()
        }));
    }
}
