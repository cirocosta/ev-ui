//! The surface itself: its state, snapshots and their changes.
//!
//! Every row has an entry in the height index: the revision the snapshot
//! gave it, and its retained chunk, if any, with the revision, width and
//! scale it was prepared for. A row is ready when the chunk matches the
//! row's current revision and the current width and scale; otherwise the
//! chunk (if any) is still drawn until a ready one replaces it.

use std::collections::VecDeque;
use std::num::NonZeroU64;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use ev_draw::chunk::{Chunk, ChunkBuilder};
use ev_draw::geom::{Rect, Scale};
use rustc_hash::{FxHashMap, FxHashSet};

use super::index::{Cursor, HeightIndex, NewRow, Removed};
use super::pool::{BATCH_OPS, Batch, Handle, Lifeline, Pool, Shared};
use super::schedule::{Done, Exchange, ReadySpan};
use super::{Anchor, Change, Prepare, RowList, SurfaceLayout, SurfaceStats};
use super::{Row, schedule::Sweep};

/// The width rows are estimated at before the first layout.
const DEFAULT_WIDTH: f32 = 640.0;

/// A time source for the inline budget: the time since some fixed origin.
pub type Clock = Arc<dyn Fn() -> Duration + Send + Sync>;

/// A retained chunk with what it was prepared for.
pub(super) struct Held {
    pub chunk: Chunk,
    pub rev: u32,
    pub width: u32,
    pub scale: u32,
    preparation: AtomicU64,
}

impl Held {
    pub fn wrap(chunk: Chunk, rev: u32, width: u32, scale: u32) -> HeldBox {
        Arc::new(Self {
            chunk,
            rev,
            width,
            scale,
            preparation: AtomicU64::new(0),
        })
    }

    #[inline]
    fn drawable_at(&self, width: u32, scale: u32, epoch: u64) -> bool {
        // compare the two u32 keys together so a warm walk can use
        // one word comparison before consulting the chunk.
        [self.width, self.scale] == [width, scale]
            && self.chunk.atlas_epoch().is_none_or(|e| e == epoch)
    }

    pub fn measurement(&self, rev: u32) -> (u32, u32) {
        if self.rev == rev {
            (self.width, self.scale)
        } else {
            (0, 0)
        }
    }

    pub fn preparation(&self) -> Option<NonZeroU64> {
        NonZeroU64::new(self.preparation.load(Ordering::Relaxed))
    }

    /// Assign an identity only when a presenter observes this preparation.
    /// A proof keeps the number without keeping an Arc allocation alive.
    pub fn stamp_preparation(&self) -> Option<NonZeroU64> {
        static NEXT_PREPARATION: AtomicU64 = AtomicU64::new(1);
        if let Some(id) = self.preparation() {
            return Some(id);
        }
        let next = NEXT_PREPARATION
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .ok()?;
        let id = self
            .preparation
            .compare_exchange(0, next, Ordering::Relaxed, Ordering::Relaxed)
            .unwrap_or_else(|existing| existing);
        NonZeroU64::new(if id == 0 { next } else { id })
    }
}

/// A retained chunk in its own allocation. Chunks move between threads
/// whole: the worker that builds one wraps it, and the last reference goes
/// back to a worker to be freed (the UI thread hands over what it drops,
/// including the references of the presented table), so the UI thread
/// neither allocates nor frees it.
pub(super) type HeldBox = Arc<Held>;

/// The surface's payload in the height index.
pub(super) struct Entry {
    /// The revision the snapshot gave the row.
    pub rev: u32,
    pub held: Option<HeldBox>,
}

impl Entry {
    /// True when the retained chunk is for the row's revision and for this
    /// width and scale, and its glyphs are from the atlas's current epoch
    /// (a stale chunk draws no glyphs, so it is rebuilt like a chunk of an
    /// old revision).
    #[inline]
    pub fn ready(&self, width: u32, scale: u32, epoch: u64) -> bool {
        self.held
            .as_ref()
            .is_some_and(|h| h.rev == self.rev && h.drawable_at(width, scale, epoch))
    }

    /// True when the row cannot be drawn right without a prepare now: it
    /// has no chunk, or its chunk is for another width or scale or from an
    /// old atlas epoch. A chunk of an older revision is not: it draws
    /// until the pool delivers the new one.
    pub fn needs_inline(&self, width: u32, scale: u32, epoch: u64) -> bool {
        self.held
            .as_ref()
            .is_none_or(|h| !h.drawable_at(width, scale, epoch))
    }
}

