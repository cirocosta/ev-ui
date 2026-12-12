//! The glyph atlas: glyphs and small images rasterize into shared CPU
//! pages. Instances name a slot, never coordinates, so the atlas may grow
//! or repack without rebuilding a chunk; a renderer resolves slots through
//! the slot table that [`Atlas::take_batches`] keeps it informed of.
//!
//! Limits: at most `max_pages` pages per kind (mask and color), 16 unless
//! the atlas is built with [`Atlas::with_page_limit`] (the Metal renderer
//! binds 16). The memory that bounds is `max_pages * page_size^2` bytes of
//! masks plus four times that of colors: 64 MiB and 256 MiB at the defaults
//! (16 pages of 2048 pixels), on the CPU, and the same again in a renderer's
//! textures. A bitmap larger than a page gets an empty slot (it draws
//! nothing) rather than failing.
//!
//! Epochs: when a bitmap fits a page but no page of its kind has room and
//! the kind is at its limit, the atlas starts a new epoch. it drops all
//! pages and old keys, preserving the glyph claim that triggered the
//! reset, and bumps [`Atlas::epoch`].
//!
//! 1. Slot ids never repeat in the life of an atlas. Epoch `n` hands out
//!    the ids from its base (the number of slots made before it) up, and
//!    the entry table a renderer keeps covers only `base..base + count`.
//! 2. So a slot id below the current base is stale: it names a bitmap that
//!    no longer exists, and a renderer must draw nothing for it. An id at
//!    or above `base + count` was made after the last `take_updates` and
//!    draws nothing either. [`Atlas::entry`] answers both with an empty
//!    entry, never with another glyph's.
//! 3. [`Atlas::epoch`] only grows, and changes after the old keys and pages
//!    were dropped. A chunk records the epoch it read before it asked for
//!    its first slot (`ChunkBuilder::use_atlas`), so any bump during or
//!    after its build makes `chunk.atlas_epoch() != atlas.epoch()`: the
//!    chunk is stale, its glyphs draw nothing, and its owner rebuilds it.
//!    A stale chunk is never mistaken for a fresh one, and a fresh one only
//!    holds slots of the current epoch.
//! 4. [`Atlas::take_updates`] sets `reset` when the epoch changed since its
//!    last call: the renderer drops its pages and entry table (frames in
//!    flight keep reading their own), then applies the updates, which hold
//!    every page and entry of the new epoch.
//!
//! Images from [`Atlas::image`] are slots too, and go stale the same way:
//! call `ChunkBuilder::use_atlas` before packing them. A working set of
//! glyphs larger than the atlas makes chunks go stale as fast as they are
//! built; size the limit for the largest screen's glyph set.
//!
//! Upload batches. Pixels reach a renderer in batches that the threads that
//! rasterize build, so that the render thread copies nothing and holds the
//! atlas lock only to swap pointers:
//!
//! - The rasterizing thread copies a bitmap into the open batch's staging
//!   rows (`UploadBatch`). A run starts tight and widens when a neighbor
//!   shares its upload region. The CPU keeps no page pixels. The slot entry
//!   goes into the same batch, so a slot never reaches a renderer without
//!   its pixels.
//! - A batch is sealed (queued, immutable) when its runs account for 64 KiB,
//!   or when a renderer takes it. Slot ids grow with batches, so a batch
//!   covers the ids from `first_slot` up to the next batch's.
//! - [`Atlas::take_batches`] is what a renderer calls each frame. The frame
//!   names the highest slot its instances use ([`BatchLimits::needed`]; a
//!   `Frame` tracks it for every chunk and transient handed to it). The
//!   invariant: every batch up to the one that holds that slot is handed
//!   over, whatever the byte quota, so any chunk a frame draws has its
//!   pixels and entries in or before that frame. Past that prefix the call
//!   hands over more batches, oldest first, while fewer than
//!   [`BatchLimits::quota`] bytes were taken, so work for upcoming rows
//!   lands a little per frame and a frame's upload stays bounded by what it
//!   draws plus the quota. A slot whose batch is not applied yet is not in
//!   the renderer's slot table (the table covers only ids it has applied),
//!   and a slot beyond the table draws nothing, never another glyph.
//! - A renderer hands spent batches back with [`Atlas::recycle`], which
//!   keeps their buffers for the next batch, so steady frames allocate
//!   nothing.
//!
//! locking and publication
//!
//! - the key map is split in 16 shards, each a read-mostly lock padded to
//!   128 bytes so that shards never share a cache line. A hit takes
//!   one shard's read lock for a lookup and nothing else.
//! - a miss inserts an empty once-cell under the shard's write lock, drops
//!   the lock, and rasterizes once. workers can wait on the cell. foreground
//!   callers use [`Atlas::try_glyph_entry`] to get a receipt instead.
//! - each shard keeps callbacks only for cells with interested windows.
//!   publication takes that cell's callbacks, a reset invalidates the old
//!   epoch's callbacks. both wake the windows after releasing all locks.
//! - packing and copying into the open batch happen under one `core` mutex,
//!   after the rasterizer has finished. That section stages one bitmap and
//!   may widen an existing run. A renderer's own section is a handful of
//!   pointer moves.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::{Mutex, RwLock};
use rustc_hash::FxHashMap;

use crate::text::FontId;

mod glyph;
pub use glyph::{GlyphMiss, PendingGlyph};

/// The default page edge, in pixels.
pub const DEFAULT_PAGE_SIZE: u16 = 2048;

/// The default most pages per kind (mask, color).
pub const DEFAULT_MAX_PAGES: u16 = 16;

const SHARDS: usize = 16;
/// Empty pixels kept between bitmaps so filtering never bleeds a neighbor.
const GAP: u32 = 1;
const MASK: u16 = 0;
const COLOR: u16 = 1;

/// A stable name for an atlas bitmap. Instances store it plus one, so zero
/// means a plain rectangle.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct GlyphSlot(pub u32);

