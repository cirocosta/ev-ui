use ev_ui::draw::{
    arena::Arena,
    atlas::{Atlas, GlyphSlot},
    color::{Paint, Rgba},
    frame::Slot,
    geom::{Point, Rect},
    instance::Instance,
    metal::{MetalBlocks, MetalRenderer},
    text::{FixedShaper, FontId, TextStyle},
};
use ev_ui::host::{Command, Script, WindowOptions};
use ev_ui::{
    App, Capture, Driver, Id, MetalPresenter, PaintCx, Presentation, Presenter, Theme, Ui,
    selection_measure,
};
use std::sync::Arc;

struct Scene {
    icon: GlyphSlot,
    stripes: Vec<GlyphSlot>,
    text: String,
    reverse: bool,
    request: Option<u64>,
    captured: Vec<u64>,
}
impl App for Scene {
    fn build(&mut self, ui: &mut Ui) {
        if !self.text.is_empty() {
            let style = TextStyle {
                font: FontId(0),
                size: 10.,
                line_height: 12.,
                paint: Paint::Literal(Rgba::hex(0xffffffff)),
                underline: false,
                strike: false,
                background: None,
            };
            ui.label(Id::new("cold"), &self.text, &style, false);
        }
        if let Some(tag) = self.request.take() {
            ui.capture(tag)
        }
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        let frame = cx.frame();
        let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.));
        let mut draw = |x: f32, width, glyph| {
            frame.over(
                Instance::image_glyph(Rect::new(x, 16., width, 8.), glyph, Paint::indexed(1))
                    .color_bitmap(),
                slot,
            )
        };
        if self.text.is_empty() {
            draw(0., 8., self.icon)
        } else {
            for (i, &glyph) in (0u8..).zip(&self.stripes) {
                draw(f32::from(if self.reverse { 7 - i } else { i }), 1., glyph);
            }
        }
    }

    fn captured(&mut self, tag: u64, frame: &Capture) {
        assert_eq!((frame.width, frame.height), (8000, 48));
        let row: Vec<_> = (0..8u8)
            .rev()
            .flat_map(|i| [0, 0, 32 + i, 255].repeat(2))
            .collect();
        for row_bytes in frame.bgra.chunks_exact(8000 * 4).skip(32) {
            assert_eq!(&row_bytes[..64], row.as_slice());
        }
        for pixel in frame
            .bgra
            .chunks_exact(8000 * 4)
            .nth(10)
            .unwrap()
            .chunks_exact(4)
            .take(24 * 321)
        {
            assert_eq!(pixel, &[255, 255, 255, 255]);
        }
        self.captured.push(tag);
    }
}

#[test]
fn cold_label_and_eight_color_pages_finish_without_extra_input() {
    let atlas = Atlas::new(256);
    let device = MetalRenderer::system_device().unwrap();
    let blocks = Arc::new(MetalBlocks::new(device.clone()));
    let arena = Arena::new(blocks.clone(), 4096);
    let renderer =
        MetalRenderer::new(device.clone(), arena.clone(), blocks, atlas.clone()).unwrap();
    let presenter = MetalPresenter::offscreen(device, renderer, 8000, 48).unwrap();
    let stripes = (0..8u8)
        .map(|i| atlas.image(256, 256, &[32 + i, 0, 0, 255].repeat(256 * 256)))
        .collect();
    let icon = atlas.image(16, 16, &[0, 0, 255, 255].repeat(16 * 16));
    let options = WindowOptions {
        size: (4000., 24.),
        ..WindowOptions::default()
    };
    let app = Scene {
        icon,
        stripes,
        text: String::new(),
        reverse: false,
        request: None,
        captured: vec![],
    };
    let driver = Driver::new(
        app,
        presenter,
        Arc::new(FixedShaper),
        atlas.clone(),
        arena,
        options,
        Theme::dark(&FixedShaper),
    );
    let mut script = Script::new(driver);
    let window = script.windows()[0];
    assert!(script.frame(window));
    assert_eq!(script.handler().stats().render.atlas_bytes, 1024);
    assert_eq!(script.handler().presenter().serial(), 1);
    assert!(!script.frame(window));
    let app = script.handler_mut().app_mut();
    app.text = (0x4e00..0x4e00 + 321).filter_map(char::from_u32).collect();
    app.request = Some(1);
    selection_measure::start_draws(window);
    script.command(Command::Menu(1));
    let mut applied = vec![];
    for attempt in 1..=9 {
        if attempt == 4 {
            let app = script.handler_mut().app_mut();
            app.reverse = true;
            app.request = Some(2);
        }
        assert!(script.frame(window), "stalled at attempt {attempt}");
        let driver = script.handler();
        let stats = driver.stats();
        let bytes = stats.render.atlas_bytes;
        let misses = atlas.stats().misses;
        eprintln!(
            "attempt={attempt} cause={} uploaded={bytes} misses={misses} serial={}",
            stats.cause.kind,
            driver.presenter().serial()
        );
        applied.push(bytes as usize);
        assert_eq!(misses, (128 * attempt).min(321));
        if attempt == 2 || attempt == 3 {
            assert_eq!(stats.cause.kind, "paint")
        }
        if attempt >= 4 {
            assert_eq!(stats.cause.kind, "atlas")
        }
        if attempt <= 8 {
            assert_eq!(bytes, 256 * 1024);
            assert_eq!(driver.last_presentation(), Some(Presentation::Deferred));
            assert_eq!(driver.presenter().serial(), 1);
            assert!(driver.app().captured.is_empty());
        } else {
            assert!((1..=256 * 1024).contains(&bytes));
            assert_eq!(driver.last_presentation(), Some(Presentation::Submitted));
            assert_eq!(driver.presenter().serial(), 3);
            assert_eq!(driver.app().captured, vec![2]);
        }
    }
    assert!(!script.frame(window));
    let report = selection_measure::stop().unwrap();
    assert_eq!(report.draws.len(), 9);
    for (i, draw) in report.draws.iter().enumerate() {
        let t = draw.render_timing.unwrap();
        let a = t.atlas.unwrap();
        assert!(a.end >= a.begin);
        assert_eq!(t.atlas_uploaded_bytes, applied[i]);
        assert_eq!(t.command_buffer.is_some(), i == 8);
        assert_eq!(t.commit.is_some(), i == 8);
        assert_eq!(draw.serial, (i == 8).then_some(2));
        assert_eq!(draw.skipped, i < 8);
        assert!(t.drawable.is_none());
    }
}
