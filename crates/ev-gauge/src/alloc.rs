//! A counting allocator. It counts per thread, so a sample sees only
//! what the measuring thread allocated, whatever other threads do.
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::{Cell, RefCell};

thread_local! {
    // const init and no destructor: touching these never allocates.
    static ALLOCS: Cell<u64> = const { Cell::new(0) };
    static BYTES: Cell<u64> = const { Cell::new(0) };
    // the trap: armed by a test around work that must not allocate
    static ARMED: Cell<bool> = const { Cell::new(false) };
    static TRAPPED: RefCell<Option<String>> = const { RefCell::new(None) };
    // the trace: every allocation of an armed thread keeps its backtrace
    static TRACING: Cell<bool> = const { Cell::new(false) };
    static TRACE: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// A `GlobalAlloc` that forwards to the system allocator and counts, per
/// thread, allocations and requested bytes. `alloc`, `alloc_zeroed` and
/// `realloc` each count as one allocation; `dealloc` is not counted.
pub struct Counting;

fn count(bytes: usize) {
    // try_with: a thread that is exiting may have lost its TLS, and an
    // allocator must not panic.
    let _ = ALLOCS.try_with(|a| a.set(a.get() + 1));
    let _ = BYTES.try_with(|b| b.set(b.get() + bytes as u64));
    if ARMED.try_with(Cell::get).unwrap_or(false) {
        trap();
    }
    if TRACING.try_with(Cell::get).unwrap_or(false) {
        trace();
    }
}

/// Keeps the backtrace of one allocation of a tracing thread. The
/// capture's own allocations are neither counted nor traced.
#[cold]
#[inline(never)]
fn trace() {
    let _ = TRACING.try_with(|on| on.set(false));
    let (allocs, bytes) = thread_counts();
    let trace = std::backtrace::Backtrace::force_capture().to_string();
    let _ = TRACE.try_with(|all| {
        if let Ok(mut all) = all.try_borrow_mut() {
            all.push(trace);
        }
    });
    let _ = ALLOCS.try_with(|a| a.set(allocs));
    let _ = BYTES.try_with(|b| b.set(bytes));
    let _ = TRACING.try_with(|on| on.set(true));
}

/// The first allocation of an armed thread keeps its backtrace. Disarm
/// before capturing: the capture allocates.
#[cold]
#[inline(never)]
fn trap() {
    let _ = ARMED.try_with(|armed| armed.set(false));
    // the capture's own allocations are not the measured work's
    let (allocs, bytes) = thread_counts();
    let trace = std::backtrace::Backtrace::force_capture().to_string();
    let _ = ALLOCS.try_with(|a| a.set(allocs));
    let _ = BYTES.try_with(|b| b.set(bytes));
    let _ = TRAPPED.try_with(|slot| {
        if let Ok(mut slot) = slot.try_borrow_mut() {
            *slot = Some(trace);
        }
    });
}

/// Arms the trap on the current thread: the next allocation records
/// where it came from, for [`take_trap`]. An armed thread pays one flag
/// read per allocation; an unarmed one pays the same read and nothing
/// else.
pub fn arm_trap() {
    let _ = TRAPPED.try_with(|slot| {
        if let Ok(mut slot) = slot.try_borrow_mut() {
            *slot = None;
        }
    });
    let _ = ARMED.try_with(|armed| armed.set(true));
}

/// Disarms the trap and takes the backtrace of the first allocation
/// since [`arm_trap`], if there was one.
pub fn take_trap() -> Option<String> {
    let _ = ARMED.try_with(|armed| armed.set(false));
    TRAPPED
        .try_with(|slot| slot.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten()
}

/// Starts keeping the backtrace of every allocation of the current
/// thread, for [`take_trace`]: a diagnostic for listing the allocation
/// sites of a piece of work, not for timed runs (each capture takes
/// microseconds).
pub fn arm_trace() {
    let _ = TRACE.try_with(|all| {
        if let Ok(mut all) = all.try_borrow_mut() {
            all.clear();
        }
    });
    let _ = TRACING.try_with(|on| on.set(true));
}

/// Stops tracing and takes the backtraces, one per allocation since
/// [`arm_trace`], in order.
pub fn take_trace() -> Vec<String> {
    let _ = TRACING.try_with(|on| on.set(false));
    TRACE
        .try_with(|all| {
            all.try_borrow_mut()
                .map(|mut all| std::mem::take(&mut *all))
                .unwrap_or_default()
        })
        .unwrap_or_default()
}

/// Groups backtraces from [`take_trace`] by their allocation site: the
/// first `depth` frames whose symbol contains one of `keep` (for
/// example the crate names that matter), innermost first. Returns the
/// sites with how many allocations each made, largest first.
pub fn sites(traces: &[String], keep: &[&str], depth: usize) -> Vec<(usize, String)> {
    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for trace in traces {
        let frames: Vec<&str> = trace
            .lines()
            .filter(|line| {
                let line = line.trim_start();
                line.split_once(':')
                    .is_some_and(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            })
            .filter(|line| keep.iter().any(|k| line.contains(k)))
            .map(|line| line.trim_start().split_once(": ").map_or(line, |(_, s)| s))
            .take(depth)
            .collect();
        *counts.entry(frames.join(" < ")).or_default() += 1;
    }
    let mut sites: Vec<(usize, String)> = counts.into_iter().map(|(k, v)| (v, k)).collect();
    sites.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    sites
}

// SAFETY: every method forwards to `System` with the caller's arguments,
// so `System`'s contract carries over; counting touches only
// thread-local cells.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        // SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        // SAFETY: the caller upholds `GlobalAlloc::alloc_zeroed`'s contract.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count(new_size);
        // SAFETY: the caller upholds `GlobalAlloc::realloc`'s contract.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller upholds `GlobalAlloc::dealloc`'s contract.
        unsafe { System.dealloc(ptr, layout) }
    }
}

/// `(allocations, bytes)` made by the current thread since it started.
/// Zero when `Counting` is not the global allocator.
pub fn thread_counts() -> (u64, u64) {
    let allocs = ALLOCS.try_with(Cell::get).unwrap_or(0);
    let bytes = BYTES.try_with(Cell::get).unwrap_or(0);
    (allocs, bytes)
}

/// True when `Counting` is the global allocator: a small allocation
/// changes the count.
pub fn installed() -> bool {
    let before = thread_counts().0;
    drop(std::hint::black_box(Box::new(0u8)));
    thread_counts().0 != before
}
