//! prove the replacement frame has exactly the pixels of a fresh render.

use std::sync::Arc;

use ev_draw::arena::Arena;
use ev_draw::atlas::{Atlas, GlyphKey};
use ev_draw::metal::{MetalBlocks, MetalRenderer};
use ev_draw::text::{CoreTextShaper, Shaper, StyleRun, TextStyle, shape};
use ev_host::{Script, WindowOptions};
use ev_ui::{App, Capture, Driver, Id, MetalPresenter, Style, Theme, Ui};

use super::{hold_key, resized};

const LABEL: &str = "Worker glyph is ready";

struct Labels {
    style: TextStyle,
    pixels: Vec<u8>,
}

impl App for Labels {
    fn build(&mut self, ui: &mut Ui) {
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
    script.send(window, resized(320.0, 96.0, 2.0));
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
    let reference = render(shaper.clone(), style, Atlas::default());
    let expected = &reference.handler().app().pixels;
    assert_eq!(expected.len(), 640 * 192 * 4);
    let atlas = Atlas::default();
    let release = hold_key(atlas.clone(), key, shaper.clone());
    let mut script = render(shaper, style, atlas);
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
