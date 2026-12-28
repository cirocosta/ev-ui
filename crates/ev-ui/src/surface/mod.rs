//! Surfaces: virtual lists over snapshots. A surface shows a sequence of
//! rows it does not own: the application gives it a [`RowList`] (a cheap
//! handle on an immutable snapshot) and tells it what changed between
//! snapshots. The surface keeps a height per row, and for rows near the
//! view a prepared chunk. A frame uses the index to pick visible chunks
//! without walking the full list.
//!
//! Contract:
//!
//! - **Prepare** turns a row into (height, chunk) for a width. The
//!   application supplies it as a pure function ([`Prepare`]); it runs on
//!   the worker threads of a [`Pool`], nearest rows first, and on the UI
//!   thread only for rows in view, within the budget of one `layout`.
//! - **Height**. a zero estimate has no rectangle but can still grow.
//!   workers measure skipped estimates in bounded batches. a measured
//!   zero stays invisible until the revision, width or scale changes.
//! - **Selection**. each round walks at most 512 positive rows. denser
//!   views keep both edges and seek by projected device pixel center.
//!   invalid scales sample at 1x. the grid spans at most
//!   [`ev_draw::image::MAX_SIDE`] centers across the viewport.
//!   rounded ties use the tallest unfolded row per subtree to skip
//!   rectangles that cannot reach the center.
//!   rows retain their exact indexed rectangles. subpixel positions
//!   between samples require unchanged geometry and carry no action id.
//! - **Work limits**. one pass attempts at most 512 inline preparations
//!   across all rounds, plans at most 512 jobs and adopts up to 256
//!   completions. the view gets slots first, then up to 128 missing
//!   measurements, then up to 512 rows within the pixel reach. queued,
//!   running and completed jobs together use at most 1,024 slots per
//!   surface. a result keeps its slot until a later pass consumes it.
//! - **Anchoring**: the scroll position is derived from the [`Anchor`] on
//!   every layout and never stored as an absolute offset, so heights that
//!   change above the view, rows that come or go, and resizes do not move
//!   the anchored row.
//! - **Revisions and resizes** keep drawing the previous chunk for a
//!   displayed row until its replacement arrives. a held dense layout
//!   can change samples when the pixel grid moves. if a newly sampled
//!   row lacks a chunk for the published layout, it gets a placeholder
//!   without a click target, even when returning to an earlier grid.
//! - use [`Surface::layout_in`] from a paint callback. the window requests
//!   an immediate frame only when the UI can advance work. a matching
//!   worker result wakes the window that last painted the surface.
//! - **Warm surfaces**: [`Surface::warm`] prepares the rows around the
//!   anchor of a surface that is not shown (a background tab) for a
//!   given size, at a priority below every shown surface's, so showing it
//!   finds its chunks ready.
//! - **Memory**: chunks are kept for rows within a retention window around
//!   the view and dropped beyond it, a few chunks per frame. Heights are
//!   kept for every row.
//!
//! costs below use n rows, v selected rows, w scheduling candidates
//! and m index chunks. an ordinary seek across chunks costs O(log m).
//! for dense views, add O(log² m) additions per sampled center. the
//! index recomputes each split in prefix order so floating-point ties
//! agree with ordinary row placement. each extra candidate checked for
//! a rounded tie costs O(log m). each queued or cancelled job also
//! repairs one shared heap path.
//!
//! | call | cost |
//! | --- | --- |
//! | `layout`, nothing changed | O(1) |
//! | `layout`, scrolled | O((v + w + 1) log m), plus sampling and prepares |
//! | `warm`, nothing changed | O(1) |
//! | `warm`, changed | O((v + w + 1) log m), plus sampling |
//! | `paint`, `hit` | O(v), `hit` also pays for a seek or sample |
//! | `set_rows` | O(rows in the changes, each with log m) |
//! | `fill` (on a worker) | O(n log m) |
//! | `adopt` | O(rows visited, each with log m + chunk size), at most `CARRY` |
//! | `set_folded` | O(log m + rows at the two edges + chunks covered) |
//! | fetching a row (`RowList::get_at`) | its own cost, plus O(log m) to find the row above |
//!
//! Limits: row ids are unique within a list; a row's depth is a `u8`;
//! over-scroll is not modeled; text selection and keyboard navigation
//! belong to the layers above and use [`Surface::hit`] and
//! [`Surface::reveal`].
//!
//! if [`Prepare::prepare`] unwinds inline or on a worker, the previous
//! chunk or placeholder stays visible. [`SurfaceStats::failed_prepares`]
//! counts current failures. the surface skips this key until the revision,
//! width or scale changes or the row leaves the scheduling window.

