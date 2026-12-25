//! The instance arena: retained chunks keep their instances in blocks that
//! a GPU backend can back with GPU-visible memory, so prepare threads write
//! straight to where the GPU reads and the UI thread never touches them.
//!
//! Ranges are freed late: a GPU may still read a range in frames that were
//! submitted before its chunk was dropped, so dropping a [`Lease`] only
//! queues its range, and the arena frees it once a renderer attests that
//! those frames are complete.
//!
//! Attestation. A range is reused only after a renderer says every frame
//! that could read it has completed, and only a renderer can say it:
//! `Arena::begin_submission` and `Arena::collect_frame` are private to this crate,
//! and collection takes a [`Completed`], a value with no public constructor.
//! The Metal renderer makes one from the serial its command buffers'
//! completion handlers record, and the headless renderer from its own frame
//! order, so safe code outside the crate cannot free a range a frame in
//! flight reads, whatever serial it names.
//! a completion covers every earlier submission, so each arena admits
//! only one renderer at a time. Metal command buffers keep that claim
//! until they finish, even if the renderer has already been dropped.
//!
//! Ownership of a range. Only the arena allocates and releases ranges, and
//! it hands them out through two types that outside code cannot build. A
//! [`Lease`] owns one range for as long as it lives and releases it on
//! drop, so a range is released once, by its owner (`Arena::release` is
//! private: a forged [`Range`] cannot be released, and a `Lease` cannot be
//! cloned). A [`Grant`] names one block and one range, exists only inside
//! `Arena::upload`, and reaches `Block::write` by value, so a write can
//! only target a range the arena just carved and no other writer holds. A
//! [`Range`] by itself is only a description: its fields are public, so
//! safe code can make any value, and a renderer must treat one as
//! untrusted (the Metal renderer bounds-checks every span: a forged range
//! draws wrong pixels at worst, and never reads outside its block).
//!
//! Serials: `Arena::begin_submission` counts frames submitted (the first call
//! returns 1). A release (a dropped lease) after `n` frames were begun is tagged `n + 1`: the
//! frame being assembled may already name the range, and it becomes frame
//! `n + 1`. `collect(done)` makes the prefix through `done.serial()`
//! eligible. A discarded CPU frame may also retire its own prefix when
//! no submitted reader remains. Later releases can carry the same tag
//! and must wait for their own proof. a delayed or repeated submission
//! checks its chunk tickets and records its own reader serial before the
//! GPU starts. a release still needed by a later reader goes to the back
//! of the queue, preserving serial order and the original batch limit.
//!
//! Allocation: free ranges sit in size classes (two levels, 16 classes per
//! power of two, as in TLSF) and carry boundary tags beside each block, so
//! ordinary uploads, releases and collects cost O(1) per range however
//! many holes the arena has. An upload probes the request's own class or
//! takes from the next nonempty larger one. before growing, it checks
//! more of the request's own class. [`Arena::with_worker_uploads`] lets
//! preparation workers retry that search after each batch of proven
//! releases, up to one default block's worth of ranges.
//! a freed range merges with free neighbors through the tags, which cost
//! 4 bytes of ordinary memory per 32-byte instance, zeroed with the block.
//!
//! Locking: one mutex guards the allocator state (free ranges, pending
//! list, counters). It is held for one allocation, one release, or at
//! most [`COLLECT_BATCH`] release checks. one frame spends at most one batch across
//! submission, capture and discard. a parked worker drains any remainder,
//! releasing the lock between batches. the growth recheck also has a fixed
//! probe budget under this lock. copying into a block happens after the
//! state lock is released, under the block's own synchronization. blocks
//! are read through a lock-free table. opening a block calls the provider
//! (a GPU allocation) holding only a growth mutex that no other operation
//! takes, so uploads into existing blocks, `release`, `begin_submission` and
//! `collect` never wait for it. Blocks are never returned: a block that
//! becomes entirely free stays allocated and is reused before a new one
//! opens.
//!
//! Limits: a block holds at most `block_capacity` instances, an upload
//! larger than that panics, there are at most 65536 blocks, and blocks times
//! capacity stays within [`MAX_INSTANCES`], so a renderer may address
//! instances across blocks with 31 bits. Opening a block past that panics.

use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::thread;
#[cfg(feature = "perf")]
use std::time::{Duration, Instant};

#[cfg(test)]
use parking_lot::MutexGuard;
use parking_lot::{Mutex, RwLock};

use crate::instance::Instance;

mod owners;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod state_lock;

/// The most instances an arena addresses across all its blocks: 2^31.
pub const MAX_INSTANCES: u64 = 1 << 31;

/// Instances per block unless the caller picks another.
pub const DEFAULT_BLOCK_CAPACITY: u32 = 1 << 16;

/// Proof that every frame up to a serial has completed: the one thing that
/// lets `Arena::collect` reuse ranges. It has no public constructor; a
/// renderer makes it from what it knows of its own frames (a command
/// buffer's completion, or for the headless renderer, the order of its
/// frames), so code outside this crate cannot forge a completion.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Completed(u64);

impl Completed {
    /// A renderer attests that frames `1..=serial` are complete.
    pub(crate) fn new(serial: u64) -> Self {
        Self(serial)
    }

    /// The newest frame serial known to be complete.
    pub fn serial(self) -> u64 {
        self.0
    }
}

/// The exclusive right to write one range of one block, once.
///
/// Soundness argument. The arena makes a `Grant` when it carves a free
/// range for an upload and moves it into the one `Block::write` of that
/// upload. The type has private fields and no constructor, is neither
/// `Clone` nor `Copy`, and `write` takes it by value, so:
///
/// - code outside this crate cannot obtain a `Grant`, hence cannot call
///   `Block::write` at all (the compiler rejects it);
/// - a grant writes at most once, because the write consumes it;
/// - two live grants never overlap, because the allocator hands a range
///   out once, until its lease is dropped and the renderer reports every
///   frame that could read it complete.
///
/// A `Block` implementation must call [`Grant::claim`] before it touches
/// memory: it checks the grant's block and length against the write.
#[derive(Debug)]
#[must_use = "a grant exists to be written through"]
pub struct Grant {
    block: u16,
    start: u32,
    len: u32,
}

impl Grant {
    /// The block the grant names.
    pub fn block(&self) -> u16 {
        self.block
    }

    /// The first instance of the granted range.
    pub fn start(&self) -> u32 {
        self.start
    }

    /// How many instances the grant covers.
    pub fn len(&self) -> u32 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Consumes the grant for a write of `data_len` instances into block
    /// `own_block` and returns the instance index to write at. Panics when
    /// the grant names another block or covers fewer than `data_len`
    /// instances: either is a bug in the arena or in a `Block`, never a
    /// condition to recover from.
    pub fn claim(self, own_block: u16, data_len: usize) -> u32 {
        assert_eq!(
            self.block, own_block,
            "grant for block {} used on block {own_block}",
            self.block
        );
        assert!(
            data_len <= self.len as usize,
            "write of {data_len} instances exceeds a grant of {} at {} in block {own_block}",
            self.len,
            self.start
        );
        self.start
    }

    #[cfg(test)]
    pub(crate) fn for_test(block: u16, start: u32, len: u32) -> Self {
        Self { block, start, len }
    }
}

