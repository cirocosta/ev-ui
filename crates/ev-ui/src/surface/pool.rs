//! A window's surfaces share preparation workers and one priority queue
//! (lowest priority number first, then first submitted).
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
//! - Dropping the last pool or surface handle signals workers to exit.
//!   Each worker finishes its current job and releases its own resources.
//!   Shutdown never waits for a running job or starts a cleanup thread.
//!
//! [`Pool::inline`] has no threads: the caller runs queued jobs with
//! [`Pool::run_pending`], in priority order, which makes scheduling tests
//! exact.
//!
//! a row prepare that unwinds reports a failure to its surface. the worker
//! starts its next job with a fresh builder.

use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use ev_draw::arena::Arena;
use ev_draw::atlas::Atlas;
use ev_draw::chunk::ChunkBuilder;
use ev_draw::text::Shaper;

use super::state::{HeldBox, Retired};
use crate::frame_wake::FrameWake;

// at most four snapshots per window, including those on worker threads.
// a step returns true to rejoin the back of this queue, behind surfaces.
const DRAFT_LIMIT: usize = 4;
type DraftStep = Box<dyn FnMut(&dyn Shaper) -> bool + Send>;

pub(super) enum PoolWake {
    Callback(Arc<dyn Fn() + Send + Sync>),
    #[cfg(any(
        target_os = "macos",
        test,
        all(target_os = "linux", feature = "linux-preview")
    ))]
    Window(ev_host::Waker),
}

impl PoolWake {
    /// a matching frame already owns the window's host signal. a custom
    /// callback still needs its independent empty-to-nonempty edge.
    pub fn first_result(&self, matched: bool) {
        match (self, matched) {
            (Self::Callback(wake), _) => wake(),
            #[cfg(any(
                target_os = "macos",
                test,
                all(target_os = "linux", feature = "linux-preview")
            ))]
            (Self::Window(host), false) => host.wake(),
            #[cfg(any(
                target_os = "macos",
                test,
                all(target_os = "linux", feature = "linux-preview")
            ))]
            (Self::Window(_), true) => {}
        }
    }
}

/// What a job runs with: the worker's builder and the shared text and
/// drawing state.
pub(super) struct Worker<'a> {
    pub builder: &'a mut ChunkBuilder,
    pub shaper: &'a dyn Shaper,
    pub atlas: &'a Atlas,
    pub arena: &'a Arena,
    pub wake: &'a PoolWake,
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
}

pub(super) enum Withdrawal {
    Cancel(Handle),
    Detach(Handle),
}

pub(super) enum JobOp {
    New(Submission),
    Reprice { handle: Handle, prio: u32 },
}

/// each hold covers at most this many cancels, job operations and chunk
/// transfers, counting a whole buffer swap as one. workers can pop
/// between holds. each cancel, detach or insertion repairs one heap path.
pub(super) const BATCH_OPS: usize = 256;

/// What a surface asks of the pool in one layout: the jobs to cancel, the
/// jobs to queue, and the chunks to free. Its vectors keep their capacity
/// between layouts, so a steady frame allocates nothing.
#[derive(Default)]
pub(super) struct Batch {
    /// Withdrawals in planning order, before new jobs or reprices.
    pub withdrawals: Vec<Withdrawal>,
    /// Out: whether each cancel in the withdrawals succeeded; detaches
    /// retain the slot and token, and are answered when repriced.
    pub cancelled: Vec<bool>,
    /// New jobs and priority changes, in submission order after withdrawals.
    pub jobs: Vec<JobOp>,
    /// Out: the handle of each operation; `NO_HANDLE` if a job already ran.
    pub handles: Vec<Handle>,
    /// Chunks for the workers to free.
    pub spent: Vec<HeldBox>,
}

/// Names a queued job; stale once the job ran or left the queue.
pub(super) type Handle = u64;

/// The handle of a job that was not submitted yet.
pub(super) const NO_HANDLE: Handle = u64::MAX;