/// What identifies a prepare: a result is good only for the same key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct JobKey {
    pub id: u64,
    pub rev: u32,
    pub width: u32,
    pub scale: u32,
}

/// A job handed to the pool and not yet absorbed.
pub(super) struct Out {
    /// Names the queued job at the pool.
    pub handle: Handle,
    /// Names the job's parked row at the exchange.
    pub token: u32,
    pub prio: u32,
    pub seen: u32,
}

/// A job planned in a layout: settled when the pool has answered.
pub(super) struct Planned {
    pub key: JobKey,
    pub prio: u32,
}

#[derive(Clone, Copy)]
pub(super) struct Pick {
    pub cursor: Cursor,
    pub top: f64,
}

/// one selection shared by inline work, readiness, scheduling and paint.
#[derive(Default)]
pub(super) struct View {
    pub scroll: f64,
    pub rows: Vec<Pick>,
    /// only a staged reflow can survey these cursors across calls.
    pub staged_index: Option<u64>,
    pub sampled: bool,
    /// the interval where skipped estimates may still grow into view.
    pub measure: Range<usize>,
}

impl View {
    pub fn clear(&mut self) {
        self.rows.clear();
        self.staged_index = None;
        self.sampled = false;
        self.measure = 0..0;
    }

    pub fn range(&self) -> Range<usize> {
        match (self.rows.first(), self.rows.last()) {
            (Some(first), Some(last)) => first.cursor.index()..last.cursor.index() + 1,
            _ => 0..0,
        }
    }
}

/// a sampled presentation may answer subpixel queries through its exact
/// height index while the geometry is unchanged, regardless of preparation.
#[derive(Clone, Copy)]
pub(super) struct Sampled {
    pub revision: u64,
    pub scroll: f64,
    /// the published chunk key stays fixed across moves to another grid.
    pub scale: Scale,
    pub grid: Scale,
    pub fill_gaps: bool,
}

/// A row as the last layout presented it: where it was drawn and the chunk
/// it drew. Input resolves against these, never against the live index.
pub(super) struct Shown {
    pub id: u64,
    /// The row's index in the snapshot of that layout.
    pub index: usize,
    /// The row's rectangle in window coordinates, not clipped.
    pub rect: Rect,
    /// before adding the window origin, for moves of a held layout.
    pub local_y: f32,
    pub held: Option<HeldBox>,
}

/// How far around the view work is scheduled and chunks are kept, in view
/// heights.
pub(super) struct Reach {
    pub above: f32,
    pub below: f32,
    /// Extra reach in the direction of travel.
    pub bonus: f32,
    pub retain: f32,
}