/// A fixed-capacity run of instance memory.
pub trait Block: Send + Sync {
    fn capacity(&self) -> u32;
    /// Copies `data` into the range `grant` names, which the arena owns
    /// for this one write: the grant is consumed, so a range is written
    /// once per allocation and never by two writers. Implementations call
    /// [`Grant::claim`] with their own block id and `data.len()` first.
    fn write(&self, grant: Grant, data: &[Instance]);
}

/// Where an arena gets its blocks, so a GPU backend can supply
/// GPU-visible ones.
pub trait Blocks: Send + Sync {
    /// Creates block number `id` (blocks are numbered from 0 in the order
    /// the arena opens them, and only one is being created at a time) with
    /// room for `capacity` instances. A provider that keeps its own list
    /// indexes it by `id`. It may be slow: no other arena operation waits
    /// for it.
    fn new_block(&self, id: u16, capacity: u32) -> Box<dyn Block>;
}

struct HeapBlock {
    data: Mutex<Vec<Instance>>,
}

struct HeapHandle {
    id: u16,
    block: Arc<HeapBlock>,
}

impl Block for HeapHandle {
    fn capacity(&self) -> u32 {
        u32::try_from(self.block.data.lock().len()).unwrap_or(u32::MAX)
    }

    fn write(&self, grant: Grant, data: &[Instance]) {
        let at = grant.claim(self.id, data.len()) as usize;
        self.block.data.lock()[at..at + data.len()].copy_from_slice(data);
    }
}

/// Blocks in ordinary memory, for headless use and tests. It keeps its
/// own handle on every block so that tests and the null renderer can read
/// instances back.
#[derive(Default)]
pub struct HeapBlocks {
    blocks: RwLock<Vec<Arc<HeapBlock>>>,
}

impl HeapBlocks {
    pub fn new() -> Self {
        Self::default()
    }

    /// The instance at `at` in `block`, or `None` out of bounds.
    pub fn get(&self, block: u16, at: u32) -> Option<Instance> {
        let block = Arc::clone(self.blocks.read().get(usize::from(block))?);
        block.data.lock().get(at as usize).copied()
    }

    /// A copy of the instances in `range`; empty when it is out of bounds.
    pub fn read(&self, range: Range) -> Vec<Instance> {
        let Some(block) = self.blocks.read().get(usize::from(range.block)).cloned() else {
            return Vec::new();
        };
        let data = block.data.lock();
        let Some(end) = range.start.checked_add(range.len) else {
            return Vec::new();
        };
        data.get(range.start as usize..end as usize)
            .map(<[_]>::to_vec)
            .unwrap_or_default()
    }
}

impl Blocks for HeapBlocks {
    fn new_block(&self, id: u16, capacity: u32) -> Box<dyn Block> {
        let block = Arc::new(HeapBlock {
            data: Mutex::new(vec![Instance::default(); capacity as usize]),
        });
        let mut blocks = self.blocks.write();
        assert_eq!(blocks.len(), usize::from(id), "blocks open in order");
        blocks.push(Arc::clone(&block));
        Box::new(HeapHandle { id, block })
    }
}

/// A run of instances in one block.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Range {
    pub block: u16,
    pub start: u32,
    pub len: u32,
}

impl Range {
    /// The empty range, which names no memory.
    pub const EMPTY: Range = Range {
        block: 0,
        start: 0,
        len: 0,
    };

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn end(&self) -> u32 {
        self.start + self.len
    }
}

/// Owns one range of the arena until dropped, then queues it for release
/// (see `Arena::collect`). Not `Clone`: each range has one owner, so it
/// is released exactly once, and only through here.
pub struct Lease {
    arena: Arena,
    range: Range,
    owner: u32,
}

impl Lease {
    /// The range this lease owns; it stays valid while the lease lives.
    pub fn range(&self) -> Range {
        self.range
    }
}

impl std::fmt::Debug for Lease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Lease").field(&self.range).finish()
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.arena.release(self.range, self.owner);
    }
}

/// Counters for tests and reports, in instances.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ArenaStats {
    pub blocks: u32,
    /// Allocated and not released.
    pub live: u64,
    /// Reusable now.
    pub free: u64,
    /// released instances, including any eligible but not yet reclaimed.
    pub pending: u64,
    /// Separate runs the free instances are split in.
    pub free_ranges: u64,
}

/// maximum releases visited in one frame or one background lock hold.
pub const COLLECT_BATCH: usize = 256;

// bound how long a preparation worker can spend helping one upload.
const GROW_RECLAIM_LIMIT: usize = DEFAULT_BLOCK_CAPACITY as usize;

/// arena retirement counters. each range represents one nonempty lease.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ReclaimStats {
    /// pending ranges ready to check against their last replay reader.
    pub eligible: usize,
    /// largest eligible backlog left by a foreground collection.
    pub peak_eligible: usize,
    /// total foreground reclaims on the last CPU frame, including retries.
    pub frame_reclaims: usize,
    /// ranges reclaimed by the parked worker since creation.
    pub worker_reclaims: u64,
    /// ranges reclaimed on worker uploads before requesting new blocks.
    pub growth_reclaims: u64,
    /// blocks opened since creation, including the initial allocation.
    pub blocks_opened: u32,
    /// whether a background worker is available to drain during idle time.
    pub worker_available: bool,
    /// cumulative foreground time acquiring the allocator lock in collect.
    #[cfg(feature = "perf")]
    pub lock_wait: Duration,
    /// cumulative foreground collection time under the lock, excluding wait.
    #[cfg(feature = "perf")]
    pub collect_time: Duration,
}

/// one CPU frame can be encoded twice (on screen and for capture) and
/// discarded. `Frame::begin` resets its allowance. the atomic keeps shared
/// frames Sync without taking a second lock.
#[derive(Default)]
pub(crate) struct FrameReclaims {
    visits: AtomicUsize,
    freed: AtomicUsize,
}

impl FrameReclaims {
    fn claim(&self, eligible: usize) -> usize {
        let used = self.visits.load(Ordering::Relaxed);
        let count = eligible.min(COLLECT_BATCH - used);
        if count == 0 {
            return 0;
        }
        // the arena lock serializes readers of the same arena. if another
        // arena is rendering this frame concurrently, defer instead of spinning.
        match self
            .visits
            .compare_exchange(used, used + count, Ordering::Relaxed, Ordering::Relaxed)
        {
            Ok(_) => count,
            Err(_) => 0,
        }
    }
}

#[derive(Default)]
struct Batch {
    visited: usize,
    freed: usize,
    blocked: bool,
}

/// held by the renderer and any outstanding work on its queue.
pub(crate) struct RendererClaim {
    #[cfg(target_os = "macos")]
    prior_serial: u64,
}

#[cfg(target_os = "macos")]
impl RendererClaim {
    // Metal starts a fresh completion counter for each queue. apply the
    // previous queue's proof only when the renderer normally collects,
    // after it has reserved any replay of the previous frame.
    pub(crate) fn completed(&self, serial: u64) -> Completed {
        Completed::new(serial.max(self.prior_serial))
    }
}

#[derive(Default)]
struct State {
    renderer: Weak<RendererClaim>,
    free: FreeList,
    /// deadlines never decrease, including after replay deferrals.
    pending: VecDeque<(u64, Range, u32)>,
    owners: owners::Owners,
    serial: u64,
    completed: u64,
    live: u64,
    pending_len: u64,
    /// visits, including deferrals, so growth cannot extend its prefix.
    visited: u64,
    blocks: u32,
    reclaims: ReclaimStats,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    batches_since_turn: u8,
    waiting_for_replay: bool,
    shutdown: bool,
    /// the most releases the worker visited while it held the lock once.
    #[cfg(test)]
    longest_batch: usize,
}

