//! compare visible glyphs and native Metal pixels with full paragraph paint.
//! no window or app event loop is required.

use std::sync::Arc;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::{Atlas, Bitmap, GlyphKey};
use ev_draw::geom::Rect;
use ev_draw::render::NullRenderer;
use ev_draw::text::{FixedShaper, FontId, FontMetrics, ShapedGlyph, Shaper, StyleRun};
use ev_host::{Script, WindowOptions};

use crate::node::UnitKind;
use crate::{
    App, Capture, Driver, Edges, Id, NullPresenter, PaintCx, TextFieldState, TextFieldStyle, Theme,
    Ui,
};

#[allow(dead_code)]
#[path = "../../tests/ui/common/events.rs"]
mod events;

struct Field {
    state: TextFieldState,
    style: TextFieldStyle,
    full: bool,
    pixels: Vec<u8>,
}

impl App for Field {
    fn build(&mut self, ui: &mut Ui) {
        ui.text_field(Id::new("field"), &mut self.state, "", &self.style);
        if self.full && !self.state.is_empty() {
            // the old path draws a single chunk and lets the GPU clip it.
            let t = &mut ui.core.table;
            t.units.last_mut().unwrap().kind = UnitKind::Clip;
            let (shaped, lines) = ui.core.texts.parts(t.labels[0].slot);
            let (a, b) = self.state.selection();
            let selection = u32::try_from(a.min(b)).unwrap()..u32::try_from(a.max(b)).unwrap();
            let inter = &mut ui.core.inter;
            lines.selection(shaped, selection, &mut inter.overlay_rects);
            inter.overlays[0].rects = 0..u32::try_from(inter.overlay_rects.len()).unwrap();
        }
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        cx.capture(1);
    }

    fn captured(&mut self, _: u64, capture: &Capture) {
        self.pixels.clone_from(&capture.bgra);
    }
}