/// A virtual list over snapshots. See the module documentation of
/// `surface`.
// invalidation, scheduling, direction and anchor policy are independent facts
#[allow(clippy::struct_excessive_bools)]
pub struct Surface<L: RowList, P: Prepare<Row = L::Row>> {
    pub(super) external: super::external::External,
    pub(super) prepare: Arc<P>,
    pub(super) pool: Arc<Shared>,
    /// Keeps the pool's workers running while the surface lives.
    _life: Arc<Lifeline>,
    pub(super) exchange: Arc<Exchange<L::Row, P>>,
    pub(super) rows: Option<L>,
    pub(super) selection_rows: Option<std::ops::RangeInclusive<usize>>,
    pub(super) index: HeightIndex<Entry>,
    pub(super) folded: FxHashSet<u64>,
    pub(super) anchor: Anchor,
    /// External placement keeps a row/origin through empty snapshots;
    /// only explicit normal navigation restores tail-follow policy.
    pub(super) external_anchor: bool,
    /// The row that `reveal` showed by its estimated height, and the
    /// anchor it left. Another anchor means the view has moved since.
    pub(super) revealed: Option<(u64, Anchor)>,
    pub(super) viewport: Rect,
    /// How much of the viewport's top a float covers: a reveal shows a
    /// row below it.
    pub(super) reveal_inset: f32,
    pub(super) scale: Scale,
    pub(super) builder: ChunkBuilder,
    pub(super) clock: Clock,
    pub(super) outstanding: FxHashMap<JobKey, Out>,
    /// failed keys and the last scheduling pass that still wanted each one
    pub(super) failed: FxHashMap<JobKey, u32>,
    pub(super) measurement_window: Range<usize>,
    pub(super) measurement_key: (u32, u32),
    /// a batch of current failures is waiting for the window to catch up
    pub(super) limit_to_window: bool,
    pub(super) view: View,
    /// The rows the last layout presented, top to bottom, and the
    /// viewport they were laid out in.
    pub(super) shown: Vec<Shown>,
    pub(super) shown_view: Rect,
    pub(super) sampled: Option<Sampled>,
    pub(super) replan: bool,
    /// The table of the layout before, while a new one is built.
    pub(super) shown_spare: Vec<Shown>,
    /// How long the last layout spent in the scheduler phase, for the
    /// perf cases.
    #[cfg(feature = "perf")]
    pub(super) schedule_time: Duration,
    pub(super) last: SurfaceLayout,
    /// jobs that could change the view or free a needed slot
    pub(super) waiting: Vec<JobKey>,
    pub(super) adopted: Option<crate::frame_wake::FrameWait>,
    /// results `set_rows` took from the allowance of the next pass.
    pub(super) adopted_early: usize,
    /// a nonzero budget could make an inline pass useful again
    pub(super) reconsider_inline: bool,
    pub(super) dirty: bool,
    /// The jobs around the view are out of date: `warm` plans them again.
    pub(super) warm_dirty: bool,
    pub(super) stats: SurfaceStats,
    pub(super) reach: Reach,
    pub(super) ready_span: ReadySpan,
    pub(super) sweep: Sweep,
    pub(super) pass: u32,
    /// The atlas epoch the last layout saw: a new one makes chunks stale.
    pub(super) epoch: u64,
    pub(super) prev_scroll: f64,
    pub(super) moving_down: bool,
    pub(super) done: Vec<Done>,
    /// What this layout asks of the pool, in one batch: jobs to cancel and
    /// to queue, and chunks for the workers to free.
    pub(super) batch: Batch,
    /// What each of `batch.jobs` is, to settle with the answer.
    pub(super) planned: Vec<Planned>,
    /// The stale jobs referred to by cancels, in withdrawal order.
    pub(super) cancel_keys: Vec<JobKey>,
    /// Exchange tokens that no job uses.
    pub(super) tokens: Vec<u32>,
    removed: Vec<Removed<Entry>>,
    /// Ids of the rows after the covers a change rewrote, until
    /// `set_rows` takes their revisions.
    pub(super) bounds: Vec<u64>,
    /// Scratch for `recompute_covers`.
    pub(super) open: Vec<(u8, u16)>,
}

impl<L: RowList, P: Prepare<Row = L::Row>> Surface<L, P> {
    /// An empty surface that prepares with `prepare`, on the threads of
    /// `pool` for rows near the view.
    pub fn new(prepare: Arc<P>, pool: &Pool) -> Self {
        let origin = Instant::now();
        Self {
            external: super::external::External::new(),
            exchange: Arc::new(Exchange::new(Arc::clone(&prepare))),
            prepare,
            pool: Arc::clone(pool.shared()),
            _life: Arc::clone(pool.life()),
            rows: None,
            selection_rows: None,
            index: HeightIndex::new(),
            folded: FxHashSet::default(),
            anchor: Anchor::Tail,
            external_anchor: false,
            revealed: None,
            viewport: Rect::default(),
            reveal_inset: 0.0,
            scale: Scale::default(),
            builder: ChunkBuilder::new(),
            clock: Arc::new(move || origin.elapsed()),
            outstanding: FxHashMap::default(),
            failed: FxHashMap::default(),
            measurement_window: 0..0,
            measurement_key: (0, 0),
            limit_to_window: false,
            view: View::default(),
            shown: Vec::new(),
            shown_view: Rect::default(),
            sampled: None,
            replan: false,
            shown_spare: Vec::new(),
            #[cfg(feature = "perf")]
            schedule_time: Duration::ZERO,
            last: SurfaceLayout {
                needs_frame: false,
                awaiting_worker: false,
                content_height: 0.0,
                scroll: 0.0,
                rows_in_view: 0..0,
                visible_rows: 0,
                placeholders: 0,
            },
            waiting: Vec::new(),
            adopted: None,
            adopted_early: 0,
            reconsider_inline: false,
            dirty: true,
            warm_dirty: true,
            stats: SurfaceStats::default(),
            reach: Reach {
                above: 3.0,
                below: 3.0,
                bonus: 2.0,
                retain: 10.0,
            },
            ready_span: ReadySpan::default(),
            sweep: Sweep::default(),
            pass: 0,
            epoch: 0,
            prev_scroll: 0.0,
            moving_down: true,
            done: Vec::new(),
            batch: Batch {
                // one sweep step retires up to this many chunks
                spent: Vec::with_capacity(super::schedule::SWEEP_CHUNKS * super::index::MAX),
                ..Batch::default()
            },
            planned: Vec::new(),
            cancel_keys: Vec::new(),
            tokens: Vec::new(),
            removed: Vec::new(),
            open: Vec::new(),
            bounds: Vec::new(),
        }
    }