impl State {
    fn attest(&mut self, done: Completed, discarded: bool) {
        self.completed = self.completed.max(done.0);
        // store a prefix length, never a reusable serial for a discard.
        // the next CPU frame can drop more leases with exactly that tag.
        if discarded && done.0 == self.serial
            || self.pending.back().is_some_and(|&(tag, ..)| tag <= done.0)
        {
            self.reclaims.eligible = self.pending.len();
        } else if self
            .pending
            .get(self.reclaims.eligible)
            .is_some_and(|&(tag, ..)| tag <= done.0)
        {
            // at most 2^31 nonempty leases can be out. use binary search
            // for mixed tags so even a large serial advance needs no scan.
            self.reclaims.eligible = self.pending.partition_point(|&(tag, ..)| tag <= done.0);
        }
    }

    fn reclaim(&mut self, limit: usize, capacity: u32) -> Batch {
        let mut batch = Batch::default();
        let count = limit.min(self.reclaims.eligible);
        for _ in 0..count {
            let &(_, range, owner) = self.pending.front().expect("eligible prefix");
            let reader = if owner != 0 {
                let Some(reader) = self.owners.reader(owner) else {
                    // a replay is checking another batch. leave this release
                    // in place until the submission commits or rolls back.
                    batch.blocked = true;
                    break;
                };
                reader
            } else {
                0
            };
            self.pending.pop_front();
            batch.visited += 1;
            if reader > self.completed {
                // pop before push so the queue never grows on this path.
                // both deadlines are at most the next submission serial.
                let tail = self.pending.back().map_or(0, |&(tag, ..)| tag);
                self.pending.push_back((reader.max(tail), range, owner));
                continue;
            }
            if owner != 0 {
                self.owners.retire(owner);
            }
            self.pending_len -= u64::from(range.len);
            self.free.insert_merged(range, capacity);
            batch.freed += 1;
        }
        self.reclaims.eligible -= batch.visited;
        self.visited += batch.visited as u64;
        batch
    }

    fn growth_end(&self) -> u64 {
        self.visited + self.reclaims.eligible.min(GROW_RECLAIM_LIMIT) as u64
    }

    fn reclaim_for_growth(&mut self, end: u64, capacity: u32) -> bool {
        // other collectors can advance past our snapshot between batches.
        let left = usize::try_from(end.saturating_sub(self.visited)).unwrap_or(COLLECT_BATCH);
        let batch = self.reclaim(left.min(COLLECT_BATCH), capacity);
        self.reclaims.growth_reclaims += batch.freed as u64;
        batch.visited != 0
    }

    fn take_before_growth(&mut self, len: u32) -> Option<Range> {
        let range = self
            .free
            .take(len)
            .or_else(|| self.free.take_hidden_fit(len))?;
        Some(self.record_take(range))
    }

    fn record_take(&mut self, range: Range) -> Range {
        self.live += u64::from(range.len);
        self.room_for_releases();
        range
    }

    /// Room in the release queue for every range that is out: a release
    /// (a chunk dropped, often on the frame path) then never grows it.
    fn room_for_releases(&mut self) {
        let need = self.free.out;
        if self.pending.capacity() < need {
            let room = need.next_power_of_two();
            self.pending.reserve(room - self.pending.len());
        }
    }
}

/// Blocks by id, readable without a lock. Two levels keep an arena that
/// never grows cheap: a table for 65536 ids is 256 lazily made segments.
struct Table {
    segments: Box<[OnceLock<Box<Segment>>]>,
}

const SEGMENT: usize = 256;
type Segment = [OnceLock<Box<dyn Block>>; SEGMENT];

impl Table {
    fn new(max_blocks: usize) -> Self {
        Self {
            segments: (0..max_blocks.div_ceil(SEGMENT))
                .map(|_| OnceLock::new())
                .collect(),
        }
    }

    fn get(&self, id: u16) -> Option<&dyn Block> {
        let id = usize::from(id);
        let segment = self.segments.get(id / SEGMENT)?.get()?;
        segment[id % SEGMENT].get().map(AsRef::as_ref)
    }

    fn set(&self, id: u16, block: Box<dyn Block>) {
        let id = usize::from(id);
        let segment = self.segments[id / SEGMENT]
            .get_or_init(|| Box::new(std::array::from_fn(|_| OnceLock::new())));
        assert!(
            segment[id % SEGMENT].set(block).is_ok(),
            "a block opens once"
        );
    }
}

struct Inner {
    id: u64,
    epoch: AtomicU64,
    replay: Mutex<()>,
    provider: Arc<dyn Blocks>,
    capacity: u32,
    /// Block `id` is set here before the state counts it, so every range
    /// the allocator hands out finds its block without a lock.
    table: Table,
    shared: Arc<Shared>,
    worker: Option<thread::Thread>,
    /// Held while a block is created; never held together with `state`
    /// across the provider call. One thread grows at a time, and only a
    /// thread that needs another block waits for it.
    growth: Mutex<()>,
}

#[derive(Default)]
struct Shared {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    state: state_lock::StateLock,
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    state: Mutex<State>,
    #[cfg(test)]
    gate: Mutex<()>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
type StateGuard<'a> = std::sync::MutexGuard<'a, State>;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
type StateGuard<'a> = parking_lot::MutexGuard<'a, State>;

impl Shared {
    fn finish_batch(&self, st: StateGuard<'_>) {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        self.state.finish_batch(st);
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        parking_lot::MutexGuard::unlock_fair(st);
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        // the worker holds no provider, blocks or arena handles. it can
        // release its allocator state independently of window teardown.
        if let Some(worker) = &self.worker {
            self.shared.state.lock().shutdown = true;
            worker.unpark();
        }
    }
}

fn drain(shared: &Shared, capacity: u32) {
    loop {
        thread::park();
        loop {
            #[cfg(test)]
            let _permit = shared.gate.lock();
            let mut st = shared.state.lock();
            if st.shutdown {
                return;
            }
            let batch = st.reclaim(COLLECT_BATCH, capacity);
            st.reclaims.worker_reclaims += batch.freed as u64;
            #[cfg(test)]
            {
                st.longest_batch = st.longest_batch.max(batch.visited);
            }
            st.waiting_for_replay = batch.blocked;
            if st.reclaims.eligible == 0 || batch.blocked {
                break;
            }
            shared.finish_batch(st);
        }
    }
}

thread_local! {
    // identity only, never dereferenced. the scope borrows the arena.
    static WORKER_ARENA: Cell<*const Inner> = const { Cell::new(std::ptr::null()) };
    #[cfg(test)]
    pub(crate) static GROWTH_HANDOFF: Cell<Option<Box<dyn FnOnce()>>> = const { Cell::new(None) };
}

/// A shared allocator of instance memory. Cloning shares it.
/// use a separate provider and arena for each concurrent renderer.
/// replacing a renderer after its queue retires does not restore
/// atlas updates or GL block uploads consumed by its predecessor.
#[derive(Clone)]
pub struct Arena {
    inner: Arc<Inner>,
}

impl Arena {
    /// An arena whose blocks hold `block_capacity` instances each.
    /// starts one parked reclaimer. if the OS refuses the thread, frames
    /// and worker uploads still perform their bounded share. idle draining
    /// is then unavailable, as reported by [`Self::reclaim_stats`].
    pub fn new(blocks: Arc<dyn Blocks>, block_capacity: u32) -> Self {
        Self::open(blocks, block_capacity, |shared| {
            thread::Builder::new()
                .name("ev-arena".into())
                .spawn(move || drain(&shared, block_capacity))
        })
    }

