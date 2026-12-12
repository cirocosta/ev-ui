//! The prepare pool: worker threads shared by every surface of the
//! process, fed from one priority queue (lowest priority number first, then
//! first submitted).
//!
//! Contract:
//!
//! - A worker holds the queue lock only to pop a job, never while running
//!   it. Workers block on a condition variable when the queue is empty;
//!   nothing spins.
//! - cancel and pop remove one live entry in O(log n). no operation
//!   scans the heap or leaves cancelled jobs for a worker to traverse.
//! - Each worker owns one reusable [`ChunkBuilder`].
//! - Queueing allocates nothing once the queue has grown to its working
//!   size: a job is a slot (reused through a free list) naming a token the
//!   job's [`Target`] resolves, and the heap holds plain entries. Chunks
//!   the UI thread no longer needs are queued for the workers to free, so
//!   the UI thread does not free what a worker built.
//! - Dropping the pool and every surface built on it stops and joins every
//!   worker. Queued jobs are dropped; a running job finishes first. A
//!   surface keeps the workers alive, so dropping the pool handle early
//!   does not strand its jobs.
//!
//! [`Pool::inline`] has no threads: the caller runs queued jobs with
//! [`Pool::run_pending`], in priority order, which makes scheduling tests
//! exact.
//!
//! Limits: a job that panics takes its worker down, and the pool runs on
//! with fewer workers.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

use ev_draw::arena::Arena;
use ev_draw::atlas::Atlas;
use ev_draw::chunk::ChunkBuilder;
use ev_draw::text::Shaper;

use super::state::HeldBox;

/// What a job runs with: the worker's builder and the shared text and
/// drawing state.
pub(super) struct Worker<'a> {
    pub builder: &'a mut ChunkBuilder,
    pub shaper: &'a dyn Shaper,
    pub atlas: &'a Atlas,
    pub arena: &'a Arena,
    pub wake: &'a (dyn Fn() + Send + Sync),
}

/// Whoever owns the payload of queued jobs: a job is a `token` that the
/// target resolves when it runs, so a job needs no allocation of its own.
pub(super) trait Target: Send + Sync {
    /// Runs the job parked under `token`.
    fn run(&self, token: u32, worker: &mut Worker<'_>);
}

/// A job to queue.
pub(super) struct Submission {
    /// Lower runs first.
    pub prio: u32,
    pub target: Arc<dyn Target>,
    pub token: u32,
    /// Queued only if this cancel of the same batch succeeded: a job that
    /// takes the place of one that moves up the queue.
    pub replaces: Option<u32>,
}

/// each hold covers at most this many cancels, submissions and chunk
/// transfers, counting a whole buffer swap as one. workers can pop
/// between holds. each cancel or submission repairs one heap path.
pub(super) const BATCH_OPS: usize = 256;

/// What a surface asks of the pool in one layout: the jobs to cancel, the
/// jobs to queue, and the chunks to free. Its vectors keep their capacity
/// between layouts, so a steady frame allocates nothing.
#[derive(Default)]
pub(super) struct Batch {
    /// Handles to cancel.
    pub cancels: Vec<Handle>,
    /// Out: whether each of `cancels` was cancelled (false: it already
    /// runs, and its result will arrive).
    pub cancelled: Vec<bool>,
    /// Jobs to queue, after the cancels.
    pub jobs: Vec<Submission>,
    /// Out: the handle of each of `jobs`; `NO_HANDLE` for one that was
    /// not queued because the cancel it replaces failed.
    pub handles: Vec<Handle>,
    /// Chunks for the workers to free.
    pub spent: Vec<HeldBox>,
}

/// Names a queued job; stale once the job ran or left the queue.
pub(super) type Handle = u64;

/// The handle of a job that was not submitted yet.
pub(super) const NO_HANDLE: Handle = u64::MAX;

fn handle(slot: u32, generation: u32) -> Handle {
    (u64::from(generation) << 32) | u64::from(slot)
}

/// a live slot points back at its entry, so cancel never searches the heap.
struct Slot {
    generation: u32,
    at: usize,
    job: Option<(Arc<dyn Target>, u32)>,
}

/// the smallest priority wins, then the oldest submission.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Entry {
    prio: u32,
    seq: u64,
    slot: u32,
}