// a live slot temporarily absent from the heap during repricing.
const DETACHED: usize = usize::MAX;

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
    // one closed surface can wait for an idle worker
    retired: Option<Retired>,
    // one large field can be reclaimed in blocks between prepares.
    releasing: bool,
    release: Option<Box<dyn FnMut() -> bool + Send>>,
    drafts: VecDeque<DraftStep>,
    active_drafts: usize,
    // all fields waiting for capacity share one frame ticket. remember
    // how long the oldest has waited, without holding any field alive.
    draft_wait: Option<(FrameWake, u32)>,
    draft_turn: u32,
    #[cfg(test)]
    before_wait: Option<std::sync::mpsc::Sender<()>>,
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
            retired: None,
            releasing: false,
            release: None,
            drafts: VecDeque::new(),
            active_drafts: 0,
            draft_wait: None,
            draft_turn: 0,
            #[cfg(test)]
            before_wait: None,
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

    fn sift_down(&mut self, mut at: usize) {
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

    fn remove_entry(&mut self, at: usize) -> u32 {
        let removed = self.heap.swap_remove(at);
        // the former last entry can violate its parent or its children,
        // never both. repair just that path and its slot back-pointers.
        if at < self.heap.len() {
            self.slots[self.heap[at].slot as usize].at = at;
            if at > 0 && self.heap[at] < self.heap[(at - 1) / 2] {
                self.sift_up(at);
            } else {
                self.sift_down(at);
            }
        }
        removed.slot
    }

    fn release_slot(&mut self, removed: u32) -> Option<(Arc<dyn Target>, u32)> {
        let slot = &mut self.slots[removed as usize];
        slot.generation = slot.generation.wrapping_add(1);
        self.free.push(removed);
        slot.job.take()
    }

    fn remove(&mut self, at: usize) -> Option<(Arc<dyn Target>, u32)> {
        let removed = self.remove_entry(at);
        self.release_slot(removed)
    }

    fn live_slot(&self, handle: Handle) -> Option<usize> {
        if handle == NO_HANDLE {
            return None;
        }
        #[allow(clippy::cast_possible_truncation)] // the halves of the handle
        let (slot, generation) = (handle as u32 as usize, (handle >> 32) as u32);
        let s = self.slots.get(slot)?;
        (s.generation == generation && s.job.is_some()).then_some(slot)
    }

    /// only a job still in the queue can give way to inline preparation.
    fn queued_slot(&self, handle: Handle) -> Option<usize> {
        self.live_slot(handle)
            .filter(|&slot| self.slots[slot].at != DETACHED)
    }

    /// Cancels a job that has not started.
    fn cancel(&mut self, handle: Handle) -> bool {
        let Some(slot) = self.live_slot(handle) else {
            return false;
        };
        let at = self.slots[slot].at;
        if at == DETACHED {
            self.release_slot(u32::try_from(slot).expect("slot index"))
                .is_some()
        } else {
            self.remove(at).is_some()
        }
    }

    /// Withdraw the old priority before any new jobs are published. A
    /// worker can pop between lock holds, so it must not see demoted work
    /// at its old priority or before the new visible jobs are queued.
    fn detach(&mut self, handle: Handle) {
        if let Some(slot) = self.queued_slot(handle) {
            self.remove_entry(self.slots[slot].at);
            self.slots[slot].at = DETACHED;
        }
    }

    /// Requeue the same parked row, slot and handle at its new priority,
    /// with fresh submission order. A job already running was not detached.
    fn reprice(&mut self, handle: Handle, prio: u32) -> Handle {
        let Some(slot) = self
            .live_slot(handle)
            .filter(|&slot| self.slots[slot].at == DETACHED)
        else {
            return NO_HANDLE;
        };
        self.insert_slot(u32::try_from(slot).expect("slot index"), prio);
        handle
    }

    fn insert_slot(&mut self, slot: u32, prio: u32) {
        self.seq += 1;
        let at = self.heap.len();
        self.slots[slot as usize].at = at;
        self.heap.push(Entry {
            prio,
            seq: self.seq,
            slot,
        });
        self.sift_up(at);
    }

    /// Queues a job and returns its handle.
    fn push(&mut self, job: Submission) -> Handle {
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
        s.job = Some((job.target, job.token));
        let queued = handle(slot, s.generation);
        self.insert_slot(slot, job.prio);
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
    pub threaded: bool,
    pub shaper: Arc<dyn Shaper>,
    pub atlas: Atlas,
    pub arena: Arena,
    pub wake: PoolWake,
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

    /// Carries out a batch: withdraws jobs, queues or reprices `jobs` and hands
    /// `spent` chunks to the workers to free, taking the queue lock once
    /// per [`BATCH_OPS`] operations (once for a typical frame). The
    /// vectors of the batch come back empty, except `cancelled` and
    /// `handles`, which answer the cancels and jobs, in order.
    pub fn apply(&self, batch: &mut Batch) {
        self.apply_with(batch, || {});
    }

    fn apply_with(&self, batch: &mut Batch, mut between_holds: impl FnMut()) {
        batch.cancelled.clear();
        batch.handles.clear();
        if batch.withdrawals.is_empty() && batch.jobs.is_empty() && batch.spent.is_empty() {
            return;
        }
        let queued = !batch.jobs.is_empty();
        let mut withdrawals = batch.withdrawals.drain(..).peekable();
        let mut jobs = batch.jobs.drain(..).peekable();
        loop {
            let mut guard = self.ui_locked();
            #[cfg(feature = "perf")]
            let held = std::time::Instant::now();
            let q = &mut *guard;
            let mut budget = BATCH_OPS;
            // Withdraw in planning order, before publishing any new
            // priority, even when the batch spans multiple lock holds.
            while budget > 0
                && let Some(withdrawal) = withdrawals.next()
            {
                match withdrawal {
                    Withdrawal::Cancel(handle) => batch.cancelled.push(q.cancel(handle)),
                    Withdrawal::Detach(handle) => q.detach(handle),
                }
                budget -= 1;
            }
            // a job waits for all withdrawals
            while budget > 0
                && let Some(job) = jobs.next()
            {
                let handle = match job {
                    JobOp::New(job) => q.push(job),
                    JobOp::Reprice { handle, prio } => q.reprice(handle, prio),
                };
                batch.handles.push(handle);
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
            let done =
                withdrawals.peek().is_none() && jobs.peek().is_none() && batch.spent.is_empty();
            #[cfg(feature = "perf")]
            self.ui_lock.note_hold(held.elapsed());
            drop(guard);
            if done {
                break;
            }
            between_holds();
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

    /// a worker owns a job as soon as it pops it, even while waiting
    /// for a builder or freeing chunks before starting the prepare.
    pub fn can_cancel(&self, handle: Handle) -> bool {
        self.ui_locked().queued_slot(handle).is_some()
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

    // if the slot is busy, the caller drops the chunks after unlocking
    pub fn retire(&self, closed: Retired) {
        let mut q = self.ui_locked();
        if q.retired.is_some() {
            return;
        }
        q.retired = Some(closed);
        drop(q);
        self.wake_workers.notify_one();
    }

    fn run(&self, target: &dyn Target, token: u32, builder: &mut ChunkBuilder) {
        let mut worker = Worker {
            builder,
            shaper: &*self.shaper,
            atlas: &self.atlas,
            arena: &self.arena,
            wake: &self.wake,
        };
        target.run(token, &mut worker);
    }

    // true when another step is queued.
    fn step(&self, mut draft: DraftStep) -> bool {
        if draft(&*self.shaper) {
            locked(&self.queue).drafts.push_back(draft);
            return true;
        }
        let wake = {
            let mut q = locked(&self.queue);
            q.active_drafts -= 1;
            q.draft_wait.take().map(|(wake, waited)| {
                q.draft_turn = waited;
                wake
            })
        };
        if let Some(wake) = wake {
            wake.wake();
        }
        false
    }

    fn work(&self) {
        let mut builder = ChunkBuilder::new();
        let mut spent: Vec<HeldBox> = Vec::with_capacity(64);
        loop {
            let job = {
                let mut q = locked(&self.queue);
                loop {
                    if q.shutdown {
                        // take the last batch even if shutdown won the race
                        // with a wake. free the chunks outside the lock.
                        let grave = std::mem::take(&mut q.grave);
                        let retired = q.retired.take();
                        let release = q.release.take();
                        let drafts = std::mem::take(&mut q.drafts);
                        drop(q);
                        drop(grave);
                        drop(retired);
                        drop(release);
                        drop(drafts);
                        return;
                    }
                    if !q.grave.is_empty() {
                        std::mem::swap(&mut spent, &mut q.grave);
                    }
                    if let Some(job) = q.pop() {
                        break Some(job);
                    }
                    if let Some(retired) = q.retired.take() {
                        drop(q);
                        drop(retired);
                        break None;
                    }
                    if let Some(mut release) = q.release.take() {
                        drop(q);
                        if release() {
                            locked(&self.queue).release = Some(release);
                        } else {
                            locked(&self.queue).releasing = false;
                        }
                        break None;
                    }
                    if let Some(draft) = q.drafts.pop_front() {
                        drop(q);
                        self.step(draft);
                        break None;
                    }
                    if !spent.is_empty() {
                        break None;
                    }
                    #[cfg(test)]
                    if let Some(ready) = q.before_wait.take() {
                        let _ = ready.send(());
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

/// only the pool and its surfaces can submit work. workers own the shared
/// state directly so they cannot keep their own lifeline alive.
pub(super) struct Lifeline {
    shared: Arc<Shared>,
}

impl Drop for Lifeline {
    fn drop(&mut self) {
        locked(&self.shared.queue).shutdown = true;
        self.shared.wake_workers.notify_all();
    }
}

// reserve before spawning. a closed window's blocked callbacks must still
// count against later opens, even when every pool has only one worker.
const WORKER_LIMIT: usize = 256;
static WORKER_SLOTS: AtomicUsize = AtomicUsize::new(WORKER_LIMIT);

struct WorkerSlots {
    available: &'static AtomicUsize,
    count: usize,
}

impl WorkerSlots {
    fn reserve(available: &'static AtomicUsize, count: usize) -> io::Result<Self> {
        if count > WORKER_LIMIT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("requested {count} prepare workers, process limit is {WORKER_LIMIT}"),
            ));
        }
        if count != 0 {
            available
                .try_update(Relaxed, Relaxed, |free| free.checked_sub(count))
                .map_err(|free| {
                    io::Error::new(
                        io::ErrorKind::WouldBlock,
                        format!("prepare worker capacity exhausted ({count} requested, {free} of {WORKER_LIMIT} available)"),
                    )
                })?;
        }
        Ok(Self { available, count })
    }

    fn take_one(&mut self) -> Option<Self> {
        self.count = self.count.checked_sub(1)?;
        Some(Self {
            available: self.available,
            count: 1,
        })
    }
}

impl Drop for WorkerSlots {
    fn drop(&mut self) {
        if self.count != 0 {
            self.available.fetch_add(self.count, Relaxed);
        }
    }
}

/// Worker threads shared by surfaces. Each native window starts its own pool.
///
/// Surfaces keep the pool running after its handle is dropped. Dropping a
/// surface cancels its queued jobs and discards late results without waking
/// the UI. A wake already in progress can finish.
///
/// A threaded pool can hold one closed surface's retained index and
/// pending chunks for an idle worker to free. If that slot is occupied,
/// the caller releases them. Inline pools always release them on the caller.
/// native fields share one additional slot for reclaiming a large draft.
/// each block yields to new prepares. the same fallback applies when busy.
///
/// Dropping the last owner signals shutdown without joining workers or
/// queuing the pool for cleanup. Each worker can finish one in-flight job,
/// then exits on its own. A blocked prepare keeps its worker and drawing
/// resources alive until it returns. The process limit of 256 background
/// workers includes workers of closed pools until they exit. Inline pools
/// consume no worker slots.
pub struct Pool {
    shared: Arc<Shared>,
    life: Arc<Lifeline>,
}

impl Pool {
    /// build a snapshot only after reserving room. a full window pool
    /// requests a single frame on completion, without polling for a slot.
    /// returns the number of consecutive builds this field has waited.
    pub(crate) fn schedule_draft(
        &self,
        wake: &FrameWake,
        waited: u32,
        make: impl FnOnce() -> DraftStep,
    ) -> u32 {
        let mut q = self.shared.ui_locked();
        // save the last slot for an older waiter when earlier fields
        // keep resubmitting. if it disappeared, the other slots keep
        // moving and the next completion picks a new oldest waiter.
        if q.active_drafts >= DRAFT_LIMIT
            || (q.active_drafts + 1 == DRAFT_LIMIT && waited < q.draft_turn)
        {
            let age = waited.saturating_add(1);
            let oldest = q.draft_wait.as_ref().map_or(age, |(_, n)| age.max(*n));
            q.draft_wait = Some((wake.clone(), oldest));
            return age;
        }
        if waited >= q.draft_turn {
            q.draft_turn = 0;
        }
        q.active_drafts += 1;
        drop(q);
        let step = make();
        self.shared.ui_locked().drafts.push_back(step);
        self.shared.wake_workers.notify_one();
        0
    }

    /// hand one large table to an idle worker. like a closed surface,
    /// release it on the calling thread if the slot is already occupied.
    pub(crate) fn release_draft(&self, release: impl FnMut() -> bool + Send + 'static) {
        let mut q = self.shared.ui_locked();
        if q.releasing || !self.shared.threaded {
            return;
        }
        q.releasing = true;
        q.release = Some(Box::new(release));
        drop(q);
        self.shared.wake_workers.notify_one();
    }

    /// Starts `threads` workers. `wake` tells the UI thread that results
    /// are ready; it is called only when a surface's result queue was empty,
    /// so a burst of results wakes once.
    ///
    /// # Panics
    /// Panics if the pool cannot start. Use [`Self::try_new`] to handle
    /// worker exhaustion or a thread creation error.
    pub fn new(
        threads: usize,
        shaper: Arc<dyn Shaper>,
        atlas: Atlas,
        arena: Arena,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self::try_new(threads, shaper, atlas, arena, wake)
            .expect("could not start surface preparation workers")
    }

    /// Starts a pool like [`Self::new`] without waiting for worker capacity.
    ///
    /// # Errors
    /// Returns [`io::ErrorKind::InvalidInput`] above the process limit and
    /// [`io::ErrorKind::WouldBlock`] when other pools occupy required slots.
    /// Each worker returns its slot after cleanup. If a thread fails to
    /// start, returns the OS error, releases unused slots immediately and
    /// signals the workers already started to exit.
    pub fn try_new(
        threads: usize,
        shaper: Arc<dyn Shaper>,
        atlas: Atlas,
        arena: Arena,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> io::Result<Self> {
        let slots = WorkerSlots::reserve(&WORKER_SLOTS, threads)?;
        Self::start(slots, shaper, atlas, arena, PoolWake::Callback(wake))
    }

    #[cfg(any(
        target_os = "macos",
        test,
        all(target_os = "linux", feature = "linux-preview")
    ))]
    pub(crate) fn try_for_window(
        threads: usize,
        shaper: Arc<dyn Shaper>,
        atlas: Atlas,
        arena: Arena,
        host: ev_host::Waker,
    ) -> io::Result<Self> {
        let slots = WorkerSlots::reserve(&WORKER_SLOTS, threads)?;
        Self::start(slots, shaper, atlas, arena, PoolWake::Window(host))
    }

    fn start(
        mut slots: WorkerSlots,
        shaper: Arc<dyn Shaper>,
        atlas: Atlas,
        arena: Arena,
        wake: PoolWake,
    ) -> io::Result<Self> {
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue::new()),
            wake_workers: Condvar::new(),
            threaded: slots.count != 0,
            shaper,
            atlas,
            arena,
            wake,
            inline_builder: Mutex::new(ChunkBuilder::new()),
            #[cfg(feature = "perf")]
            ui_lock: LockCount::default(),
        });
        // a failed spawn must signal any workers that already started
        let life = Arc::new(Lifeline {
            shared: Arc::clone(&shared),
        });
        while let Some(slot) = slots.take_one() {
            let state = Arc::clone(&shared);
            let worker = std::thread::Builder::new().spawn(move || {
                // release the worker's state before returning the slot,
                // including when a prepare panics
                let _slot = slot;
                let shared = state;
                shared.arena.with_worker_uploads(|| shared.work());
            })?;
            drop(worker);
        }
        Ok(Self { shared, life })
    }

    /// A pool without threads: queued jobs run when the caller calls
    /// [`Pool::run_pending`].
    pub fn inline(shaper: Arc<dyn Shaper>, atlas: Atlas, arena: Arena) -> Self {
        Self::new(0, shaper, atlas, arena, Arc::new(|| {}))
    }

    /// Runs up to `max` jobs on the calling thread and returns how many ran.
    /// Surface jobs run in priority order before text field draft steps.
    /// Each step counts once, even if it only observes cancellation.
    pub fn run_pending(&self, max: usize) -> usize {
        let mut ran = 0;
        self.shared.free_spent();
        while ran < max {
            let mut q = locked(&self.shared.queue);
            if let Some((target, token)) = q.pop() {
                drop(q);
                self.shared
                    .run(&*target, token, &mut locked(&self.shared.inline_builder));
            } else if let Some(draft) = q.drafts.pop_front() {
                drop(q);
                // workers poll the queue again themselves. a caller can
                // return at its limit while every worker is asleep.
                if self.shared.step(draft) && self.shared.threaded {
                    self.shared.wake_workers.notify_one();
                }
            } else {
                break;
            }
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

    /// Number of surface jobs and text field draft steps waiting to run.
    /// Cancellation removes a queued surface job immediately. A cancelled
    /// draft step stays in the count until a worker or [`Pool::run_pending`]
    /// takes it.
    pub fn queued(&self) -> usize {
        let q = locked(&self.shared.queue);
        q.heap.len() + q.drafts.len()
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

    #[test]
    fn run_pending_hands_the_next_draft_step_back_to_a_sleeping_worker() {
        use std::sync::mpsc;

        let timeout = Duration::from_secs(5);
        let (s, a, r) = parts();
        let pool = Pool::new(1, s, a, r, Arc::new(|| {}));
        let (start, started) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        pool.release_draft(move || {
            start.send(()).unwrap();
            wait.recv_timeout(timeout).unwrap();
            false
        });
        started.recv_timeout(timeout).unwrap();

        let frames = crate::frame_wake::FrameWakes::default();
        let ticket = frames.begin(ev_host::Waker::new(Arc::default(), Arc::new(|| {})));
        let (ready, parked) = mpsc::channel();
        locked(&pool.shared.queue).before_wait = Some(ready);
        let (end, done) = mpsc::channel();
        let mut first = true;
        pool.schedule_draft(&ticket, 0, || {
            Box::new(move |_| {
                if std::mem::take(&mut first) {
                    resume.send(()).unwrap();
                    // the worker holds the queue lock until it parks.
                    // the caller can requeue only after that handoff.
                    parked.recv_timeout(timeout).unwrap();
                    true
                } else {
                    end.send(()).unwrap();
                    false
                }
            })
        });
        assert_eq!(pool.run_pending(1), 1);
        done.recv_timeout(timeout).expect("draft step stranded");
        assert_eq!(pool.queued(), 0);
    }

    #[test]
    fn one_releasing_draft_yields_to_new_surface_work() {
        use std::sync::mpsc;
        let timeout = Duration::from_secs(5);
        let (s, a, r) = parts();
        let pool = Pool::new(1, s, a, r, Arc::new(|| {}));
        let log = Arc::new(Log::default());
        let (start, started) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        let (end, done) = mpsc::channel();
        let records = Arc::clone(&log);
        let mut first = true;
        pool.release_draft(move || {
            if std::mem::take(&mut first) {
                locked(&records.0).push(1);
                start.send(()).unwrap();
                wait.recv_timeout(timeout).unwrap();
                true
            } else {
                locked(&records.0).push(3);
                end.send(()).unwrap();
                false
            }
        });
        started.recv_timeout(timeout).unwrap();
        let other = Arc::new(());
        let seen = Arc::downgrade(&other);
        pool.release_draft(move || {
            let _ = &other;
            panic!("second table should be dropped by the caller");
        });
        assert!(seen.upgrade().is_none());
        submit(&pool, vec![job(0, &log, 2)]);
        resume.send(()).unwrap();
        done.recv_timeout(timeout).unwrap();
        assert_eq!(*locked(&log.0), [1, 2, 3]);
    }

    #[test]
    fn later_fields_get_a_turn_while_earlier_drafts_keep_resubmitting() {
        let (s, a, r) = parts();
        let pool = Pool::inline(s, a, r);
        let frames = crate::frame_wake::FrameWakes::default();
        let mut admitted = [0; 3 * DRAFT_LIMIT];
        let mut waited = [0; 3 * DRAFT_LIMIT];
        // all batches complete before the next build. the fields are
        // declared in the same order in every build.
        for _ in 0..admitted.len() {
            let wake = frames.begin(ev_host::Waker::new(Arc::default(), Arc::new(|| {})));
            for (count, age) in admitted.iter_mut().zip(&mut waited) {
                *age = pool.schedule_draft(&wake, *age, || {
                    *count += 1;
                    Box::new(|_| false)
                });
            }
            assert_eq!(pool.run_pending(100), DRAFT_LIMIT);
            assert!(frames.take());
        }
        assert!(admitted.iter().all(|&n| n > 0), "{admitted:?}");
    }

    #[test]
    fn an_absent_waiter_cannot_hold_up_the_next_turn() {
        let (s, a, r) = parts();
        let pool = Pool::inline(s, a, r);
        let frames = crate::frame_wake::FrameWakes::default();
        let begin = || frames.begin(ev_host::Waker::new(Arc::default(), Arc::new(|| {})));
        let wake = begin();
        for _ in 0..DRAFT_LIMIT {
            assert_eq!(pool.schedule_draft(&wake, 0, || Box::new(|_| false)), 0);
        }
        assert_eq!(pool.schedule_draft(&wake, 99, || unreachable!()), 100);
        assert_eq!(pool.run_pending(100), DRAFT_LIMIT);
        assert!(frames.take());

        // the previous waiter is gone. leave the last slot idle for
        // just this turn, then accept the real waiter.
        let wake = begin();
        for _ in 1..DRAFT_LIMIT {
            assert_eq!(pool.schedule_draft(&wake, 0, || Box::new(|_| false)), 0);
        }
        let age = pool.schedule_draft(&wake, 0, || unreachable!());
        assert_eq!(age, 1);
        assert!(!frames.take());
        assert_eq!(pool.run_pending(1), 1);
        assert!(frames.take());
        let wake = begin();
        assert_eq!(pool.schedule_draft(&wake, 0, || Box::new(|_| false)), 0);
        assert_eq!(pool.schedule_draft(&wake, age, || Box::new(|_| false)), 0);
        assert_eq!(pool.run_pending(100), DRAFT_LIMIT);
        assert!(!frames.take());
    }

    #[test]
    fn draft_steps_share_capacity_and_yield_to_all_surface_priorities() {
        let (s, a, r) = parts();
        let pool = Pool::inline(s, a, r);
        let log = Arc::new(Log::default());
        let frames = crate::frame_wake::FrameWakes::default();
        let wake = frames.begin(ev_host::Waker::new(Arc::default(), Arc::new(|| {})));
        for number in 0..DRAFT_LIMIT {
            let records = Arc::clone(&log);
            pool.schedule_draft(&wake, 0, || {
                let mut left = 2;
                Box::new(move |_| {
                    locked(&records.0).push(u32::try_from(number).unwrap());
                    left -= 1;
                    left != 0
                })
            });
        }
        assert_eq!(pool.run_pending(1), 1);
        assert_eq!(pool.queued(), DRAFT_LIMIT);
        submit(&pool, vec![job(u32::MAX, &log, 42)]);
        pool.schedule_draft(&wake, 0, || panic!("no snapshot without capacity"));
        assert_eq!(pool.run_pending(DRAFT_LIMIT), DRAFT_LIMIT);
        assert!(!frames.take());
        assert_eq!(pool.run_pending(1), 1);
        assert!(frames.take());
        assert_eq!(pool.run_pending(100), DRAFT_LIMIT - 1);
        assert!(!frames.take());
        assert_eq!(*locked(&log.0), [0, 42, 1, 2, 3, 0, 1, 2, 3]);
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
        }
    }

    fn submit(pool: &Pool, jobs: Vec<Submission>) -> Vec<Handle> {
        let mut batch = Batch {
            jobs: jobs.into_iter().map(JobOp::New).collect(),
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
        assert!(pool.shared().can_cancel(handles[1]));
        assert!(pool.shared().cancel(handles[1]));
        assert!(!pool.shared().can_cancel(handles[1]));
        assert!(!pool.shared().cancel(handles[1]), "once is enough");
        assert_eq!(pool.queued(), 1);
        assert_eq!(pool.run_pending(10), 1);
        assert_eq!(*locked(&log.0), vec![1]);
        assert!(!pool.shared().can_cancel(handles[0]));
        assert!(!pool.shared().cancel(handles[0]), "it already ran");
        assert!(!pool.shared().can_cancel(NO_HANDLE));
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
        assert!(!pool.shared().can_cancel(old));
        assert!(pool.shared().can_cancel(new));
        assert!(!pool.shared().cancel(old));
        assert_eq!(pool.queued(), 1);
        assert!(pool.shared().cancel(new));
    }

    #[test]
    fn repricing_keeps_the_job_and_ignores_stale_handles() {
        let (s, a, r) = parts();
        let pool = Pool::inline(s, a, r);
        let log = Arc::new(Log::default());
        let handles = submit(
            &pool,
            vec![
                job(0, &log, 1),
                job(7, &log, 2),
                job(1, &log, 3),
                job(9, &log, 4),
            ],
        );
        assert_eq!(pool.run_pending(1), 1);
        let reused = submit(&pool, vec![job(7, &log, 5)])[0];
        assert_ne!(handles[0], reused);
        let reprice = |handle| JobOp::Reprice { handle, prio: 1 };
        let mut batch = Batch {
            withdrawals: [handles[0], handles[3], handles[1], reused]
                .into_iter()
                .map(Withdrawal::Detach)
                .collect(),
            jobs: vec![
                reprice(handles[0]),
                reprice(handles[3]),
                JobOp::New(job(1, &log, 6)),
                reprice(handles[1]),
                reprice(reused),
            ],
            ..Batch::default()
        };
        pool.shared().apply(&mut batch);
        assert_eq!(batch.handles[0], NO_HANDLE);
        assert_eq!(batch.handles[1], handles[3]);
        assert_eq!(batch.handles[3], handles[1]);
        assert_eq!(batch.handles[4], reused);
        assert_eq!(pool.queued(), 5);
        assert_eq!(pool.run_pending(10), 5);
        // New entries and reprices share the same sequence, while token
        // identity survives repricing and no worker result is duplicated.
        assert_eq!(*locked(&log.0), vec![1, 3, 4, 6, 2, 5]);
    }

    #[test]
    fn a_demotion_goes_behind_jobs_already_waiting_in_that_tier() {
        let (s, a, r) = parts();
        let pool = Pool::inline(s, a, r);
        let log = Arc::new(Log::default());
        let handles = submit(
            &pool,
            vec![job(0, &log, 1), job(1, &log, 2), job(1, &log, 3)],
        );
        let mut batch = Batch {
            withdrawals: vec![Withdrawal::Detach(handles[0])],
            jobs: vec![JobOp::Reprice {
                handle: handles[0],
                prio: 1,
            }],
            ..Batch::default()
        };
        pool.shared().apply(&mut batch);
        assert_eq!(batch.handles, vec![handles[0]]);
        assert_eq!(pool.run_pending(10), 3);
        assert_eq!(*locked(&log.0), vec![2, 3, 1]);
    }

    #[test]
    fn cancelling_and_repricing_the_same_handle_does_not_revive_it() {
        for detach_first in [false, true] {
            let (s, a, r) = parts();
            let pool = Pool::inline(s, a, r);
            let log = Arc::new(Log::default());
            let handle = submit(&pool, vec![job(1, &log, 1)])[0];
            let mut withdrawals = vec![Withdrawal::Cancel(handle), Withdrawal::Detach(handle)];
            if detach_first {
                withdrawals.reverse();
            }
            let mut batch = Batch {
                withdrawals,
                jobs: vec![
                    JobOp::Reprice { handle, prio: 0 },
                    JobOp::New(job(0, &log, 2)),
                ],
                ..Batch::default()
            };
            pool.shared().apply(&mut batch);
            assert_eq!(batch.cancelled, vec![true]);
            assert_eq!(batch.handles[0], NO_HANDLE);
            assert_ne!(batch.handles[1], handle);
            assert_eq!(pool.queued(), 1);
            assert_eq!(pool.run_pending(10), 1);
            assert_eq!(*locked(&log.0), vec![2]);
        }
    }

    #[test]
    fn demotions_are_withdrawn_before_workers_see_new_visible_jobs() {
        let (s, a, r) = parts();
        let pool = Pool::inline(s, a, r);
        let log = Arc::new(Log::default());
        let n = u32::try_from(BATCH_OPS).unwrap();
        let handles = submit(&pool, (0..n).map(|i| job(0, &log, i)).collect());
        let mut batch = Batch {
            withdrawals: handles.iter().copied().map(Withdrawal::Detach).collect(),
            jobs: (n..2 * n)
                .map(|i| JobOp::New(job(0, &log, i)))
                .chain(
                    handles
                        .iter()
                        .map(|&handle| JobOp::Reprice { handle, prio: 2 }),
                )
                .collect(),
            ..Batch::default()
        };
        let mut gaps = 0;
        pool.shared().apply_with(&mut batch, || {
            gaps += 1;
            if gaps == 1 {
                assert_eq!(pool.run_pending(1), 0, "old visible jobs must be withdrawn");
            } else {
                assert_eq!(pool.run_pending(1), 1);
                assert_eq!(*locked(&log.0), vec![n]);
            }
        });
        assert_eq!(gaps, 2);
        assert_eq!(&batch.handles[n as usize..], &handles);
        assert_eq!(pool.run_pending(2 * n as usize), 2 * n as usize - 1);
        assert_eq!(*locked(&log.0), (n..2 * n).chain(0..n).collect::<Vec<_>>());
    }

    #[test]
    fn a_long_batch_is_carried_out_whole_in_order() {
        let (s, a, r) = parts();
        let pool = Pool::inline(s, a, r);
        let log = Arc::new(Log::default());
        let n = 3 * u32::try_from(BATCH_OPS).unwrap_or(256) + 7;
        let first = submit(&pool, (0..n).map(|i| job(1, &log, i)).collect());
        // cancel every second one and queue as many again, in one batch
        let withdrawals: Vec<_> = first
            .iter()
            .copied()
            .step_by(2)
            .map(Withdrawal::Cancel)
            .collect();
        let mut batch = Batch {
            cancelled: Vec::new(),
            jobs: (0..n).map(|i| JobOp::New(job(0, &log, n + i))).collect(),
            withdrawals,
            ..Batch::default()
        };
        let cancelled = batch.withdrawals.len();
        pool.shared().apply(&mut batch);
        assert_eq!(batch.cancelled.len(), cancelled);
        assert!(batch.cancelled.iter().all(|&c| c));
        assert_eq!(batch.handles.len(), n as usize);
        assert!(batch.handles.iter().all(|&h| h != NO_HANDLE));
        assert!(batch.withdrawals.is_empty() && batch.jobs.is_empty());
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

    #[test]
    fn a_worker_observing_shutdown_first_retires_the_last_batch() {
        use crate::surface::state::Held;
        use ev_draw::geom::Size;

        let (s, a, r) = parts();
        let chunk = ChunkBuilder::new().finish(Size::new(1.0, 1.0), &r);
        let held = Held::wrap(chunk, 0, 0, 0);
        let retired = Arc::downgrade(&held);
        // start the worker after shutdown to force the last-batch race
        let pool = Pool::inline(s, a, r);
        let shared = Arc::clone(pool.shared());
        locked(&shared.queue).grave.push(held);
        drop(pool);
        let worker = Arc::clone(&shared);
        std::thread::spawn(move || worker.work()).join().unwrap();
        assert!(retired.upgrade().is_none());
        assert!(locked(&shared.queue).grave.is_empty());
    }

    /// Counts runs and wakes.
    struct Count(Arc<AtomicUsize>);

    impl Target for Count {
        fn run(&self, _: u32, w: &mut Worker<'_>) {
            w.wake.first_result(false);
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn a_retiring_worker_keeps_its_slot_until_cleanup() {
        use std::sync::mpsc;

        // two slots left in an isolated budget so unrelated tests can run
        static AVAILABLE: AtomicUsize = AtomicUsize::new(2);
        let reserve = |count| WorkerSlots::reserve(&AVAILABLE, count);
        let wait_for = |free| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while AVAILABLE.load(Relaxed) != free {
                assert!(Instant::now() < deadline, "workers did not exit");
                std::thread::yield_now();
            }
        };
        let (start, started) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let wait = Mutex::new(wait);
        let wake = Arc::new(move || {
            start.send(()).unwrap();
            locked(&wait).recv_timeout(Duration::from_secs(5)).unwrap();
        });
        let (s, a, r) = parts();
        let pool = Pool::start(reserve(2).unwrap(), s, a, r, PoolWake::Callback(wake)).unwrap();
        assert_eq!(reserve(1).err().unwrap().kind(), io::ErrorKind::WouldBlock);
        drop(reserve(0).unwrap());
        submit(
            &pool,
            vec![Submission {
                prio: 0,
                target: Arc::new(Count(Arc::default())),
                token: 1,
            }],
        );
        started.recv_timeout(Duration::from_secs(5)).unwrap();
        drop(pool);
        wait_for(1);
        // the idle worker returned its slot. a larger request cannot take
        // that slot away from a replacement that fits.
        assert_eq!(reserve(2).err().unwrap().kind(), io::ErrorKind::WouldBlock);
        let replacement = reserve(1).unwrap();
        assert_eq!(reserve(1).err().unwrap().kind(), io::ErrorKind::WouldBlock);
        release.send(()).unwrap();
        wait_for(1);
        drop(replacement);
        assert_eq!(AVAILABLE.load(Relaxed), 2);
    }

    #[test]
    fn failed_startup_and_unwind_return_their_worker_slots() {
        static AVAILABLE: AtomicUsize = AtomicUsize::new(3);
        let mut slots = WorkerSlots::reserve(&AVAILABLE, 3).unwrap();
        let started = slots.take_one().unwrap();
        let failed = slots.take_one().unwrap();
        drop(failed);
        drop(slots);
        assert_eq!(AVAILABLE.load(Relaxed), 2);
        let result = std::panic::catch_unwind(move || {
            let _slot = started;
            panic!("prepare failed");
        });
        assert!(result.is_err());
        assert_eq!(AVAILABLE.load(Relaxed), 3);

        let (s, a, r) = parts();
        let oversized = Pool::try_new(WORKER_LIMIT + 1, s, a, r, Arc::new(|| {}));
        assert_eq!(oversized.err().unwrap().kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn workers_run_jobs_and_wake_the_ui() {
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