/// Where a slot's bitmap lives.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
#[repr(C)]
pub struct SlotEntry {
    pub page: u16,
    /// 0 mask (A8), 1 color (RGBA8).
    pub kind: u16,
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
    /// Offset from the glyph origin to the bitmap's left edge, in device
    /// pixels.
    pub left: i16,
    /// Offset from the baseline up to the bitmap's top edge, in device
    /// pixels (positive is above the baseline).
    pub top: i16,
}

/// What identifies a rasterized glyph.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct GlyphKey {
    pub font: FontId,
    pub glyph: u32,
    /// Device pixels times four.
    pub size_q: u16,
    /// The x offset of the pen in quarter pixels, 0..4.
    pub subpixel: u8,
}

/// A rasterizer's output, in a buffer the atlas reuses between calls.
#[derive(Clone, Debug, Default)]
pub struct Bitmap {
    pub width: u16,
    pub height: u16,
    pub left: i16,
    pub top: i16,
    /// True for RGBA8 pixels (emoji); false for A8 coverage.
    pub color: bool,
    /// `width * height` rows of pixels, tightly packed.
    pub data: Vec<u8>,
}

impl Bitmap {
    fn reset(&mut self) {
        self.width = 0;
        self.height = 0;
        self.left = 0;
        self.top = 0;
        self.color = false;
        self.data.clear();
    }

    fn is_complete(&self) -> bool {
        let bpp = if self.color { 4 } else { 1 };
        self.data.len() >= usize::from(self.width) * usize::from(self.height) * bpp
    }
}

/// A page a renderer must create.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct NewPage {
    pub page: u16,
    pub kind: u16,
    /// The edge in pixels; pages are square.
    pub size: u16,
}

/// A region of a page to upload; its pixels are in the batch's `bytes`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct DirtyRect {
    pub page: u16,
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
    /// Where the first row starts in the batch's `bytes`.
    pub offset: usize,
    /// Pixels from the start of one row to the next, at least `w`.
    pub stride: u16,
    /// 0 mask (A8), 1 color (RGBA8): the page's kind, which sets the bytes
    /// per pixel.
    pub kind: u16,
}

/// Everything a renderer must apply since the last [`Atlas::take_updates`].
/// Keep one and pass it again: its buffers are reused. Prefer
/// [`Atlas::take_batches`], which copies nothing: this is the same data,
/// copied tightly, for headless renderers and tests.
#[derive(Clone, Debug, Default)]
pub struct AtlasUpdates {
    pub new_pages: Vec<NewPage>,
    pub rects: Vec<DirtyRect>,
    pub bytes: Vec<u8>,
    /// Slot-table entries that were added.
    pub entries: Vec<(GlyphSlot, SlotEntry)>,
    /// True when the epoch changed since the last call: drop every page and
    /// entry first. `new_pages` and `entries` then hold all of the new
    /// epoch's.
    pub reset: bool,
    /// The atlas epoch these updates bring a renderer to.
    pub epoch: u64,
    /// The first slot id of that epoch: the entry table starts there.
    pub slot_base: u32,
    /// How long the last `take_updates` or `take_batches` waited for the
    /// atlas lock, for reports.
    pub lock_wait: Duration,
}

impl AtlasUpdates {
    fn clear(&mut self) {
        self.new_pages.clear();
        self.rects.clear();
        self.bytes.clear();
        self.entries.clear();
        self.reset = false;
    }

    /// True when there is nothing to apply.
    pub fn is_empty(&self) -> bool {
        self.new_pages.is_empty() && self.rects.is_empty() && self.entries.is_empty() && !self.reset
    }
}

/// Pixels and slot entries a renderer applies together, built by the
/// threads that rasterize and immutable once the renderer holds it. See the
/// module docs.
#[derive(Debug, Default)]
pub struct UploadBatch {
    /// Pages to create first.
    pub new_pages: Vec<NewPage>,
    /// Regions to upload, with rows at `DirtyRect::stride` in `bytes`.
    pub rects: Vec<DirtyRect>,
    pub bytes: Vec<u8>,
    /// Slot-table entries to add, in ascending slot order.
    pub entries: Vec<(GlyphSlot, SlotEntry)>,
    /// True when the batch starts a new epoch: drop every page and entry
    /// before applying it.
    pub reset: bool,
    /// The epoch the batch belongs to.
    pub epoch: u64,
    /// The first slot id of that epoch.
    pub slot_base: u32,
    /// The id of the first entry the batch holds, or would hold.
    first_slot: u32,
    /// The size of the full shelf runs, including those still stored tight.
    quota_bytes: usize,
}

impl UploadBatch {
    /// True when there is nothing to apply.
    pub fn is_empty(&self) -> bool {
        self.new_pages.is_empty() && self.rects.is_empty() && self.entries.is_empty() && !self.reset
    }

    pub(crate) fn quota_bytes(&self) -> usize {
        self.quota_bytes
    }

    fn clear(&mut self) {
        self.new_pages.clear();
        self.rects.clear();
        self.bytes.clear();
        self.entries.clear();
        self.reset = false;
        self.quota_bytes = 0;
    }
}

/// What a frame asks of [`Atlas::take_batches`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct BatchLimits {
    /// One more than the highest slot id the frame's instances name, or 0
    /// when they name none (`Frame::atlas_slot_limit`). Every batch up to
    /// the one holding that slot is handed over.
    pub needed: u32,
    /// Past that, batches are handed over while fewer bytes than this were
    /// charged for the full shelf runs. Paying for each full run keeps the
    /// number of uploads bounded even when the staging rows are tight.
    pub quota: usize,
}

/// Full shelf run bytes after which the open batch is sealed.
const SEAL_BYTES: usize = 64 * 1024;
/// Bytes per row of a shared run, unless one bitmap is wider. A wider run
/// holds more neighbors of a shelf in one region, but costs more to
/// initialize; measured with `draw.metal.atlas_contention`, 512
/// bytes gave p99 frames 66 us over idle ones, 2048 gave 30 us.
const RUN_ROW_BYTES: usize = 2048;
/// Spent batches kept for reuse.
const SPENT_BATCHES: usize = 16;