struct Queue {
    heap: Vec<Entry>,
    slots: Vec<Slot>,
    free: Vec<u32>,
    seq: u64,
    shutdown: bool,
    /// Chunks the UI thread is done with: workers free them.
    grave: Vec<HeldBox>,
}

impl Queue {
    fn new() -> Self {
        Self {
            heap: Vec::new(),
            slots: Vec::new(),
            free: Vec::new(),
            seq: 0,
            shutdown: false,
            // a sweep step retires about this many chunks: room for a few
            grave: Vec::with_capacity(4096),
        }
    }

    fn swap(&mut self, a: usize, b: usize) {
        self.heap.swap(a, b);
        self.slots[self.heap[a].slot as usize].at = a;
        self.slots[self.heap[b].slot as usize].at = b;
    }

    fn sift_up(&mut self, mut at: usize) {
        while at > 0 {
            let parent = (at - 1) / 2;
            if self.heap[parent] <= self.heap[at] {
                break;
            }
            self.swap(parent, at);
            at = parent;
        }
    }

    fn remove(&mut self, mut at: usize) -> Option<(Arc<dyn Target>, u32)> {
        let removed = self.heap.swap_remove(at);
        let slot = &mut self.slots[removed.slot as usize];
        slot.generation = slot.generation.wrapping_add(1);
        self.free.push(removed.slot);
        let job = slot.job.take();

        // the former last entry can violate its parent or its children,
        // never both. repair just that path and its slot back-pointers.
        if at < self.heap.len() {
            self.slots[self.heap[at].slot as usize].at = at;
            if at > 0 && self.heap[at] < self.heap[(at - 1) / 2] {
                self.sift_up(at);
            } else {
                while 2 * at + 1 < self.heap.len() {
                    let mut child = 2 * at + 1;
                    if child + 1 < self.heap.len() && self.heap[child + 1] < self.heap[child] {
                        child += 1;
                    }
                    if self.heap[at] <= self.heap[child] {
                        break;
                    }
                    self.swap(at, child);
                    at = child;
                }
            }
        }
        job
    }

    /// Cancels a job that has not started.
    fn cancel(&mut self, handle: Handle) -> bool {
        if handle == NO_HANDLE {
            return false;
        }
        #[allow(clippy::cast_possible_truncation)] // the halves of the handle
        let (slot, generation) = (handle as u32, (handle >> 32) as u32);
        let Some(s) = self.slots.get(slot as usize) else {
            return false;
        };
        if s.generation != generation || s.job.is_none() {
            return false;
        }
        self.remove(s.at).is_some()
    }

    /// Queues a job and returns its handle.
    fn push(&mut self, job: Submission) -> Handle {
        self.seq += 1;
        let slots = &mut self.slots;
        let slot = self.free.pop().unwrap_or_else(|| {
            slots.push(Slot {
                generation: 0,
                at: 0,
                job: None,
            });
            u32::try_from(slots.len() - 1).unwrap_or(u32::MAX)
        });
        let s = &mut self.slots[slot as usize];
        s.at = self.heap.len();
        s.job = Some((job.target, job.token));
        let queued = handle(slot, s.generation);
        self.heap.push(Entry {
            prio: job.prio,
            seq: self.seq,
            slot,
        });
        self.sift_up(self.heap.len() - 1);
        queued
    }

    fn pop(&mut self) -> Option<(Arc<dyn Target>, u32)> {
        self.heap.first()?;
        self.remove(0)
    }
}