    /// Replaces the time source of the inline budget, for tests.
    pub fn set_clock(&mut self, clock: Clock) {
        self.clock = clock;
    }

    /// How many view heights around the view to prepare ahead, above and
    /// below, and how many to keep prepared chunks for. preparation extends
    /// farther in the direction of travel, up to the retention limit. zero
    /// retention still prepares visible rows and skipped estimates in view.
    pub fn set_reach(&mut self, above: f32, below: f32, retain: f32) {
        self.reach.above = above;
        self.reach.below = below;
        self.reach.retain = retain.max(0.0);
        self.touch();
    }

    /// Marks what the last layout and the planned jobs saw as out of date.
    pub(super) fn touch(&mut self) {
        self.view.staged_index = None;
        self.dirty = true;
        self.warm_dirty = true;
    }

    /// How long the scheduler phase of the last layout that ran it took.
    #[cfg(feature = "perf")]
    pub(crate) fn schedule_time(&self) -> Duration {
        self.schedule_time
    }

    /// Released chunks not yet handed to the pool to free, for tests: a
    /// layout leaves none behind.
    #[doc(hidden)]
    pub fn spent_waiting(&self) -> usize {
        self.batch.spent.len()
    }

    /// The counters as of the last `layout`.
    pub fn stats(&self) -> &SurfaceStats {
        &self.stats
    }

    /// Rows in the current snapshot.
    pub fn len(&self) -> usize {
        self.index.len()
    }

    /// True when the snapshot has no rows.
    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    /// Height index nodes visited by queries since the last reset.
    #[cfg(feature = "probe")]
    pub fn index_steps(&self) -> u64 {
        self.index.steps()
    }

    /// Zeroes the count of `index_steps`.
    #[cfg(feature = "probe")]
    pub fn reset_index_steps(&self) {
        self.index.reset_steps();
    }

    /// The index of the row with `id` in the current snapshot, or `None`
    /// when it has none. Ids need not be ordered: the height index keeps
    /// them in a map and finds the row in O(1) plus a scan of one chunk
    /// (at most `MAX` rows), whatever the length of the list.
    pub fn row_index(&self, id: u64) -> Option<usize> {
        self.index.find(id)
    }

    /// The width rows are estimated at before they are prepared: the
    /// viewport's, or a default before the first layout.
    pub fn estimate_width(&self) -> f32 {
        if self.viewport.w > 0.0 {
            self.viewport.w
        } else {
            DEFAULT_WIDTH
        }
    }

    /// The atlas epoch that retained chunks must have been built in.
    pub(super) fn atlas_epoch(&self) -> u64 {
        self.pool.atlas.epoch()
    }

    pub(super) fn keys(&self) -> (u32, u32) {
        (self.viewport.w.to_bits(), self.scale.0.to_bits())
    }

    /// Takes the chunk out of the books.
    pub(super) fn forget(stats: &mut SurfaceStats, held: &Held) {
        stats.chunks_retained = stats.chunks_retained.saturating_sub(1);
        stats.bytes_retained = stats
            .bytes_retained
            .saturating_sub(u64::from(held.chunk.instance_count()) * 32);
    }

    pub(super) fn retain(stats: &mut SurfaceStats, held: &Held) {
        stats.chunks_retained += 1;
        stats.bytes_retained += u64::from(held.chunk.instance_count()) * 32;
    }