    fn open(
        blocks: Arc<dyn Blocks>,
        block_capacity: u32,
        spawn: impl FnOnce(Arc<Shared>) -> std::io::Result<thread::JoinHandle<()>>,
    ) -> Self {
        assert!(block_capacity > 0, "an arena block must hold instances");
        let by_space = MAX_INSTANCES / u64::from(block_capacity);
        let max_blocks = usize::try_from(by_space.clamp(1, 65536)).unwrap_or(65536);
        let shared = Arc::new(Shared::default());
        let worker = spawn(Arc::clone(&shared))
            .ok()
            .map(|worker| worker.thread().clone());
        Self {
            inner: Arc::new(Inner {
                id: Self::next_id(),
                epoch: AtomicU64::new(0),
                replay: Mutex::new(()),
                provider: blocks,
                capacity: block_capacity,
                table: Table::new(max_blocks),
                shared,
                worker,
                growth: Mutex::new(()),
            }),
        }
    }

    /// Instances per block.
    pub fn block_capacity(&self) -> u32 {
        self.inner.capacity
    }

    // published blocks stay open. submission separately checks range ownership.
    pub(crate) fn has_block(&self, id: u16) -> bool {
        self.inner.table.get(id).is_some()
    }

    // an independent queue cannot attest that earlier submissions finished.
    // serialize construction across arena clones, never the frame path.
    pub(crate) fn claim_renderer(
        &self,
        blocks: &dyn Blocks,
    ) -> Result<Arc<RendererClaim>, &'static str> {
        if !std::ptr::addr_eq(self.inner.provider.as_ref(), blocks) {
            return Err("renderer blocks do not belong to this arena");
        }
        let mut state = self.inner.shared.state.lock();
        if state.renderer.upgrade().is_some() {
            return Err("arena already has a renderer or pending commands");
        }
        let claim = Arc::new(RendererClaim {
            #[cfg(target_os = "macos")]
            prior_serial: state.serial,
        });
        state.renderer = Arc::downgrade(&claim);
        Ok(claim)
    }

    /// on a preparation worker, allow uploads to this arena to reclaim
    /// already proven ranges before growing. retry every [`COLLECT_BATCH`]
    /// ranges, stopping at the first fit or after [`DEFAULT_BLOCK_CAPACITY`]
    /// ranges per upload, even for larger blocks. a fit beyond that limit
    /// may still cost a block to keep the worker available for other jobs.
    /// only the calling thread participates, for the duration of `work`.
    /// keep this scope off the frame thread, including inline preparation.
    pub fn with_worker_uploads<T>(&self, work: impl FnOnce() -> T) -> T {
        struct Restore(*const Inner);
        impl Drop for Restore {
            fn drop(&mut self) {
                WORKER_ARENA.set(self.0);
            }
        }
        let _restore = Restore(WORKER_ARENA.replace(Arc::as_ptr(&self.inner)));
        work()
    }

    /// Allocates a free range, writes `data`, and returns the lease that
    /// owns the range. Many threads may call it
    /// at once. The ordinary search is bounded. If it misses, the growth
    /// path makes a bounded recheck before asking the provider for
    /// memory outside the allocator lock, so uploads with an ordinary fit in
    /// blocks, `release`, `begin_submission` and `collect` do not wait for it.
    /// A block that becomes entirely free stays allocated (blocks are
    /// never returned) and is reused before a new one opens. Panics when
    /// `data` is longer than a block.
    pub fn upload(&self, data: &[Instance]) -> Lease {
        if data.is_empty() {
            return Lease {
                arena: self.clone(),
                range: Range::EMPTY,
                owner: 0,
            };
        }
        let inner = &*self.inner;
        let len = u32::try_from(data.len()).unwrap_or(u32::MAX);
        assert!(
            len <= inner.capacity,
            "arena: {len} instances do not fit in a block of {}",
            inner.capacity
        );
        let range = inner.allocate(len);
        // the allocator lock is gone; only this block's own sync remains
        let grant = Grant {
            block: range.block,
            start: range.start,
            len: range.len,
        };
        inner
            .table
            .get(range.block)
            .expect("a range names an open block")
            .write(grant, data);
        Lease {
            arena: self.clone(),
            range,
            owner: 0,
        }
    }

    /// Queues `range` to be freed by a later `Arena::collect`; it stays
    /// intact until the frame that begins next, and every earlier one, have
    /// completed. Private: only a [`Lease`] knows its range is its own.
    fn release(&self, range: Range, owner: u32) {
        if range.is_empty() {
            return;
        }
        let mut st = self.inner.shared.state.lock();
        // the next frame to begin may read it: it can already hold the chunk
        let serial = st.serial + 1;
        st.pending.push_back((serial, range, owner));
        st.live -= u64::from(range.len);
        st.pending_len += u64::from(range.len);
    }

    /// tests and benchmarks that submit without a frame descriptor.
    #[cfg(any(test, feature = "perf"))]
    pub(crate) fn begin_frame(&self) -> u64 {
        self.issue(&mut self.inner.shared.state.lock())
    }

