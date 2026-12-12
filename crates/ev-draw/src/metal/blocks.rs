//! GPU-visible memory: the arena's blocks and the mapped buffers the
//! renderer writes each frame.
//!
//! Every buffer has shared storage and untracked hazards: Metal does no
//! dependency tracking on it, so the encode path pays nothing for it. The
//! price is that the code, not the driver, must never write a range that an
//! unfinished frame reads. Each user below states why it holds.

use std::mem::MaybeUninit;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_metal::{MTLBuffer, MTLDevice, MTLResourceOptions};
use parking_lot::{Mutex, RwLock};

use super::{Device, MetalError};
use crate::arena::{Block, Blocks, Grant, Range};
use crate::instance::Instance;

/// A Metal buffer.
pub(super) type Buffer = Retained<ProtocolObject<dyn MTLBuffer>>;

const OPTIONS: MTLResourceOptions =
    MTLResourceOptions::StorageModeShared.union(MTLResourceOptions::HazardTrackingModeUntracked);

/// A shared-storage buffer and its CPU address.
pub(super) struct Mapped {
    pub(super) buffer: Buffer,
    ptr: NonNull<u8>,
    len: usize,
}

// SAFETY: the pointer is the buffer's `contents()`, valid for as long as
// `buffer` lives, which `Mapped` owns. Metal documents buffers as safe to
// use from any thread; what remains is data races between our own
// writes, which each user of `Mapped` rules out (see the arena's `Block`
// contract and the renderer's frame ring).
unsafe impl Send for Mapped {}
// SAFETY: as above; `&Mapped` only reads the pointer value, never the bytes.
unsafe impl Sync for Mapped {}

impl Mapped {
    /// Allocates `len` bytes (at least one page).
    pub(super) fn new(device: &Device, len: usize, what: &str) -> Result<Self, MetalError> {
        let len = len.max(16);
        let buffer = device
            .newBufferWithLength_options(len, OPTIONS)
            .ok_or_else(|| MetalError::new(format!("allocating {len} bytes for {what}")))?;
        let ptr = NonNull::new(buffer.contents().as_ptr().cast::<u8>())
            .ok_or_else(|| MetalError::new(format!("{what} has no CPU address")))?;
        Ok(Self { buffer, ptr, len })
    }

    pub(super) fn len(&self) -> usize {
        self.len
    }

    /// Copies the first `bytes` of `other` into this buffer.
    pub(super) fn copy_from(&self, other: &Mapped, bytes: usize) {
        assert!(
            bytes <= self.len && bytes <= other.len,
            "copy exceeds a buffer"
        );
        // SAFETY: both ranges are inside their buffers (checked above) and
        // the buffers are distinct allocations, so they cannot overlap. The
        // caller owns `self`, which no frame reads yet.
        unsafe { std::ptr::copy_nonoverlapping(other.ptr.as_ptr(), self.ptr.as_ptr(), bytes) };
    }

    /// Copies `data` to byte `offset`. Panics when it does not fit: callers
    /// size their buffers from the same counts they copy.
    pub(super) fn write<T: Copy>(&self, offset: usize, data: &[T]) {
        let bytes = std::mem::size_of_val(data);
        assert!(
            offset.checked_add(bytes).is_some_and(|end| end <= self.len),
            "write of {bytes} bytes at {offset} exceeds a buffer of {}",
            self.len
        );
        // SAFETY: the destination lies inside the buffer (checked above)
        // and cannot overlap `data`, which is ordinary Rust memory. `T` is
        // `Copy`, so a byte copy of it is valid. The caller owns this range
        // of the buffer for the write: for arena blocks it holds the
        // range's `Grant`, for the frame ring and slot table it holds the
        // buffer exclusively (no frame in flight reads it).
        unsafe {
            std::ptr::copy_nonoverlapping(
                data.as_ptr().cast::<u8>(),
                self.ptr.as_ptr().add(offset),
                bytes,
            );
        }
    }

