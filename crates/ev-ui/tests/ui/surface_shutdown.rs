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
    let (report, progress) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let mut surface = Surface::new(
        Arc::new(Held {
            progress: report,
            release: Mutex::new(wait),
        }),
        &pool,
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
        pool,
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
