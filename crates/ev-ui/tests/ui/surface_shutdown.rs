//! Closing a window while its preparation worker is still inside a row.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ev_draw::geom::Scale;
use ev_ui::Id;
use ev_ui::surface::{Pool, Prepare, PrepareCx, Prepared, Surface};

use crate::common::Rig;
use crate::common::events::{pointer_down, pointer_up};
use crate::surface_support::{self, R, TextPrepare, VIEW, everything, rows};

const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, PartialEq, Eq)]
enum Stage {
    Started,
    Finished,
}

struct Held {
    progress: Sender<Stage>,
    release: Mutex<Receiver<()>>,
}

impl Prepare for Held {
    type Row = R;

    fn estimate(&self, _: &R, _: f32) -> f32 {
        32.0
    }

    fn allow_inline(&self, _: &R) -> bool {
        false
    }

    fn prepare(&self, row: &R, cx: &mut PrepareCx<'_>) -> Prepared {
        self.progress.send(Stage::Started).unwrap();
        // a synchronous join must fail the test without hanging its runner
        let _ = self.release.lock().unwrap().recv_timeout(TIMEOUT);
        let prepared = TextPrepare::new().prepare(row, cx);
        self.progress.send(Stage::Finished).unwrap();
        prepared
    }
}

struct Gate {
    progress: Receiver<Stage>,
    release: Sender<()>,
    wakes: Receiver<()>,
}

fn held_window() -> (Pool, Rig, Gate) {
    let (wake, wakes) = mpsc::channel();
    let pool = surface_support::Rig::new().thread_pool(1, Arc::new(move || wake.send(()).unwrap()));
    let (window, gate) = hold_worker(&pool, wakes);
    (pool, window, gate)
}

fn hold_worker(pool: &Pool, wakes: Receiver<()>) -> (Rig, Gate) {
    let (report, progress) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let mut surface = Surface::new(
        Arc::new(Held {
            progress: report,
            release: Mutex::new(wait),
        }),
        pool,
    );
    // one job runs and one must stay queued until it is cancelled
    let list = rows(2);
    surface.set_rows(list.clone(), &everything(&list));
    let window = Rig::new(VIEW.w, VIEW.h, 2.0, move |_| {
        surface.layout(VIEW, Scale(2.0), Duration::ZERO);
    });
    assert_eq!(progress.recv_timeout(TIMEOUT), Ok(Stage::Started));
    assert_eq!(pool.queued(), 1);
    (
        window,
        Gate {
            progress,
            release,
            wakes,
        },
    )
}

impl Gate {
    fn release(&self) {
        self.release.send(()).expect("close waited for the worker");
        assert_eq!(self.progress.recv_timeout(TIMEOUT), Ok(Stage::Finished));
        assert_eq!(
            self.progress.recv_timeout(TIMEOUT),
            Err(RecvTimeoutError::Disconnected),
            "the prepare should retire after exactly one run"
        );
    }

    fn finish(self) {
        self.release();
        assert_eq!(
            self.wakes.recv_timeout(TIMEOUT),
            Err(RecvTimeoutError::Disconnected),
            "the pool should release the wake without calling it"
        );
    }
}

#[test]
fn closing_the_last_owner_allows_another_window_to_paint_before_prepare_finishes() {
    let clicked = Rc::new(Cell::new(false));
    let click = clicked.clone();
    let mut survivor = Rig::new(200.0, 100.0, 1.0, move |ui| {
        if ui.button(Id::new("stay"), "Stay").clicked {
            click.set(true);
        }
    });
    let painted = Rc::new(Cell::new(false));
    let paint = painted.clone();
    survivor.app().paint = Some(Box::new(move |_| paint.set(clicked.get())));

    let (pool, closing, gate) = held_window();
    drop(pool);
    drop(closing);
    survivor.send(pointer_down(10.0, 10.0));
    survivor.send(pointer_up(10.0, 10.0));
    assert!(survivor.frame());
    assert!(painted.get());
    assert_eq!(
        gate.progress.try_recv(),
        Err(TryRecvError::Empty),
        "close waited for the worker"
    );
    assert_eq!(gate.wakes.try_recv(), Err(TryRecvError::Empty));
    gate.finish();
}

