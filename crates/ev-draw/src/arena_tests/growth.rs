//! Growing the arena asks the provider for a block (a GPU allocation in
//! the Metal backend). That must not stop the rest of the arena.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

use crate::arena::{
    Arena, Block, Blocks, COLLECT_BATCH, Completed, DEFAULT_BLOCK_CAPACITY, FrameReclaims,
    GROWTH_HANDOFF, HeapBlocks, Lease,
};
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
    for capacity in [512, 4096, DEFAULT_BLOCK_CAPACITY] {
        for held in [false, true] {
            let arena = Arena::new(Arc::new(HeapBlocks::new()), capacity);
            let _held = held.then(|| arena.hold_reclaimer());
            let all: Vec<_> = (0..capacity)
                .map(|_| arena.upload(&[Instance::default()]))
                .collect();
            drop(all);
            arena.collect(Completed::new(arena.begin_frame()));
            if !held {
                arena.wait_for_reclaims();
            }
            let data = instances(capacity as usize);
            let (full, elapsed) = std::thread::scope(|scope| {
                scope
                    .spawn(|| {
                        let start = Instant::now();
                        let full = arena.with_worker_uploads(|| arena.upload(&data));
                        (full, start.elapsed())
                    })
                    .join()
                    .unwrap()
            });
            let counts = arena.reclaim_stats();
            eprintln!(
                "capacity={capacity} held={held} block={} upload={elapsed:?} {counts:?}",
                full.range().block
            );
            assert_eq!(counts.frame_reclaims, COLLECT_BATCH);
            if held {
                assert_eq!(counts.worker_reclaims, 0);
                assert_eq!(
                    counts.growth_reclaims,
                    u64::from(capacity) - COLLECT_BATCH as u64
                );
            } else {
                assert_eq!(counts.growth_reclaims, 0);
            }
            assert_eq!(
                full.range().block,
                0,
                "an eligible full block must be reused"
            );
            assert_eq!(counts.blocks_opened, 1);
            assert_eq!(counts.eligible, 0);
        }
    }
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
    let _first_batch = arena.upload(&instances(256));
    let full = instances(1024);
    let _unrelated = other.with_worker_uploads(|| arena.upload(&full));
    assert_eq!(arena.reclaim_stats().eligible, 512);
    let worker = arena.with_worker_uploads(|| arena.upload(&[Instance::default()]));
    assert_eq!(worker.range().block, 0);
    assert_eq!(
        arena.reclaim_stats().eligible,
        256,
        "stop at the first batch that fits"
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
fn growth_assistance_does_not_wait_for_a_slow_provider() {
    check_slow_provider(Assist::Alone);
}

#[test]
fn growth_handoff_rechecks_a_fit_left_by_another_collector() {
    check_slow_provider(Assist::LastBatch);
}

#[test]
fn growth_handoff_rechecks_a_hidden_fit_left_by_another_collector() {
    check_slow_provider(Assist::HiddenFit);
}

#[test]
fn worker_checks_a_hidden_fit_when_the_collector_finished_first() {
    check_slow_provider(Assist::AlreadyCollected);
}

#[test]
fn growth_handoff_takes_a_fit_before_helping_with_more_releases() {
    check_slow_provider(Assist::MoreBatches);
}

#[derive(Clone, Copy)]
enum Assist {
    Alone,
    LastBatch,
    HiddenFit,
    AlreadyCollected,
    MoreBatches,
}

fn check_slow_provider(case: Assist) {
    let (capacity, request) = match case {
        Assist::Alone => (4096, 4096),
        Assist::LastBatch => (768, 768),
        Assist::HiddenFit | Assist::AlreadyCollected => (17 * 769, 769),
        Assist::MoreBatches => (1024, 768),
    };
    let handoff = !matches!(case, Assist::Alone | Assist::AlreadyCollected);
    let slow = Arc::new(Slow {
        heap: HeapBlocks::new(),
        gate: Gate::default(),
        created: AtomicU32::new(0),
    });
    let arena = Arena::new(slow.clone(), capacity);
    let _held = arena.hold_reclaimer();
    let mut separators = Vec::new();
    if matches!(case, Assist::HiddenFit | Assist::AlreadyCollected) {
        // the first 752 releases form a run of 769. the next 16 put
        // undersized runs of the same class ahead of it in the list.
        for _ in 0..751 {
            drop(arena.upload(&[Instance::default()]));
        }
        drop(arena.upload(&instances(18)));
        for _ in 0..16 {
            separators.push(arena.upload(&[Instance::default()]));
            drop(arena.upload(&instances(768)));
        }
    } else {
        for _ in 0..capacity {
            drop(arena.upload(&[Instance::default()]));
        }
    }
    let grower = {
        let arena = arena.clone();
        std::thread::spawn(move || arena.upload(&[Instance::default()]))
    };
    slow.gate.wait_for_arrival();
    let done_serial = Completed::new(arena.begin_frame());
    arena.collect(done_serial);
    if matches!(case, Assist::AlreadyCollected) {
        arena.collect(done_serial);
        arena.collect(done_serial);
        assert_eq!(arena.reclaim_stats().eligible, 0);
    }
    let (done, finished) = mpsc::channel();
    let worker = {
        let arena = arena.clone();
        std::thread::spawn(move || {
            if handoff {
                let other = arena.clone();
                GROWTH_HANDOFF.set(Some(Box::new(move || {
                    let left = if matches!(case, Assist::MoreBatches) {
                        256
                    } else {
                        0
                    };
                    assert_eq!(other.reclaim_stats().growth_reclaims, 256);
                    assert_eq!(other.reclaim_stats().eligible, left + 256);
                    other.collect(done_serial);
                    assert_eq!(other.reclaim_stats().eligible, left);
                })));
            }
            let full = arena.with_worker_uploads(|| arena.upload(&instances(request)));
            done.send(full).unwrap();
        })
    };
    let reused = finished.recv_timeout(WATCHDOG);
    slow.gate.open();
    worker.join().unwrap();
    let _grown = grower.join().unwrap();
    assert_eq!(reused.expect("worker waited for growth").range().block, 0);
    assert_eq!(slow.created.load(Ordering::SeqCst), 2);
    if handoff {
        assert_eq!(arena.reclaim_stats().growth_reclaims, 256);
    }
}

#[test]
fn workers_stop_after_one_default_block_of_releases() {
    let capacity = 2 * DEFAULT_BLOCK_CAPACITY;
    let arena = Arena::new(Arc::new(HeapBlocks::new()), capacity);
    let _held = arena.hold_reclaimer();
    for _ in 0..capacity {
        drop(arena.upload(&[Instance::default()]));
    }
    arena.collect(Completed::new(arena.begin_frame()));
    let data = instances(capacity as usize);
    let start = Instant::now();
    let full = arena.with_worker_uploads(|| arena.upload(&data));
    let elapsed = start.elapsed();
    let counts = arena.reclaim_stats();
    eprintln!("capacity={capacity} upload={elapsed:?} {counts:?}");
    assert_eq!(full.range().block, 1);
    assert_eq!(counts.blocks_opened, 2);
    assert_eq!(counts.frame_reclaims, COLLECT_BATCH);
    assert_eq!(counts.growth_reclaims, u64::from(DEFAULT_BLOCK_CAPACITY));
    assert_eq!(
        counts.eligible,
        DEFAULT_BLOCK_CAPACITY as usize - COLLECT_BATCH
    );
}

#[test]
fn worker_does_not_reuse_a_later_drop_with_the_discarded_tag() {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 4096);
    let _held = arena.hold_reclaimer();
    for _ in 0..4095 {
        drop(arena.upload(&[Instance::default()]));
    }
    let marker = Instance {
        rect: [17.0; 4],
        ..Instance::default()
    };
    let later = arena.upload(&[marker]);
    let protected = later.range();
    arena.collect_after_discard(Completed::new(0), &FrameReclaims::default());
    drop(later);
    let full = instances(4096);
    let next = arena.with_worker_uploads(|| arena.upload(&full));
    assert_eq!(next.range().block, 1);
    assert_eq!(arena.stats().pending, 1);
    assert_eq!(arena.reclaim_stats().eligible, 0);
    assert_eq!(heap.read(protected), [marker]);
    arena.collect(Completed::new(arena.begin_frame()));
    assert_eq!(
        arena
            .with_worker_uploads(|| arena.upload(&full))
            .range()
            .block,
        0
    );
    assert_eq!(arena.stats().blocks, 2);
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