pub(super) struct Shared {
    queue: Mutex<Queue>,
    wake_workers: Condvar,
    pub shaper: Arc<dyn Shaper>,
    pub atlas: Atlas,
    pub arena: Arena,
    pub wake: Arc<dyn Fn() + Send + Sync>,
    inline_builder: Mutex<ChunkBuilder>,
    /// What the UI thread's calls (`submit`, `cancel`) took of the queue
    /// lock: acquisitions, and nanoseconds spent waiting for it. For the
    /// perf cases.
    #[cfg(feature = "perf")]
    ui_lock: LockCount,
}

/// A count of lock acquisitions and the time spent waiting for them.
#[cfg(feature = "perf")]
#[derive(Default)]
struct LockCount {
    acquisitions: std::sync::atomic::AtomicU64,
    wait_nanos: std::sync::atomic::AtomicU64,
    /// The longest the lock was held by one acquisition of a batch.
    hold_max_nanos: std::sync::atomic::AtomicU64,
}

#[cfg(feature = "perf")]
impl LockCount {
    fn note_hold(&self, held: std::time::Duration) {
        let nanos = u64::try_from(held.as_nanos()).unwrap_or(u64::MAX);
        self.hold_max_nanos
            .fetch_max(nanos, std::sync::atomic::Ordering::Relaxed);
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    /// The queue lock, taken by the UI thread: under the `perf` feature
    /// the acquisition and the wait for it are counted.
    fn ui_locked(&self) -> MutexGuard<'_, Queue> {
        #[cfg(feature = "perf")]
        {
            use std::sync::atomic::Ordering::Relaxed;
            let start = std::time::Instant::now();
            let guard = locked(&self.queue);
            let waited = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
            self.ui_lock.acquisitions.fetch_add(1, Relaxed);
            self.ui_lock.wait_nanos.fetch_add(waited, Relaxed);
            guard
        }
        #[cfg(not(feature = "perf"))]
        locked(&self.queue)
    }

    /// Carries out a batch: cancels `cancels`, queues `jobs` and hands
    /// `spent` chunks to the workers to free, taking the queue lock once
    /// per [`BATCH_OPS`] operations (once for a typical frame). The
    /// vectors of the batch come back empty, except `cancelled` and
    /// `handles`, which answer `cancels` and `jobs`, in order.
    pub fn apply(&self, batch: &mut Batch) {
        batch.cancelled.clear();
        batch.handles.clear();
        if batch.cancels.is_empty() && batch.jobs.is_empty() && batch.spent.is_empty() {
            return;
        }
        let queued = !batch.jobs.is_empty();
        let mut cancels = batch.cancels.drain(..).peekable();
        let mut jobs = batch.jobs.drain(..).peekable();
        loop {
            let mut guard = self.ui_locked();
            #[cfg(feature = "perf")]
            let held = std::time::Instant::now();
            let q = &mut *guard;
            let mut budget = BATCH_OPS;
            while budget > 0
                && let Some(handle) = cancels.next()
            {
                batch.cancelled.push(q.cancel(handle));
                budget -= 1;
            }
            // a job waits for the cancels, which all came first
            while budget > 0
                && let Some(job) = jobs.next()
            {
                let skipped = job
                    .replaces
                    .is_some_and(|k| !batch.cancelled.get(k as usize).copied().unwrap_or(false));
                batch
                    .handles
                    .push(if skipped { NO_HANDLE } else { q.push(job) });
                budget -= 1;
            }
            // a bulk removal hands off the whole buffer when possible.
            // with a backlog, move only a bounded tail per hold. as with
            // the job vectors, growth costs are amortized. publishing a
            // bulk edit remains proportional to the edit, outside layout.
            if budget > 0 && !batch.spent.is_empty() {
                if q.grave.is_empty() && batch.spent.len() > BATCH_OPS {
                    std::mem::swap(&mut q.grave, &mut batch.spent);
                } else {
                    let start = batch.spent.len().saturating_sub(budget);
                    q.grave.extend(batch.spent.drain(start..));
                }
            }
            let done = cancels.peek().is_none() && jobs.peek().is_none() && batch.spent.is_empty();
            #[cfg(feature = "perf")]
            self.ui_lock.note_hold(held.elapsed());
            drop(guard);
            if done {
                break;
            }
        }
        if queued {
            self.wake_workers.notify_all();
        } else {
            self.wake_workers.notify_one();
        }
    }