    /// external work and staged cursors always expire. geometry can
    /// survive a same-height install. a ready span only stores indices,
    /// so even a height change outside it leaves the proof intact.
    pub(super) fn advance_index_revision(&mut self, same_geometry: bool, changed: Range<usize>) {
        let previous = self.external.index_revision();
        self.external.index_changed();
        if self.ready_span.revision == previous && !self.ready_span.overlaps(changed) {
            self.ready_span.revision = self.external.index_revision();
        }
        if same_geometry
            && let Some(sample) = &mut self.sampled
            && sample.revision == previous
        {
            sample.revision = self.external.index_revision();
        }
    }

    /// installs a new snapshot. `changes` lists every difference from the
    /// previous one in ascending order. the first call passes one change
    /// covering everything. an empty list declares the same rows in the
    /// same order with unchanged ids, depths and revisions.
    ///
    /// heights and chunks of unchanged rows are kept. a changed row whose
    /// id survives keeps showing its previous chunk until the new revision
    /// is prepared. results already in for rows a change replaces are
    /// installed first, within the limit of the next pass: they are for the
    /// old revision, and a row revised before every frame would otherwise
    /// never show one.
    pub fn set_rows(&mut self, rows: L, changes: &[Change]) {
        let revises = |c: &Change| !c.old.is_empty() && !c.new.is_empty();
        if changes.iter().any(revises) {
            self.absorb_early();
        }
        self.reconcile_selection(changes);
        let unchanged = changes.is_empty() && self.rows.is_some() && rows.len() == self.index.len();
        // a splice or a new revision can also change neighboring rows.
        let affected = if unchanged { 0..0 } else { 0..self.index.len() };
        self.advance_index_revision(unchanged, affected);
        let before = match self.anchor {
            Anchor::Row { id, .. } => self.index.find(id).map(|i| (id, i)),
            Anchor::Tail => None,
        };
        let scroll_before = self.resolve_scroll();
        let sweep_row = self.sweep.row();
        let mut removed = std::mem::take(&mut self.removed);
        let mut spliced = false;
        let mut hint = None;
        for change in changes {
            spliced |= self.apply_change(&rows, change, &mut removed, &mut hint);
        }
        if spliced && changes.len() > 1 {
            // a row that moved up was inserted by one change and its old
            // place removed by a later one, which forgot its id: found by
            // id no longer, its prepared revisions were dropped as stale
            // and the layout waited for them for ever
            for change in changes {
                self.index.claim_ids(change.new.clone());
            }
        }
        self.removed = removed;
        self.rows = Some(rows);
        // the rows were fetched with the row before as the row above;
        // where folds make it another, the revision says so now
        for change in changes {
            self.refresh_above(change.new.clone());
        }
        let mut bounds = std::mem::take(&mut self.bounds);
        for id in bounds.drain(..) {
            if let Some(at) = self.index.find(id) {
                self.refresh_row(at);
            }
        }
        self.bounds = bounds;
        // staged cursors belong to the old index revision. input and
        // paint still use the presented table until the next layout.
        self.resume_sweep(sweep_row, changes);
        self.fix_anchor(before, changes, scroll_before);
        self.retire_bulk();
        self.touch();
    }

    /// charge a bulk removal to the edit that caused it. small edits
    /// can still share the next layout's queue acquisition.
    pub(super) fn retire_bulk(&mut self) {
        if self.batch.spent.len() > BATCH_OPS {
            self.pool.apply(&mut self.batch);
        }
    }

    /// Keeps the retention sweep at the row it had reached, moved by the
    /// changes before it. A snapshot that restarted it would leave the
    /// chunks past the first few frames' reach for good when a snapshot
    /// arrives every frame, because a layout visits only a few chunks.
    fn resume_sweep(&mut self, row: usize, changes: &[Change]) {
        let mut at = row.cast_signed();
        for change in changes {
            if change.old.end <= row {
                at += change.new.len().cast_signed() - change.old.len().cast_signed();
            } else {
                if change.old.start < row {
                    // inside rows that were replaced: start over them
                    at = change.new.start.cast_signed();
                }
                break;
            }
        }
        match usize::try_from(at).ok().filter(|&r| r < self.index.len()) {
            Some(row) => {
                let cursor = self.index.cursor(row);
                self.sweep.move_to(cursor.chunk(), cursor.chunk_start());
            }
            None => self.sweep.restart(),
        }
    }

