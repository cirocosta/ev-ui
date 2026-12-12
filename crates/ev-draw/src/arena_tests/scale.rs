//! The arena with many free ranges: the cost of an operation must not
//! depend on how fragmented the free list is.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::arena::{Arena, Completed, HeapBlocks, Lease, Range};
use crate::instance::Instance;

fn arena(capacity: u32) -> (Arena, Arc<HeapBlocks>) {
    let heap = Arc::new(HeapBlocks::new());
    (Arena::new(heap.clone(), capacity), heap)
}

fn marked(n: usize, mark: f32) -> Vec<Instance> {
    vec![
        Instance {
            rect: [mark, 0.0, 0.0, 0.0],
            ..Instance::default()
        };
        n
    ]
}

struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// `count` two-instance holes between live two-instance chunks: the shape
/// that made a first-fit list O(holes) per operation. Returns the live
/// chunks.
fn holes(arena: &Arena, count: usize) -> Vec<Lease> {
    let pair = marked(2, 1.0);
    let all: Vec<Lease> = (0..count * 2).map(|_| arena.upload(&pair)).collect();
    let mut live = Vec::new();
    for (i, range) in all.into_iter().enumerate() {
        if i % 2 == 0 {
            drop(range);
        } else {
            live.push(range);
        }
    }
    let frame = arena.begin_frame();
    arena.collect(Completed::new(frame));
    live
}

#[test]
fn a_hundred_thousand_holes_cost_the_same_as_none() {
    let (arena, _) = arena(1 << 16);
    let live = holes(&arena, 100_000);
    let tail = arena.stats().free_ranges;
    assert!(tail >= 100_000, "holes and a tail: {tail}");

    // each upload fills one hole: no scan, no new block
    let started = Instant::now();
    let pair = marked(2, 2.0);
    let refill: Vec<Lease> = (0..10_000).map(|_| arena.upload(&pair)).collect();
    assert_eq!(arena.stats().free_ranges, tail - 10_000);
    drop(refill);
    let frame = arena.begin_frame();
    arena.collect(Completed::new(frame));
    let elapsed = started.elapsed();
    assert_eq!(arena.stats().free_ranges, tail);
    // a first-fit list needed 0.3 s for the uploads and 0.17 s to collect
    // them with 100k holes; this is a generous bound for a debug build
    assert!(
        elapsed < Duration::from_millis(250),
        "10k uploads and a collect took {elapsed:?}"
    );
    assert_eq!(live.len(), 100_000);
}

#[test]
fn a_big_collect_does_not_hold_the_lock_for_long() {
    let (arena, _) = arena(1 << 16);
    let _live = holes(&arena, 100_000);
    let pair = marked(2, 2.0);
    let refill: Vec<Lease> = (0..40_000).map(|_| arena.upload(&pair)).collect();
    drop(refill);
    let frame = arena.begin_frame();
    // another thread takes the lock all the time; its longest wait bounds
    // how long one batch of the collect holds it
    let stop = Arc::new(AtomicBool::new(false));
    let probe = {
        let (arena, stop) = (arena.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut worst = Duration::ZERO;
            while !stop.load(Ordering::Relaxed) {
                let at = Instant::now();
                arena.begin_frame();
                worst = worst.max(at.elapsed());
            }
            worst
        })
    };
    arena.collect(Completed::new(frame));
    stop.store(true, Ordering::Relaxed);
    let worst = probe.join().unwrap();
    assert_eq!(arena.stats().pending, 0);
    assert!(
        worst < Duration::from_millis(10),
        "a lock wait of {worst:?} while collecting 40k ranges"
    );
}

#[test]
fn random_sizes_never_overlap_and_merge_back_to_whole_blocks() {
    const CAPACITY: u32 = 1 << 14;
    let (arena, heap) = arena(CAPACITY);
    let mut rng = XorShift(0x9E37_79B9_7F4A_7C15);
    let mut live: Vec<(Lease, f32)> = Vec::new();
    for op in 0..20_000u32 {
        if live.len() < 400 && !rng.next().is_multiple_of(2) {
            let len = 1 + usize::try_from(rng.next() % 300).unwrap();
            let mark = f32::from(u16::try_from(op % 60_000).unwrap());
            live.push((arena.upload(&marked(len, mark)), mark));
        } else if !live.is_empty() {
            let i = usize::try_from(rng.next() % live.len() as u64).unwrap();
            drop(live.swap_remove(i).0);
        }
        if op % 7 == 0 {
            let frame = arena.begin_frame();
            arena.collect(Completed::new(frame));
        }
    }
    let mut sorted: Vec<(Range, f32)> = live.iter().map(|(l, m)| (l.range(), *m)).collect();
    sorted.sort_by_key(|(r, _)| (r.block, r.start));
    for pair in sorted.windows(2) {
        let (a, b) = (pair[0].0, pair[1].0);
        assert!(
            a.block != b.block || a.start + a.len <= b.start,
            "{a:?} overlaps {b:?}"
        );
    }
    for (lease, mark) in &live {
        let range = lease.range();
        assert_eq!(heap.read(range), marked(range.len as usize, *mark));
    }
    drop(live);
    let frame = arena.begin_frame();
    arena.collect(Completed::new(frame));
    let stats = arena.stats();
    assert_eq!(stats.live + stats.pending, 0);
    assert_eq!(
        stats.free_ranges,
        u64::from(stats.blocks),
        "every block is one free run again"
    );
}