/// Counters for tests and reports.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct AtlasStats {
    pub pages: u32,
    pub slots: u32,
    /// Bitmaps rasterized (cache misses).
    pub misses: u64,
    pub page_bytes: u64,
    /// See [`Atlas::epoch`].
    pub epoch: u64,
}

#[derive(Copy, Clone)]
struct Resolved {
    slot: GlyphSlot,
    entry: SlotEntry,
    unplaceable: bool,
}

/// A key whose atlas lookup has finished.
pub enum ReadyGlyph {
    Slot(GlyphSlot, SlotEntry),
    /// The rasterizer supplied ink the atlas could not store.
    Unplaceable,
}

/// One shard of the key map, padded to 128 bytes (a cache line pair on
/// Apple silicon) so that threads hitting different shards do not
/// contend on a shared line.
#[repr(align(128))]
#[derive(Default)]
struct Shard {
    cells: RwLock<FxHashMap<GlyphKey, Arc<glyph::Cell>>>,
    waiting: Mutex<FxHashMap<(usize, u64), glyph::Interests>>,
}

struct Shelf {
    y: u32,
    h: u32,
    /// The next free x.
    x: u32,
}

struct Page {
    kind: u16,
    // a page shared by several writers cannot prove self-eviction.
    owner: Option<std::thread::ThreadId>,
    shelves: Vec<Shelf>,
    next_y: u32,
}

#[derive(Default)]
struct Core {
    pages: Vec<Page>,
    // only the thread that ran out of room can retry that rollover.
    rollover: Option<(std::thread::ThreadId, Option<u16>)>,
    /// The entries of the current epoch: slot id `base + i` is `entries[i]`.
    entries: Vec<SlotEntry>,
    /// The first slot id of the current epoch.
    base: u32,
    epoch: u64,
    /// The batch being filled by the threads that rasterize.
    open: UploadBatch,
    /// Sealed batches no renderer has taken yet, oldest first.
    sealed: VecDeque<UploadBatch>,
}

struct Inner {
    page_size: u16,
    max_pages: u16,
    /// A copy of `Core::epoch` that is readable without its lock. It is
    /// stored last when an epoch starts, after the old keys and pages were
    /// dropped.
    epoch: AtomicU64,
    // a later mask overflow can otherwise hide image pressure.
    last_color_overflow: AtomicU64,
    shards: [Shard; SHARDS],
    core: Mutex<Core>,
    pool: Mutex<Vec<Bitmap>>,
    /// Batches a renderer finished with, for the next ones. Never held
    /// while taking `core`, and only briefly under it.
    spent: Mutex<Vec<UploadBatch>>,
    misses: AtomicU64,
    images: AtomicU64,
}

/// A shared glyph cache. Cloning shares it.
#[derive(Clone)]
pub struct Atlas {
    inner: Arc<Inner>,
}

/// A single opportunity to repack a rollover in the original glyph order.
/// Another glyph or image arriving first invalidates the opportunity.
pub struct GlyphRollover<'a> {
    atlas: &'a Atlas,
    epoch: u64,
    kind: Option<u16>,
    submissions: (u64, u64),
}

impl GlyphRollover<'_> {
    /// Whether a color glyph overflowed a page shared with images.
    pub fn color(&self) -> bool {
        self.kind == Some(COLOR)
    }

    /// Start fresh only if the same glyph rollover is still current.
    /// Returns false for image rollovers or intervening producers.
    pub fn retry(self) -> bool {
        let mut core = self.atlas.inner.core.lock();
        if core.epoch != self.epoch
            || self.kind.is_none()
            || core.rollover != Some((std::thread::current().id(), self.kind))
            || self.atlas.submissions() != self.submissions
        {
            return false;
        }
        self.atlas.inner.new_epoch(&mut core, None, None);
        drop(core);
        self.atlas.notify_reset();
        true
    }
}

impl Default for Atlas {
    fn default() -> Self {
        Self::new(DEFAULT_PAGE_SIZE)
    }
}

#[allow(clippy::cast_possible_truncation)] // the shard index is four bits
fn shard_of(key: &GlyphKey) -> usize {
    let mixed = key.glyph
        ^ (u32::from(key.font.0) << 20)
        ^ (u32::from(key.size_q) << 4)
        ^ u32::from(key.subpixel);
    (mixed.wrapping_mul(0x9E37_79B1) >> 28) as usize
}

#[allow(clippy::cast_possible_truncation)] // a page id is bounded when pages open
fn page_id(i: usize) -> u16 {
    i as u16
}

/// The id that new slots get once 2^32 have been made: no entry, so it
/// draws nothing.
const EXHAUSTED: GlyphSlot = GlyphSlot(u32::MAX - 1);

fn bytes_per_pixel(kind: u16) -> usize {
    if kind == COLOR { 4 } else { 1 }
}

impl Atlas {
    /// An atlas whose pages are `page_size` pixels square, with at most
    /// [`DEFAULT_MAX_PAGES`] pages per kind.
    pub fn new(page_size: u16) -> Self {
        Self::with_page_limit(page_size, DEFAULT_MAX_PAGES)
    }

    /// An atlas with at most `max_pages` pages of `page_size` pixels per
    /// kind (mask, color). When one is needed beyond that, a new epoch
    /// starts (see the module docs). Panics when `max_pages` is zero.
    pub fn with_page_limit(page_size: u16, max_pages: u16) -> Self {
        assert!(
            (1..=16384).contains(&max_pages),
            "an atlas holds 1 to 16384 pages per kind, not {max_pages}"
        );
        Self {
            inner: Arc::new(Inner {
                page_size,
                max_pages,
                epoch: AtomicU64::new(0),
                last_color_overflow: AtomicU64::new(0),
                shards: std::array::from_fn(|_| Shard::default()),
                core: Mutex::new(Core::default()),
                pool: Mutex::new(Vec::new()),
                spent: Mutex::new(Vec::new()),
                misses: AtomicU64::new(0),
                images: AtomicU64::new(0),
            }),
        }
    }