    /// The `count` index pairs at byte `offset`, for the caller to fill.
    /// Offset must be a multiple of 8.
    #[allow(clippy::cast_ptr_alignment)] // checked: 8-aligned offset from a page-aligned base
    pub(super) fn pairs_mut(&mut self, offset: usize, count: usize) -> &mut [[u32; 2]] {
        assert!(
            offset.is_multiple_of(8) && offset + count * 8 <= self.len,
            "{count} pairs at {offset} exceed a buffer of {}",
            self.len
        );
        // SAFETY: in bounds and 8-aligned (checked above; `contents()` is
        // page aligned); `[u32; 2]` is valid for any bits; `&mut self`
        // makes this the only Rust reference into the buffer, and the
        // caller picked the buffer because no frame in flight reads it.
        unsafe {
            std::slice::from_raw_parts_mut(self.ptr.as_ptr().add(offset).cast::<[u32; 2]>(), count)
        }
    }

    /// the frame's two parallel arrays, with a possible alignment gap.
    #[allow(clippy::cast_ptr_alignment)] // both addresses are checked before use
    pub(super) fn transient_slices(
        &mut self,
        index: usize,
        instances: usize,
        count: usize,
    ) -> (&mut [MaybeUninit<[u32; 2]>], &mut [MaybeUninit<Instance>]) {
        let base = self.ptr.as_ptr();
        let pairs = base.wrapping_add(index).cast::<MaybeUninit<[u32; 2]>>();
        let data = base.wrapping_add(instances).cast::<MaybeUninit<Instance>>();
        assert!(
            isize::try_from(self.len).is_ok()
                && index <= instances
                && instances <= self.len
                && count <= (instances - index) / size_of::<[u32; 2]>()
                && count <= (self.len - instances) / size_of::<Instance>()
                && pairs.addr().is_multiple_of(8) // Metal reads uint2
                && data.is_aligned(),
            "invalid transient buffer layout"
        );
        // SAFETY: both arrays are aligned, in bounds and disjoint. the
        // counts above avoid overflow even for a malformed layout. the
        // frame ring grants exclusive access until submission and &mut self
        // excludes other Rust borrows. the storage may be uninitialized.
        unsafe {
            (
                std::slice::from_raw_parts_mut(pairs, count),
                std::slice::from_raw_parts_mut(data, count),
            )
        }
    }
}

/// One arena block: a buffer of `capacity` instances.
struct MetalBlock {
    id: u16,
    mapped: Mapped,
    capacity: u32,
    // normal writes are disjoint and proceed concurrently. a cold scan
    // excludes writers even if handed a stale frame or a foreign arena.
    access: RwLock<()>,
}

impl Block for Arc<MetalBlock> {
    fn capacity(&self) -> u32 {
        self.capacity
    }

    /// Soundness. A `Grant` is the arena's proof that this range is
    /// carved for one writer: only the arena makes grants (private
    /// fields, no constructor, not `Clone`), one per upload, and `write`
    /// consumes it, so safe code outside the crate cannot call this at all
    /// and two calls never hold the same range. `claim` checks the grant
    /// against this block and `data.len()`, and `Mapped::write` checks
    /// the bytes against the buffer, so the copy stays inside the grant.
    /// The range was either never referenced by a frame, or released by its
    /// chunk and freed only after this renderer attested, through
    /// `Arena::collect` with a `Completed` that only a renderer can make
    /// (here, from the serial that command buffer completion handlers
    /// record after the GPU finished that frame and every earlier one),
    /// that every frame that could read it is complete. Safe code outside
    /// the crate cannot call `collect` or make a `Completed`, so it cannot
    /// name a completion that did not happen. A range that is being
    /// written is therefore neither written by another thread nor read by
    /// the GPU.
    fn write(&self, grant: Grant, data: &[Instance]) {
        let at = grant.claim(self.id, data.len()) as usize;
        let _writer = self.access.read();
        self.mapped.write(at * size_of::<Instance>(), data);
    }
}

