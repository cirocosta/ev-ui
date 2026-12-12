//! Growing the arena asks the provider for a block (a GPU allocation in
//! the Metal backend). That must not stop the rest of the arena.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::Duration;

use crate::arena::{Arena, Block, Blocks, COLLECT_BATCH, Completed, HeapBlocks, Lease};
use crate::instance::Instance;

/// How long a test waits for something that must happen before it calls
/// the arena stuck. It is a watchdog for a hang, not a measurement: no
/// assertion depends on how long anything took.
const WATCHDOG: Duration = Duration::from_secs(60);

/// A door the test opens: the provider waits at it.
#[derive(Default)]
struct Gate {
    state: Mutex<(bool, bool)>,
    changed: Condvar,
}

impl Gate {
    /// The provider arrives and waits until the door is open.
    fn pass(&self) {
        let mut state = self.state.lock().unwrap();
        state.0 = true;
        self.changed.notify_all();
        while !state.1 {
            state = self.changed.wait(state).unwrap();
        }
    }

    /// Waits until the provider is at the door.
    fn wait_for_arrival(&self) {
        let mut state = self.state.lock().unwrap();
        while !state.0 {
            let (next, timeout) = self.changed.wait_timeout(state, WATCHDOG).unwrap();
            assert!(!timeout.timed_out(), "the provider was never asked");
            state = next;
        }
    }

    fn open(&self) {
        self.state.lock().unwrap().1 = true;
        self.changed.notify_all();
    }
}

/// Creates its first block at once and every later one when the test
/// opens the gate.
struct Slow {
    heap: HeapBlocks,
    gate: Gate,
    created: AtomicU32,
}

impl Blocks for Slow {
    fn new_block(&self, id: u16, capacity: u32) -> Box<dyn Block> {
        if id > 0 {
            self.gate.pass();
        }
        self.created.fetch_add(1, Ordering::SeqCst);
        self.heap.new_block(id, capacity)
    }
}

fn instances(n: usize) -> Vec<Instance> {
    vec![Instance::default(); n]
}

#[test]
fn worker_retries_an_eligible_fit_before_opening_a_block() {
    let arena = Arena::new(Arc::new(HeapBlocks::new()), 512);
    let _held = arena.hold_reclaimer();
    let all: Vec<_> = (0..512)
        .map(|_| arena.upload(&[Instance::default()]))
        .collect();
    drop(all);
    arena.collect(Completed::new(arena.begin_frame()));
    assert_eq!(arena.reclaim_stats().eligible, COLLECT_BATCH);
    let full = std::thread::scope(|scope| {
        scope
            .spawn(|| arena.with_worker_uploads(|| arena.upload(&instances(512))))
            .join()
            .unwrap()
    });
    let counts = arena.reclaim_stats();
    assert_eq!(full.range().block, 0);
    assert_eq!(counts.blocks_opened, 1);
    assert_eq!(counts.worker_reclaims, 0);
    assert_eq!(counts.growth_reclaims, 256);
    assert_eq!(counts.eligible, 0);
}

#[test]
fn growth_assistance_is_bounded_and_scoped_to_the_worker_and_arena() {
    let arena = Arena::new(Arc::new(HeapBlocks::new()), 1024);
    let other = Arena::new(Arc::new(HeapBlocks::new()), 1024);
    let held = arena.hold_reclaimer();
    let pending: Vec<_> = (0..768)
        .map(|_| arena.upload(&[Instance::default()]))
        .collect();
    let _in_flight = arena.upload(&instances(256));
    drop(pending);
    arena.collect(Completed::new(arena.begin_frame()));
    let full = instances(1024);
    let _unrelated = other.with_worker_uploads(|| arena.upload(&full));
    assert_eq!(arena.reclaim_stats().eligible, 512);
    let _worker = arena.with_worker_uploads(|| arena.upload(&full));
    assert_eq!(
        arena.reclaim_stats().eligible,
        256,
        "at most one extra batch"
    );
    let _inline = arena.upload(&full);
    assert_eq!(arena.reclaim_stats().eligible, 256);
    drop(held);
    arena.wait_for_reclaims();
    let counts = arena.reclaim_stats();
    assert_eq!(counts.growth_reclaims, 256);
    assert_eq!(counts.worker_reclaims, 256);
}

#[test]
fn operations_do_not_wait_for_a_slow_provider() {
    let slow = Arc::new(Slow {
        heap: HeapBlocks::new(),
        gate: Gate::default(),
        created: AtomicU32::new(0),
    });
    let arena = Arena::new(slow.clone(), 1000);
    // block 0 holds 900 free instances; the grower asks for 950, and the
    // provider will not answer until the test opens the gate
    let first = arena.upload(&instances(100));
    let grower = {
        let arena = arena.clone();
        std::thread::spawn(move || arena.upload(&instances(950)))
    };
    slow.gate.wait_for_arrival();

    // while the provider waits, other threads do everything but grow: if
    // any of this waited for the provider, it would never finish
    let (done, finished) = mpsc::channel();
    let workers: Vec<_> = (0..4)
        .map(|_| {
            let (arena, done) = (arena.clone(), done.clone());
            std::thread::spawn(move || {
                let mut held: Vec<Lease> = Vec::new();
                for _ in 0..200 {
                    held.push(arena.upload(&instances(1)));
                    drop(held.swap_remove(0));
                    let frame = arena.begin_frame();
                    arena.collect(Completed::new(frame));
                    let _ = arena.stats();
                }
                done.send(()).unwrap();
            })
        })
        .collect();
    for _ in &workers {
        finished
            .recv_timeout(WATCHDOG)
            .expect("an operation waited for the provider");
    }
    assert!(!grower.is_finished(), "the grower is still waiting");
    assert_eq!(slow.created.load(Ordering::SeqCst), 1, "no block yet");

    slow.gate.open();
    let range = grower.join().unwrap().range();
    for worker in workers {
        worker.join().unwrap();
    }
    assert_eq!(range.block, 1);
    assert_eq!(slow.created.load(Ordering::SeqCst), 2);
    assert_eq!(arena.stats().blocks, 2);
    drop(first);
}