    /// The current epoch: 0 at first, and one more each time the atlas
    /// ran out of pages and started over. Slots from an earlier epoch draw
    /// nothing; see the module docs.
    pub fn epoch(&self) -> u64 {
        self.inner.epoch.load(Ordering::Acquire)
    }

    /// Whether a color page overflowed after `epoch`, even if a mask
    /// page overflowed later. Only color pages compete with images.
    pub fn color_overflow_since(&self, epoch: u64) -> bool {
        self.inner.last_color_overflow.load(Ordering::Relaxed) > epoch
    }

    /// Counts of glyph rasterizations and image uploads that reached
    /// the packer, including stale work. Images share color pages only.
    pub fn submissions(&self) -> (u64, u64) {
        (
            self.inner.misses.load(Ordering::Relaxed),
            self.inner.images.load(Ordering::Relaxed),
        )
    }

    /// Observe an overflow only if the calling thread filled every page
    /// of the overflowing kind by itself. A worker can fill the remaining
    /// space while the application paints, without rolling a page.
    pub fn local_rollover(&self, epoch: u64) -> Option<GlyphRollover<'_>> {
        let core = self.inner.core.lock();
        let (owner, kind) = core.rollover?;
        (core.epoch == epoch && owner == std::thread::current().id()).then(|| GlyphRollover {
            atlas: self,
            epoch,
            kind,
            submissions: self.submissions(),
        })
    }

    /// Whether a draw from `epoch` with slots below `needed` can reuse
    /// the atlas contents. A busy producer rules out reuse without waiting.
    pub fn can_reuse(&self, epoch: u64, needed: u32) -> bool {
        if needed == 0 {
            return true;
        }
        let Some(core) = self.inner.core.try_lock() else {
            return false;
        };
        // check the epoch under the queue lock. after a reset even the
        // first pending batch may start beyond all the old slots.
        if core.epoch != epoch {
            return false;
        }
        // both queues are ordered by slot, with the open batch last.
        let first = core.sealed.front().unwrap_or(&core.open);
        first.first_slot >= needed || first.is_empty()
    }

    /// Pages per kind, at most.
    pub fn page_limit(&self) -> u16 {
        self.inner.max_pages
    }

    /// The pages' edge in pixels.
    pub fn page_size(&self) -> u16 {
        self.inner.page_size
    }

    /// Reads an already resolved glyph, including a resolved empty bitmap.
    /// Absent and in-flight slots return None without starting or waiting on
    /// rasterization.
    #[inline]
    pub fn glyph_if_ready(&self, key: GlyphKey) -> Option<ReadyGlyph> {
        let resolved = self.resolved(key)?;
        Some(if resolved.unplaceable {
            ReadyGlyph::Unplaceable
        } else {
            ReadyGlyph::Slot(resolved.slot, resolved.entry)
        })
    }

    /// The slot for `key`. On a miss `rasterize` runs once, outside every
    /// lock, on the thread that got there first. a reset that invalidates
    /// the claim during rasterization yields a stale slot with no pixels.
    #[inline]
    pub fn glyph(&self, key: GlyphKey, rasterize: &mut dyn FnMut(&mut Bitmap)) -> GlyphSlot {
        self.glyph_entry(key, rasterize).0
    }

    /// Packs an RGBA8 image (an icon) and returns its slot. A buffer shorter
    /// than `width * height * 4`, or an image larger than a page, gets an
    /// empty slot.
    pub fn image(&self, width: u16, height: u16, rgba: &[u8]) -> GlyphSlot {
        let complete = rgba.len() >= usize::from(width) * usize::from(height) * 4;
        debug_assert!(complete, "image buffer is shorter than its size");
        let mut core = self.inner.core.lock();
        self.inner.images.fetch_add(1, Ordering::Relaxed);
        let epoch = core.epoch;
        let entry = if complete {
            let bitmap = Placed {
                kind: COLOR,
                w: width,
                h: height,
                left: 0,
                top: 0,
                data: rgba,
            };
            self.inner.place(&mut core, &bitmap, None)
        } else {
            SlotEntry {
                kind: COLOR,
                ..SlotEntry::default()
            }
        };
        let slot = core.push_entry(entry);
        self.inner.seal_if_full(&mut core);
        if epoch != core.epoch {
            drop(core);
            self.notify_reset();
        }
        slot
    }

    /// Hands a renderer the batches it must apply for a frame: every batch
    /// up to the one holding slot `limits.needed - 1`, then more, oldest
    /// first, while fewer than `limits.quota` bytes were taken (see the
    /// module docs). Appends them to `out` in the order to apply them and
    /// returns how long it waited for the lock. The lock is held for a
    /// few pointer moves: nothing is copied. Hand the batches back with
    /// [`Atlas::recycle`] after applying them.
    pub fn take_batches(&self, limits: BatchLimits, out: &mut Vec<UploadBatch>) -> Duration {
        self.take_batches_with_quota(limits, out, |_, quota| quota)
    }

    /// The producer may have reset while the renderer was replaying a batch.
    /// Force that reset even if the remaining quota and required slots are zero.
    #[cfg(target_os = "macos")]
    pub(crate) fn take_batches_after_retry(
        &self,
        limits: BatchLimits,
        out: &mut Vec<UploadBatch>,
        retried_epoch: u64,
    ) -> Duration {
        self.take_batches_with_quota(limits, out, |core, quota| {
            if core.epoch == retried_epoch {
                quota
            } else {
                quota.max(1)
            }
        })
    }

    fn take_batches_with_quota(
        &self,
        limits: BatchLimits,
        out: &mut Vec<UploadBatch>,
        quota: impl FnOnce(&Core, usize) -> usize,
    ) -> Duration {
        let waiting = Instant::now();
        let mut core = self.inner.core.lock();
        let waited = waiting.elapsed();
        let quota = quota(&core, limits.quota);
        self.take_locked(&mut core, limits.needed, quota, out);
        waited
    }

    /// Accepts immutable current-epoch slots and checks out their batches
    /// as one transaction. A dropping/worker renderer must not grab a new
    /// epoch's atlas batch for an old queued frame.
    #[cfg(all(target_os = "linux", feature = "linux-preview"))]
    pub(crate) fn take_if_covers(
        &self,
        (first, last): (u32, u32),
        out: &mut Vec<UploadBatch>,
    ) -> bool {
        if (first, last) == (0, 0) {
            return true;
        }
        let mut core = self.inner.core.lock();
        let end = core
            .base
            .saturating_add(u32::try_from(core.entries.len()).unwrap_or(u32::MAX));
        // The frame stores IDs plus one; core.base is the first zero-based
        // index of the epoch. Filter the exhausted sentinel as well.
        if first <= core.base || first > last || last > end || last > EXHAUSTED.0 {
            return false;
        }
        self.take_locked(&mut core, last, 0, out);
        true
    }

    fn take_locked(&self, core: &mut Core, needed: u32, quota: usize, out: &mut Vec<UploadBatch>) {
        // the open batch joins the queue when the frame needs a slot in it
        if needed > core.open.first_slot && !core.open.is_empty() {
            self.inner.seal(core);
        }
        // batches are in slot order. stop at the first unneeded batch
        // so background work cannot extend the time under the atlas lock.
        let mut taken = 0;
        while let Some(batch) = core.sealed.pop_front_if(|b| b.first_slot < needed) {
            taken += batch.quota_bytes();
            out.push(batch);
        }
        // the background share: whatever else is ready, up to the quota
        while taken < quota {
            if core.sealed.is_empty() && !core.open.is_empty() {
                self.inner.seal(core);
            }
            let Some(batch) = core.sealed.pop_front() else {
                break;
            };
            taken += batch.quota_bytes();
            out.push(batch);
        }
    }

    /// Takes back batches a renderer applied, keeping their buffers.
    pub fn recycle(&self, batches: &mut Vec<UploadBatch>) {
        self.inner.recycle(batches.drain(..));
    }

    /// Recycles the applied prefix while the renderer retains the rest for retry.
    #[cfg(target_os = "macos")]
    pub(crate) fn recycle_applied(&self, batches: &mut Vec<UploadBatch>, applied: usize) {
        self.inner.recycle(batches.drain(..applied));
    }

    /// Moves everything a renderer must upload into `out` (clearing it
    /// first), copying the staged pixels tightly. A headless renderer or a
    /// test takes this; the Metal renderer takes batches. Everything the
    /// atlas holds is handed over, not a quota.
    pub fn take_updates(&self, out: &mut AtlasUpdates) {
        out.clear();
        let mut batches = Vec::new();
        let limits = BatchLimits {
            needed: u32::MAX,
            quota: usize::MAX,
        };
        let waited = self.take_batches(limits, &mut batches);
        out.lock_wait = waited;
        for batch in &batches {
            out.reset |= batch.reset;
            out.new_pages.extend_from_slice(&batch.new_pages);
            out.entries.extend_from_slice(&batch.entries);
            for rect in &batch.rects {
                let bpp = bytes_per_pixel(rect.kind);
                let tight = DirtyRect {
                    offset: out.bytes.len(),
                    stride: rect.w,
                    ..*rect
                };
                let row = usize::from(rect.w) * bpp;
                for y in 0..usize::from(rect.h) {
                    let start = rect.offset + y * usize::from(rect.stride) * bpp;
                    out.bytes
                        .extend_from_slice(&batch.bytes[start..start + row]);
                }
                out.rects.push(tight);
            }
        }
        self.recycle(&mut batches);
        let core = self.inner.core.lock();
        out.epoch = core.epoch;
        out.slot_base = core.base;
    }

    /// The slot table entry for `slot`; a default (empty) entry when the
    /// slot is unknown or from an earlier epoch.
    pub fn entry(&self, slot: GlyphSlot) -> SlotEntry {
        let core = self.inner.core.lock();
        slot.0
            .checked_sub(core.base)
            .and_then(|i| core.entries.get(i as usize))
            .copied()
            .unwrap_or_default()
    }

    pub fn stats(&self) -> AtlasStats {
        let core = self.inner.core.lock();
        AtlasStats {
            pages: u32::try_from(core.pages.len()).unwrap_or(u32::MAX),
            slots: u32::try_from(core.entries.len()).unwrap_or(u32::MAX),
            misses: self.inner.misses.load(Ordering::Relaxed),
            page_bytes: core
                .pages
                .iter()
                .map(|p| {
                    let edge = u64::from(self.inner.page_size);
                    edge * edge * bytes_per_pixel(p.kind) as u64
                })
                .sum(),
            epoch: core.epoch,
        }
    }
}