    /// one standalone completion, outside a reusable CPU frame.
    #[cfg(any(
        test,
        feature = "perf",
        all(target_os = "linux", feature = "linux-preview")
    ))]
    pub(crate) fn collect(&self, done: Completed) {
        self.collect_frame(done, &FrameReclaims::default());
    }

    pub(crate) fn collect_frame(&self, done: Completed, frame: &FrameReclaims) {
        self.collect_released(done, frame, false);
    }

    /// The CPU frame can no longer read its ranges. Collect releases tagged
    /// for that unsubmitted frame once all submitted readers have finished.
    #[cfg(any(
        target_os = "macos",
        all(target_os = "linux", feature = "linux-preview"),
        test
    ))]
    pub(crate) fn collect_after_discard(&self, done: Completed, frame: &FrameReclaims) {
        self.collect_released(done, frame, true);
    }

    fn collect_released(&self, done: Completed, frame: &FrameReclaims, discarded: bool) {
        #[cfg(feature = "perf")]
        let start = Instant::now();
        let mut st = self.inner.shared.state.lock();
        #[cfg(feature = "perf")]
        let acquired = Instant::now();
        let idle = st.reclaims.eligible == 0;
        if discarded {
            self.inner.epoch.fetch_add(1, Ordering::Relaxed);
        }
        st.attest(done, discarded);
        let count = frame.claim(st.reclaims.eligible);
        let batch = st.reclaim(count, self.inner.capacity);
        st.reclaims.frame_reclaims = if batch.freed != 0 {
            frame.freed.fetch_add(batch.freed, Ordering::Relaxed) + batch.freed
        } else {
            frame.freed.load(Ordering::Relaxed)
        };
        st.reclaims.peak_eligible = st.reclaims.peak_eligible.max(st.reclaims.eligible);
        let wake = idle && st.reclaims.eligible != 0;
        #[cfg(feature = "perf")]
        {
            st.reclaims.lock_wait += acquired - start;
            st.reclaims.collect_time += acquired.elapsed();
        }
        drop(st);
        if wake && let Some(worker) = &self.inner.worker {
            worker.unpark();
        }
    }

    /// snapshot of proven work and its cost. [`Self::stats`] reports
    /// instance totals, including releases still waiting for proof.
    pub fn reclaim_stats(&self) -> ReclaimStats {
        let st = self.inner.shared.state.lock();
        ReclaimStats {
            blocks_opened: st.blocks,
            worker_available: self.inner.worker.is_some(),
            ..st.reclaims
        }
    }

    #[cfg(test)]
    pub(crate) fn hold_reclaimer(&self) -> MutexGuard<'_, ()> {
        self.inner.shared.gate.lock()
    }

    #[cfg(test)]
    pub(crate) fn longest_worker_batch(&self) -> usize {
        self.inner.shared.state.lock().longest_batch
    }

    #[cfg(test)]
    pub(crate) fn hold_state(&self) -> impl Drop + '_ {
        self.inner.shared.state.lock()
    }

    /// tests and benchmark setup only. do not advance the renderer watermark.
    #[cfg(any(test, feature = "perf"))]
    pub(crate) fn wait_for_reclaims(&self) {
        use std::time::{Duration, Instant};
        let start = Instant::now();
        while self.reclaim_stats().eligible != 0 {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "idle drain stalled"
            );
            thread::sleep(Duration::from_micros(100));
        }
    }

    pub fn stats(&self) -> ArenaStats {
        let st = self.inner.shared.state.lock();
        let total = u64::from(st.blocks) * u64::from(self.inner.capacity);
        ArenaStats {
            blocks: st.blocks,
            live: st.live,
            free: total - st.live - st.pending_len,
            pending: st.pending_len,
            free_ranges: st.free.ranges,
        }
    }
}

/// True when `blocks` blocks of `capacity` instances stay addressable.
fn fits_address_space(blocks: u32, capacity: u32) -> bool {
    u64::from(blocks) * u64::from(capacity) <= MAX_INSTANCES
}

impl Inner {
    fn allocate(&self, len: u32) -> Range {
        let mut st = self.shared.state.lock();
        if let Some(range) = st.free.take(len) {
            return st.record_take(range);
        }
        if std::ptr::eq(WORKER_ARENA.get(), self) {
            if let Some(range) = st.free.take_hidden_fit(len) {
                return st.record_take(range);
            }
            // freeze the prefix before helping. later proofs cannot prolong
            // this upload. leave the growth mutex available to other callers.
            let end = st.growth_end();
            while st.reclaim_for_growth(end, self.capacity) {
                if let Some(range) = st.take_before_growth(len) {
                    return range;
                }
                if st.visited == end {
                    break;
                }
                self.shared.finish_batch(st);
                #[cfg(test)]
                if let Some(handoff) = GROWTH_HANDOFF.take() {
                    handoff();
                }
                st = self.shared.state.lock();
                // another collector may have made room and finished our
                // entire prefix. check before helping again or waiting to grow.
                if let Some(range) = st.take_before_growth(len) {
                    return range;
                }
            }
        }
        drop(st);
        self.grow(len)
    }

    /// Opens a block unless another thread already made room, and takes
    /// `len` from the result. The provider runs under `growth` only.
    fn grow(&self, len: u32) -> Range {
        let _growing = self.growth.lock();
        let opened = {
            let mut st = self.shared.state.lock();
            // a collect or another grower may have made room while we waited.
            if let Some(range) = st.take_before_growth(len) {
                return range;
            }
            // only a holder of growth changes the count, so it is stable
            // after we drop the state lock to ask the provider.
            st.blocks
        };
        let Ok(id) = u16::try_from(opened) else {
            panic!("arena: more than 65536 blocks");
        };
        assert!(
            fits_address_space(opened + 1, self.capacity),
            "arena: {} blocks of {} instances exceed {MAX_INSTANCES} instances",
            opened + 1,
            self.capacity
        );
        let block = self.provider.new_block(id, self.capacity);
        debug_assert!(block.capacity() >= self.capacity);
        self.table.set(id, block);
        let tags = vec![0u32; self.capacity as usize].into_boxed_slice();
        let mut st = self.shared.state.lock();
        st.blocks += 1;
        st.free.open_block(id, tags, self.capacity);
        // the fresh block is one run that holds any upload
        let range = st.free.take(len).expect("the new block fits");
        st.record_take(range)
    }
}

const NIL: u32 = u32::MAX;
/// Subdivisions per power of two: `1 << SUB_BITS`.
const SUB_BITS: u32 = 4;
const SUBS: u32 = 1 << SUB_BITS;
const ROWS: usize = (32 - SUB_BITS + 1) as usize;
/// Free runs that `find` inspects in the request's own size class before
/// it moves to a larger one: the class holds runs both too small and big
/// enough for the request.
const OWN_CLASS_SCAN: usize = 16;
// keep the growth recheck bounded while it shares the render-state lock.
const GROW_CLASS_SCAN: usize = 64;
/// Tag marking the last position of a run longer than one; the low bits
/// hold the length minus one. Any other nonzero tag is a run's first
/// position and holds its node index plus one.
const END: u32 = 1 << 31;

#[derive(Copy, Clone)]
struct Node {
    block: u16,
    start: u32,
    len: u32,
    prev: u32,
    next: u32,
}

/// The free runs: size classes over linked nodes, and boundary tags beside
/// each block, so that taking, inserting and merging a run are O(1).
///
/// A block's tag array has one `u32` per instance. Tag `t` at position
/// `p` means: 0, `p` is no boundary of a free run; `END | (len - 1)`, `p`
/// is the last position of a free run of `len`; any other value, `p` is
/// the first position of the run held in node `t - 1` (a run of one
/// position has just this tag). Tags are set when a run is inserted and
/// cleared when it is removed, so a neighbor of a run is free exactly when
/// the tag next to it is nonzero.
struct FreeList {
    nodes: Vec<Node>,
    spare: Vec<u32>,
    tags: Vec<Box<[u32]>>,
    /// Class `(row, sub)` is `row * SUBS + sub`; each holds the head of a
    /// list of runs.
    heads: Vec<u32>,
    /// Bit `r` is set when row `r` has a nonempty class.
    rows: u32,
    /// Bit `s` of `subs[r]` is set when class `(r, s)` is nonempty.
    subs: [u16; ROWS],
    ranges: u64,
    /// Ranges taken and not yet freed. Free runs are merged, so two of
    /// them in one block have a taken range between them: there are never
    /// more runs than `out` plus one per block. `take` keeps room for that
    /// many nodes, so a free never grows the list.
    out: usize,
}

impl Default for FreeList {
    fn default() -> Self {
        Self {
            nodes: Vec::new(),
            spare: Vec::new(),
            tags: Vec::new(),
            heads: vec![NIL; ROWS * SUBS as usize],
            rows: 0,
            subs: [0; ROWS],
            ranges: 0,
            out: 0,
        }
    }
}