    /// True when the edit spliced the index. An in-place revision does
    /// not change ID ownership, so a batch of only those edits needs no
    /// second claim pass.
    fn apply_change(
        &mut self,
        rows: &L,
        change: &Change,
        removed: &mut Vec<Removed<Entry>>,
        hint: &mut Option<Cursor>,
    ) -> bool {
        // after the earlier changes the index matches the new list up to here
        let len = self.index.len();
        debug_assert!(change.new.start <= len && change.old.end >= change.old.start);
        let mut at = change.new.start.min(len);
        let mut cut = change.old.len().min(len - at);
        if cut == change.new.len() && cut > 0 && change.new.end <= len {
            let same = self.update_in_place(rows, change.new.clone(), hint);
            if same == cut {
                return false;
            }
            at += same;
            cut -= same;
        }
        // Any structural splice can invalidate every saved cursor.
        *hint = None;
        removed.clear();
        self.index.splice(at..at + cut, std::iter::empty(), removed);
        let mut min_depth = removed.iter().map(|r| r.depth).min().unwrap_or(u8::MAX);

        let width = self.estimate_width();
        let by_id: FxHashMap<u64, usize> =
            removed.iter().enumerate().map(|(k, r)| (r.id, k)).collect();
        let mut carried = false;
        let prepare = &self.prepare;
        let fresh = rows.walk(at..change.new.end).map(|row| {
            min_depth = min_depth.min(row.depth());
            let old = by_id.get(&row.id()).map(|&k| &mut removed[k]);
            let (height, held) = match old {
                Some(old) => {
                    let held = old.data.held.take();
                    carried |= held.is_some();
                    (old.height, held)
                }
                None => (prepare.estimate(&row, width), None),
            };
            NewRow {
                id: row.id(),
                height: if height.is_finite() {
                    height.max(0.0)
                } else {
                    0.0
                },
                depth: row.depth(),
                data: Entry {
                    rev: row.rev(),
                    held,
                },
            }
        });
        let mut none = Vec::new();
        self.index.splice(at..at, fresh, &mut none);
        let inserted = change.new.end.saturating_sub(at);
        // keep a failed row in the overlap when earlier rows move it.
        let window = &mut self.measurement_window;
        for edge in [&mut window.start, &mut window.end] {
            if *edge > at {
                *edge = at + inserted + edge.saturating_sub(at + cut);
            }
        }
        if carried {
            self.mark_held(at, inserted);
        }
        for gone in removed.drain(..) {
            if let Some(held) = gone.data.held {
                Self::forget(&mut self.stats, &held);
                self.batch.spent.push(held);
            }
        }
        let end = self.recompute_covers(at, inserted, min_depth);
        // the row at the end of the rewrite follows what the change did to
        // the folds before it; later changes move it, so keep its id
        if L::READS_ABOVE
            && let Some(row) = self.index.get(end)
        {
            self.bounds.push(row.id);
        }
        true
    }

    /// Updates the revision of rows that keep their id and depth. Returns
    /// how many leading rows of `range` it covered.
    fn update_in_place(
        &mut self,
        rows: &L,
        range: std::ops::Range<usize>,
        hint: &mut Option<Cursor>,
    ) -> usize {
        let mut cursor = self.index.cursor_near(range.start, *hint);
        let mut done = 0;
        while done < range.len() {
            let at = range.start + done;
            let Some(row) = rows.get_at(at, at.checked_sub(1)) else {
                break;
            };
            let current = self.index.row(&cursor);
            if current.id != row.id() || current.depth != row.depth() {
                break;
            }
            self.set_revision(&cursor, row.rev());
            done += 1;
            if done < range.len() {
                self.index.step(&mut cursor);
            }
        }
        if done == range.len() {
            *hint = Some(cursor);
        }
        done
    }

    /// a second change before layout can restore the retained revision.
    /// restore its measurement too so the index and scheduler agree.
    pub(super) fn set_revision(&mut self, cursor: &Cursor, rev: u32) {
        let entry = self.index.row(cursor).data;
        if entry.rev != rev {
            let measured = entry.held.as_ref().map_or((0, 0), |h| h.measurement(rev));
            self.index.edit_measured(cursor, None, None, measured).rev = rev;
        }
    }

    /// Sets the held flag of the rows that carried a chunk over.
    fn mark_held(&mut self, start: usize, count: usize) {
        let count = count.min(self.index.len().saturating_sub(start));
        if count == 0 {
            return;
        }
        let mut cursor = self.index.cursor(start);
        for k in 0..count {
            let entry = self.index.row(&cursor).data;
            if let Some(held) = &entry.held {
                let measured = held.measurement(entry.rev);
                self.index
                    .edit_measured(&cursor, None, Some(true), measured);
            }
            if k + 1 < count {
                self.index.step(&mut cursor);
            }
        }
    }
}