/// A bitmap on its way into a page.
struct Placed<'a> {
    kind: u16,
    w: u16,
    h: u16,
    left: i16,
    top: i16,
    data: &'a [u8],
}

impl Inner {
    /// Rasterizes into a pooled buffer, then packs it. report a reset to
    /// the producer so it can wake old interests after publishing.
    fn produce(
        &self,
        producer: &glyph::Producer,
        rasterize: &mut dyn FnMut(&mut Bitmap),
    ) -> (Resolved, bool) {
        let mut bitmap = self.pool.lock().pop().unwrap_or_default();
        bitmap.reset();
        rasterize(&mut bitmap);
        debug_assert!(bitmap.is_complete(), "rasterizer left too few pixels");
        let kind = if bitmap.color { COLOR } else { MASK };
        let mut core = self.core.lock();
        self.misses.fetch_add(1, Ordering::Relaxed);
        if !producer.current(core.epoch) {
            // a late bitmap must not displace a new epoch's pixels.
            drop(core);
            self.pool.lock().push(bitmap);
            return (
                Resolved {
                    slot: EXHAUSTED,
                    entry: SlotEntry::default(),
                    unplaceable: true,
                },
                false,
            );
        }
        let epoch = core.epoch;
        let entry = if bitmap.is_complete() {
            self.place(
                &mut core,
                &Placed {
                    kind,
                    w: bitmap.width,
                    h: bitmap.height,
                    left: bitmap.left,
                    top: bitmap.top,
                    data: &bitmap.data,
                },
                Some(producer.key),
            )
        } else {
            SlotEntry {
                kind,
                ..SlotEntry::default()
            }
        };
        let slot = core.push_entry(entry);
        let reset = epoch != core.epoch;
        self.seal_if_full(&mut core);
        let unplaceable = bitmap.width != 0
            && bitmap.height != 0
            && (entry.w == 0 || entry.h == 0 || slot == EXHAUSTED);
        drop(core);
        self.pool.lock().push(bitmap);
        (
            Resolved {
                slot,
                entry,
                unplaceable,
            },
            reset,
        )
    }
}