    /// Cancels a job that has not started. False when it already runs (or
    /// ran): its result will arrive.
    pub fn cancel(&self, handle: Handle) -> bool {
        self.ui_locked().cancel(handle)
    }

    // a chunk can own application data whose destructor calls back into
    // the pool. keep the buffer for the next batch when it is still free.
    fn free_spent(&self) {
        let mut q = locked(&self.queue);
        if q.grave.is_empty() {
            return;
        }
        let mut spent = std::mem::take(&mut q.grave);
        drop(q);
        spent.clear();
        let mut q = locked(&self.queue);
        if q.grave.is_empty() && q.grave.capacity() < spent.capacity() {
            q.grave = spent;
        }
    }

    fn run(&self, target: &dyn Target, token: u32, builder: &mut ChunkBuilder) {
        let mut worker = Worker {
            builder,
            shaper: &*self.shaper,
            atlas: &self.atlas,
            arena: &self.arena,
            wake: &*self.wake,
        };
        target.run(token, &mut worker);
    }

    fn work(&self) {
        let mut builder = ChunkBuilder::new();
        let mut spent: Vec<HeldBox> = Vec::with_capacity(64);
        loop {
            let job = {
                let mut q = locked(&self.queue);
                loop {
                    if q.shutdown {
                        return;
                    }
                    if !q.grave.is_empty() {
                        std::mem::swap(&mut spent, &mut q.grave);
                    }
                    if let Some(job) = q.pop() {
                        break Some(job);
                    }
                    if !spent.is_empty() {
                        break None;
                    }
                    q = self
                        .wake_workers
                        .wait(q)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            };
            spent.clear();
            if let Some((target, token)) = job {
                self.run(&*target, token, &mut builder);
            }
        }
    }
}

/// Keeps the workers alive: the last clone to drop stops and joins them.
/// A surface holds one, so a pool whose handle was dropped (an
/// application's context that went out of scope) still serves the
/// surfaces built on it, instead of leaving their jobs to never run.
pub(super) struct Lifeline {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

impl Drop for Lifeline {
    fn drop(&mut self) {
        locked(&self.shared.queue).shutdown = true;
        self.shared.wake_workers.notify_all();
        for thread in self.threads.drain(..) {
            // a worker that panicked in a job has nothing more to say
            let _ = thread.join();
        }
    }
}

/// Worker threads shared by surfaces. Each native window starts its own pool.
pub struct Pool {
    shared: Arc<Shared>,
    life: Arc<Lifeline>,
}

impl Pool {
    /// Starts `threads` workers. `wake` tells the UI thread that results
    /// are ready; it is called only when a surface's result queue was empty,
    /// so a burst of results wakes once.
    pub fn new(
        threads: usize,
        shaper: Arc<dyn Shaper>,
        atlas: Atlas,
        arena: Arena,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue::new()),
            wake_workers: Condvar::new(),
            shaper,
            atlas,
            arena,
            wake,
            inline_builder: Mutex::new(ChunkBuilder::new()),
            #[cfg(feature = "perf")]
            ui_lock: LockCount::default(),
        });
        let threads = (0..threads)
            .map(|_| {
                let shared = Arc::clone(&shared);
                std::thread::spawn(move || shared.work())
            })
            .collect();
        let life = Arc::new(Lifeline {
            shared: Arc::clone(&shared),
            threads,
        });
        Self { shared, life }
    }

    /// A pool without threads: queued jobs run when the caller calls
    /// [`Pool::run_pending`].
    pub fn inline(shaper: Arc<dyn Shaper>, atlas: Atlas, arena: Arena) -> Self {
        Self::new(0, shaper, atlas, arena, Arc::new(|| {}))
    }

    /// Runs up to `max` queued jobs on the calling thread, in priority
    /// order, and returns how many ran.
    pub fn run_pending(&self, max: usize) -> usize {
        let mut ran = 0;
        self.shared.free_spent();
        while ran < max {
            let Some((target, token)) = locked(&self.shared.queue).pop() else {
                break;
            };
            self.shared
                .run(&*target, token, &mut locked(&self.shared.inline_builder));
            ran += 1;
        }
        ran
    }

    /// How many times the UI thread's calls took the queue lock, and the
    /// nanoseconds they waited for it, since the pool started.
    #[cfg(feature = "perf")]
    pub(crate) fn ui_lock_counts(&self) -> (u64, u64) {
        use std::sync::atomic::Ordering::Relaxed;
        let count = &self.shared.ui_lock;
        (
            count.acquisitions.load(Relaxed),
            count.wait_nanos.load(Relaxed),
        )
    }

    /// The longest one acquisition of a batch held the queue lock, in
    /// nanoseconds, since the pool started.
    #[cfg(feature = "perf")]
    pub(crate) fn ui_lock_hold_max(&self) -> u64 {
        self.shared
            .ui_lock
            .hold_max_nanos
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Jobs waiting to run, not counting cancelled ones.
    pub fn queued(&self) -> usize {
        let q = locked(&self.shared.queue);
        q.heap.len()
    }

    pub(super) fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    pub(super) fn life(&self) -> &Arc<Lifeline> {
        &self.life
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use ev_draw::arena::HeapBlocks;
    use ev_draw::text::FixedShaper;

    use super::*;

    fn parts() -> (Arc<dyn Shaper>, Atlas, Arena) {
        let arena = Arena::new(Arc::new(HeapBlocks::new()), 64);
        (Arc::new(FixedShaper), Atlas::default(), arena)
    }

    /// Records the tokens it ran.
    #[derive(Default)]
    struct Log(Mutex<Vec<u32>>);

    impl Target for Log {
        fn run(&self, token: u32, _: &mut Worker<'_>) {
            locked(&self.0).push(token);
        }
    }

    fn job(prio: u32, log: &Arc<Log>, token: u32) -> Submission {
        Submission {
            prio,
            target: Arc::clone(log) as Arc<dyn Target>,
            token,
            replaces: None,
        }
    }

    fn submit(pool: &Pool, jobs: Vec<Submission>) -> Vec<Handle> {
        let mut batch = Batch {
            jobs,
            ..Batch::default()
        };
        pool.shared().apply(&mut batch);
        assert!(batch.jobs.is_empty());
        batch.handles
    }

    #[test]
    fn retire_bulk_by_buffer_then_bound_backlogged_transfers() {
        let (s, a, r) = parts();
        let chunk = ChunkBuilder::new().finish(ev_draw::geom::Size::new(1., 1.), &r);
        let held = super::super::state::Held::wrap(chunk, 0, 0, 0);
        let pool = Pool::inline(s, a, r);
        let mut batch = Batch {
            spent: vec![Arc::clone(&held); BATCH_OPS * 32],
            ..Batch::default()
        };
        let ptr = batch.spent.as_ptr();
        pool.shared().apply(&mut batch);
        assert!(batch.spent.is_empty());
        assert_eq!(locked(&pool.shared().queue).grave.as_ptr(), ptr);

        batch.spent.resize(BATCH_OPS + 1, Arc::clone(&held));
        pool.shared().apply(&mut batch);
        assert!(batch.spent.is_empty());
        #[cfg(feature = "perf")]
        assert_eq!(pool.ui_lock_counts().0, 3);
        assert_eq!(Arc::strong_count(&held), BATCH_OPS * 33 + 2);
        pool.run_pending(0);
        assert_eq!(Arc::strong_count(&held), 1);
    }

    #[test]
    fn inline_runs_in_priority_then_submission_order() {
        let (s, a, r) = parts();
        let pool = Pool::inline(s, a, r);
        let log = Arc::new(Log::default());
        let jobs = vec![
            job(5, &log, 1),
            job(1, &log, 2),
            job(5, &log, 3),
            job(0, &log, 4),
        ];
        submit(&pool, jobs);
        assert_eq!(pool.queued(), 4);
        assert_eq!(pool.run_pending(3), 3);
        assert_eq!(*locked(&log.0), vec![4, 2, 1]);
        assert_eq!(pool.run_pending(10), 1);
        assert_eq!(*locked(&log.0), vec![4, 2, 1, 3]);
    }

    #[test]
    fn a_cancelled_job_never_runs_and_a_job_that_ran_cannot_be_cancelled() {
        let (s, a, r) = parts();
        let pool = Pool::inline(s, a, r);
        let log = Arc::new(Log::default());
        let handles = submit(&pool, vec![job(0, &log, 1), job(1, &log, 2)]);
        assert!(pool.shared().cancel(handles[1]));
        assert!(!pool.shared().cancel(handles[1]), "once is enough");
        assert_eq!(pool.queued(), 1);
        assert_eq!(pool.run_pending(10), 1);
        assert_eq!(*locked(&log.0), vec![1]);
        assert!(!pool.shared().cancel(handles[0]), "it already ran");
        assert!(!pool.shared().cancel(NO_HANDLE));
    }

    #[test]
    fn a_stale_handle_does_not_cancel_the_job_that_reuses_its_slot() {
        let (s, a, r) = parts();
        let pool = Pool::inline(s, a, r);
        let log = Arc::new(Log::default());
        let old = submit(&pool, vec![job(0, &log, 1)])[0];
        assert_eq!(pool.run_pending(10), 1);
        let new = submit(&pool, vec![job(0, &log, 2)])[0];
        assert_ne!(old, new);
        assert!(!pool.shared().cancel(old));
        assert_eq!(pool.queued(), 1);
        assert!(pool.shared().cancel(new));
    }

    #[test]
    fn a_job_that_replaces_another_is_queued_only_if_the_cancel_worked() {
        let (s, a, r) = parts();
        let pool = Pool::inline(s, a, r);
        let log = Arc::new(Log::default());
        let handles = submit(&pool, vec![job(5, &log, 1), job(5, &log, 2)]);
        // job 1 runs, so its cancel fails; job 2 waits, so its cancel works
        assert_eq!(pool.run_pending(1), 1);
        let again = |token, k| Submission {
            replaces: Some(k),
            ..job(0, &log, token)
        };
        let mut batch = Batch {
            cancels: vec![handles[0], handles[1]],
            jobs: vec![again(3, 0), again(4, 1)],
            ..Batch::default()
        };
        pool.shared().apply(&mut batch);
        assert_eq!(batch.cancelled, vec![false, true]);
        assert_eq!(batch.handles[0], NO_HANDLE, "its cancel failed");
        assert_ne!(batch.handles[1], NO_HANDLE);
        assert_eq!(pool.queued(), 1);
        assert_eq!(pool.run_pending(10), 1);
        assert_eq!(*locked(&log.0), vec![1, 4]);
    }

    #[test]
    fn a_long_batch_is_carried_out_whole_in_order() {
        let (s, a, r) = parts();
        let pool = Pool::inline(s, a, r);
        let log = Arc::new(Log::default());
        let n = 3 * u32::try_from(BATCH_OPS).unwrap_or(256) + 7;
        let first = submit(&pool, (0..n).map(|i| job(1, &log, i)).collect());
        // cancel every second one and queue as many again, in one batch
        let cancels: Vec<Handle> = first.iter().copied().step_by(2).collect();
        let mut batch = Batch {
            cancelled: Vec::new(),
            jobs: (0..n).map(|i| job(0, &log, n + i)).collect(),
            cancels,
            ..Batch::default()
        };
        let cancelled = batch.cancels.len();
        pool.shared().apply(&mut batch);
        assert_eq!(batch.cancelled.len(), cancelled);
        assert!(batch.cancelled.iter().all(|&c| c));
        assert_eq!(batch.handles.len(), n as usize);
        assert!(batch.handles.iter().all(|&h| h != NO_HANDLE));
        assert!(batch.cancels.is_empty() && batch.jobs.is_empty());
        assert_eq!(pool.run_pending(usize::MAX), n as usize + n as usize / 2);
        // the new jobs have the higher priority and go first, in order
        let ran = locked(&log.0).clone();
        assert_eq!(ran[..n as usize], (n..2 * n).collect::<Vec<_>>()[..]);
    }

    #[test]
    fn cancelled_jobs_do_not_pile_up_in_the_heap() {
        let (s, a, r) = parts();
        let pool = Pool::inline(s, a, r);
        let log = Arc::new(Log::default());
        for round in 0..200 {
            let jobs: Vec<Submission> = (0..10).map(|i| job(i, &log, round)).collect();
            for h in submit(&pool, jobs) {
                assert!(pool.shared().cancel(h));
            }
        }
        assert_eq!(pool.queued(), 0);
        assert!(locked(&pool.shared().queue).heap.len() < 200);
        // the slots are reused: the table stays near the heap's size
        assert!(locked(&pool.shared().queue).slots.len() < 200);
    }

    #[test]
    fn cancelling_interior_jobs_immediately_reuses_their_slots_and_preserves_order() {
        let (s, a, r) = parts();
        let pool = Pool::inline(s, a, r);
        let log = Arc::new(Log::default());
        let priority = |i: u32| i.wrapping_mul(47) % 113;
        let handles = submit(
            &pool,
            (0..4096).map(|i| job(priority(i), &log, i)).collect(),
        );
        for i in (0..4096).filter(|i| i % 3 != 0) {
            assert!(pool.shared().cancel(handles[i]));
        }
        let live = pool.queued();
        assert_eq!(locked(&pool.shared().queue).heap.len(), live);
        submit(
            &pool,
            (4096..6000).map(|i| job(priority(i), &log, i)).collect(),
        );
        assert_eq!(locked(&pool.shared().queue).slots.len(), 4096);
        let mut expected: Vec<_> = (0..4096).step_by(3).chain(4096..6000).collect();
        expected.sort_by_key(|&i| priority(i));
        assert_eq!(pool.run_pending(usize::MAX), expected.len());
        assert_eq!(*locked(&log.0), expected);
    }

    /// Counts runs and wakes.
    struct Count(Arc<AtomicUsize>);

    impl Target for Count {
        fn run(&self, _: u32, w: &mut Worker<'_>) {
            (w.wake)();
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn workers_run_jobs_and_join_on_drop() {
        let (s, a, r) = parts();
        let woken = Arc::new(AtomicUsize::new(0));
        let wake = {
            let woken = Arc::clone(&woken);
            Arc::new(move || {
                woken.fetch_add(1, Ordering::SeqCst);
            })
        };
        let pool = Pool::new(3, s, a, r, wake);
        let done = Arc::new(AtomicUsize::new(0));
        let target: Arc<dyn Target> = Arc::new(Count(Arc::clone(&done)));
        let jobs: Vec<Submission> = (0..50)
            .map(|i| Submission {
                replaces: None,
                prio: i,
                target: Arc::clone(&target),
                token: i,
            })
            .collect();
        submit(&pool, jobs);
        let deadline = Instant::now() + Duration::from_secs(5);
        while done.load(Ordering::SeqCst) < 50 {
            assert!(Instant::now() < deadline, "workers stalled");
            std::thread::yield_now();
        }
        drop(pool);
        assert_eq!(woken.load(Ordering::SeqCst), 50);
    }
}
