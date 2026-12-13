use ev_ui::{
    App, Context, EventCx, Id, PaintCx, Ui, WindowConfig, draw as ev_draw,
    host::{Event, Host, Waker},
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
include!("common.rs");

struct AppScene {
    scene: Scene,
    attempt: u32,
    done: Arc<AtomicBool>,
    waker: Waker,
}

impl App for AppScene {
    fn build(&mut self, _: &mut Ui) {}
    fn pre_input(&mut self, _: &mut EventCx, _: Option<Id>, event: &Event) {
        if self.attempt >= 2 {
            panic!("fresh input while uploading: {event:?}");
        }
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        let n = self.attempt;
        if n == 0 {
            cx.request_frame();
        } else {
            capture(&self.scene.atlas, n - 1);
        }
        self.scene.draw(n, cx.frame());
        println!("paint={n} reverse={} requests_frame={}", n >= 4, n == 0);
        self.attempt += 1;
        if n == 8 {
            let atlas = self.scene.atlas.clone();
            let done = self.done.clone();
            let waker = self.waker.clone();
            std::thread::spawn(move || {
                capture(&atlas, 8);
                std::thread::sleep(Duration::from_millis(160));
                done.store(true, Ordering::Release);
                waker.wake();
            });
        }
    }

    fn host_wake(&mut self, host: &mut dyn Host) -> bool {
        if self.done.load(Ordering::Acquire) {
            assert_eq!(self.attempt, 9);
            println!(
                "verified nine paints, one application frame request, no input during retries"
            );
            host.quit();
        }
        false
    }
}

fn main() -> Result<(), String> {
    let mut config = WindowConfig::default();
    config.options.title = "Stock atlas replay".into();
    config.options.size = (512., 384.);
    config.options.min_size = (512., 384.);
    config.arena_block_instances = std::num::NonZeroU32::new(256).unwrap();
    config.prepare_threads = std::num::NonZeroUsize::new(1).unwrap();
    let done = Arc::new(AtomicBool::new(false));
    let checked = done.clone();
    unsafe {
        config.run(
            move |cx| AppScene {
                scene: Scene::new(&cx.atlas, &cx.arena),
                attempt: 0,
                done,
                waker: cx.waker.clone(),
            },
            Context::system_theme,
        )?;
    }
    assert!(checked.load(Ordering::Acquire));
    Ok(())
}