impl Inner {
    fn recycle(&self, batches: impl Iterator<Item = UploadBatch>) {
        let mut spent = self.spent.lock();
        for mut batch in batches {
            if spent.len() < SPENT_BATCHES {
                batch.clear();
                spent.push(batch);
            }
        }
    }

    /// Places a bitmap; when its kind has no room and is at its page
    /// limit, starts a new epoch first. The caller holds the core lock.
    fn place(&self, core: &mut Core, bitmap: &Placed, producer: Option<GlyphKey>) -> SlotEntry {
        if let Some(entry) = core.place(self.page_size, self.max_pages, bitmap) {
            return entry;
        }
        self.new_epoch(core, producer, Some(bitmap.kind));
        // an empty page takes any bitmap that fits one
        core.place(self.page_size, self.max_pages, bitmap)
            .unwrap_or_default()
    }

    /// Queues the open batch and starts the next one, from a spent batch's
    /// buffers when there is one.
    fn seal(&self, core: &mut Core) {
        let mut next = self.spent.lock().pop().unwrap_or_default();
        next.epoch = core.epoch;
        next.slot_base = core.base;
        next.first_slot = core.base + u32::try_from(core.entries.len()).unwrap_or(u32::MAX);
        let full = std::mem::replace(&mut core.open, next);
        core.sealed.push_back(full);
    }

    fn seal_if_full(&self, core: &mut Core) {
        if core.open.quota_bytes() >= SEAL_BYTES {
            self.seal(core);
        }
    }

    /// Drops every page, entry and old key. Order matters to readers without
    /// the core lock: the key map goes first and the epoch last, so a
    /// reader that sees the new epoch finds no key of the old one, and a
    /// reader that still sees the old one is stale by the time it is done.
    fn new_epoch(&self, core: &mut Core, producer: Option<GlyphKey>, kind: Option<u16>) {
        let owner = std::thread::current().id();
        let shared = core
            .pages
            .iter()
            .any(|p| Some(p.kind) == kind && p.owner != Some(owner));
        for (i, shard) in self.shards.iter().enumerate() {
            let mut cells = shard.cells.write();
            if let Some(first) = producer.filter(|k| shard_of(k) == i) {
                // this cell will publish the first glyph of the new epoch.
                // dropping it even briefly would let another caller claim it.
                cells.retain(|key, _| *key == first);
            } else {
                cells.clear();
            }
        }
        core.base = core
            .base
            .saturating_add(u32::try_from(core.entries.len()).unwrap_or(u32::MAX));
        core.entries.clear();
        core.pages.clear();
        // nothing of the old epoch reaches a renderer any more: the next
        // batch tells it to start over
        let mut open = std::mem::take(&mut core.open);
        open.clear();
        core.epoch += 1;
        core.rollover = (!shared).then_some((owner, producer.and(kind)));
        if kind == Some(COLOR) {
            self.last_color_overflow.store(core.epoch, Ordering::Relaxed);
        }
        open.reset = true;
        open.epoch = core.epoch;
        open.slot_base = core.base;
        open.first_slot = core.base;
        core.open = open;
        self.recycle(core.sealed.drain(..));
        self.epoch.store(core.epoch, Ordering::Release);
    }
}

impl Core {
    fn push_entry(&mut self, entry: SlotEntry) -> GlyphSlot {
        let id = u32::try_from(self.entries.len())
            .ok()
            .and_then(|n| self.base.checked_add(n))
            .filter(|id| *id < EXHAUSTED.0);
        let Some(id) = id else {
            return EXHAUSTED;
        };
        self.entries.push(entry);
        self.open.entries.push((GlyphSlot(id), entry));
        GlyphSlot(id)
    }

    /// Packs and copies a bitmap. An empty or oversized one gets a
    /// zero-size entry and no space. `None` means the bitmap fits a page
    /// but its kind is at the page limit and full.
    fn place(&mut self, page_size: u16, max_pages: u16, bitmap: &Placed) -> Option<SlotEntry> {
        let (w, h) = (bitmap.w, bitmap.h);
        let mut entry = SlotEntry {
            kind: bitmap.kind,
            left: bitmap.left,
            top: bitmap.top,
            ..SlotEntry::default()
        };
        if w == 0 || h == 0 || w > page_size || h > page_size {
            // nothing to draw, or too big for any page: the slot stays valid
            return Some(entry);
        }
        let (page, x, y, shelf_h) = self.pack(
            page_size,
            max_pages,
            bitmap.kind,
            u32::from(w),
            u32::from(h),
        )?;
        let owner = &mut self.pages[usize::from(page)].owner;
        *owner = owner.filter(|id| *id == std::thread::current().id());
        self.stage(page_size, (page, x, y, shelf_h), bitmap);
        entry.page = page;
        entry.x = x;
        entry.y = y;
        entry.w = w;
        entry.h = h;
        Some(entry)
    }

