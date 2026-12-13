use ev_ui::{
    App, Context, PaintCx, Ui, WindowConfig,
    draw::{
        atlas::{Atlas, GlyphSlot},
        color::Paint,
        frame::Slot,
        geom::{Point, Rect},
        instance::Instance,
    },
    host::{Host, Waker},
};
use std::{
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

struct Pressure {
    atlas: Atlas,
    latest: Option<GlyphSlot>,
    waiting: bool,
    armed: bool,
    attempts: usize,
    stable: usize,
    wake: Waker,
    stage: Arc<AtomicUsize>,
}

impl App for Pressure {
    fn build(&mut self, _: &mut Ui) {}

    fn paint(&mut self, cx: &mut PaintCx) {
        // leave native show, focus and expose out of the pressure count.
        if !self.armed {
            if !self.waiting {
                self.waiting = true;
                let stage = self.stage.clone();
                let wake = self.wake.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(250));
                    stage.store(3, Ordering::Release);
                    wake.wake();
                });
            }
            return;
        }
        let glyph = if let Some(latest) = self.latest {
            self.stable += 1;
            assert!(self.stable <= 4, "unexpected steady retry");
            if self.stable == 4 {
                let stage = self.stage.clone();
                let wake = self.wake.clone();
                std::thread::spawn(move || {
                    let start = Instant::now();
                    let expected = [0, 255, 0].repeat(16 * 16);
                    loop {
                        let output = Command::new("magick")
                            .args([
                                "import",
                                "-silent",
                                "-window",
                                "root",
                                "-crop",
                                "16x16+312+232",
                                "+repage",
                                "-depth",
                                "8",
                                "rgb:-",
                            ])
                            .output()
                            .unwrap();
                        assert!(output.status.success());
                        if output.stdout == expected {
                            std::fs::write("recovered.rgb", output.stdout).unwrap();
                            break;
                        }
                        assert!(start.elapsed() < Duration::from_secs(2));
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    std::thread::sleep(Duration::from_millis(160));
                    stage.store(2, Ordering::Release);
                    wake.wake();
                });
            }
            latest
        } else {
            self.attempts += 1;
            self.wake.wake();
            assert!(self.attempts < 16, "unbounded image replacement");
            if self.attempts == 1 {
                let stage = self.stage.clone();
                let wake = self.wake.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(850));
                    stage.store(1, Ordering::Release);
                    wake.wake();
                });
            }
            self.atlas
                .image(512, 512, &[255, 0, 0, 255].repeat(512 * 512))
        };
        println!(
            "attempts={} stable={} slot={} epoch={}",
            self.attempts,
            self.stable,
            glyph.0,
            self.atlas.epoch()
        );
        let frame = cx.frame();
        let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
        let image =
            Instance::image_glyph(Rect::new(248., 184., 16., 16.), glyph, Paint::indexed(1))
                .color_bitmap();
        frame.over(image, slot);
    }

    fn host_wake(&mut self, host: &mut dyn Host) -> bool {
        match self.stage.load(Ordering::Acquire) {
            3 if !self.armed => {
                self.armed = true;
                println!("start replacement pressure after the initial blank window");
                true
            }
            1 if self.latest.is_none() => {
                assert_eq!(self.attempts, 10);
                self.latest = Some(
                    self.atlas
                        .image(512, 512, &[0, 255, 0, 255].repeat(512 * 512)),
                );
                println!(
                    "parked after 10 attempts, one independent wake requests the latest image"
                );
                true
            }
            2 => {
                assert_eq!(self.stable, 4);
                println!("four steady attempts, final 256 pixels green, no extra paint");
                host.quit();
                false
            }
            _ => {
                println!("host_wake after paint {} declines a frame", self.attempts);
                false
            }
        }
    }
}

fn main() -> Result<(), String> {
    let mut config = WindowConfig::default();
    config.options.title = "Atlas pressure".into();
    config.options.size = (512., 384.);
    config.options.min_size = (512., 384.);
    config.arena_block_instances = std::num::NonZeroU32::new(256).unwrap();
    config.prepare_threads = std::num::NonZeroUsize::new(1).unwrap();
    let stage = Arc::new(AtomicUsize::new(0));
    let check = stage.clone();
    unsafe {
        config.run(
            move |cx| Pressure {
                atlas: cx.atlas.clone(),
                latest: None,
                waiting: false,
                armed: false,
                attempts: 0,
                stable: 0,
                wake: cx.waker.clone(),
                stage,
            },
            Context::system_theme,
        )?;
    }
    assert_eq!(check.load(Ordering::Acquire), 2);
    Ok(())
}