// keep the closing surface's chunks together, including rows removed
// since the last layout and results that never reached the index.
pub(super) type Retired = (HeightIndex<Entry>, Vec<Shown>, Vec<HeldBox>, VecDeque<Done>);

impl<L: RowList, P: Prepare<Row = L::Row>> Drop for Surface<L, P> {
    /// Jobs that wait for a surface that is gone are not worth running.
    fn drop(&mut self) {
        let pending = self.exchange.results.close();
        let spent = std::mem::take(&mut self.batch.spent);
        self.batch.withdrawals.clear();
        self.batch.withdrawals.extend(
            self.outstanding
                .values()
                .map(|out| super::pool::Withdrawal::Cancel(out.handle)),
        );
        self.batch.jobs.clear();
        self.pool.apply(&mut self.batch);
        // warming a new snapshot can leave the last chunk reference in
        // the previous presentation. placeholders own no chunks.
        let presented = self.last.visible_rows > self.last.placeholders;
        if self.pool.threaded
            && (self.stats.chunks_retained != 0
                || presented
                || !spent.is_empty()
                || !pending.is_empty())
        {
            self.pool.retire((
                std::mem::take(&mut self.index),
                std::mem::take(&mut self.shown),
                spent,
                pending,
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ev_draw::arena::{Arena, HeapBlocks};
    use ev_draw::atlas::Atlas;
    use ev_draw::text::FixedShaper;

    use super::*;
    use crate::surface::{PrepareCx, Prepared};

    #[derive(Clone)]
    struct R(u64, u32);

    impl Row for R {
        fn id(&self) -> u64 {
            self.0
        }
        fn rev(&self) -> u32 {
            self.1
        }
        fn depth(&self) -> u8 {
            0
        }
    }

    #[derive(Clone)]
    struct List(Arc<Vec<R>>);

    impl RowList for List {
        type Row = R;
        fn len(&self) -> usize {
            self.0.len()
        }
        fn get(&self, index: usize) -> Option<R> {
            self.0.get(index).cloned()
        }
    }

    /// Never asked to prepare: the test does not lay out.
    struct Never;

    impl Prepare for Never {
        type Row = R;
        fn estimate(&self, _: &R, _: f32) -> f32 {
            10.0
        }
        fn prepare(&self, _: &R, _: &mut PrepareCx<'_>) -> Prepared {
            unreachable!("no layout runs")
        }
    }

    #[test]
    fn a_row_is_found_by_its_id_not_its_position() {
        let pool = Pool::inline(
            Arc::new(FixedShaper),
            Atlas::default(),
            Arena::new(Arc::new(HeapBlocks::new()), 64),
        );
        let mut surface = Surface::new(Arc::new(Never), &pool);
        // ids are scattered hashes, not 0..n
        let ids: Vec<u64> = (0..500u64)
            .map(|i| i.wrapping_mul(0x9E37_79B9_7F4A_7C15))
            .collect();
        let list = List(Arc::new(ids.iter().map(|&i| R(i, 0)).collect()));
        surface.set_rows(
            list,
            &[Change {
                old: 0..0,
                new: 0..500,
            }],
        );
        for (at, id) in ids.iter().enumerate() {
            assert_eq!(surface.row_index(*id), Some(at));
        }
        assert_eq!(surface.row_index(7), None);
    }

    #[test]
    fn consecutive_revisions_reuse_the_cursor_after_crossing_a_chunk() {
        let pool = Pool::inline(
            Arc::new(FixedShaper),
            Atlas::default(),
            Arena::new(Arc::new(HeapBlocks::new()), 64),
        );
        let mut surface = Surface::new(Arc::new(Never), &pool);
        let original = List(Arc::new((0..256).map(|id| R(id, 0)).collect()));
        surface.set_rows(
            original.clone(),
            &[Change {
                old: 0..0,
                new: 0..256,
            }],
        );
        let boundary = surface.index.chunk_start(1);
        let mut revised = (*original.0).clone();
        for row in &mut revised[boundary - 2..boundary + 4] {
            row.1 = 1;
        }
        let revised = List(Arc::new(revised));
        let mut removed = Vec::new();
        let mut hint = None;
        let first = boundary - 2..boundary + 2;
        assert!(!surface.apply_change(
            &revised,
            &Change {
                old: first.clone(),
                new: first
            },
            &mut removed,
            &mut hint
        ));
        assert_eq!(hint, Some(surface.index.cursor(boundary + 1)));
        let second = boundary + 2..boundary + 4;
        surface.index.reset_steps();
        assert!(!surface.apply_change(
            &revised,
            &Change {
                old: second.clone(),
                new: second
            },
            &mut removed,
            &mut hint
        ));
        assert_eq!(
            surface.index.steps(),
            0,
            "the next revision consumes the stepped cursor"
        );
        assert_eq!(hint, Some(surface.index.cursor(boundary + 3)));
        for at in boundary - 2..boundary + 4 {
            let row = surface.index.get(at).unwrap();
            assert_eq!(row.id, revised.0[at].id());
            assert_eq!(row.data.rev, 1);
        }
    }

    #[test]
    fn revision_cursor_is_cleared_before_a_chunk_merge_or_partial_splice() {
        let pool = Pool::inline(
            Arc::new(FixedShaper),
            Atlas::default(),
            Arena::new(Arc::new(HeapBlocks::new()), 64),
        );
        let mut surface = Surface::new(Arc::new(Never), &pool);
        let list = List(Arc::new((0..256).map(|id| R(id, 0)).collect()));
        surface.set_rows(
            list.clone(),
            &[Change {
                old: 0..0,
                new: 0..256,
            }],
        );
        let mut removed = Vec::new();
        let mut hint = None;
        let mut next = (*list.0).clone();
        next.drain(66..128);
        let next = List(Arc::new(next));
        assert!(!surface.apply_change(
            &next,
            &Change {
                old: 65..66,
                new: 65..66
            },
            &mut removed,
            &mut hint
        ));
        assert_eq!(hint, Some(surface.index.cursor(65)));
        let chunks = surface.index.chunk_count();
        assert!(surface.apply_change(
            &next,
            &Change {
                old: 66..128,
                new: 66..66
            },
            &mut removed,
            &mut hint
        ));
        assert!(
            surface.index.chunk_count() < chunks,
            "the deletion merges chunks"
        );
        assert_eq!(hint, None, "a structural edit retires its cursor");
        assert!(!surface.apply_change(
            &next,
            &Change {
                old: 128..129,
                new: 66..67
            },
            &mut removed,
            &mut hint
        ));
        assert_eq!(hint, Some(surface.index.cursor(66)));

        let mut replaced = (*next.0).clone();
        replaced[68] = R(1000, 0);
        let replaced = List(Arc::new(replaced));
        assert!(surface.apply_change(
            &replaced,
            &Change {
                old: 67..69,
                new: 67..69
            },
            &mut removed,
            &mut hint
        ));
        assert_eq!(hint, None, "a partial matching prefix still splices");
        for (at, row) in replaced.0.iter().enumerate() {
            assert_eq!(surface.row_index(row.id()), Some(at));
        }
    }

    #[test]
    fn picks_share_the_presentation_high_water_before_they_need_it() {
        let pool = Pool::inline(
            Arc::new(FixedShaper),
            Atlas::default(),
            Arena::new(Arc::new(HeapBlocks::new()), 64),
        );
        let mut surface = Surface::new(Arc::new(Never), &pool);
        surface.set_rows(
            List(Arc::new((1..=100).map(|id| R(id, 0)).collect())),
            &[Change {
                old: 0..0,
                new: 0..100,
            }],
        );
        // The Vec<Pick> grows by powers of two, while the presentation
        // tables warm to 12, 24, then 48. The next 33-row view must fit.
        for height in [120.0, 240.0, 250.0] {
            surface.layout(
                Rect::new(0.0, 0.0, 400.0, height),
                Scale(1.0),
                Duration::ZERO,
            );
        }
        let capacity = surface.view.rows.capacity();
        assert!(surface.shown.capacity() >= 48);
        assert!(
            capacity >= surface.shown.capacity(),
            "picks {capacity}, shown {}",
            surface.shown.capacity()
        );
        let layout = surface.layout(
            Rect::new(0.0, 0.0, 400.0, 330.0),
            Scale(1.0),
            Duration::ZERO,
        );
        assert_eq!(layout.visible_rows, 33);
        assert_eq!(surface.view.rows.capacity(), capacity);
    }
}