#[test]
fn a_dropped_surface_does_not_wake_its_sibling() {
    let (pool, closing, gate) = held_window();
    let sibling = surface_support::Rig::new().surface(&pool);
    drop(pool);
    drop(closing);
    gate.release();
    assert_eq!(gate.wakes.try_recv(), Err(TryRecvError::Empty));
    drop(sibling);
}

#[test]
fn a_stuck_window_does_not_delay_retirement_of_reopened_windows() {
    let mut held = Vec::new();
    for _ in 0..8 {
        let (pool, closing, gate) = held_window();
        drop(pool);
        drop(closing);
        held.push(gate);
    }
    // the oldest prepare is still blocked when every later pool exits
    for gate in held.into_iter().rev() {
        gate.finish();
    }
}

// an image layout may inspect the pool while its last chunk is released
struct Layout(std::sync::Weak<Pool>, Sender<usize>);

impl Drop for Layout {
    fn drop(&mut self) {
        if let Some(pool) = self.0.upgrade() {
            self.1.send(pool.queued()).unwrap();
        }
    }
}

struct Image(std::sync::Weak<Pool>, Sender<usize>);

impl Prepare for Image {
    type Row = R;

    fn estimate(&self, _: &R, _: f32) -> f32 {
        32.0
    }

    fn prepare(&self, _: &R, cx: &mut PrepareCx<'_>) -> Prepared {
        let size = ev_draw::geom::Size::new(cx.width, 32.0);
        cx.builder.set_image_content(ev_draw::chunk::ImageContent {
            key: ev_draw::image::ImageKey(1),
            size,
            raster: [1; 4],
            factor: 1.0,
            first: 0,
            layout: Arc::new(Layout(self.0.clone(), self.1.clone())),
        });
        Prepared {
            height: size.h,
            chunk: cx.builder.finish(size, cx.arena),
        }
    }
}

fn queued_image(pool: &Arc<Pool>) -> (Surface<surface_support::TestList, Image>, Receiver<usize>) {
    let (tx, rx) = mpsc::channel();
    let mut surface = Surface::new(Arc::new(Image(Arc::downgrade(pool), tx)), pool);
    let list = rows(1);
    surface.set_rows(list.clone(), &everything(&list));
    surface.layout(VIEW, Scale(2.0), Duration::ZERO);
    (surface, rx)
}

fn prepared_image(
    pool: &Arc<Pool>,
) -> (Surface<surface_support::TestList, Image>, Receiver<usize>) {
    let image = queued_image(pool);
    assert_eq!(pool.run_pending(1), 1);
    image
}

#[test]
fn unabsorbed_results_share_one_retirement_slot_until_shutdown() {
    let (wake, wakes) = mpsc::channel();
    let pool = Arc::new(
        surface_support::Rig::new().thread_pool(1, Arc::new(move || wake.send(()).unwrap())),
    );
    // finish three surfaces on the worker before blocking it on a fourth
    let [(first, waiting), overflow @ ..] = [(); 3].map(|()| {
        let image = queued_image(&pool);
        assert_eq!(wakes.recv_timeout(TIMEOUT), Ok(()));
        image
    });
    let (closing, gate) = hold_worker(&pool, wakes);
    drop(closing);
    drop(first);
    let released = overflow.map(|(surface, released)| {
        drop(surface);
        released.try_recv()
    });
    assert_eq!(waiting.try_recv(), Err(TryRecvError::Empty));
    drop(pool);
    gate.finish();
    assert_eq!(
        waiting.recv_timeout(TIMEOUT),
        Err(RecvTimeoutError::Disconnected)
    );
    assert_eq!(released, [Ok(0), Ok(0)]);
}