mod adopt;
mod anchor;
mod external;
mod folds;
pub mod index;
mod layout;
mod pool;
pub(crate) mod scene;
mod schedule;
pub(crate) mod selection;
mod state;
mod tree;

use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};

use ev_draw::arena::Arena;
use ev_draw::atlas::Atlas;
use ev_draw::chunk::{Chunk, ChunkBuilder};
use ev_draw::geom::{Point, Scale};
use ev_draw::text::Shaper;

pub use adopt::CARRY;
pub use external::{ExternalStale, SurfaceWork, SurfaceWorkArea};
pub use pool::Pool;
pub use state::{Clock, Surface};

/// A row the last layout showed: where it was drawn and what it drew.
pub struct ShownRow<'a> {
    pub id: u64,
    /// The row's index in the snapshot of that layout.
    pub index: usize,
    /// Window coordinates, not clipped.
    pub rect: ev_draw::geom::Rect,
    /// `None` for a row that was a placeholder.
    pub chunk: Option<&'a Chunk>,
    /// The prepared revision that the layout showed.
    #[cfg(feature = "perf")]
    pub prepared_revision: Option<u32>,
    /// The shaping width of the chunk that actually painted.
    #[cfg(any(feature = "probe", feature = "perf"))]
    pub prepared_width: Option<f32>,
}

/// A row as the surface sees it. Cheap to clone: the application's row
/// type is typically an `Arc`.
pub trait Row: Clone + Send + Sync + 'static {
    /// Stable across snapshots; unique within one.
    fn id(&self) -> u64;
    /// Rises when the row's content changes.
    fn rev(&self) -> u32;
    /// Nesting: a tool call's output lines are deeper rows after it.
    fn depth(&self) -> u8;
}

/// Random access to the current snapshot's rows. Cheap to clone; `get` is
/// O(log n) at worst.
pub trait RowList: Clone + Send + Sync + 'static {
    type Row: Row;

    /// Whether `get_at` reads the row above. A surface over a list that
    /// does not spares itself finding that row and fetching the rows
    /// that follow a change again.
    const READS_ABOVE: bool = false;

    fn len(&self) -> usize;
    fn get(&self, index: usize) -> Option<Self::Row>;

    /// The row at `index`, for a list whose painter reads the row shown
    /// above it. `above` is the index of that row: not always `index - 1`,
    /// because a row under a closed fold is hidden, so after a closed fold
    /// the row above is the fold's. It is `None` for the first row.
    /// The surface calls this, never `get`, wherever it fetches a row, so
    /// a list that reads its neighbors takes them from `above` and walks
    /// no rows to find them. A row's revision must account for what it
    /// reads of `above`, and the list must set [`READS_ABOVE`]. The
    /// default ignores `above`.
    ///
    /// [`READS_ABOVE`]: Self::READS_ABOVE
    fn get_at(&self, index: usize, above: Option<usize>) -> Option<Self::Row> {
        let _ = above;
        self.get(index)
    }

    /// The rows a snapshot adds, in index order.
    ///
    /// An override must yield exactly the rows returned by
    /// `range.filter_map(|i| self.get_at(i, i.checked_sub(1)))`, preserving
    /// row data, order, and skipped `None` results. The predecessor is the
    /// row before in the snapshot, not the preceding item yielded.
    /// Override this only if advancing from one row to the next is cheaper
    /// than looking it up by index.
    fn walk(&self, range: Range<usize>) -> impl Iterator<Item = Self::Row> {
        range.filter_map(|i| self.get_at(i, i.checked_sub(1)))
    }

    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// One changed region between two snapshots: the `old` rows were replaced
/// by the `new` rows (indices into the old and the new list).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub old: Range<usize>,
    pub new: Range<usize>,
}

