// One normal Linux launcher, bundled Plex Mono, ten color pages and
// twenty lines of 64 distinct glyphs at quarter-point size increments.
use ev_ui::{
    App, Context, Id, PaintCx, Style, Ui, WindowConfig,
    draw::{
        atlas::{Atlas, GlyphSlot},
        color::Paint,
        frame::Slot,
        geom::{Point, Rect},
        instance::Instance,
        text::{FontId, TextStyle},
    },
    host::{Host, Waker},
};
use std::{
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

struct Cold {
    atlas: Atlas,
    font: FontId,
    images: Vec<GlyphSlot>,
    attempts: u64,
    wake: Waker,
    complete: Arc<AtomicBool>,
}

impl App for Cold {
    fn build(&mut self, ui: &mut Ui) {
        const TEXT: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789!?";
        ui.container(Id::new("labels"), &Style::column().grow(), |ui| {
            for i in 0..20u16 {
                let style = TextStyle {
                    font: self.font,
                    size: 8. + f32::from(i) * 0.25,
                    line_height: 16.,
                    paint: Paint::indexed(3),
                    underline: false,
                    strike: false,
                    background: None,
                };
                ui.label(Id::new(&format!("row-{i}")), TEXT, &style, false);
            }
        });
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        self.attempts += 1;
        let (glyphs, images) = self.atlas.submissions();
        println!(
            "attempt={} glyphs={glyphs} icons={images} epoch={}",
            self.attempts,
            self.atlas.epoch()
        );
        assert_eq!(self.atlas.epoch(), 0);
        assert_eq!(images, 10);
        assert_eq!(glyphs, 128 * self.attempts.min(10));
        assert!(self.attempts <= 11);
        let frame = cx.frame();
        let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.));
        for (i, glyph) in (0u16..).zip(self.images.iter().copied()) {
            let rect = Rect::new(240. + f32::from(i) * 16., 344., 16., 16.);
            frame.over(
                Instance::image_glyph(rect, glyph, Paint::indexed(1)).color_bitmap(),
                slot,
            );
        }
        if self.attempts == 11 {
            let wake = self.wake.clone();
            let done = self.complete.clone();
            let atlas = self.atlas.clone();
            std::thread::spawn(move || {
                let start = Instant::now();
                loop {
                    let output = Command::new("magick")
                        .args([
                            "import",
                            "-silent",
                            "-window",
                            "root",
                            "-crop",
                            "160x16+320+392",
                            "+repage",
                            "-depth",
                            "8",
                            "rgb:-",
                        ])
                        .output()
                        .unwrap();
                    assert!(output.status.success());
                    if output.stdout == [0, 255, 0].repeat(160 * 16) && atlas.can_reuse(0, 1290) {
                        std::fs::write("complete.rgb", output.stdout).unwrap();
                        break;
                    }
                    assert!(start.elapsed() < Duration::from_secs(2));
                    std::thread::sleep(Duration::from_millis(4));
                }
                std::thread::sleep(Duration::from_millis(160));
                done.store(true, Ordering::Release);
                wake.wake();
            });
        }
    }

    fn host_wake(&mut self, host: &mut dyn Host) -> bool {
        if self.complete.load(Ordering::Acquire) {
            assert_eq!(self.attempts, 11);
            println!("11 paints, 1290 slots ready, 2560 green pixels, no extra paint");
            host.quit();
        }
        false
    }
}

fn main() -> Result<(), String> {
    let mut config = WindowConfig::default();
    config.options.title = "Cold labels".into();
    config.options.size = (640., 384.);
    config.options.min_size = (640., 384.);
    config.arena_block_instances = std::num::NonZeroU32::new(256).unwrap();
    config.prepare_threads = std::num::NonZeroUsize::new(1).unwrap();
    let complete = Arc::new(AtomicBool::new(false));
    let check = complete.clone();
    // initial thread, sole owner of SDL video and the X11 window.
    unsafe {
        config.run(
            move |cx| Cold {
                atlas: cx.atlas.clone(),
                font: cx.shaper.font("ui-monospace", 400, false),
                images: (0..10)
                    .map(|_| {
                        cx.atlas
                            .image(256, 256, &[0, 255, 0, 255].repeat(256 * 256))
                    })
                    .collect(),
                attempts: 0,
                wake: cx.waker.clone(),
                complete,
            },
            Context::system_theme,
        )?;
    }
    assert!(check.load(Ordering::Acquire));
    Ok(())
}
