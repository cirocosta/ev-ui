//! The counting allocator and the instruction counter, installed for real.

use ev_gauge::alloc::{self, Counting};
#[cfg(target_os = "macos")]
use ev_gauge::cpu;
use ev_gauge::measure;

#[global_allocator]
static ALLOC: Counting = Counting;

#[test]
fn installed_is_detected() {
    assert!(alloc::installed());
}

#[test]
fn one_allocation_of_known_size() {
    let (v, sample) = measure(|| Vec::<u8>::with_capacity(64));
    assert_eq!(sample.allocs, 1);
    assert_eq!(sample.alloc_bytes, 64);
    drop(v);
}

#[test]
fn no_allocation_counts_zero() {
    let (_, sample) = measure(|| std::hint::black_box(1 + 1));
    assert_eq!(sample.allocs, 0);
    assert_eq!(sample.alloc_bytes, 0);
}

#[test]
fn other_threads_do_not_leak_in() {
    let ((), sample) = measure(|| {
        std::thread::spawn(|| {
            let v: Vec<u64> = Vec::with_capacity(1000);
            std::hint::black_box(v);
        })
        .join()
        .unwrap();
    });
    // spawning and joining allocate on this thread too, but the
    // other thread's 8000 bytes are not among them.
    assert!(sample.alloc_bytes < 8000, "{sample:?}");
}

#[test]
fn an_armed_trap_keeps_where_the_first_allocation_came_from() {
    #[inline(never)]
    fn allocates_here() -> Vec<u8> {
        // keep this distinct from once so optimized builds retain both sites.
        std::hint::black_box(Vec::with_capacity(31))
    }
    let before = alloc::thread_counts();
    alloc::arm_trap();
    let first = allocates_here();
    let second = std::hint::black_box(Vec::<u8>::with_capacity(8));
    // the backtrace's own allocations are not counted
    let after = alloc::thread_counts();
    assert_eq!((after.0 - before.0, after.1 - before.1), (2, 31 + 8));
    let trace = alloc::take_trap().expect("the allocation was trapped");
    assert!(trace.contains("allocates_here"), "{trace}");
    drop((first, second));
    // taking it disarms it: later allocations leave nothing
    drop(std::hint::black_box(Vec::<u8>::with_capacity(16)));
    assert!(alloc::take_trap().is_none());
}

#[test]
fn a_trace_keeps_every_allocation_and_groups_them_by_site() {
    #[inline(never)]
    fn once() -> Vec<u8> {
        std::hint::black_box(Vec::with_capacity(32))
    }
    #[inline(never)]
    fn twice() -> (Vec<u8>, Vec<u8>) {
        (
            std::hint::black_box(Vec::with_capacity(8)),
            std::hint::black_box(Vec::with_capacity(16)),
        )
    }
    let before = alloc::thread_counts();
    alloc::arm_trace();
    let a = once();
    let b = twice();
    let traces = alloc::take_trace();
    // the captures' own allocations are not counted
    assert_eq!(alloc::thread_counts().0 - before.0, 3);
    assert_eq!(traces.len(), 3);
    let sites = alloc::sites(&traces, &["once", "twice"], 1);
    assert_eq!(sites.len(), 2, "{sites:?}");
    assert_eq!(sites[0].0, 2);
    assert!(sites[0].1.contains("twice"), "{sites:?}");
    assert_eq!(sites[1].0, 1);
    assert!(sites[1].1.contains("once"), "{sites:?}");
    drop((a, b));
    // taking the trace stops it
    drop(std::hint::black_box(Vec::<u8>::with_capacity(16)));
    assert_eq!(alloc::take_trace().len(), 0);
}

#[test]
fn a_long_trace_counts_only_the_measured_allocations() {
    // more than 256, so the vector of traces grows while tracing
    const MADE: usize = 600;
    alloc::arm_trace();
    let before = alloc::thread_counts().0;
    let kept: Vec<Vec<u8>> = (0..MADE)
        .map(|_| std::hint::black_box(Vec::with_capacity(8)))
        .collect();
    // the one allocation of `collect`'s own buffer is among the counted
    let counted = alloc::thread_counts().0 - before;
    let traces = alloc::take_trace();
    assert_eq!(counted, traces.len() as u64, "a trace for each count");
    assert!(traces.len() > MADE, "{} traces", traces.len());
    drop(kept);
}

#[test]
fn an_unarmed_thread_traps_nothing() {
    drop(std::hint::black_box(Vec::<u8>::with_capacity(16)));
    assert!(alloc::take_trap().is_none());
}

#[test]
fn realloc_counts_once() {
    let mut v: Vec<u8> = Vec::with_capacity(8);
    let ((), sample) = measure(|| v.reserve_exact(4096));
    assert_eq!(sample.allocs, 1);
}

#[cfg(target_os = "macos")]
#[test]
fn instructions_grow_with_work() {
    let before = cpu::thread_instructions().expect("per-thread counters");
    let mut x = 0u64;
    for i in 0..1_000_000u64 {
        x = std::hint::black_box(x.wrapping_add(i));
    }
    let after = cpu::thread_instructions().unwrap();
    assert!(after - before > 1_000_000, "{before} -> {after}");
    let ((), sample) = measure(|| {
        for i in 0..100_000u64 {
            x = std::hint::black_box(x.wrapping_add(i));
        }
    });
    assert!(sample.instructions > 100_000, "{sample:?}");
}