#[test]
fn a_closed_inline_surface_releases_unabsorbed_results_immediately() {
    let pool = Arc::new(surface_support::Rig::new().inline_pool());
    let (surface, released) = prepared_image(&pool);
    drop(surface);
    assert_eq!(released.try_recv(), Ok(0));
    assert_eq!(pool.run_pending(0), 0);
}

fn remove_image(surface: &mut Surface<surface_support::TestList, Image>) {
    surface.set_rows(
        rows(0),
        &[ev_ui::surface::Change {
            old: 0..1,
            new: 0..0,
        }],
    );
}

#[test]
fn inline_cleanup_can_inspect_the_queue() {
    let pool = Arc::new(surface_support::Rig::new().inline_pool());
    let (mut surface, released) = prepared_image(&pool);
    // make the unabsorbed result stale and put its chunk on the grave
    remove_image(&mut surface);
    surface.layout(VIEW, Scale(2.0), Duration::ZERO);
    assert_eq!(released.try_recv(), Err(TryRecvError::Empty));
    // keep the runner able to report a recursive lock
    let cleanup = std::thread::spawn(move || pool.run_pending(0));
    assert_eq!(released.recv_timeout(TIMEOUT), Ok(0));
    assert_eq!(cleanup.join().unwrap(), 0);
}

#[test]
fn the_last_presented_chunk_retires_after_its_index_entry_is_gone() {
    let (pool, closing, gate) = held_window();
    let pool = Arc::new(pool);
    drop(closing); // placeholders alone should not occupy the slot
    let (mut surface, released) = prepared_image(&pool);
    assert_eq!(gate.wakes.try_recv(), Ok(()));
    let layout = surface.layout(VIEW, Scale(2.0), Duration::ZERO);
    assert_eq!((layout.visible_rows, layout.placeholders), (1, 0));

    // warming the empty snapshot keeps the previous presentation
    remove_image(&mut surface);
    surface.warm(ev_draw::geom::Size::new(VIEW.w, VIEW.h), Scale(2.0));
    assert_eq!(surface.stats().chunks_retained, 0);
    assert_eq!(surface.spent_waiting(), 0);
    assert_eq!(pool.run_pending(0), 0);
    assert_eq!(released.try_recv(), Err(TryRecvError::Empty));
    drop(surface);
    let on_close = released.try_recv();
    gate.release();
    assert_eq!(on_close, Err(TryRecvError::Empty));
    assert_eq!(released.recv_timeout(TIMEOUT), Ok(0));
}