/// The class `(row, sub)` of runs of `len`, rounded down. Lengths below
/// `SUBS` have a class each; above, every power of two splits in `SUBS`.
fn class_of(len: u32) -> (usize, usize) {
    if len < SUBS {
        return (0, len as usize);
    }
    let top = len.ilog2();
    let sub = (len >> (top - SUB_BITS)) & (SUBS - 1);
    ((top - SUB_BITS + 1) as usize, sub as usize)
}

impl FreeList {
    fn open_block(&mut self, id: u16, tags: Box<[u32]>, capacity: u32) {
        assert_eq!(self.tags.len(), usize::from(id), "blocks open in order");
        self.tags.push(tags);
        self.reserve();
        self.insert(id, 0, capacity);
    }

    /// Room for every run that the ranges now out can leave behind, and
    /// for as many spare nodes. Called where memory is asked for anyway (a
    /// take, a new block), never on a free: frees run in `collect`, on
    /// the frame path, where an allocation would be a late frame's cause.
    fn reserve(&mut self) {
        let need = self.out + self.tags.len() + 1;
        if self.nodes.capacity() < need {
            let room = need.next_power_of_two();
            self.nodes.reserve(room - self.nodes.len());
        }
        if self.spare.capacity() < need {
            let room = need.next_power_of_two();
            self.spare.reserve(room - self.spare.len());
        }
    }

    fn insert(&mut self, block: u16, start: u32, len: u32) {
        let node = Node {
            block,
            start,
            len,
            prev: NIL,
            next: NIL,
        };
        let at = if let Some(at) = self.spare.pop() {
            self.nodes[at as usize] = node;
            at
        } else {
            self.nodes.push(node);
            u32::try_from(self.nodes.len() - 1).unwrap_or(NIL)
        };
        self.tag(at);
        self.link(at);
        self.ranges += 1;
    }

    /// Writes the boundary tags of node `at`.
    fn tag(&mut self, at: u32) {
        let Node {
            block, start, len, ..
        } = self.nodes[at as usize];
        let tags = &mut self.tags[usize::from(block)];
        if len > 1 {
            tags[(start + len - 1) as usize] = END | (len - 1);
        }
        tags[start as usize] = at + 1;
    }

    /// Puts node `at` first in the list of its size class.
    fn link(&mut self, at: u32) {
        let (row, sub) = class_of(self.nodes[at as usize].len);
        let class = row * SUBS as usize + sub;
        let head = self.heads[class];
        self.nodes[at as usize].prev = NIL;
        self.nodes[at as usize].next = head;
        if head != NIL {
            self.nodes[head as usize].prev = at;
        }
        self.heads[class] = at;
        self.rows |= 1 << row;
        self.subs[row] |= 1 << sub;
    }

    /// Takes node `at` out of its size class list; its tags stay.
    fn unlink(&mut self, at: u32) {
        let node = self.nodes[at as usize];
        let (row, sub) = class_of(node.len);
        if node.prev == NIL {
            self.heads[row * SUBS as usize + sub] = node.next;
            if node.next == NIL {
                self.subs[row] &= !(1 << sub);
                if self.subs[row] == 0 {
                    self.rows &= !(1 << row);
                }
            }
        } else {
            self.nodes[node.prev as usize].next = node.next;
        }
        if node.next != NIL {
            self.nodes[node.next as usize].prev = node.prev;
        }
    }

    fn remove(&mut self, at: u32) -> Node {
        self.unlink(at);
        let node = self.nodes[at as usize];
        let tags = &mut self.tags[usize::from(node.block)];
        tags[(node.start + node.len - 1) as usize] = 0;
        tags[node.start as usize] = 0;
        self.spare.push(at);
        self.ranges -= 1;
        node
    }

    /// Adds a freed run, merged with free neighbors in its block.
    fn insert_merged(&mut self, range: Range, capacity: u32) {
        // a range comes back whole, as `take` gave it: the bound on the
        // runs counts on it
        self.out -= 1;
        let (mut start, mut len) = (range.start, range.len);
        let tags = &self.tags[usize::from(range.block)];
        let before = start.checked_sub(1).map(|p| tags[p as usize]);
        let after = (range.end() < capacity).then(|| tags[range.end() as usize]);
        let before = match before {
            Some(tag) if tag != 0 => Some(if tag & END != 0 {
                // an end tag names its length; the run's first tag is
                // `len` positions back
                tags[(start - ((tag & !END) + 1)) as usize] - 1
            } else {
                // the lone tag of a run of one
                tag - 1
            }),
            _ => None,
        };
        if let Some(at) = before {
            let prev = self.remove(at);
            start = prev.start;
            len += prev.len;
        }
        if let Some(tag @ 1..) = after {
            let next = self.remove(tag - 1);
            len += next.len;
        }
        self.insert(range.block, start, len);
    }

    /// Removes the free run that [`FreeList::find`] picks for `len` and
    /// returns its first `len` positions; the rest of it stays free.
    fn take(&mut self, len: u32) -> Option<Range> {
        let at = self.find(len)?;
        Some(self.take_at(at, len))
    }

    /// The ordinary search already checked the first nodes and the larger
    /// classes. Check more of its own-class suffix before growing.
    fn take_hidden_fit(&mut self, len: u32) -> Option<Range> {
        let (row, sub) = class_of(len);
        let mut at = self.heads[row * SUBS as usize + sub];
        for _ in 0..OWN_CLASS_SCAN {
            if at == NIL {
                return None;
            }
            at = self.nodes[at as usize].next;
        }
        for _ in 0..GROW_CLASS_SCAN {
            if at == NIL {
                break;
            }
            let node = self.nodes[at as usize];
            if node.len >= len {
                return Some(self.take_at(at, len));
            }
            at = node.next;
        }
        None
    }

    fn take_at(&mut self, at: u32, len: u32) -> Range {
        let node = self.nodes[at as usize];
        if node.len == len {
            self.remove(at);
        } else {
            // the rest keeps the node: only its start moves
            self.unlink(at);
            let tags = &mut self.tags[usize::from(node.block)];
            tags[node.start as usize] = 0;
            let rest = &mut self.nodes[at as usize];
            rest.start += len;
            rest.len -= len;
            self.tag(at);
            self.link(at);
        }
        self.out += 1;
        self.reserve();
        Range {
            block: node.block,
            start: node.start,
            len,
        }
    }

