//! prove the replacement frame has exactly the pixels of a fresh render.

use std::sync::Arc;

use ev_draw::arena::Arena;
use ev_draw::atlas::{Atlas, GlyphKey};
use ev_draw::metal::{MetalBlocks, MetalRenderer};
use ev_draw::text::{CoreTextShaper, Shaper, StyleRun, TextStyle, shape};
use ev_host::{Script, WindowOptions};
use ev_ui::{App, Capture, Driver, Id, MetalPresenter, Sizing, Style, Theme, Ui};

use super::{hold_key, resized};

const LABEL: &str = "Worker glyph is ready";
const CLIPPED: &str = "jÅfî yJ gpy xyz 0123456789Z";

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