/// Where the arena gets GPU-visible blocks. Hand it to `Arena::new` and to
/// `MetalRenderer::new`, which binds the buffers it creates.
/// use a fresh provider for every arena. block ids are permanent.
///
/// A large `block_capacity` is cheap: shared buffers map address space
/// and commit pages when first written, so 1 << 22 instances (128 MiB)
/// costs resident memory only for the instances written.
pub struct MetalBlocks {
    device: Shareable<Device>,
    // indexed by block id
    buffers: Mutex<Vec<Arc<MetalBlock>>>,
    count: AtomicU32,
}

/// A Metal object that threads share.
struct Shareable<T>(T);

// SAFETY: the devices and buffers held in this type are Metal objects,
// which Apple documents as safe to use from any thread (a device creates
// resources concurrently, and a buffer's contents pointer is plain memory).
// They are only cloned, created from, or read as a pointer here; data races
// on contents are ruled out by the arena's ownership of ranges.
unsafe impl<T> Send for Shareable<T> {}
// SAFETY: as for `Send`.
unsafe impl<T> Sync for Shareable<T> {}

impl MetalBlocks {
    pub fn new(device: Device) -> Self {
        Self {
            device: Shareable(device),
            buffers: Mutex::new(Vec::new()),
            count: AtomicU32::new(0),
        }
    }

    /// Blocks created so far.
    pub(super) fn count(&self) -> u32 {
        self.count.load(Ordering::Acquire)
    }

    /// The buffer of block `id`, if it exists.
    pub(super) fn buffer(&self, id: u32) -> Option<Buffer> {
        self.buffers
            .lock()
            .get(id as usize)
            .map(|b| b.mapped.buffer.clone())
    }

    pub(super) fn glyphs(&self, range: Range, slots: &mut Vec<u32>) {
        let Some(block) = self.buffers.lock().get(usize::from(range.block)).cloned() else {
            return;
        };
        if range.start.saturating_add(range.len) > block.capacity {
            return;
        }
        slots.reserve(range.len as usize);
        let _scan = block.access.write();
        // SAFETY: Metal supplies zeroed, page-aligned storage. the checked
        // range is inside that buffer, held by block. all instance fields
        // accept any bits. the gate excludes CPU writes for this span and
        // the GPU only reads arena buffers.
        let items = unsafe {
            std::slice::from_raw_parts(
                block
                    .mapped
                    .ptr
                    .cast::<Instance>()
                    .as_ptr()
                    .add(range.start as usize),
                range.len as usize,
            )
        };
        slots.extend(items.iter().filter_map(|item| item.glyph.checked_sub(1)));
    }
}

impl Blocks for MetalBlocks {
    /// panics if the system cannot allocate the buffer or the id is
    /// not the next one in the arena.
    fn new_block(&self, id: u16, capacity: u32) -> Box<dyn Block> {
        let bytes = capacity as usize * size_of::<Instance>();
        let mapped = Mapped::new(&self.device.0, bytes, "an arena block")
            .unwrap_or_else(|error| panic!("metal arena: {error}"));
        let mut buffers = self.buffers.lock();
        assert_eq!(buffers.len(), usize::from(id), "blocks open in order");
        let block = Arc::new(MetalBlock {
            id,
            mapped,
            capacity,
            access: RwLock::new(()),
        });
        buffers.push(Arc::clone(&block));
        self.count.store(
            u32::try_from(buffers.len()).unwrap_or(u32::MAX),
            Ordering::Release,
        );
        Box::new(block)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Barrier};

    use super::*;
    use crate::arena::{Arena, Completed, DEFAULT_BLOCK_CAPACITY, Lease, Range};
    use crate::metal::MetalRenderer;