    /// A free run of at least `len`: a few from the request's own class
    /// first, then the head of the next nonempty larger class, where
    /// every run fits.
    fn find(&self, len: u32) -> Option<u32> {
        let (row, sub) = class_of(len);
        let mut at = self.heads[row * SUBS as usize + sub];
        for _ in 0..OWN_CLASS_SCAN {
            if at == NIL {
                break;
            }
            if self.nodes[at as usize].len >= len {
                return Some(at);
            }
            at = self.nodes[at as usize].next;
        }
        let same_row = self.subs[row] >> sub >> 1;
        let (row, sub) = if same_row == 0 {
            let above = self
                .rows
                .checked_shr(u32::try_from(row + 1).unwrap_or(32))
                .unwrap_or(0);
            if above == 0 {
                return None;
            }
            let row = row + 1 + above.trailing_zeros() as usize;
            (row, self.subs[row].trailing_zeros() as usize)
        } else {
            (row, sub + 1 + same_row.trailing_zeros() as usize)
        };
        Some(self.heads[row * SUBS as usize + sub])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn simultaneous_constructors_claim_only_one_timeline() {
        let (arena, blocks) = arena(1);
        let start = std::sync::Barrier::new(2);
        let claim = || {
            start.wait();
            arena.claim_renderer(blocks.as_ref())
        };
        thread::scope(|scope| {
            let other = scope.spawn(claim);
            let local = claim();
            let remote = other.join().unwrap();
            assert_ne!(local.is_ok(), remote.is_ok());
        });
    }

    #[test]
    fn growth_assistance_stops_at_its_original_proof() {
        let (arena, _) = arena(1536);
        let _held = arena.hold_reclaimer();
        for _ in 0..1025 {
            drop(arena.upload(&[Instance::default()]));
        }
        let later = arena.upload(&marked(511, 1.0));
        arena.collect(Completed::new(arena.begin_frame()));
        let state = &arena.inner.shared.state;
        let end = state.lock().growth_end();
        assert!(state.lock().reclaim_for_growth(end, 1536));

        // another collector advances the head and proves a new release
        // while this uploader has handed off the lock.
        drop(later);
        arena.collect(Completed::new(arena.begin_frame()));
        let mut st = state.lock();
        assert!(st.reclaim_for_growth(end, 1536));
        assert!(st.reclaim_for_growth(end, 1536));
        assert!(!st.reclaim_for_growth(end, 1536));
        assert_eq!(st.reclaims.eligible, 1);
        assert_eq!(st.pending_len, 511);
        assert_eq!(st.reclaims.growth_reclaims, 513);
        st.reclaim(1, 1536);
        assert!(!st.reclaim_for_growth(end, 1536));
    }

    #[test]
    fn a_failed_worker_start_keeps_foreground_work_bounded_and_drops_cleanly() {
        let heap = Arc::new(HeapBlocks::new());
        let arena = Arena::open(heap.clone(), 1024, |_| {
            Err(std::io::ErrorKind::WouldBlock.into())
        });
        let shared = Arc::downgrade(&arena.inner.shared);
        assert!(!arena.reclaim_stats().worker_available);
        for _ in 0..1024 {
            drop(arena.upload(&[Instance::default()]));
        }
        let serial = arena.begin_frame();
        let frame = FrameReclaims::default();
        arena.collect_frame(Completed::new(serial - 1), &frame);
        assert_eq!(arena.stats().free, 0);
        arena.collect_frame(Completed::new(serial), &frame);
        arena.collect_after_discard(Completed::new(serial), &frame);
        assert_eq!(arena.reclaim_stats().eligible, 768);
        arena.collect(Completed::new(serial));
        assert_eq!(arena.reclaim_stats().eligible, 512);
        assert_eq!(arena.reclaim_stats().worker_reclaims, 0);
        drop(arena);
        assert!(shared.upgrade().is_none());
        assert_eq!(Arc::strong_count(&heap), 1);
    }

    #[test]
    fn final_drop_releases_blocks_even_when_the_reclaimer_is_held() {
        use std::time::{Duration, Instant};

        let (arena, heap) = arena(512);
        let shared = Arc::clone(&arena.inner.shared);
        let worker = Arc::downgrade(&shared);
        let held = shared.gate.lock();
        for _ in 0..512 {
            drop(arena.upload(&[Instance::default()]));
        }
        arena.collect(Completed::new(arena.begin_frame()));
        assert_eq!(arena.reclaim_stats().eligible, 256);
        drop(arena);
        assert_eq!(
            Arc::strong_count(&heap),
            1,
            "provider retained during shutdown"
        );
        drop(held);
        drop(shared);
        let start = Instant::now();
        while worker.strong_count() > 0 {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "worker did not exit"
            );
            thread::sleep(Duration::from_micros(100));
        }
    }

    #[test]
    fn discarded_frames_release_ranges_after_earlier_gpu_readers_finish() {
        let (arena, _) = arena(16);
        let lease = arena.upload(&marked(16, 1.0));
        let range = lease.range();
        let submitted = arena.begin_frame();
        drop(lease);

        arena.collect_after_discard(Completed::new(submitted - 1), &FrameReclaims::default());
        assert_eq!(arena.stats().pending, 16);
        arena.collect(Completed::new(submitted));
        assert_eq!(arena.stats().pending, 16);
        arena.collect_after_discard(Completed::new(submitted), &FrameReclaims::default());
        assert_eq!(arena.stats().pending, 0);
        assert_eq!(arena.upload(&marked(16, 2.0)).range(), range);
        assert_eq!(arena.begin_frame(), submitted + 1);
    }

    #[test]
    fn upload_writes_and_reads_back() {
        let (arena, heap) = arena(16);
        let lease = arena.upload(&marked(3, 7.0));
        let range = lease.range();
        assert_eq!(
            range,
            Range {
                block: 0,
                start: 0,
                len: 3
            }
        );
        assert_eq!(heap.read(range), marked(3, 7.0));
        assert_eq!(heap.get(0, 2).map(|i| i.rect[0]), Some(7.0));
        assert_eq!(heap.get(0, 16), None);
        assert_eq!(arena.upload(&[]).range(), Range::EMPTY);
    }

    #[test]
    #[should_panic(expected = "do not fit in a block of 4")]
    fn oversized_upload_panics_clearly() {
        let (arena, _) = arena(4);
        arena.upload(&marked(5, 0.0));
    }

    /// The free runs as (block, start, len), walked through the size
    /// classes, sorted.
    fn runs(free: &FreeList) -> Vec<(u16, u32, u32)> {
        let mut out = Vec::new();
        for head in &free.heads {
            let mut at = *head;
            while at != NIL {
                let n = free.nodes[at as usize];
                out.push((n.block, n.start, n.len));
                at = n.next;
            }
        }
        out.sort_unstable();
        out
    }

    fn free_with_block(capacity: u32) -> FreeList {
        let mut free = FreeList::default();
        free.open_block(0, vec![0; capacity as usize].into_boxed_slice(), capacity);
        free
    }

    /// The capacities a free may not grow: the nodes and their spares.
    fn room(free: &FreeList) -> (usize, usize) {
        (free.nodes.capacity(), free.spare.capacity())
    }

    #[test]
    fn freeing_never_grows_the_free_list_however_it_fragments() {
        // the worst order for the list: every other run first, so each
        // freed run stands alone between two that are still out
        let mut free = free_with_block(4096);
        let taken: Vec<Range> = (0..1024).map(|_| free.take(4).unwrap()).collect();
        let before = room(&free);
        for range in taken.iter().step_by(2) {
            free.insert_merged(*range, 4096);
            assert_eq!(room(&free), before, "a free grew the list");
        }
        assert_eq!(free.ranges, 512);
        for range in taken.iter().skip(1).step_by(2) {
            free.insert_merged(*range, 4096);
            assert_eq!(room(&free), before, "a merge grew the list");
        }
        assert_eq!(runs(&free), vec![(0, 0, 4096)]);
    }

    #[test]
    fn random_takes_and_frees_grow_the_free_list_only_on_a_take() {
        let mut free = free_with_block(1 << 14);
        let mut out: Vec<Range> = Vec::new();
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..20_000 {
            let roll = next();
            if roll % 3 != 0 || out.is_empty() {
                let len = 1 + u32::try_from(next() % 12).unwrap();
                if let Some(range) = free.take(len) {
                    out.push(range);
                }
            } else {
                let at = usize::try_from(next()).unwrap_or(0) % out.len();
                let range = out.swap_remove(at);
                let before = room(&free);
                free.insert_merged(range, 1 << 14);
                assert_eq!(room(&free), before, "a free grew the list");
            }
            // no more runs than what is out can separate, and one per block
            assert!(free.ranges <= out.len() as u64 + 1);
        }
    }

