//! compare visible glyphs and native Metal pixels with full paragraph paint.
//! no window or app event loop is required.

use std::sync::Arc;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::{Atlas, Bitmap, GlyphKey};
use ev_draw::geom::Rect;
use ev_draw::render::NullRenderer;
use ev_draw::text::{FixedShaper, FontId, FontMetrics, LineMetrics, ShapedGlyph, Shaper, StyleRun};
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
    parent_scroll: Option<f32>,
    pixels: Vec<u8>,
}

impl App for Field {
    fn build(&mut self, ui: &mut Ui) {
        let mut field = |ui: &mut Ui| {
            ui.text_field(Id::new("field"), &mut self.state, "", &self.style);
        };
        if let Some(offset) = self.parent_scroll {
            let root = Id::new("root");
            ui.set_scroll_offset(root, offset);
            ui.scroll(root, &crate::Style::column().grow(), field);
        } else {
            field(ui);
        }
        if !self.full && !self.state.selected_text().is_empty() {
            // one descriptor per long paragraph, independent of line
            // count. these fixtures have just one paragraph.
            let (.., lines) = ui.core.texts.parts(ui.core.table.labels[0].slot);
            if lines.lines.len() > crate::text_field::BLOCK_LINES {
                assert_eq!(ui.core.inter.overlay_rects.len(), 1);
            }
        }
        if self.full && !self.state.is_empty() {
            // the old path draws a single chunk and lets the GPU clip it.
            let t = &mut ui.core.table;
            t.units.last_mut().unwrap().kind = UnitKind::Clip;
            let (shaped, lines) = ui.core.texts.parts(t.labels[0].slot);
            let (a, b) = self.state.selection();
            let selection = u32::try_from(a.min(b)).unwrap()..u32::try_from(a.max(b)).unwrap();
            let inter = &mut ui.core.inter;
            let mut rects = Vec::new();
            lines.selection(shaped, selection, &mut rects);
            inter.overlay_rects.clear();
            inter
                .overlay_rects
                .extend(rects.into_iter().map(crate::text_field::FieldRects::One));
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
        parent_scroll: None,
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

/// offsets and bitmap bearings can move ink into a distant clip.
#[derive(Copy, Clone, Debug)]
enum Shifted {
    Horizontal,
    Vertical,
    FarHorizontal,
    FarVertical,
    HorizontalOffsets([f32; 3]),
    Backwards,
    Corner { single: bool, mixed: bool },
    VerticalPair(f32, f32),
    AcrossParagraphs,
    Tall,
    ExtraTall,
    PaintedSpaces,
    OffsetSpace(u32, f32),
}

impl Shaper for Shifted {
    fn font(&self, name: &str, weight: u16, italic: bool) -> FontId {
        FixedShaper.font(name, weight, italic)
    }

    fn metrics(&self, font: FontId) -> FontMetrics {
        FixedShaper.metrics(font)
    }

    #[allow(clippy::cast_precision_loss)] // these fixtures have at most 65,536 clusters
    fn shape(&self, text: &str, runs: &[StyleRun], out: &mut Vec<ShapedGlyph>) {
        FixedShaper.shape(text, runs, out);
        for glyph in out {
            match (self, glyph.cluster) {
                (Self::FarHorizontal, 128) => glyph.x_offset = 48_384.0,
                (Self::FarHorizontal, 8192) => glyph.x_offset = -49_152.0,
                (Self::Corner { single, mixed }, at) => {
                    let step = if *single { 128 } else { 80 };
                    let hit = *mixed && at == 200 * step;
                    if at % step == 0 {
                        if *single {
                            glyph.x_offset = -6.0 * at as f32;
                            glyph.y_offset = if hit { 0.0 } else { 100.0 };
                        } else {
                            glyph.y_offset = -10.0 * (at / 10) as f32;
                            glyph.x_offset = if hit { 0.0 } else { 1000.0 };
                        }
                    } else if *mixed && at % step <= 2 {
                        // these glyphs reach only the opposite axis.
                        if *single {
                            glyph.x_offset = 500_000.0;
                        } else {
                            glyph.y_offset = 500_000.0;
                        }
                    }
                }
                (Self::HorizontalOffsets(offsets), at) => {
                    if let Some(&x) = offsets.get(at as usize % 128) {
                        glyph.x_offset = x;
                    }
                }
                (Self::Backwards, at) => match at % 128 {
                    0 => glyph.x_offset = -500_000.0,
                    1 => glyph.x_offset = 500_000.0,
                    3 => glyph.advance = -1200.0,
                    4 => glyph.advance = 1212.0,
                    _ => {}
                },
                (Self::FarVertical, 100) => glyph.y_offset = 8090.0,
                (Self::FarVertical, 8192) => glyph.y_offset = -8190.0,
                (Self::VerticalPair(y, _), 100) | (Self::VerticalPair(_, y), 101) => {
                    glyph.y_offset = *y;
                }
                (Self::AcrossParagraphs, 390) => glyph.y_offset = -590.0,
                // spaces still hang in layout. rasterize them to make
                // both clipping mistakes and excess work visible.
                (Self::PaintedSpaces | Self::OffsetSpace(..), _)
                    if glyph.glyph == u32::from(' ') =>
                {
                    glyph.glyph = u32::from('s');
                    if let Self::OffsetSpace(at, offset) = *self
                        && glyph.cluster == at
                    {
                        glyph.x_offset = offset;
                    }
                }
                // lines 7 and 16 paint into lines 9 and 12.
                (Self::Vertical, 70) => glyph.y_offset = 20.0,
                (Self::Vertical, 161) => glyph.y_offset = -40.0,
                // distant pens on both sides paint at x = 2400.
                (Self::Horizontal, 0) => glyph.x_offset = 2400.0,
                (Self::Horizontal, 800) => glyph.x_offset = -2400.0,
                // unshifted glyphs on lines 7 and 0 extend to y = 94.
                (Self::Tall, 70) | (Self::ExtraTall, 0) => glyph.glyph = u32::from('b'),
                _ => {}
            }
        }
    }

    fn rasterize(&self, key: GlyphKey, out: &mut Bitmap) {
        FixedShaper.rasterize(key, out);
        if key.glyph == u32::from('b') {
            out.height = if matches!(self, Self::Tall) { 24 } else { 94 };
            out.data.resize(usize::from(out.width * out.height), 255);
        }
    }
}

struct DistantEmoji;

impl Shaper for DistantEmoji {
    fn font(&self, name: &str, weight: u16, italic: bool) -> FontId {
        FixedShaper.font(name, weight, italic)
    }

    fn metrics(&self, font: FontId) -> FontMetrics {
        FixedShaper.metrics(font)
    }

    fn shape(&self, text: &str, runs: &[StyleRun], out: &mut Vec<ShapedGlyph>) {
        FixedShaper.shape(text, runs, out);
        if let Some(first) = out.first_mut() {
            first.x_offset = 5_999_987.5;
        }
    }

    fn glyph_bounds(&self, size_q: u16) -> Rect {
        FixedShaper.glyph_bounds(size_q)
    }

    fn rasterize(&self, key: GlyphKey, out: &mut Bitmap) {
        FixedShaper.rasterize(key, out);
    }
}

/// this rasterizer advertises a bitmap taller than the default allowance.
struct ExtraTall;

impl Shaper for ExtraTall {
    fn font(&self, name: &str, weight: u16, italic: bool) -> FontId {
        FixedShaper.font(name, weight, italic)
    }

    fn metrics(&self, font: FontId) -> FontMetrics {
        FixedShaper.metrics(font)
    }

    fn shape(&self, text: &str, runs: &[StyleRun], out: &mut Vec<ShapedGlyph>) {
        Shifted::ExtraTall.shape(text, runs, out);
    }

    fn glyph_bounds(&self, size_q: u16) -> Rect {
        let mut rect = FixedShaper.glyph_bounds(size_q);
        rect.h = rect.h.max(94.0);
        rect
    }

    fn rasterize(&self, key: GlyphKey, out: &mut Bitmap) {
        Shifted::ExtraTall.rasterize(key, out);
    }
}

/// sparse masks expose the stroke between glyphs. the underline can be
/// far below every bitmap or the bitmap far to the right of its pen.
struct DistantStroke {
    left: i16,
}

impl Shaper for DistantStroke {
    fn font(&self, name: &str, weight: u16, italic: bool) -> FontId {
        FixedShaper.font(name, weight, italic)
    }

    fn metrics(&self, font: FontId) -> FontMetrics {
        FixedShaper.metrics(font)
    }

    fn line_metrics(&self, font: FontId) -> LineMetrics {
        let mut metrics = FixedShaper.line_metrics(font);
        if self.left == 0 {
            metrics.underline_position = 1.5;
        }
        metrics
    }

    fn shape(&self, text: &str, runs: &[StyleRun], out: &mut Vec<ShapedGlyph>) {
        FixedShaper.shape(text, runs, out);
    }

    fn glyph_bounds(&self, _: u16) -> Rect {
        Rect::new(f32::from(self.left), -8.0, 3.0, 10.0)
    }

    fn rasterize(&self, _: GlyphKey, out: &mut Bitmap) {
        out.left = self.left;
        out.top = 8;
        out.width = 3;
        out.height = 10;
        out.data.resize(30, 255);
    }
}

fn painted_field(
    full: bool,
    shaper: Arc<dyn Shaper>,
    text: &str,
    configure: impl FnOnce(&mut TextFieldStyle),
    width: f32,
    scale: f32,
    delta: f32,
) -> (Script<Driver<Field, NullPresenter>>, Atlas) {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 16_384);
    let atlas = Atlas::default();
    let renderer = NullRenderer::new(arena.clone(), heap, atlas.clone());
    let theme = Theme::dark(&*shaper);
    let mut style = TextFieldStyle::from_theme(&theme);
    style.border = None;
    configure(&mut style);
    let mut state = TextFieldState::new();
    state.set_text(text);
    state.select(0, 0);
    let app = Field {
        state,
        style,
        full,
        parent_scroll: None,
        pixels: Vec::new(),
    };
    let driver = Driver::new(
        app,
        NullPresenter(renderer),
        shaper,
        atlas.clone(),
        arena,
        WindowOptions::default(),
        theme,
    );
    let mut script = Script::new(driver);
    let window = script.windows()[0];
    for event in [
        events::resized(width, 100.0, scale),
        events::scroll(12.0, 8.0, 0.0, delta),
    ] {
        script.send(window, event);
        while script.frame(window) {}
    }
    (script, atlas)
}

fn shifted_glyphs(full: bool, shifted: Shifted) -> Vec<Rect> {
    let single = matches!(shifted, Shifted::Horizontal);
    let (script, _) = painted_field(
        full,
        match shifted {
            Shifted::ExtraTall => Arc::new(ExtraTall),
            _ => Arc::new(shifted),
        },
        &"a".repeat(1024),
        |style| {
            style.text.size = 10.0;
            style.text.line_height = 10.0;
            style.padding = Edges::default();
            style.max_lines = 4;
            style.single_line = single;
        },
        60.0,
        1.0,
        if single { -2400.0 } else { -90.0 },
    );
    visible_glyphs(&script)
}

fn visible_glyphs(script: &Script<Driver<Field, NullPresenter>>) -> Vec<Rect> {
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
fn horizontal_clips_with_zero_width_glyphs_match_full_paint() {
    let text = "ab\u{200b}c\t ".repeat(800);
    for delta in [0.0, -1300.0, -10_000.0, -100_000.0] {
        let clipped = |full| {
            let (script, _) = painted_field(
                full,
                Arc::new(FixedShaper),
                &text,
                |style| {
                    style.single_line = true;
                    style.padding = Edges::all(4.5);
                    style.text.size = 13.7;
                },
                300.0,
                1.0,
                delta,
            );
            if !full {
                assert!(script.handler().stats().render.instances < 1024);
            }
            visible_glyphs(&script)
        };
        let expected = clipped(true);
        assert!(expected.len() >= 10);
        assert_eq!(clipped(false), expected, "scroll delta {delta}");
    }
}

#[test]
fn hanging_spaces_in_wrapped_lines_paint_only_near_the_viewport() {
    for (prefix, tail, shaper, count) in [
        (12, 4096, Shifted::PaintedSpaces, 20),
        (82, 4096, Shifted::PaintedSpaces, 40),
        (12, 4096, Shifted::OffsetSpace(900, -5340.0), 21),
        (12, 65_536, Shifted::OffsetSpace(65_547, -393_222.0), 21),
        (82, 65_536, Shifted::OffsetSpace(65_617, -393_222.0), 41),
    ] {
        let text = "a".repeat(prefix) + &" ".repeat(tail);
        let paint = |full| {
            let (script, _) = painted_field(
                full,
                Arc::new(shaper),
                &text,
                |style| {
                    style.text.size = 10.0;
                    style.text.line_height = 10.0;
                    style.padding = Edges::default();
                    style.max_lines = 4;
                },
                60.0,
                1.0,
                -1e6,
            );
            if !full {
                let instances = script.handler().stats().render.instances;
                assert!(
                    instances < 512,
                    "{prefix} leading letters, {tail} spaces, {instances} instances"
                );
            }
            visible_glyphs(&script)
        };
        let expected = paint(true);
        assert_eq!(expected.len(), count);
        assert_eq!(paint(false), expected);
    }
}

#[test]
fn a_wider_viewport_exposes_more_of_the_same_hanging_line() {
    let (mut script, _) = painted_field(
        false,
        Arc::new(Shifted::PaintedSpaces),
        &" ".repeat(4096),
        |style| {
            style.text.size = 10.0;
            style.text.line_height = 10.0;
            style.padding = Edges::default();
        },
        60.0,
        1.0,
        0.0,
    );
    let window = script.windows()[0];
    for (width, count) in [(60.0, 10), (1800.0, 300), (60.0, 10)] {
        script.send(window, events::resized(width, 100.0, 1.0));
        while script.frame(window) {}
        assert_eq!(visible_glyphs(&script).len(), count);
        assert!(script.handler().stats().render.instances < 512);
    }
}

#[test]
fn offset_glyphs_match_full_paint() {
    for (shifted, count) in [
        (Shifted::Horizontal, 12),
        (Shifted::Vertical, 42),
        (Shifted::Tall, 41),
        (Shifted::ExtraTall, 41),
    ] {
        let expected = shifted_glyphs(true, shifted);
        assert_eq!(expected.len(), count);
        let actual = shifted_glyphs(false, shifted);
        assert_eq!(actual.len(), expected.len(), "{shifted:?}");
        assert_eq!(actual, expected);
    }
}

#[test]
fn a_glyph_can_reach_the_clip_from_an_offscreen_paragraph() {
    let text = "a".repeat(200) + "\n" + &"a".repeat(400);
    let paint = |full| {
        let (script, _) = painted_field(
            full,
            Arc::new(Shifted::AcrossParagraphs),
            &text,
            |style| {
                style.text.size = 10.0;
                style.text.line_height = 10.0;
                style.padding = Edges::default();
                style.max_lines = 64;
            },
            60.0,
            1.0,
            0.0,
        );
        visible_glyphs(&script)
    };
    let expected = paint(true);
    assert_eq!(expected.len(), 101);
    assert_eq!(paint(false), expected);
}

#[test]
fn fractional_parent_scroll_matches_full_field_paint() {
    let text = "a".repeat(6400);
    for scale in [1.25, 1.5, 1.75] {
        let paint = |full| {
            let (mut script, _) = painted_field(
                full,
                Arc::new(FixedShaper),
                &text,
                |style| {
                    style.text.size = 13.0;
                    style.text.line_height = 18.0;
                    style.padding = Edges::all(4.0);
                    style.max_lines = 512;
                },
                300.0,
                scale,
                0.0,
            );
            let window = script.windows()[0];
            [
                (0., 4096.),
                (187., 301.),
                (1191., 149.),
                (6., 233.),
                (0., 4096.),
            ]
            .map(|(offset, height)| {
                script.handler_mut().app_mut().parent_scroll = Some(offset);
                script.send(window, events::resized(300.0, height, scale));
                while script.frame(window) {}
                visible_glyphs(&script)
            })
        };
        for (a, b) in paint(false).iter().zip(paint(true)) {
            assert!(a.len() > 100);
            assert_eq!(a.len(), b.len(), "scale {scale}");
            for (i, (l, r)) in a.iter().zip(&b).enumerate() {
                assert_eq!(l, r, "scale {scale}, glyph {i}");
            }
        }
    }
}

#[test]
fn a_tall_field_skips_gaps_between_displaced_glyphs() {
    let text = vec!["a".repeat(384); 64].join("\n");
    for (shaper, bound) in [
        (Shifted::FarVertical, 5),
        (Shifted::VerticalPair(-8190.0, 0.0), 5),
        (Shifted::VerticalPair(8090.0, -8190.0), 5),
        (Shifted::VerticalPair(8090.0, 14.0), 5),
        // one displaced glyph per paragraph can reach the window
        // from another four blocks fifty paragraphs away.
        (Shifted::VerticalPair(5600.0, -5600.0), 9),
    ] {
        let paint = |full| {
            let (mut script, _) = painted_field(
                full,
                Arc::new(shaper),
                &text,
                |style| {
                    style.text.size = 10.0;
                    style.text.line_height = 14.0;
                    style.padding = Edges::all(4.0);
                    style.max_lines = 2048;
                },
                300.0,
                1.0,
                0.0,
            );
            let window = script.windows()[0];
            [0.0, 1e6, 3377.0, 0.0].map(|offset| {
                script.handler_mut().app_mut().parent_scroll = Some(offset);
                script.send(window, events::resized(300.0, 400.0, 1.0));
                while script.frame(window) {}
                if !full {
                    let sent = script.handler().stats().render.instances;
                    assert!(
                        sent <= bound * 384 + 1,
                        "{shaper:?} at {offset} sent {sent}"
                    );
                }
                visible_glyphs(&script)
            })
        };
        let expected = paint(true);
        assert!(expected.iter().all(|frame| frame.len() >= 1384));
        assert_eq!(paint(false), expected);
    }
}

fn check_distinct_groups(single: bool) {
    let paint = |full| {
        let (mut script, _) = painted_field(
            full,
            Arc::new(if single {
                Shifted::FarHorizontal
            } else {
                Shifted::FarVertical
            }),
            &"a".repeat(8193),
            |style| {
                style.text.size = 10.0;
                style.text.line_height = 10.0;
                style.text.underline = true;
                style.padding = Edges::default();
                style.max_lines = 4;
                style.single_line = single;
            },
            60.0,
            1.0,
            0.0,
        );
        let window = script.windows()[0];
        let mut frames = Vec::new();
        for delta in [0.0, -1.0, -2130.0, -1e6, 1e6] {
            script.send(window, events::scroll(12.0, 8.0, 0.0, delta));
            while script.frame(window) {}
            if !full {
                let instances = script.handler().stats().render.instances;
                assert!(instances <= 1024, "{instances} instances at delta {delta}");
            }
            frames.push((visible_glyphs(&script), visible_rules(&script)));
        }
        frames
    };
    let expected = paint(true);
    assert_eq!(expected[0].0.len(), if single { 11 } else { 41 });
    assert_eq!(expected[0].1.len(), if single { 1 } else { 4 });
    assert_eq!(paint(false), expected);
}

#[test]
fn a_far_horizontal_offset_skips_the_gap_between_groups() {
    check_distinct_groups(true);
}

#[test]
fn a_long_line_skips_gaps_between_displaced_glyphs() {
    let text = "a".repeat(65_536);
    let offsets = Shifted::HorizontalOffsets;
    for (shaper, underline, visible) in [
        (offsets([-500_000.0, 500_000.0, 0.0]), false, 48),
        (offsets([-500_000.0, 500_000.0, -196_608.0]), true, 48),
        (offsets([-500_000.0, -12.0, 0.0]), true, 48),
        (offsets([-196_608.0, 196_608.0, 0.0]), true, 49),
        (Shifted::Backwards, true, 47),
    ] {
        let paint = |full| {
            let (mut script, _) = painted_field(
                full,
                Arc::new(shaper),
                &text,
                |style| {
                    style.fill = None;
                    style.single_line = true;
                    style.padding = Edges::default();
                    style.text.size = 10.0;
                    style.text.line_height = 10.0;
                    style.text.underline = underline;
                },
                300.0,
                1.0,
                0.0,
            );
            let window = script.windows()[0];
            [0.0, -195_415.0, -1200.0, -1e6, 1e6].map(|delta| {
                script.send(window, events::scroll(12.0, 8.0, delta, 0.0));
                while script.frame(window) {}
                if !full {
                    let sent = script.handler().stats().render.instances;
                    assert!(sent < 1024, "{shaper:?} at {delta} sent {sent}");
                }
                (visible_glyphs(&script), visible_rules(&script))
            })
        };
        let expected = paint(true);
        assert_eq!(expected[0].0.len(), visible, "{shaper:?}");
        assert_eq!(expected[0].1.len(), usize::from(underline));
        assert_eq!(paint(false), expected, "{shaper:?}");
    }
}

#[test]
fn the_same_displaced_glyph_must_reach_both_axes() {
    let text = "a".repeat(65_536);
    for (single, mixed, visible) in [
        (true, false, 49),
        (true, true, 48),
        (false, false, 39),
        (false, true, 38),
    ] {
        let paint = |full| {
            let (mut script, _) = painted_field(
                full,
                Arc::new(Shifted::Corner { single, mixed }),
                &text,
                |style| {
                    style.fill = None;
                    style.single_line = single;
                    style.max_lines = 4;
                    style.padding = Edges::default();
                    style.text.size = 10.0;
                    style.text.line_height = 10.0;
                    style.text.underline = mixed;
                },
                if single { 300.0 } else { 60.0 },
                if mixed { 1.5 } else { 1.0 },
                0.0,
            );
            let window = script.windows()[0];
            let mut paint = 0;
            [0.0, -1.0, -3090.0, 1e6].map(|delta| {
                // force fresh full paint. ordinary label hashes round
                // away fractional origin changes below 1/64 px.
                if full {
                    paint += 1;
                    script.handler_mut().app_mut().style.text.paint =
                        ev_draw::color::Paint::indexed(paint);
                }
                script.send(window, events::scroll(12.0, 8.0, 0.0, delta));
                while script.frame(window) {}
                if !full {
                    let sent = script.handler().stats().render.instances;
                    assert!(sent < 1024, "single {single} mixed {mixed} sent {sent}");
                }
                (visible_glyphs(&script), visible_rules(&script))
            })
        };
        let expected = paint(true);
        assert_eq!(expected[0].0.len(), visible);
        assert_eq!(paint(false), expected);
    }
}

#[test]
fn a_displaced_emoji_can_enter_the_clip_after_slot_snapping() {
    let text = "\u{1f642}".to_string() + &"x".repeat(1_048_576);
    let edge = |full| {
        let (script, _) = painted_field(
            full,
            Arc::new(DistantEmoji),
            &text,
            |style| {
                style.single_line = true;
                style.text.size = 10.0;
                style.text.line_height = 10.0;
                style.padding = Edges::all(2.0);
            },
            300.0,
            1.5,
            -6_000_000.0,
        );
        if !full {
            assert!(script.handler().stats().render.instances < 1024);
        }
        script
            .handler()
            .presenter()
            .0
            .resolved()
            .find_map(|(glyph, slot)| {
                let r = glyph.rect();
                glyph.is_color_bitmap().then_some(
                    (r.x * 1.5 + 0.5).floor()
                        + (slot.offset[0] * 1.5 + 0.5).floor()
                        + (r.w * 1.5 + 0.5).floor(),
                )
            })
    };
    let expected = edge(true);
    assert_eq!(expected, Some(4.0)); // one column inside the clip at x = 3
    assert_eq!(edge(false), expected);
}

#[test]
fn a_deep_clip_preserves_the_original_decoration_extents() {
    use ev_draw::color::Paint;

    let text = "x".repeat(65_535) + " ";
    let quads = |full| {
        let (script, _) = painted_field(
            full,
            Arc::new(FixedShaper),
            &text,
            |style| {
                style.single_line = true;
                style.padding = Edges::default();
                style.text.size = 14.0;
                style.text.line_height = 18.0;
                style.text.paint = Paint::indexed(99);
                style.text.background = Some(Paint::indexed(98));
                style.text.underline = true;
                style.text.strike = true;
            },
            300.0,
            1.5,
            -1e9,
        );
        if !full {
            assert!(script.handler().stats().render.instances < 1024);
        }
        script
            .handler()
            .presenter()
            .0
            .resolved()
            .filter_map(|(instance, _)| {
                let paint = instance.fill_paint();
                (instance.glyph_slot().is_none()
                    && (paint == Paint::indexed(99) || paint == Paint::indexed(98)))
                .then_some(instance.rect())
            })
            .collect::<Vec<_>>()
    };
    // at 1.5x scaling a cropped origin and width separately used to
    // change the right edge from 434.5 to 434.4375 device pixels.
    let expected = quads(true);
    assert_eq!(expected.len(), 3);
    assert_eq!(quads(false), expected);
}

#[test]
fn a_shifted_color_glyph_stays_below_the_underline_and_strike() {
    let text = "a".repeat(8192) + "\u{1f642}";
    let order = |full| {
        let (script, _) = painted_field(
            full,
            Arc::new(Shifted::FarHorizontal),
            &text,
            |style| {
                style.text.size = 10.0;
                style.text.line_height = 10.0;
                style.text.underline = true;
                style.text.strike = true;
                style.padding = Edges::default();
                style.single_line = true;
            },
            60.0,
            1.0,
            0.0,
        );
        script
            .handler()
            .presenter()
            .0
            .resolved()
            .filter_map(|(instance, slot)| {
                let [x, y, w, h] = slot.clip;
                let rect = instance
                    .rect()
                    .translate(slot.offset[0], slot.offset[1])
                    .intersect(Rect::new(x, y, w, h));
                (!rect.is_empty()
                    && (instance.is_color_bitmap()
                        || (instance.glyph_slot().is_none() && rect.h <= 1.0)))
                    .then_some((instance.is_color_bitmap(), rect))
            })
            .collect::<Vec<_>>()
    };
    let expected = order(true);
    assert_eq!(expected.len(), 3);
    assert!(expected[0].0);
    assert_eq!(order(false), expected);
}

#[test]
fn a_far_vertical_offset_skips_the_gap_between_blocks() {
    check_distinct_groups(false);
}

fn visible_strokes(full: bool, single: bool, marked: bool) -> Vec<Rect> {
    let (mut script, _) = painted_field(
        full,
        Arc::new(DistantStroke {
            left: if single { 2000 } else { 0 },
        }),
        &"a".repeat(1024),
        |style| {
            style.text.size = 10.0;
            style.text.line_height = 10.0;
            style.text.underline = !marked;
            style.padding = Edges::default();
            style.max_lines = 4;
            style.single_line = single;
        },
        60.0,
        1.0,
        if single { -2400.0 } else { -90.0 },
    );
    if marked {
        let window = script.windows()[0];
        for event in [
            events::pointer_down(2.0, 5.0),
            events::pointer_up(2.0, 5.0),
            events::compose("aaaaaaaaaa", (0, 0), Some((70, 80))),
            events::scroll(12.0, 8.0, 0.0, 1e6),
            events::scroll(12.0, 8.0, 0.0, -90.0),
        ] {
            script.send(window, event);
            while script.frame(window) {}
        }
        assert_eq!(script.handler().app().state.composition(), Some((70, 80)));
    }
    visible_rules(&script)
}

fn visible_rules(script: &Script<Driver<Field, NullPresenter>>) -> Vec<Rect> {
    script
        .handler()
        .presenter()
        .0
        .resolved()
        .filter_map(|(instance, slot)| {
            let [x, y, w, h] = slot.clip;
            let rect = instance
                .rect()
                .translate(slot.offset[0], slot.offset[1])
                .intersect(Rect::new(x, y, w, h));
            (instance.glyph_slot().is_none() && (rect.h - 1.0).abs() < f32::EPSILON && rect.w > 1.0)
                .then_some(rect)
        })
        .collect()
}

#[test]
fn a_distant_underline_crossing_the_clip_matches_full_paint() {
    let expected = visible_strokes(true, false, false);
    assert_eq!(expected[0], Rect::new(0.0, 3.0, 60.0, 1.0));
    assert_eq!(visible_strokes(false, false, false), expected);
}

#[test]
fn a_distant_marked_underline_matches_full_paint() {
    let expected = visible_strokes(true, false, true);
    assert_eq!(expected, [Rect::new(0.0, 3.0, 60.0, 1.0)]);
    assert_eq!(visible_strokes(false, false, true), expected);
}

#[test]
fn horizontal_clipping_includes_the_stroke_under_distant_glyphs() {
    let expected = visible_strokes(true, true, false);
    assert_eq!(expected, [Rect::new(0.0, 9.0, 60.0, 1.0)]);
    assert_eq!(visible_strokes(false, true, false), expected);
}

#[test]
fn a_deep_horizontal_clip_preserves_the_full_paint_pen_origin() {
    use ev_draw::atlas::ReadyGlyph;

    // both cancellation in the local origin and adding it only after
    // accumulating advances can move b over a subpixel boundary.
    for (scale, pad, size, size_q, delta, at, expected) in [
        (1.0, 4.5, 11.2, 45, -34_500.0, 5147, (93.0, 0)),
        (1.5, 5.0, 14.0, 84, -34_000.0, 4078, (260.0, 3)),
    ] {
        let mut text = "a".repeat(5300);
        text.replace_range(at..=at, "b");
        let marker = |full| {
            let (script, atlas) = painted_field(
                full,
                Arc::new(FixedShaper),
                &text,
                |style| {
                    style.single_line = true;
                    style.padding = Edges::all(pad);
                    style.text.font = FontId(0);
                    style.text.size = size;
                },
                300.0,
                scale,
                delta,
            );
            let (slot, phase) = (0..4)
                .find_map(|subpixel| {
                    let key = GlyphKey {
                        font: FontId(0),
                        glyph: u32::from('b'),
                        size_q,
                        subpixel,
                    };
                    match atlas.glyph_if_ready(key)? {
                        ReadyGlyph::Slot(slot, _) => Some((slot, subpixel)),
                        ReadyGlyph::Unplaceable => None,
                    }
                })
                .unwrap();
            let x = script
                .handler()
                .presenter()
                .0
                .resolved()
                .find_map(|(instance, transform)| {
                    (instance.glyph_slot() == Some(slot))
                        .then(|| instance.rect().x + transform.offset[0])
                })
                .unwrap();
            (x, phase)
        };
        assert_eq!(marker(true), expected);
        assert_eq!(marker(false), expected);
    }
}

#[cfg(target_os = "macos")]
#[test]
fn coretext_swashes_can_enter_the_clip_from_another_block() {
    use ev_draw::text::CoreTextShaper;

    let shaper = Arc::new(CoreTextShaper::new());
    let font = shaper.font("Zapfino", 400, false);
    let text = "q".repeat(24) + "ĥ" + &"q".repeat(12);
    for (line_height, max_lines, height) in [(50.0, 7, 346.0), (12.0, 2, 100.0)] {
        let paint = |full| {
            let (mut script, _) = painted_field(
                full,
                shaper.clone(),
                &text,
                |style| {
                    style.padding = Edges::default();
                    style.text.font = font;
                    style.text.size = 40.0;
                    style.text.line_height = line_height;
                    style.max_lines = max_lines;
                },
                100.0,
                1.0,
                0.0,
            );
            let window = script.windows()[0];
            script.send(window, events::resized(100.0, height, 1.0));
            while script.frame(window) {}
            visible_glyphs(&script)
        };
        let expected = paint(true);
        assert_ne!(expected.len(), 0);
        let actual = paint(false);
        assert_eq!(actual.len(), expected.len(), "line height {line_height}");
        assert_eq!(actual, expected);
    }
}