    fn blocks() -> Option<Arc<MetalBlocks>> {
        let Some(device) = MetalRenderer::system_device() else {
            eprintln!("skipped: no Metal device on this machine");
            return None;
        };
        Some(Arc::new(MetalBlocks::new(device)))
    }

    #[test]
    fn invalid_transient_ranges_never_yield_slices() {
        let Some(blocks) = blocks() else { return };
        let mut mapped = Mapped::new(&blocks.device.0, 128, "test").unwrap();
        for (index, instances, count) in [
            (8, 0, 1),
            (0, 8, 2),
            (1, 16, 1),
            (4, 16, 1),
            (0, 17, 1),
            (0, 104, 1),
            (0, usize::MAX, 1),
            (0, 16, usize::MAX),
        ] {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                mapped.transient_slices(index, instances, count);
            }));
            assert!(result.is_err(), "accepted {index}, {instances}, {count}");
        }
    }

    #[test]
    fn a_second_arena_cannot_replace_a_metal_block() {
        let Some(blocks) = blocks() else { return };
        let first = Arena::new(blocks.clone(), 16);
        let _lease = first.upload(&[Instance::default()]);
        let original = blocks.buffer(0).unwrap();
        let second = Arena::new(blocks.clone(), 16);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            second.upload(&[Instance::default()])
        }));
        assert!(result.is_err());
        let current = blocks.buffer(0).unwrap();
        assert_eq!(Retained::as_ptr(&original), Retained::as_ptr(&current));
    }

    #[test]
    #[should_panic(expected = "exceeds a grant of 2")]
    fn a_metal_write_beyond_its_grant_panics() {
        let Some(blocks) = blocks() else {
            // keep the expected panic when there is no device
            panic!("exceeds a grant of 2");
        };
        let block = blocks.new_block(0, 16);
        block.write(Grant::for_test(0, 0, 2), &[Instance::default(); 3]);
    }

    #[test]
    #[should_panic(expected = "grant for block 1 used on block 0")]
    fn a_metal_write_to_the_wrong_block_panics() {
        let Some(blocks) = blocks() else {
            panic!("grant for block 1 used on block 0");
        };
        let block = blocks.new_block(0, 16);
        block.write(Grant::for_test(1, 0, 2), &[Instance::default(); 2]);
    }

    #[test]
    fn an_arena_upload_writes_through_its_grant() {
        let Some(blocks) = blocks() else { return };
        let arena = Arena::new(blocks.clone(), 16);
        let data = [Instance {
            rect: [3.0, 0.0, 0.0, 0.0],
            ..Instance::default()
        }; 4];
        let lease = arena.upload(&data);
        let buffer = blocks.buffer(0).expect("block 0 exists");
        // SAFETY: the buffer holds 16 instances of shared storage and
        // nothing else writes or draws from it in this test.
        let first = unsafe { buffer.contents().cast::<Instance>().as_ref() };
        assert_eq!(first.rect[0], 3.0);
        assert_eq!(lease.range().len, 4);
    }

    fn collect(arena: &Arena) {
        arena.collect(Completed::new(arena.begin_frame()));
    }

    fn fragmented(arena: &Arena, fit_first: bool, short_runs: u32) -> (Vec<Lease>, Range) {
        let one = [Instance::default()];
        let fit = arena.upload(&[Instance::default(); 65]);
        let range = fit.range();
        let mut live = vec![arena.upload(&one)];
        let mut short = Vec::new();
        for _ in 0..short_runs {
            short.push(arena.upload(&[Instance::default(); 64]));
            live.push(arena.upload(&one));
        }
        let remaining = arena.block_capacity() - 66 - short_runs * 65;
        live.push(arena.upload(&vec![Instance::default(); remaining as usize]));

        // Collect puts the last released run at the front of its class.
        if fit_first {
            drop(short);
            drop(fit);
        } else {
            drop(fit);
            drop(short);
        }
        collect(arena);
        let stats = arena.stats();
        assert_eq!(stats.blocks, 1);
        assert_eq!(stats.free_ranges, u64::from(short_runs) + 1);
        assert_eq!(stats.free, u64::from(short_runs) * 64 + 65);
        (live, range)
    }

    #[test]
    fn either_release_order_reuses_the_same_metal_buffer() {
        for fit_first in [true, false] {
            let Some(blocks) = blocks() else { return };
            let arena = Arena::new(blocks.clone(), DEFAULT_BLOCK_CAPACITY);
            let (live, fit) = fragmented(&arena, fit_first, 16);
            let lease = arena.upload(&[Instance::default(); 65]);
            let buffers: Vec<_> = (0..blocks.count())
                .map(|id| blocks.buffer(id).unwrap().length())
                .collect();
            eprintln!(
                "fit_first={fit_first} destination={:?} buffer_bytes={buffers:?}",
                lease.range()
            );
            assert_eq!(lease.range(), fit);
            let initial = DEFAULT_BLOCK_CAPACITY as usize * size_of::<Instance>();
            assert_eq!(buffers, [initial]);

            drop(lease);
            drop(live);
            collect(&arena);
            assert_eq!(arena.stats().free_ranges, 1);
            assert_eq!(blocks.count(), 1);
        }
    }

    #[test]
    fn the_growth_probe_checks_at_most_eighty_same_class_runs() {
        let Some(first_blocks) = blocks() else { return };
        let arena = Arena::new(first_blocks.clone(), DEFAULT_BLOCK_CAPACITY);
        let (live, fit) = fragmented(&arena, false, 79);
        let lease = arena.upload(&[Instance::default(); 65]);
        assert_eq!(lease.range(), fit);
        assert_eq!(first_blocks.count(), 1);
        drop(lease);
        drop(live);

        let Some(blocks) = blocks() else { return };
        let arena = Arena::new(blocks.clone(), DEFAULT_BLOCK_CAPACITY);
        let (_live, fit) = fragmented(&arena, false, 80);
        let lease = arena.upload(&[Instance::default(); 65]);
        assert_eq!(fit.block, 0);
        assert_eq!(lease.range().block, 1);
        assert_eq!(blocks.count(), 2);
    }

    #[test]
    fn two_metal_uploaders_only_take_the_hidden_fit_once() {
        let Some(blocks) = blocks() else { return };
        let arena = Arena::new(blocks.clone(), DEFAULT_BLOCK_CAPACITY);
        let (_live, fit) = fragmented(&arena, false, 16);
        let start = Barrier::new(3);
        let mut results = std::thread::scope(|threads| {
            let upload = |marker| {
                let start = &start;
                let arena = &arena;
                threads.spawn(move || {
                    start.wait();
                    let data = [Instance {
                        fill: marker,
                        ..Instance::default()
                    }; 65];
                    (arena.upload(&data), marker)
                })
            };
            let left = upload(11);
            let right = upload(29);
            start.wait();
            [left.join().unwrap(), right.join().unwrap()]
        });
        results.sort_by_key(|(lease, _)| lease.range().block);
        assert_eq!(blocks.count(), 2);
        assert_eq!(results[0].0.range(), fit);
        assert_eq!(results[1].0.range().block, 1);

        for (lease, marker) in &results {
            let range = lease.range();
            let buffer = blocks.buffer(u32::from(range.block)).unwrap();
            assert!(buffer.length() >= (range.start + range.len) as usize * size_of::<Instance>());
            // SAFETY: both producers have joined and these live leases
            // prevent reuse. Each in-bounds range holds initialized instances.
            let pixels = unsafe {
                std::slice::from_raw_parts(
                    buffer
                        .contents()
                        .cast::<Instance>()
                        .as_ptr()
                        .add(range.start as usize),
                    range.len as usize,
                )
            };
            assert!(pixels.iter().all(|instance| instance.fill == *marker));
        }
    }
}