/// What a prepare gets to work with.
pub struct PrepareCx<'a> {
    pub builder: &'a mut ChunkBuilder,
    pub shaper: &'a dyn Shaper,
    pub atlas: &'a Atlas,
    pub arena: &'a Arena,
    pub scale: Scale,
    /// The width to wrap to, in logical pixels: the viewport's width.
    pub width: f32,
}

impl PrepareCx<'_> {
    fn run<P: Prepare>(&mut self, painter: &P, row: &P::Row) -> Option<Prepared> {
        if let Ok(prepared) = catch_unwind(AssertUnwindSafe(|| painter.prepare(row, self))) {
            Some(prepared)
        } else {
            // the next row must never inherit a partial chunk.
            *self.builder = ChunkBuilder::new();
            None
        }
    }
}

/// A prepared row.
pub struct Prepared {
    pub height: f32,
    pub chunk: Chunk,
}

/// The application's row painter. Shared by all workers.
pub trait Prepare: Send + Sync + 'static {
    type Row: Row;

    /// A cheap guess of a row's height at a width, used until the row is
    /// prepared. Must not shape text. a zero estimate defers preparation
    /// to the pool. it can still become a positive measured height.
    fn estimate(&self, row: &Self::Row, width: f32) -> f32;

    /// Whether an unprepared row may use the UI thread's inline budget.
    /// Return false for rows that depend on expensive work beyond their text.
    fn allow_inline(&self, _row: &Self::Row) -> bool {
        true
    }

    /// Builds the row's chunk for `cx.width`. Inline prepares must stay
    /// well under 2 ms: the application splits big content into several rows.
    fn prepare(&self, row: &Self::Row, cx: &mut PrepareCx<'_>) -> Prepared;
}

/// What a surface keeps still while content changes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Anchor {
    /// Stick to the end: new rows keep the view at the bottom.
    Tail,
    /// Keep this row's top at `offset` logical pixels below the top of the
    /// view (negative when scrolled into the row).
    Row { id: u64, offset: f32 },
}

/// What a frame needs to know after [`Surface::layout`].
#[derive(Clone, Debug, PartialEq)]
pub struct SurfaceLayout {
    /// visible rows, skipped estimates or buffered results need another
    /// pass, including when a worker owns the next step.
    /// `false` means settled. a failed row can still show a placeholder.
    /// use [`Surface::layout_in`] or [`Surface::request_progress`] to
    /// schedule that frame without polling.
    pub needs_frame: bool,
    /// when true, `needs_frame` is true but only a worker result or new
    /// input can make progress. when false and `needs_frame` is true,
    /// request a frame immediately. [`crate::SurfaceView`] handles both.
    pub awaiting_worker: bool,
    /// The height of all visible rows; lossy past 2^24 px, use it for
    /// scroll bars only.
    pub content_height: f32,
    pub scroll: f32,
    /// the range from the first to one past the last selected row. it may
    /// contain folded, zero-height or unsampled subpixel rows.
    pub rows_in_view: Range<usize>,
    /// the count of selected rows, including placeholders. use
    /// [`Surface::shown_rows`] for their individual rectangles.
    pub visible_rows: u32,
    /// Rows in view that draw a placeholder: those without any chunk.
    pub placeholders: u32,
}

/// What is under a window point.
#[derive(Clone, Debug, PartialEq)]
pub struct SurfaceHit {
    /// The row's index in the snapshot the point was presented with; it
    /// can differ from the current snapshot's index of the row, use `id`.
    pub index: usize,
    pub id: u64,
    /// The row is still in the current snapshot. False when a snapshot
    /// removed the row the reader saw: the caller ignores the hit.
    pub present: bool,
    /// The hit id from the row's chunk, if a region matched.
    pub hit: Option<u64>,
    /// The point in the row's coordinates.
    pub local: Point,
}

/// Counters, as of the last `layout`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SurfaceStats {
    /// successful prepares on the UI thread.
    pub prepares_inline: u64,
    /// Results from the pool that were installed.
    pub prepares_pool: u64,
    /// inline or pool prepares that unwound while their key was still current.
    pub failed_prepares: u64,
    /// Results discarded because the row's revision or the width changed.
    pub stale_results: u64,
    /// Queued jobs dropped before they ran.
    pub jobs_dropped: u64,
    pub chunks_retained: u64,
    /// Instance bytes of the retained chunks.
    pub bytes_retained: u64,
}
