use std::sync::Arc;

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

#[test]
fn a_collected_range_is_reused_and_split() {
    let (arena, _) = arena(100);
    let a = arena.upload(&marked(30, 1.0));
    let _b = arena.upload(&marked(30, 2.0));
    let _c = arena.upload(&marked(30, 3.0));
    drop(a);
    assert_eq!(arena.begin_frame(), 1);
    arena.collect(Completed::new(1));
    let d = arena.upload(&marked(20, 4.0));
    assert_eq!(
        d.range(),
        Range {
            block: 0,
            start: 0,
            len: 20
        },
        "the hole fits"
    );
    let e = arena.upload(&marked(10, 5.0));
    assert_eq!(e.range().start, 20, "the rest of the hole is next");
    let f = arena.upload(&marked(10, 6.0));
    assert_eq!(f.range().start, 90, "then the tail of the block");
}

#[test]
fn no_reuse_before_the_frame_that_may_read_it_completes() {
    let (arena, heap) = arena(100);
    let a = arena.upload(&marked(60, 1.0));
    let a_range = a.range();
    drop(a);
    assert_eq!(arena.begin_frame(), 1);
    // frame 1 is still in flight: collecting 0 frees nothing
    arena.collect(Completed::new(0));
    let stats = arena.stats();
    assert_eq!((stats.live, stats.pending, stats.free), (0, 60, 40));
    let b = arena.upload(&marked(60, 2.0));
    assert_eq!(
        b.range().block,
        1,
        "the pending range is not reused: a new block opens"
    );
    assert_eq!(
        heap.read(a_range),
        marked(60, 1.0),
        "and its data is intact"
    );
    arena.collect(Completed::new(1));
    assert_eq!(arena.stats().pending, 0);
    let c = arena.upload(&marked(60, 3.0));
    assert_eq!(
        c.range(),
        a_range,
        "after the frame completes it is reusable"
    );
}

#[test]
fn a_release_waits_for_the_next_frame_even_before_any_frame() {
    let (arena, _) = arena(10);
    let a = arena.upload(&marked(10, 1.0));
    let a_range = a.range();
    drop(a);
    // the frame being assembled may already name the range
    arena.collect(Completed::new(0));
    assert_eq!(arena.stats().pending, 10);
    assert_eq!(arena.begin_frame(), 1);
    arena.collect(Completed::new(1));
    assert_eq!(arena.upload(&marked(10, 2.0)).range(), a_range);
    assert_eq!(arena.stats().blocks, 1);
}

#[test]
fn a_release_after_a_frame_began_waits_for_the_following_one() {
    let (arena, _) = arena(10);
    let a = arena.upload(&marked(10, 1.0));
    assert_eq!(arena.begin_frame(), 1);
    drop(a);
    // frame 1 began before the release, but frame 2 may still draw it
    arena.collect(Completed::new(1));
    assert_eq!(arena.stats().pending, 10);
    assert_eq!(arena.begin_frame(), 2);
    arena.collect(Completed::new(2));
    assert_eq!(arena.stats().pending, 0);
}

#[test]
fn adjacent_free_ranges_coalesce() {
    let (arena, _) = arena(30);
    let mut ranges: Vec<Option<Lease>> = (0u8..3)
        .map(|i| Some(arena.upload(&marked(10, f32::from(i)))))
        .collect();
    // release out of order so merging happens on both sides
    for i in [0, 2, 1] {
        drop(ranges[i].take());
    }
    let frame = arena.begin_frame();
    arena.collect(Completed::new(frame));
    let whole = arena.upload(&marked(30, 9.0));
    assert_eq!(
        whole.range(),
        Range {
            block: 0,
            start: 0,
            len: 30
        }
    );
    assert_eq!(arena.stats().blocks, 1, "no growth was needed");
}

#[test]
fn stats_add_up() {
    let (arena, _) = arena(50);
    let a = arena.upload(&marked(20, 1.0));
    let _b = arena.upload(&marked(10, 2.0));
    drop(a);
    let stats = arena.stats();
    assert_eq!(
        (stats.blocks, stats.live, stats.pending, stats.free),
        (1, 10, 20, 20)
    );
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

#[test]
fn eight_threads_upload_and_release_without_overlap() {
    const THREADS: u64 = 8;
    const OPS: u64 = 2_500; // 20k operations in all
    let (arena, heap) = arena(512);
    let workers: Vec<_> = (0..THREADS)
        .map(|t| {
            let (arena, heap) = (arena.clone(), heap.clone());
            std::thread::spawn(move || {
                let mut rng = XorShift(0x2545_F491_4F6C_DD1D ^ (t + 1));
                let mut live: Vec<(Lease, f32)> = Vec::new();
                for op in 0..OPS {
                    let r = rng.next();
                    if live.len() < 24 && !r.is_multiple_of(3) {
                        let len = 1 + usize::try_from(rng.next() % 64).unwrap();
                        let mark = f32::from(u16::try_from(t * OPS + op).unwrap());
                        live.push((arena.upload(&marked(len, mark)), mark));
                    } else if !live.is_empty() {
                        let i = usize::try_from(rng.next() % live.len() as u64).unwrap();
                        let (lease, mark) = live.swap_remove(i);
                        let range = lease.range();
                        assert_eq!(heap.read(range), marked(range.len as usize, mark));
                        drop(lease);
                    }
                    if op % 50 == 0 {
                        let frame = arena.begin_frame();
                        arena.collect(Completed::new(frame.saturating_sub(1)));
                    }
                }
                live
            })
        })
        .collect();
    let mut live: Vec<(Lease, f32)> = workers
        .into_iter()
        .flat_map(|w| w.join().unwrap())
        .collect();

    // live ranges are disjoint and still hold what their owner wrote
    live.sort_by_key(|(l, _)| (l.range().block, l.range().start));
    for pair in live.windows(2) {
        let (a, b) = (pair[0].0.range(), pair[1].0.range());
        assert!(
            a.block != b.block || a.start + a.len <= b.start,
            "{a:?} overlaps {b:?}"
        );
    }
    for (lease, mark) in &live {
        let range = lease.range();
        assert_eq!(heap.read(range), marked(range.len as usize, *mark));
    }
    let sum: u64 = live.iter().map(|(l, _)| u64::from(l.range().len)).sum();
    let stats = arena.stats();
    assert_eq!(stats.live, sum);
    assert_eq!(
        stats.live + stats.free + stats.pending,
        u64::from(stats.blocks) * 512
    );

    // releasing everything and collecting merges each block back to one run
    drop(live);
    let frame = arena.begin_frame();
    arena.collect(Completed::new(frame));
    arena.wait_for_reclaims();
    let stats = arena.stats();
    assert_eq!((stats.live, stats.pending), (0, 0));
    assert_eq!(stats.free, u64::from(stats.blocks) * 512);
    let _held: Vec<Lease> = (0..stats.blocks)
        .map(|_| arena.upload(&marked(512, 1.0)))
        .collect();
    assert_eq!(
        arena.stats().blocks,
        stats.blocks,
        "every block coalesced to one run"
    );
}
