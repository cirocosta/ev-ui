//! Replay pointer input through the same app at 60 Hz, streaming BGRA to stdout.
use std::{
    io::{IsTerminal, Write},
    sync::Arc,
    time::Duration,
};

use ev_ui::draw::{
    arena::Arena,
    atlas::Atlas,
    metal::{MetalBlocks, MetalRenderer},
    text::{CoreTextShaper, Shaper},
};
use ev_ui::host::{Button, Event, Modifiers, Pointer, PointerKind, Script, Time};
use ev_ui::{App, Capture, Driver, Id, MetalPresenter, PaintCx, Ui};

use super::checklist::{self, List};

#[derive(Default)]
struct Recording {
    list: List,
    pixels: Vec<u8>,
}

impl App for Recording {
    fn build(&mut self, ui: &mut Ui) {
        self.list.build(ui);
        ui.capture(0);
        ui.request_frame();
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        self.list.paint(cx);
    }

    fn paint_float(&mut self, cx: &mut PaintCx, id: Id) {
        self.list.paint_float(cx, id);
    }

    fn captured(&mut self, _: u64, capture: &Capture) {
        self.pixels.clone_from(&capture.bgra);
    }
}

pub fn run() -> Result<(), String> {
    let mut out = std::io::stdout().lock();
    if out.is_terminal() {
        return Err("pipe --record to a raw BGRA video encoder".into());
    }
    let options = checklist::options();
    let size = options.size;
    let device = MetalRenderer::system_device().ok_or("no Metal device")?;
    let blocks = Arc::new(MetalBlocks::new(device.clone()));
    let arena = Arena::new(blocks.clone(), 1 << 20);
    let atlas = Atlas::default();
    let shaper: Arc<dyn Shaper> = Arc::new(CoreTextShaper::new());
    let renderer = MetalRenderer::new(device.clone(), arena.clone(), blocks, atlas.clone())
        .map_err(|e| e.to_string())?;
    let presenter =
        MetalPresenter::offscreen(device, renderer, 1200, 816).map_err(|e| e.to_string())?;
    let theme = checklist::theme(&*shaper);
    let driver = Driver::new(
        Recording::default(),
        presenter,
        shaper,
        atlas,
        arena,
        options,
        theme,
    );
    let mut script = Script::new(driver);
    let window = script.windows()[0];
    let tick = Duration::from_secs_f64(1. / 60.);
    script.set_refresh_interval(tick);
    script.send(window, Event::Resized { size, scale: 2. });

    for frame in 0..270 {
        for (start, task) in [
            (8, 0),
            (38, 1),
            (62, 2),
            (86, 3),
            (138, 0),
            (163, 1),
            (187, 2),
            (210, 3),
        ] {
            if frame == start || frame == start + 4 {
                let rect = script
                    .handler()
                    .geometry()
                    .rect(checklist::button(task))
                    .ok_or("missing task")?;
                let center = checklist::checkbox_center(rect);
                let kind = if frame == start {
                    PointerKind::Down
                } else {
                    PointerKind::Up
                };
                let mut pointer = Pointer {
                    kind,
                    position: (center.x, center.y),
                    button: Some(Button::Left),
                    clicks: 1,
                    modifiers: Modifiers::NONE,
                    time: Time::default() + tick * frame,
                };
                script.send(window, Event::Pointer(pointer));
                if kind == PointerKind::Up {
                    pointer.kind = PointerKind::Moved;
                    pointer.position = (1., 1.);
                    pointer.button = None;
                    script.send(window, Event::Pointer(pointer));
                }
            }
        }
        if !script.frame_now(window) {
            return Err(format!("missing frame {frame}"));
        }
        let pixels = &mut script.handler_mut().app_mut().pixels;
        if pixels.len() != 1200 * 816 * 4 {
            return Err(format!("missing pixels at frame {frame}"));
        }
        out.write_all(pixels).map_err(|e| e.to_string())?;
        pixels.clear();
        script.advance(tick);
    }
    Ok(())
}