#[cfg(target_os = "macos")]
fn render(full: bool, single: bool, line_height: f32, pad: Option<f32>) -> Vec<Vec<u8>> {
    use crate::MetalPresenter;
    use ev_draw::metal::{MetalBlocks, MetalRenderer};
    use ev_draw::text::CoreTextShaper;
    use ev_host::Modifiers;

    let device = MetalRenderer::system_device().unwrap();
    let blocks = Arc::new(MetalBlocks::new(device.clone()));
    let arena = Arena::new(blocks.clone(), 1 << 16);
    let atlas = Atlas::default();
    let shaper = Arc::new(CoreTextShaper::new());
    let renderer =
        MetalRenderer::new(device.clone(), arena.clone(), blocks, atlas.clone()).unwrap();
    let presenter = MetalPresenter::offscreen(device, renderer, 600, 400).unwrap();
    let theme = Theme::dark(&*shaper);
    let mut style = TextFieldStyle::from_theme(&theme);
    style.min_lines = 4;
    style.max_lines = 4;
    if single {
        style = style.single_line();
    }
    if let Some(px) = pad {
        style.padding = Edges::all(px);
        style.text.size = 13.7;
    }
    style.text.line_height = line_height;
    style.text.underline = true;
    style.text.strike = true;
    style.text.background = Some(theme.background);
    let app = Field {
        state: TextFieldState::new(),
        style,
        full,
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
    let text = "glyphs gjpq e\u{301} 日本語 office \u{1f642} wrapped ".repeat(180);
    let mut frames = Vec::new();
    for event in [
        events::resized(300.0, 200.0, 1.0),
        events::pointer_down(14.0, 12.0),
        events::pointer_up(14.0, 12.0),
        events::text_commit(&text),
        events::scroll(40.0, 14.0, 0.0, 137.5),
        events::pointer_down(84.0, 14.0),
        events::pointer_up(84.0, 14.0),
        events::text_commit("x"),
        events::key_char('a', Modifiers::META),
        events::scroll(40.0, 14.0, 0.0, 99.5),
        events::resized(253.0, 200.0, 1.5),
        events::resized(253.0, 200.0, 2.0),
        events::scroll(40.0, 14.0, 0.0, 1200.25),
        events::scroll(40.0, 14.0, 0.0, -88.5),
        events::scroll(40.0, 14.0, 0.0, 1e6),
        events::scroll(40.0, 14.0, 0.0, -9.0 * line_height),
        events::scroll(40.0, 14.0, 0.0, 1e6),
    ] {
        script.send(window, event);
        let mut n = 0;
        while script.frame(window) {
            n += 1;
            assert!(n < 8, "failed to settle at line height {line_height}");
            let app = script.handler_mut().app_mut();
            let pixels = std::mem::take(&mut app.pixels);
            assert_ne!(pixels.len(), 0);
            frames.push(pixels);
        }
    }
    let app = script.handler_mut().app_mut();
    assert_eq!(app.state.text().len(), text.len() + 1);
    assert_eq!(app.state.selected_text().len(), text.len() + 1);
    assert!(app.state.scroll_offset() < f32::EPSILON);
    frames
}

#[cfg(target_os = "macos")]
#[test]
fn field_blocks_match_full_paint_on_metal() {
    if ev_draw::metal::MetalRenderer::system_device().is_none() {
        eprintln!("no Metal device");
        return;
    }
    for (single, height, pad) in [
        (false, 12.5, None),
        (true, 12.5, None),
        (false, 3.0, None),
        (true, 12.5, Some(4.5)),
        (true, 12.5, Some(13.0 / 3.0)),
    ] {
        let expected = render(true, single, height, pad);
        let actual = render(false, single, height, pad);
        assert_eq!(actual.len(), expected.len());
        for (index, (a, b)) in actual.iter().zip(expected).enumerate() {
            assert_eq!(a.len(), b.len());
            let difference = a.iter().zip(&b).position(|(left, right)| left != right);
            assert_eq!(
                difference, None,
                "first differing byte on frame {index}, single {single}, height {height}, pad {pad:?}"
            );
        }
    }
}

/// offsets can move ink across the clip even when its line or pen is far away.
struct Shifted {
    single: bool,
}

impl Shaper for Shifted {
    fn font(&self, name: &str, weight: u16, italic: bool) -> FontId {
        FixedShaper.font(name, weight, italic)
    }

    fn metrics(&self, font: FontId) -> FontMetrics {
        FixedShaper.metrics(font)
    }

    fn shape(&self, text: &str, runs: &[StyleRun], out: &mut Vec<ShapedGlyph>) {
        FixedShaper.shape(text, runs, out);
        for glyph in out {
            match (self.single, glyph.cluster) {
                // lines 7 and 16 paint into lines 9 and 12.
                (false, 70) => glyph.y_offset = 20.0,
                (false, 161) => glyph.y_offset = -40.0,
                // distant pens on both sides paint at x = 2400.
                (true, 0) => glyph.x_offset = 2400.0,
                (true, 800) => glyph.x_offset = -2400.0,
                _ => {}
            }
        }
    }

    fn rasterize(&self, key: GlyphKey, out: &mut Bitmap) {
        FixedShaper.rasterize(key, out);
    }
}

fn shifted_glyphs(full: bool, single: bool) -> Vec<Rect> {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 4096);
    let atlas = Atlas::default();
    let shaper = Arc::new(Shifted { single });
    let renderer = NullRenderer::new(arena.clone(), heap, atlas.clone());
    let theme = Theme::dark(&*shaper);
    let mut style = TextFieldStyle::from_theme(&theme);
    style.text.size = 10.0;
    style.text.line_height = 10.0;
    style.padding = Edges::default();
    style.border = None;
    style.max_lines = 4;
    style.single_line = single;
    let mut state = TextFieldState::new();
    state.set_text(&"a".repeat(1024));
    state.select(0, 0);
    let app = Field {
        state,
        style,
        full,
        pixels: Vec::new(),
    };
    let driver = Driver::new(
        app,
        NullPresenter(renderer),
        shaper,
        atlas,
        arena,
        WindowOptions::default(),
        theme,
    );
    let mut script = Script::new(driver);
    let window = script.windows()[0];
    let delta = if single { -2400.0 } else { -90.0 };
    for event in [
        events::resized(60.0, 100.0, 1.0),
        events::scroll(5.0, 5.0, 0.0, delta),
    ] {
        script.send(window, event);
        while script.frame(window) {}
    }
    script
        .handler()
        .presenter()
        .0
        .resolved()
        .filter_map(|(instance, slot)| {
            instance.glyph_slot()?;
            let [x, y, w, h] = slot.clip;
            let rect = instance
                .rect()
                .translate(slot.offset[0], slot.offset[1])
                .intersect(Rect::new(x, y, w, h));
            (!rect.is_empty()).then_some(rect)
        })
        .collect()
}

#[test]
fn offset_glyphs_match_full_paint() {
    for single in [true, false] {
        let expected = shifted_glyphs(true, single);
        assert_eq!(expected.len(), if single { 12 } else { 42 });
        let actual = shifted_glyphs(false, single);
        assert_eq!(actual.len(), expected.len(), "single {single}");
        assert_eq!(actual, expected);
    }
}