#[test]
fn a_chunk_first_shown_on_a_new_grid_retires_on_the_worker() {
    use ev_draw::geom::{Rect, Size};
    use ev_ui::{Style, SurfaceView};
    use std::cell::RefCell;

    struct Tiny(Image);
    impl Prepare for Tiny {
        type Row = R;
        fn estimate(&self, _: &R, _: f32) -> f32 {
            0.125
        }
        fn prepare(&self, row: &R, cx: &mut PrepareCx<'_>) -> Prepared {
            let height = self.estimate(row, cx.width);
            let chunk = if row.id == 3 {
                self.0.prepare(row, cx).chunk
            } else {
                cx.builder.finish(Size::new(cx.width, height), cx.arena)
            };
            Prepared { height, chunk }
        }
    }

    let (pool, closing, gate) = held_window();
    let pool = Arc::new(pool);
    drop(closing);
    let (tx, released) = mpsc::channel();
    let mut surface = Surface::new(Arc::new(Tiny(Image(Arc::downgrade(&pool), tx))), &pool);
    let list = rows(768);
    surface.set_rows(list.clone(), &everything(&list));
    let rect = Rect::new(0.0, 0.0, 800.0, 96.0);
    let size = Size::new(rect.w, rect.h);
    let layout = surface.layout(rect, Scale(1.0), Duration::ZERO);
    assert_eq!(layout.visible_rows, layout.placeholders);
    for _ in 0..8 {
        pool.run_pending(usize::MAX);
        surface.warm(size, Scale(1.0));
    }
    assert_eq!(surface.stats().chunks_retained, 768);

    // the 2x pixel grid exposes row 3 before another layout.
    let view = Rc::new(RefCell::new(SurfaceView::new(Id::new("held"), surface)));
    let declared = view.clone();
    let mut rig = Rig::new(rect.w, rect.h, 2.0, move |ui| {
        ui.container(Id::new("root"), &Style::column().grow(), |ui| {
            declared.borrow_mut().declare(ui);
        });
    });
    let painted = view.clone();
    rig.app().paint = Some(Box::new(move |cx| {
        painted
            .borrow_mut()
            .paint_with_layout_width(cx, None, true, |_, _, _, _, _| {});
    }));
    rig.send(ev_host::Event::Visibility(true));
    assert!(rig.frame());
    drop(rig);
    {
        let mut view = view.borrow_mut();
        let surface = view.surface_mut();
        assert!(
            surface
                .shown_rows()
                .any(|row| row.id == 3 && row.chunk.is_some())
        );
        surface.set_rows(
            rows(0),
            &[ev_ui::surface::Change {
                old: 0..768,
                new: 0..0,
            }],
        );
        surface.warm(size, Scale(1.0));
        assert_eq!(surface.stats().chunks_retained, 0);
        assert_eq!(surface.spent_waiting(), 0);
        assert_eq!(pool.run_pending(0), 0);
    }
    assert_eq!(released.try_recv(), Err(TryRecvError::Empty));
    drop(view);
    let on_close = released.try_recv();
    gate.release();
    assert_eq!(on_close, Err(TryRecvError::Empty));
    assert_eq!(released.recv_timeout(TIMEOUT), Ok(0));
}

// keep the only worker behind a gate while the caller installs an image
// in another surface's index and then closes that surface.
fn retire_image(pool: &Arc<Pool>, gate: &Gate) -> Receiver<usize> {
    let (mut surface, released) = prepared_image(pool);
    assert_eq!(gate.wakes.try_recv(), Ok(()));
    surface.layout(VIEW, Scale(2.0), Duration::ZERO);
    assert_eq!(surface.stats().chunks_retained, 1);
    drop(surface);
    released
}

#[test]
fn one_retired_index_waits_for_a_busy_worker_and_cleanup_can_inspect_the_queue() {
    let (pool, closing, gate) = held_window();
    let pool = Arc::new(pool);
    drop(closing);
    let first = retire_image(&pool, &gate);
    assert_eq!(first.try_recv(), Err(TryRecvError::Empty));
    // no unbounded backlog when several surfaces close together
    let second = retire_image(&pool, &gate);
    assert_eq!(second.try_recv(), Ok(0));
    // the waiting index also fills the slot for unabsorbed results
    let (pending, released) = prepared_image(&pool);
    assert_eq!(gate.wakes.try_recv(), Ok(()));
    drop(pending);
    assert_eq!(released.try_recv(), Ok(0));
    gate.release();
    assert_eq!(first.recv_timeout(TIMEOUT), Ok(0));
    assert_eq!(gate.wakes.try_recv(), Err(TryRecvError::Empty));
}

#[test]
fn a_retired_index_is_released_when_the_last_owner_closes() {
    let (pool, closing, gate) = held_window();
    let pool = Arc::new(pool);
    drop(closing);
    let released = retire_image(&pool, &gate);
    drop(pool);
    assert_eq!(released.try_recv(), Err(TryRecvError::Empty));
    gate.finish();
    // the layout holds only a weak reference to the pool, so on shutdown
    // its destructor closes the channel without sending a queue length
    assert_eq!(
        released.recv_timeout(TIMEOUT),
        Err(RecvTimeoutError::Disconnected)
    );
}
