//! only a visible draw turned away by the queue should wake the driver.
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::color::Palette;
use ev_draw::frame::{Frame, Slot};
use ev_draw::geom::{Point, Rect};
use ev_draw::image::{Budgets, ImageDraw, ImageKey, ImageStore, LoadCtx, Pixels};
use ev_draw::render::{NullRenderer, RenderStats};
use ev_draw::text::FixedShaper;
use ev_host::{Event, FrameTime, Host, Script, Window, WindowOptions};
use ev_ui::{App, Driver, NullPresenter, PaintCx, Presenter, Theme, Ui};

const WAIT: Duration = Duration::from_secs(15);
const KEY: ImageKey = ImageKey(2);
const FALLBACK: ImageKey = ImageKey(3);

struct Tile {
    x: f32,
    wakes: usize,
}

impl App for Tile {
    fn build(&mut self, _: &mut Ui) {}

    fn host_wake(&mut self, _: &mut dyn Host) -> bool {
        self.wakes += 1;
        false
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        let frame = cx.frame();
        let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.));
        frame.image(
            ImageDraw::new(Rect::new(self.x, 0., 4., 4.), KEY).fallback(FALLBACK),
            slot,
        );
    }
}

fn pixel(_: &LoadCtx<'_>) -> Result<Pixels, String> {
    Pixels::from_straight(1, 1, vec![255; 4])
}

// like Metal, resolve images before trying to acquire a drawable.
struct Draw(NullPresenter, bool);

impl Presenter for Draw {
    fn present(
        &mut self,
        frame: &Frame,
        palette: &Palette,
        window: &mut dyn Window,
        time: &FrameTime,
    ) -> RenderStats {
        let mut stats = self.0.present(frame, palette, window, time);
        stats.skipped = self.1;
        stats
    }

    fn images_need_retry(&self) -> bool {
        self.0.images_need_retry()
    }
}

#[derive(Clone, Copy)]
enum Next {
    Idle,
    Hide,
    Withdraw,
    MissDrawables,
}

fn trial(x: f32, next: Next, retry: bool) {
    let store = ImageStore::with_threads(Budgets::default(), 1);
    let (send, recv) = mpsc::channel();
    let (release, hold) = mpsc::channel::<()>();
    let hold = Mutex::new(hold);
    store.request(ImageKey(1), move |cx| {
        send.send(()).unwrap();
        let _ = hold.lock().unwrap().recv_timeout(WAIT);
        pixel(cx)
    });
    recv.recv_timeout(WAIT).unwrap();
    for i in 0..1024 {
        store.request(ImageKey(i + 10), pixel);
    }
    store.register(KEY, None, pixel);
    store.insert_rgba(FALLBACK, 1, 1, vec![255; 4]).unwrap();
    let atlas = Atlas::default();
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1024);
    let presenter = NullPresenter(
        NullRenderer::new(arena.clone(), heap, atlas.clone()).with_images(store.clone()),
    );
    let mut script = Script::new(Driver::new(
        Tile { x, wakes: 0 },
        Draw(presenter, false),
        Arc::new(FixedShaper),
        atlas,
        arena,
        WindowOptions::default(),
        Theme::dark(&FixedShaper),
    ));
    let window = script.windows()[0];
    let wake = script.host().waker();
    store.set_waker(Arc::new(move || wake.wake()));
    assert!(script.frame(window));
    assert_eq!(script.handler().stats().render.images, u32::from(x >= 0.));
    assert!(!script.frame(window));
    // a different image can wake the app while the queue is still full.
    store.insert_rgba(ImageKey(5), 1, 1, vec![255; 4]).unwrap();
    assert!(script.wake_pending());
    assert!(!script.frame(window));
    match next {
        Next::Hide => script.send(window, Event::Visibility(false)),
        Next::Withdraw => {
            script.handler_mut().app_mut().x = -1000.;
            script.send(window, Event::Visibility(true));
            assert!(script.frame(window));
        }
        Next::MissDrawables => {
            script.handler_mut().presenter_mut().1 = true;
            script.send(window, Event::Visibility(true));
            assert!(script.frame(window));
            assert!(script.frame(window));
            assert!(!script.frame(window));
            script.handler_mut().presenter_mut().1 = false;
        }
        Next::Idle => {}
    }
    store.remove(ImageKey(10));
    assert!(script.wake_pending());
    assert_eq!(script.handler().app().wakes, 2);
    assert_eq!(script.frame(window), retry);
    assert_eq!(store.stats().pending, 1024 + usize::from(retry));
    assert!(!script.frame(window));
    drop(release);
    assert!(store.wait_idle(WAIT));
    assert_eq!(store.resolve(KEY).is_some(), retry);
}

#[test]
fn capacity_retries_a_visible_image_even_while_a_fallback_draws() {
    trial(0., Next::Idle, true);
    trial(0., Next::MissDrawables, true);
}

#[test]
fn a_hidden_image_retry_reaches_the_app_without_requesting_a_frame() {
    trial(0., Next::Hide, false);
}

#[test]
fn prefetch_and_retired_draws_cannot_force_a_frame() {
    trial(-10., Next::Idle, false);
    trial(0., Next::Withdraw, false);
}