    /// Copies a placed bitmap's rows into the open batch: into the run of
    /// its shelf that has room for it, else into a new run starting at it.
    /// The run's first bitmap stages tight rows. A second member widens the
    /// run to its reserved shelf window, initialized to zero between glyphs.
    fn stage(
        &mut self,
        page_size: u16,
        (page, x, y, shelf_h): (u16, u16, u16, u16),
        bitmap: &Placed,
    ) {
        let bpp = bytes_per_pixel(bitmap.kind);
        let (w, h) = (usize::from(bitmap.w), usize::from(bitmap.h));
        let batch = &mut self.open;
        let run_stride = |x, width| {
            (RUN_ROW_BYTES / bpp)
                .max(width)
                .min(usize::from(page_size - x))
        };
        let found = batch.rects.iter().rposition(|r| {
            r.page == page
                && r.y == y
                && x >= r.x
                && usize::from(x) + w <= usize::from(r.x) + run_stride(r.x, usize::from(r.stride))
        });
        let Some(at) = found else {
            let stride = run_stride(x, w);
            let offset = batch.bytes.len();
            batch.bytes.extend_from_slice(&bitmap.data[..w * h * bpp]);
            batch.quota_bytes += stride * bpp * usize::from(shelf_h);
            batch.rects.push(DirtyRect {
                page,
                x,
                y,
                w: bitmap.w,
                h: bitmap.h,
                offset,
                stride: bitmap.w,
                kind: bitmap.kind,
            });
            return;
        };
        let run = &mut batch.rects[at];
        let stored_stride = usize::from(run.stride);
        let stride = run_stride(run.x, stored_stride);
        if stored_stride < stride {
            let offset = batch.bytes.len();
            batch
                .bytes
                .resize(offset + stride * bpp * usize::from(shelf_h), 0);
            let row = stored_stride * bpp;
            for r in 0..usize::from(run.h) {
                let src = run.offset + r * row;
                batch
                    .bytes
                    .copy_within(src..src + row, offset + r * stride * bpp);
            }
            run.offset = offset;
            run.stride = u16::try_from(stride).unwrap_or(u16::MAX);
        }
        let column = usize::from(x - run.x);
        for r in 0..h {
            let dst = run.offset + (r * stride + column) * bpp;
            let row = w * bpp;
            batch.bytes[dst..dst + row].copy_from_slice(&bitmap.data[r * row..(r + 1) * row]);
        }
        run.w = run.w.max(x - run.x + bitmap.w);
        run.h = run.h.max(bitmap.h);
    }

    /// Shelf packing: best-fit among the open shelves of pages of `kind`,
    /// else a new shelf, else a new page unless the kind has `max_pages`.
    /// The bitmap must fit a page.
    #[allow(clippy::cast_possible_truncation)] // coordinates stay below the page size
    fn pack(
        &mut self,
        page_size: u16,
        max_pages: u16,
        kind: u16,
        w: u32,
        h: u32,
    ) -> Option<(u16, u16, u16, u16)> {
        let edge = u32::from(page_size);
        let mut best: Option<(usize, usize)> = None;
        let mut best_h = u32::MAX;
        for (pi, page) in self
            .pages
            .iter()
            .enumerate()
            .filter(|(_, p)| p.kind == kind)
        {
            for (si, shelf) in page.shelves.iter().enumerate() {
                if shelf.h >= h && shelf.x + w <= edge && shelf.h < best_h {
                    best = Some((pi, si));
                    best_h = shelf.h;
                }
            }
        }
        if let Some((pi, si)) = best {
            let target = &mut self.pages[pi].shelves[si];
            let (x, y, shelf_h) = (target.x, target.y, target.h);
            target.x += w + GAP;
            return Some((page_id(pi), x as u16, y as u16, shelf_h as u16));
        }
        for (pi, page) in self
            .pages
            .iter_mut()
            .enumerate()
            .filter(|(_, p)| p.kind == kind)
        {
            if let Some(y) = page.open_shelf(edge, w, h) {
                let shelf_h = page.shelves.last().map_or(h, |s| s.h);
                return Some((page_id(pi), 0, y as u16, shelf_h as u16));
            }
        }
        if self.pages.iter().filter(|p| p.kind == kind).count() >= usize::from(max_pages) {
            return None;
        }
        let mut page = Page {
            kind,
            owner: Some(std::thread::current().id()),
            shelves: Vec::new(),
            next_y: 0,
        };
        let y = page.open_shelf(edge, w, h)?;
        let shelf_h = page.shelves.last().map_or(h, |s| s.h);
        self.pages.push(page);
        let id = page_id(self.pages.len() - 1);
        self.open.new_pages.push(NewPage {
            page: id,
            kind,
            size: page_size,
        });
        Some((id, 0, y as u16, shelf_h as u16))
    }
}

