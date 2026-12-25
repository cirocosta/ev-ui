//! The arena with many free ranges: the cost of an operation must not
//! depend on how fragmented the free list is.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::arena::{Arena, COLLECT_BATCH, Completed, HeapBlocks, Lease, Range};
use crate::frame::Frame;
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
    arena.wait_for_reclaims();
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
    arena.wait_for_reclaims();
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

/// Collects 40k ranges while another thread takes the lock all the time.
/// Its longest wait bounds how long one batch of the collect holds it.
/// Returns that wait and how long the whole collect took.
fn longest_lock_wait(arena: &Arena) -> (Duration, Duration) {
    let pair = marked(2, 2.0);
    let refill: Vec<Lease> = (0..40_000).map(|_| arena.upload(&pair)).collect();
    drop(refill);
    let frame = arena.begin_frame();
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
    let started = Instant::now();
    arena.collect(Completed::new(frame));
    arena.wait_for_reclaims();
    let elapsed = started.elapsed();
    stop.store(true, Ordering::Relaxed);
    let worst = probe.join().unwrap();
    assert_eq!(arena.stats().pending, 0);
    (worst, elapsed)
}

#[test]
fn a_big_collect_does_not_hold_the_lock_for_long() {
    let (arena, _) = arena(1 << 16);
    let _live = holes(&arena, 100_000);
    // a busy machine can pause a thread while the other waits. a batch that
    // holds the lock for most of the collect does so in every attempt.
    let mut waits = Vec::new();
    while waits.len() < 10 {
        let (worst, elapsed) = longest_lock_wait(&arena);
        if worst < elapsed / 4 {
            return;
        }
        waits.push((worst, elapsed));
    }
    panic!("lock waits and times to collect 40k ranges: {waits:?}");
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
    arena.wait_for_reclaims();
    let stats = arena.stats();
    assert_eq!(stats.live + stats.pending, 0);
    assert_eq!(
        stats.free_ranges,
        u64::from(stats.blocks),
        "every block is one free run again"
    );
}

fn retire_burst(count: usize) -> (Arena, Completed) {
    let (arena, _) = arena(crate::arena::DEFAULT_BLOCK_CAPACITY);
    let mut odd = Vec::new();
    let mut even = Vec::new();
    for i in 0..count {
        let lease = arena.upload(&[Instance::default()]);
        if i % 2 == 0 {
            even.push(lease);
        } else {
            odd.push(lease);
        }
    }
    drop(even);
    drop(odd);
    let serial = arena.begin_frame();
    arena.collect(Completed::new(serial - 1));
    assert_eq!(arena.stats().pending, count as u64);
    (arena, Completed::new(serial))
}

#[test]
fn one_frame_reclaims_at_most_one_batch() {
    let count = COLLECT_BATCH + 1;
    let (arena, done) = retire_burst(count);
    let _held = arena.hold_reclaimer();
    arena.collect(done);
    assert_eq!(
        arena.stats().pending,
        1,
        "the next release needs an off-frame owner"
    );
}

#[test]
#[cfg(all(target_os = "linux", feature = "linux-preview"))]
fn a_reused_packet_starts_a_new_budget_when_it_copies_the_next_submission() {
    let (arena, done) = retire_burst(2 * COLLECT_BATCH);
    let _held = arena.hold_reclaimer();
    let mut packet = Frame::new();
    arena.collect_frame(done, &packet.reclaims);
    assert_eq!(arena.reclaim_stats().eligible, COLLECT_BATCH);
    packet.copy_submission_from(&Frame::new());
    arena.collect_frame(done, &packet.reclaims);
    assert_eq!(arena.reclaim_stats().eligible, 0);
}

#[test]
fn capture_and_discard_share_the_frame_budget_and_protect_later_drops() {
    let (arena, heap) = arena(1024);
    let held = arena.hold_reclaimer();
    let mut frame = Frame::new();
    let old: Vec<_> = (0..128)
        .map(|_| arena.upload(&[Instance::default()]))
        .collect();
    let discarded: Vec<_> = (0..768)
        .map(|_| arena.upload(&[Instance::default()]))
        .collect();
    let later = arena.upload(&marked(128, 7.0));
    let protected = later.range();
    drop(old);
    let serial = arena.begin_frame();
    drop(discarded);
    arena.collect_after_discard(Completed::new(serial - 1), &frame.reclaims);
    assert_eq!(
        arena.stats().free,
        0,
        "a submitted reader is still in flight"
    );
    let done = Completed::new(serial);
    arena.collect_frame(done, &frame.reclaims);
    assert_eq!(arena.stats().free, 128, "only the first tag completed");
    arena.collect_after_discard(done, &frame.reclaims);
    assert_eq!(arena.stats().free, 256);
    assert_eq!(arena.reclaim_stats().eligible, 640);
    drop(later);
    // the next frame reuses the discarded serial. earlier proofs may
    // neither retract the eligible prefix nor extend it to the new drop.
    arena.collect_frame(done, &frame.reclaims);
    arena.collect_frame(Completed::new(0), &frame.reclaims);
    assert_eq!(arena.stats().free, 256);
    assert_eq!(arena.reclaim_stats().eligible, 640);
    frame.begin(frame.size(), frame.scale(), frame.clear());
    arena.collect_frame(done, &frame.reclaims);
    assert_eq!(arena.stats().free, 512);
    drop(held);
    arena.wait_for_reclaims();
    assert_eq!(arena.reclaim_stats().worker_reclaims, 384);
    assert_eq!(arena.stats().pending, 128);
    let reused = arena.upload(&marked(896, 3.0));
    let pressure = arena.upload(&marked(128, 4.0));
    assert_eq!((reused.range().block, pressure.range().block), (0, 1));
    assert_eq!(heap.read(protected), marked(128, 7.0));
    arena.collect(Completed::new(arena.begin_frame()));
    assert_eq!(arena.upload(&marked(128, 5.0)).range(), protected);
}

#[test]
#[ignore = "release-mode retirement timing probe"]
fn audit_retire_burst() {
    for count in [1000, 10_000, 100_000, 500_000] {
        let mut samples = [Duration::ZERO; 11];
        for sample in &mut samples {
            let (arena, done) = retire_burst(count);
            let start = Instant::now();
            arena.collect(done);
            *sample = start.elapsed();
            arena.wait_for_reclaims();
            let stats = arena.stats();
            assert_eq!(stats.pending, 0);
            assert_eq!(stats.free_ranges, u64::from(stats.blocks));
        }
        samples.sort_unstable();
        eprintln!(
            "ranges={count} median={:?} worst={:?}",
            samples[5], samples[10]
        );
    }
}

#[test]
#[ignore = "release-mode arena lifecycle timing probe"]
fn audit_arena_lifecycle() {
    let mut starts = [Duration::ZERO; 101];
    let mut stops = starts;
    for (start, stop) in starts.iter_mut().zip(&mut stops) {
        let at = Instant::now();
        let pair = std::hint::black_box(arena(crate::arena::DEFAULT_BLOCK_CAPACITY));
        *start = at.elapsed();
        let at = Instant::now();
        drop(pair);
        *stop = at.elapsed();
    }
    starts.sort_unstable();
    stops.sort_unstable();
    eprintln!(
        "start median={:?} worst={:?} stop median={:?} worst={:?}",
        starts[50], starts[100], stops[50], stops[100]
    );
}