    #[test]
    fn insert_merged_joins_both_sides() {
        let r = |start, len| Range {
            block: 0,
            start,
            len,
        };
        let mut free = free_with_block(40);
        // four takes: a range is freed whole, as it was taken
        for at in 0..4 {
            assert_eq!(free.take(10).unwrap(), r(at * 10, 10));
        }
        assert_eq!(runs(&free), Vec::<(u16, u32, u32)>::new());
        free.insert_merged(r(0, 10), 40);
        free.insert_merged(r(20, 10), 40);
        assert_eq!(runs(&free), vec![(0, 0, 10), (0, 20, 10)]);
        free.insert_merged(r(10, 10), 40);
        assert_eq!(runs(&free), vec![(0, 0, 30)]);
        free.insert_merged(r(30, 10), 40);
        assert_eq!(runs(&free), vec![(0, 0, 40)]);
        assert_eq!(free.ranges, 1);
    }

    #[test]
    fn runs_of_one_merge_through_their_lone_tag() {
        let r = |start, len| Range {
            block: 0,
            start,
            len,
        };
        let mut free = free_with_block(8);
        for at in 0..4 {
            assert_eq!(free.take(1).unwrap(), r(at, 1));
        }
        assert_eq!(free.take(4).unwrap(), r(4, 4));
        free.insert_merged(r(1, 1), 8);
        free.insert_merged(r(3, 1), 8);
        free.insert_merged(r(2, 1), 8);
        assert_eq!(runs(&free), vec![(0, 1, 3)]);
        free.insert_merged(r(0, 1), 8);
        free.insert_merged(r(4, 4), 8);
        assert_eq!(runs(&free), vec![(0, 0, 8)]);
    }

    #[test]
    fn a_run_in_a_larger_class_serves_a_request() {
        let mut free = free_with_block(1000);
        // class boundaries: 100 and 103 share a class, 120 does not
        let a = free.take(100).unwrap();
        let b = free.take(1).unwrap();
        let c = free.take(103).unwrap();
        let d = free.take(1).unwrap();
        for r in [a, c] {
            free.insert_merged(r, 1000);
        }
        let _ = (b, d);
        // 100 and 103 share a class; only the 103 run holds 101
        let got = free.take(101).unwrap();
        assert_eq!(got.start, c.start, "a fitting run of the own class");
    }

    #[test]
    fn the_address_space_limit_is_exact() {
        assert!(fits_address_space(2, 1 << 30));
        assert!(!fits_address_space(3, 1 << 30));
        assert!(fits_address_space(1, 1 << 31));
        assert!(!fits_address_space(65536, 1 << 16 | 1));
        assert!(fits_address_space(65536, 1 << 15));
    }

    #[test]
    fn class_of_rounds_down_and_is_monotone() {
        let mut last = (0, 0);
        for len in 1..100_000u32 {
            let class = class_of(len);
            assert!(class >= last, "{len}");
            last = class;
        }
        assert_eq!(class_of(15), (0, 15));
        assert_eq!(class_of(16), (1, 0));
        assert_eq!(class_of(31), (1, 15));
        assert_eq!(class_of(32), (2, 0));
        assert_eq!(class_of(1 << 31), (28, 0));
        assert_eq!(class_of(u32::MAX), (28, 15));
    }

    #[test]
    fn a_provider_is_told_each_block_id() {
        use std::sync::atomic::{AtomicU32, Ordering};

        struct Ids(Mutex<Vec<u16>>, AtomicU32);
        struct Nothing;
        impl Block for Nothing {
            fn capacity(&self) -> u32 {
                2
            }
            fn write(&self, _: Grant, _: &[Instance]) {}
        }
        impl Blocks for Ids {
            fn new_block(&self, id: u16, capacity: u32) -> Box<dyn Block> {
                self.0.lock().push(id);
                self.1.store(capacity, Ordering::Relaxed);
                Box::new(Nothing)
            }
        }
        let ids = Arc::new(Ids(Mutex::new(Vec::new()), AtomicU32::new(0)));
        let arena = Arena::new(ids.clone(), 2);
        let pair = [Instance::default(); 2];
        let _held: Vec<Lease> = (0..3).map(|_| arena.upload(&pair)).collect();
        assert_eq!(*ids.0.lock(), vec![0, 1, 2]);
        assert_eq!(ids.1.load(Ordering::Relaxed), 2);
    }

    /// A block that records what each write was granted.
    #[test]
    fn upload_grants_exactly_the_range_it_returns() {
        struct Spy(Mutex<Vec<(u16, u32, u32, usize)>>);
        struct SpyBlock(Arc<Spy>, u16);
        impl Block for SpyBlock {
            fn capacity(&self) -> u32 {
                8
            }
            fn write(&self, grant: Grant, data: &[Instance]) {
                let (block, len) = (grant.block(), grant.len());
                let start = grant.claim(self.1, data.len());
                self.0.0.lock().push((block, start, len, data.len()));
            }
        }
        impl Blocks for Arc<Spy> {
            fn new_block(&self, id: u16, _: u32) -> Box<dyn Block> {
                Box::new(SpyBlock(self.clone(), id))
            }
        }
        let spy = Arc::new(Spy(Mutex::new(Vec::new())));
        let arena = Arena::new(Arc::new(spy.clone()), 8);
        let a = arena.upload(&marked(5, 1.0));
        let b = arena.upload(&marked(5, 2.0));
        assert_eq!(
            a.range(),
            Range {
                block: 0,
                start: 0,
                len: 5
            }
        );
        assert_eq!(
            b.range(),
            Range {
                block: 1,
                start: 0,
                len: 5
            }
        );
        assert_eq!(*spy.0.lock(), vec![(0, 0, 5, 5), (1, 0, 5, 5)]);
    }

    #[test]
    #[should_panic(expected = "exceeds a grant of 2")]
    fn a_write_beyond_its_grant_panics() {
        let (arena, _) = arena(16);
        let _held = arena.upload(&marked(2, 1.0));
        let heap = HeapHandle {
            id: 0,
            block: Arc::new(HeapBlock {
                data: Mutex::new(vec![Instance::default(); 16]),
            }),
        };
        heap.write(Grant::for_test(0, 0, 2), &marked(3, 1.0));
    }

    #[test]
    #[should_panic(expected = "grant for block 1 used on block 0")]
    fn a_write_to_the_wrong_block_panics() {
        let heap = HeapHandle {
            id: 0,
            block: Arc::new(HeapBlock {
                data: Mutex::new(vec![Instance::default(); 16]),
            }),
        };
        heap.write(Grant::for_test(1, 0, 2), &marked(2, 1.0));
    }

    #[test]
    fn a_dropped_lease_releases_its_range_once() {
        let (arena, _) = arena(16);
        let lease = arena.upload(&marked(4, 1.0));
        assert_eq!(arena.stats().live, 4);
        drop(lease);
        let stats = arena.stats();
        assert_eq!((stats.live, stats.pending), (0, 4));
        arena.begin_frame();
        arena.collect(Completed::new(1));
        assert_eq!(arena.stats().pending, 0);
    }
}