impl Page {
    /// Starts a shelf for a `w` by `h` bitmap at x = 0 and returns its y.
    /// Shelves are a little taller than the first bitmap so that similar
    /// glyphs share them.
    fn open_shelf(&mut self, edge: u32, w: u32, h: u32) -> Option<u32> {
        let shelf_h = (h + 3).min(edge.saturating_sub(self.next_y)).max(h);
        if self.next_y + shelf_h > edge {
            return None;
        }
        let y = self.next_y;
        self.next_y += shelf_h + GAP;
        self.shelves.push(Shelf {
            y,
            h: shelf_h,
            x: w + GAP,
        });
        Some(y)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(glyph: u32) -> GlyphKey {
        GlyphKey {
            font: FontId(1),
            glyph,
            size_q: 40,
            subpixel: 0,
        }
    }

    fn boxed(w: u16, h: u16) -> impl FnMut(&mut Bitmap) {
        move |b| {
            b.width = w;
            b.height = h;
            b.left = 1;
            b.top = i16::try_from(h).unwrap_or(0);
            b.data.resize(usize::from(w) * usize::from(h), 255);
        }
    }

    #[test]
    fn shards_do_not_share_cache_lines() {
        assert_eq!(align_of::<Shard>(), 128);
        assert_eq!(size_of::<Shard>() % 128, 0);
        let atlas = Atlas::new(64);
        let at = |i: usize| &raw const atlas.inner.shards[i] as usize;
        assert!(at(1) - at(0) >= 128);
    }

    #[test]
    fn a_rollover_keeps_its_producer_claimed_while_later_shards_clear() {
        let atlas = Atlas::with_page_limit(8, 1);
        let in_shard = |i| (0..256).map(key).find(|key| shard_of(key) == i).unwrap();
        let first = in_shard(0);
        let marker = in_shard(1);
        atlas.glyph(marker, &mut boxed(8, 8));
        std::thread::scope(|scope| {
            // hold the reset between clearing the marker and publishing
            // the new epoch. the foreground must still find the producer.
            let gate = atlas.inner.shards[2].cells.read();
            let producer = scope.spawn(|| atlas.glyph(first, &mut boxed(8, 8)));
            let deadline = Instant::now() + Duration::from_secs(5);
            while atlas.glyph_if_ready(marker).is_some() {
                assert!(Instant::now() < deadline, "reset did not reach the marker");
                std::thread::yield_now();
            }
            let observed = atlas.try_glyph_entry(first, &mut 0, &mut |_| unreachable!());
            drop(gate);
            let slot = producer.join().unwrap();
            assert!(matches!(observed, Err(GlyphMiss::Pending(_))));
            assert_eq!(atlas.glyph(first, &mut |_| unreachable!()), slot);
            assert_eq!(atlas.stats().misses, 2);
        });
    }

    #[test]
    fn a_busy_interest_shard_does_not_block_unrelated_windows_or_publication() {
        let atlas = Atlas::new(64);
        let (published, done) = std::sync::mpsc::channel();
        let busy = shard_of(&key(1));
        assert_ne!(busy, shard_of(&key(2)));
        assert_ne!(busy, shard_of(&key(3)));
        std::thread::scope(|scope| {
            let held = atlas.inner.shards[busy].waiting.lock();
            scope.spawn(|| {
                let wake: Arc<dyn Fn() + Send + Sync> =
                    Arc::new(move || published.send(()).unwrap());
                atlas.glyph(key(2), &mut |_| {
                    let Err(GlyphMiss::Pending(receipt)) =
                        atlas.try_glyph_entry(key(2), &mut 0, &mut |_| unreachable!())
                    else {
                        panic!("expected a pending glyph");
                    };
                    receipt.wake_when_ready(&wake);
                    atlas.glyph(key(3), &mut |_| {});
                });
            });
            let result = done.recv_timeout(Duration::from_secs(3));
            drop(held);
            result.expect("independent glyphs shared a registration lock");
        });
    }

    #[test]
    fn a_reset_after_sampling_the_epoch_prevents_reuse() {
        let atlas = Atlas::with_page_limit(4, 1);
        assert_eq!(atlas.glyph(key(1), &mut boxed(4, 4)), GlyphSlot(0));
        atlas.take_updates(&mut AtlasUpdates::default());
        let submitted = atlas.epoch();
        assert!(atlas.can_reuse(submitted, 1));

        // the worker resets the page between the driver's epoch sample
        // and its upload check. the new batch starts beyond the draw.
        assert_eq!(atlas.glyph(key(2), &mut boxed(4, 4)), GlyphSlot(1));
        assert_ne!(atlas.epoch(), submitted);
        assert!(!atlas.can_reuse(submitted, 1));
        atlas.take_updates(&mut AtlasUpdates::default());
        assert!(!atlas.can_reuse(submitted, 1));
    }

    #[test]
    fn required_uploads_follow_the_first_open_or_sealed_batch() {
        let atlas = Atlas::new(64);
        let epoch = atlas.epoch();
        assert!(atlas.can_reuse(epoch, 1));
        atlas.glyph(key(1), &mut boxed(5, 7));
        assert!(!atlas.can_reuse(epoch, 1));
        atlas.take_updates(&mut AtlasUpdates::default());
        assert!(atlas.can_reuse(epoch, 1));
        atlas.glyph(key(2), &mut boxed(5, 7));
        assert!(atlas.can_reuse(epoch, 1));
        assert!(!atlas.can_reuse(epoch, 2));
        {
            let mut core = atlas.inner.core.lock();
            atlas.inner.seal(&mut core);
            assert!(atlas.can_reuse(epoch, 0), "no slots need the queue");
            assert!(!atlas.can_reuse(epoch, 1), "a busy producer prevents reuse");
        }
        assert!(atlas.can_reuse(epoch, 1));
        assert!(!atlas.can_reuse(epoch, 2));
    }

    #[test]
    fn hit_returns_the_same_slot_and_entry() {
        let atlas = Atlas::new(64);
        let (s1, e1) = atlas.glyph_entry(key(1), &mut boxed(5, 7));
        let (s2, e2) = atlas.glyph_entry(key(1), &mut |_| panic!("hit must not rasterize"));
        assert_eq!((s1, e1), (s2, e2));
        assert_eq!(atlas.entry(s1), e1);
        assert_eq!((e1.w, e1.h, e1.left, e1.top), (5, 7, 1, 7));
    }

    #[test]
    fn empty_bitmap_is_a_valid_zero_slot() {
        let atlas = Atlas::new(64);
        let slot = atlas.glyph(key(32), &mut |_| {});
        let entry = atlas.entry(slot);
        assert_eq!((entry.w, entry.h), (0, 0));
        assert_eq!(atlas.stats().pages, 0);
    }

    #[test]
    fn image_goes_to_a_color_page() {
        let atlas = Atlas::new(64);
        let slot = atlas.image(2, 2, &[7; 16]);
        let entry = atlas.entry(slot);
        assert_eq!((entry.kind, entry.w, entry.h), (1, 2, 2));
        let mut up = AtlasUpdates::default();
        atlas.take_updates(&mut up);
        assert_eq!(up.bytes, vec![7; 16]);
    }

    #[test]
    fn oversized_bitmap_gets_an_empty_slot() {
        let atlas = Atlas::new(8);
        let slot = atlas.glyph(key(1), &mut boxed(9, 2));
        assert_eq!(atlas.entry(slot).w, 0);
    }
}
