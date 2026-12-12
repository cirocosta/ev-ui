//! A frame: `layout` brings the surface up to date for a viewport, `paint`
//! and `hit` read the rows it picked.
//!
//! `layout` absorbs the finished prepares, resolves the anchor to a scroll
//! position, picks the rows in view, prepares the missing ones inline
//! within the budget (heights that change move the scroll position through
//! the anchor, so the view is picked again), and schedules the pool for
//! the rows around the view. When nothing changed since the last frame it
//! returns the last answer without touching a row.
//!
//! Costs: `layout` O(1) when nothing changed; otherwise O(log m + v + w)
//! plus the inline prepares, with v rows in view and w rows in the
//! schedule window. `paint` and `hit` are O(v) and allocate nothing once
//! the frame's buffers are warm.

use std::sync::Arc;
use std::time::Duration;

use ev_draw::color::{Paint, PaletteIndex};
use ev_draw::frame::{Frame, Slot};
use ev_draw::geom::{Point, Rect, Scale, Size};
use ev_draw::instance::Instance;

use super::index::Cursor;
use super::schedule::WARM_PRIO;
use super::state::{Held, HeldBox, JobKey, Shown, Surface};
use super::{Prepare, PrepareCx, Row, RowList, ShownRow, SurfaceHit, SurfaceLayout};

/// Inline rounds per layout: each round can change heights, which can
/// bring other rows into view.
const MAX_ROUNDS: usize = 4;

/// The paint of a placeholder: a faint palette color, applied over the
/// background.
const PLACEHOLDER: Paint = Paint::Indexed {
    index: PaletteIndex(255),
    alpha: 40,
};

impl<L: RowList, P: Prepare<Row = L::Row>> Surface<L, P> {
    /// Lays out for a viewport: absorbs finished prepares, resolves the
    /// anchor to a scroll position, picks the rows in view, prepares
    /// missing rows in view inline while `budget` lasts, and schedules the
    /// pool for the rows around the view.
    ///
    /// this low-level call has no window to wake. when painting a visible
    /// surface, use [`Self::layout_in`] or call [`Self::request_progress`]
    /// after layout. polling `needs_frame` alone repeats unchanged frames
    /// during worker waits.
    pub fn layout(&mut self, viewport: Rect, scale: Scale, budget: Duration) -> SurfaceLayout {
        self.sync_layout_inputs(viewport, scale);
        #[cfg(feature = "perf")]
        {
            self.schedule_time = Duration::ZERO;
        }
        if self.viewport.is_empty() {
            return self.collapse();
        }
        if !self.dirty && (!self.reconsider_inline || budget.is_zero()) {
            self.sweep_step();
            self.free_spent();
            return self.last.clone();
        }
        let scroll = self.settle();
        let scroll = self.prepare_visible(scroll, budget);
        self.present();
        // the sweep judges chunks against the window of this layout: after a
        // snapshot that moved rows, the window of the last one is off by
        // as many rows as moved. it runs before the scheduler, so the chunks
        // it releases go to the pool in the scheduler's batch
        self.plan_sweep();
        self.sweep_step();
        #[cfg(feature = "perf")]
        let started = std::time::Instant::now();
        self.schedule(0);
        #[cfg(feature = "perf")]
        {
            self.schedule_time = started.elapsed();
        }
        self.warm_dirty = false;
        let (visible, placeholders, immediate) = self.frame_demand(!budget.is_zero());
        let awaiting_worker = !self.waiting.is_empty();
        #[allow(clippy::cast_possible_truncation)] // the lossy f32 values are documented
        let layout = SurfaceLayout {
            needs_frame: immediate || awaiting_worker,
            awaiting_worker,
            content_height: self.index.total() as f32,
            scroll: scroll as f32,
            rows_in_view: self.view.cursor.map_or(0..0, |c| c.index()..self.view.end),
            visible_rows: visible,
            placeholders,
        };
        self.dirty = immediate;
        self.last = layout.clone();
        layout
    }

    /// lay out a visible surface at the paint context's scale and arrange
    /// the next frame. draw it with [`Self::paint`] or custom paint code.
    /// a worker wait wakes this window even when [`crate::App::wake`]
    /// returns false.
    #[track_caller]
    pub fn layout_in(
        &mut self,
        cx: &mut crate::PaintCx<'_>,
        viewport: Rect,
        budget: Duration,
    ) -> SurfaceLayout {
        let layout = self.layout(viewport, cx.scale(), budget);
        self.request_progress(cx);
        layout
    }

    /// call on every visible paint after [`Self::layout`] or a successful
    /// [`Self::place_external`]. [`Self::layout_in`] and [`crate::SurfaceView`]
    /// handle this automatically. a new frame retires the previous wait,
    /// even when the layout is unchanged.
    ///
    /// outside a driver, service [`super::Pool::new`]'s wake callback or
    /// run the inline pool manually before laying out again.
    #[track_caller]
    pub fn request_progress(&self, cx: &mut crate::PaintCx<'_>) {
        if self.last.awaiting_worker {
            self.exchange.results.watch(&self.waiting, cx.frame_wake);
        } else if self.last.needs_frame {
            cx.request_frame();
        }
    }

    /// Hands the chunks a quiet frame's sweep released to the pool in the
    /// same frame: such a frame schedules nothing, so no other batch would
    /// carry them. Only spent chunks go this way; jobs and cancels wait for
    /// the scheduler, which reads their answers.
    fn free_spent(&mut self) {
        let batch = &self.batch;
        if !batch.spent.is_empty() && batch.jobs.is_empty() && batch.cancels.is_empty() {
            self.pool.apply(&mut self.batch);
        }
    }

    /// Stages a width change without replacing the last presented rows.
    /// Only the pool prepares the new width, so calling this for several
    /// surfaces does not multiply the frame's synchronous prepare budget.
    pub(crate) fn stage_reflow(&mut self, viewport: Rect, cx: &crate::PaintCx<'_>) -> (bool, bool) {
        self.sync_layout_inputs(viewport, cx.scale());
        let scroll = self.resolve_scroll();
        self.pick_view(scroll);
        self.dirty = true;
        self.schedule(0);
        let (_, _, immediate) = self.frame_demand(false);
        let waiting = !self.waiting.is_empty();
        if waiting {
            self.exchange.results.watch(&self.waiting, cx.frame_wake);
        } else if immediate {
            cx.frame_wake.wake();
        }
        (immediate || waiting, waiting)
    }

    /// Checks the live atlas as well as the staged rows. A worker result
    /// does not change readiness until the next staging pass absorbs it.
    pub(crate) fn reflow_ready(&self) -> bool {
        let mut ready = true;
        self.survey(|_, _| ready = false);
        ready
    }

    #[allow(clippy::cast_possible_truncation)] // same diagnostics as ordinary layout
    pub(crate) fn commit_reflow(&mut self) -> SurfaceLayout {
        let scroll = self.settle();
        self.pick_view(scroll);
        self.present();
        self.pool.apply(&mut self.batch);
        self.last = SurfaceLayout {
            needs_frame: false,
            awaiting_worker: false,
            content_height: self.index.total() as f32,
            scroll: scroll as f32,
            rows_in_view: self.view.cursor.map_or(0..0, |c| c.index()..self.view.end),
            visible_rows: u32::try_from(self.shown.len()).expect("visible row count"),
            // a failed worker can leave a staged row without a prior chunk.
            placeholders: if self.failed.is_empty() {
                0
            } else {
                self.shown_placeholders()
            },
        };
        self.last.clone()
    }

    /// Relocates a held presentation if the last mouse-up also moved its node.
    pub(crate) fn move_presentation(&mut self, rect: Rect) {
        let dx = rect.x - self.shown_view.x;
        let dy = rect.y - self.shown_view.y;
        if dx != 0.0 || dy != 0.0 {
            self.shown_view = self.shown_view.translate(dx, dy);
            for row in &mut self.shown {
                row.rect = row.rect.translate(dx, dy);
            }
        }
    }

    /// Clears an empty presentation without preparing or scheduling rows.
    /// The anchor and indexed chunks remain for the next visible layout.
    #[allow(clippy::cast_possible_truncation)] // the lossy f32 values are documented
    pub(crate) fn collapse(&mut self) -> SurfaceLayout {
        self.view.cursor = None;
        self.view.end = 0;
        let old = std::mem::take(&mut self.shown);
        self.retire_shown(old);
        self.shown_view = Rect::default();
        self.dirty = true;
        self.last = SurfaceLayout {
            needs_frame: false,
            awaiting_worker: false,
            content_height: self.index.total() as f32,
            scroll: self.resolve_scroll() as f32,
            rows_in_view: 0..0,
            visible_rows: 0,
            placeholders: 0,
        };
        self.last.clone()
    }

    /// Prepares the rows around the anchor for a viewport of `size` at
    /// `scale` without drawing: for a surface that is not shown (a tab in
    /// the background), so that showing it finds its chunks ready. The
    /// jobs run after every job of a surface that is shown. Call it
    /// whenever the surface might be stale; it costs O(1) when nothing
    /// changed since the last call, and otherwise the walk of a layout
    /// plus the installs of the results that arrived. The size and scale
    /// should be those the surface will be laid out with: a chunk is for
    /// one width and scale.
    pub fn warm(&mut self, size: Size, scale: Scale) {
        let viewport = Rect::new(self.viewport.x, self.viewport.y, size.w, size.h);
        self.sync_layout_inputs(viewport, scale);
        if !self.warm_dirty {
            return;
        }
        let scroll = self.settle();
        self.pick_view(scroll);
        self.schedule(WARM_PRIO);
        self.warm_dirty = false;
    }

    fn sync_layout_inputs(&mut self, viewport: Rect, scale: Scale) {
        self.external.invalidate_work();
        if viewport != self.viewport || scale != self.scale {
            self.viewport = viewport;
            self.scale = scale;
            self.touch();
        }
        let epoch = self.atlas_epoch();
        if epoch != self.epoch {
            // chunks of the old epoch draw no glyphs: look at every row again
            self.epoch = epoch;
            self.touch();
        }
        self.absorb();
    }

    /// Picks and prepares visible rows. A height change can reveal more rows.
    pub(super) fn prepare_visible(&mut self, mut scroll: f64, budget: Duration) -> f64 {
        let mut started = None;
        self.pick_view(scroll);
        for _ in 0..MAX_ROUNDS {
            if !self.inline_round(budget, &mut started) {
                break;
            }
            scroll = self.settle();
            self.pick_view(scroll);
        }
        if (scroll - self.prev_scroll).abs() > f64::EPSILON {
            self.moving_down = scroll > self.prev_scroll;
            self.prev_scroll = scroll;
        }
        scroll
    }

    /// Installs the results the pool finished. A result is good only for
    /// the row's current revision and the current width and scale.
    pub(super) fn absorb(&mut self) {
        let mut done = std::mem::take(&mut self.done);
        self.exchange.results.take(&mut done);
        if !done.is_empty() {
            self.touch();
        }
        let (width, scale) = self.keys();
        for result in done.drain(..) {
            let key = result.key;
            if let Some(out) = self.outstanding.remove(&key) {
                // the result is in: the parked row's slot is free again
                self.exchange.discard(&mut self.tokens, out.token);
            }
            let current = self.index.find_cursor(key.id).filter(|c| {
                self.index.row(c).data.rev == key.rev && key.width == width && key.scale == scale
            });
            match (current, result.prepared) {
                (Some(cursor), Some((height, held))) => {
                    self.stats.prepares_pool += 1;
                    self.install(&cursor, height, held);
                }
                (Some(_), None) => self.record_failure(key),
                (None, prepared) => {
                    self.stats.stale_results += 1;
                    if let Some((_, held)) = prepared {
                        self.batch.spent.push(held);
                    }
                }
            }
        }
        self.done = done;
    }

    /// Stores a prepared row: its height and its chunk.
    fn install(&mut self, cursor: &Cursor, height: f32, held: HeldBox) {
        self.external.index_changed();
        Self::retain(&mut self.stats, &held);
        let height = if height.is_finite() {
            height.max(0.0)
        } else {
            0.0
        };
        let entry = self.index.edit(cursor, Some(height), Some(true));
        if let Some(old) = entry.held.replace(held) {
            Self::forget(&mut self.stats, &old);
            self.batch.spent.push(old);
        }
        self.touch();
    }

    /// Finds the rows in view for `scroll`.
    pub(super) fn pick_view(&mut self, scroll: f64) {
        self.view.scroll = scroll;
        self.view.cursor = None;
        self.view.end = 0;
        let Some(first) = self.index.cursor_at(scroll) else {
            return;
        };
        let mut cursor = first;
        let top = self.index.top_of(&cursor);
        let bottom = scroll + f64::from(self.viewport.h);
        let mut y = top;
        let mut last;
        loop {
            y += f64::from(self.index.row(&cursor).height);
            last = cursor.index();
            if y >= bottom || !self.index.skip(&mut cursor) {
                break;
            }
        }
        self.view.top = top;
        self.view.end = last + 1;
        self.view.cursor = Some(first);
    }

    /// Prepares rows in view on the UI thread while the budget lasts: first
    /// those without any chunk, then those whose chunk cannot be drawn as
    /// it is (another width or scale, or glyphs of an old atlas epoch). A
    /// row whose revision rose keeps drawing its previous chunk, whose
    /// text is nearly right, while the pool prepares the new one. Returns
    /// true when it prepared any.
    pub(super) fn inline_round(
        &mut self,
        budget: Duration,
        started: &mut Option<Duration>,
    ) -> bool {
        if budget.is_zero() {
            return false;
        }
        let Some(first) = self.view.cursor else {
            return false;
        };
        let (width, scale) = self.keys();
        let epoch = self.atlas_epoch();
        let mut progressed = false;
        for blank in [true, false] {
            let mut cursor = first;
            while cursor.index() < self.view.end {
                let row = self.index.row(&cursor);
                if row.data.needs_inline(width, scale, epoch) && row.data.held.is_none() == blank {
                    if started.is_some_and(|start| (self.clock)().saturating_sub(start) >= budget) {
                        return progressed;
                    }
                    progressed |= self.prepare_inline(&cursor, started);
                }
                if !self.index.skip(&mut cursor) {
                    break;
                }
            }
        }
        progressed
    }

    /// Prepares the row at `cursor` now, unless a pool worker already
    /// builds the same key.
    fn prepare_inline(&mut self, cursor: &Cursor, started: &mut Option<Duration>) -> bool {
        let (width, scale) = self.keys();
        let above = if L::READS_ABOVE {
            self.index.above_of(cursor)
        } else {
            None
        };
        let Some(row) = self
            .rows
            .as_ref()
            .and_then(|r| r.get_at(cursor.index(), above))
        else {
            return false;
        };
        if !self.prepare.allow_inline(&row) {
            return false;
        }
        let key = JobKey {
            id: row.id(),
            // what the index holds says what the row was last known to
            // be; a row that reads more than it says would prepare for ever
            rev: self.index.row(cursor).data.rev,
            width,
            scale,
        };
        if self.failed.contains_key(&key) {
            return false;
        }
        if let Some(out) = self.outstanding.get(&key) {
            // a queued job gives way; a running one will deliver
            if !self.pool.cancel(out.handle) {
                return false;
            }
            self.exchange.discard(&mut self.tokens, out.token);
            self.outstanding.remove(&key);
            self.stats.jobs_dropped += 1;
        }
        // only start the budget once we own a row. otherwise a failed or
        // worker-owned row can starve the same eligible row on every frame.
        started.get_or_insert_with(|| (self.clock)());
        let mut cx = PrepareCx {
            builder: &mut self.builder,
            shaper: &*self.pool.shaper,
            atlas: &self.pool.atlas,
            arena: &self.pool.arena,
            scale: self.scale,
            width: self.viewport.w,
        };
        let Some(prepared) = cx.run(&*self.prepare, &row) else {
            self.record_failure(key);
            return false;
        };
        self.stats.prepares_inline += 1;
        let held = Held::wrap(prepared.chunk, key.rev, key.width, key.scale);
        self.install(cursor, prepared.height, held);
        true
    }

    fn record_failure(&mut self, key: JobKey) {
        self.stats.failed_prepares += 1;
        self.failed.insert(key, self.pass);
    }

    /// decide only after admission. external placement can expose a row
    /// outside the work window. a revision with a drawable chunk is always
    /// worker-only, even with a large inline budget.
    pub(super) fn frame_demand(&mut self, budget: bool) -> (u32, u32, bool) {
        let mut waiting = std::mem::take(&mut self.waiting);
        waiting.clear();
        let mut immediate = false;
        let mut reconsider_inline = false;
        let (visible, placeholders) = self.survey(|key, inline| {
            if immediate {
                return;
            }
            let Some(out) = self.outstanding.get(&key) else {
                immediate = true;
                return;
            };
            if inline
                && budget
                && self.exchange.allows_inline(out.token)
                && self.pool.can_cancel(out.handle)
            {
                immediate = true;
                return;
            }
            reconsider_inline |= inline && !budget;
            waiting.push(key);
        });
        if immediate {
            waiting.clear();
        }
        self.waiting = waiting;
        self.reconsider_inline = reconsider_inline;
        (visible, placeholders, immediate)
    }

    /// count visible rows and placeholders. report the exact keys that
    /// could change those rows, including whether inline work could help.
    fn survey(&self, mut missing: impl FnMut(JobKey, bool)) -> (u32, u32) {
        let (width, scale) = self.keys();
        let epoch = self.atlas_epoch();
        let (mut visible, mut placeholders) = (0, 0);
        let Some(mut cursor) = self.view.cursor else {
            return (0, 0);
        };
        while cursor.index() < self.view.end {
            let row = self.index.row(&cursor);
            visible += 1;
            placeholders += u32::from(row.data.held.is_none());
            if !row.data.ready(width, scale, epoch) {
                let key = JobKey {
                    id: row.id,
                    rev: row.data.rev,
                    width,
                    scale,
                };
                if !self.failed.contains_key(&key) {
                    missing(key, row.data.needs_inline(width, scale, epoch));
                }
            }
            if !self.index.skip(&mut cursor) {
                break;
            }
        }
        (visible, placeholders)
    }

    /// Hands the chunk references of the table `old` to the pool, except
    /// those the current table still holds, so that the last reference to
    /// a chunk is never dropped on the UI thread.
    fn retire_shown(&mut self, mut old: Vec<Shown>) {
        let mut from = 0;
        for shown in old.drain(..) {
            let Some(held) = shown.held else {
                continue;
            };
            // rows keep their order, so a chunk that stays is near where
            // the last one was found
            let (before, after) = self.shown.split_at(from.min(self.shown.len()));
            let kept = after
                .iter()
                .position(|s| s.held.as_ref().is_some_and(|h| Arc::ptr_eq(h, &held)))
                .map(|k| from + k)
                .or_else(|| {
                    before
                        .iter()
                        .position(|s| s.held.as_ref().is_some_and(|h| Arc::ptr_eq(h, &held)))
                });
            match kept {
                Some(k) => from = k + 1,
                None => self.batch.spent.push(held),
            }
        }
        self.shown_spare = old;
    }

    /// Records the rows in view as presented: their ids, indices,
    /// rectangles and chunks. Allocates nothing once the tables have grown
    /// to the rows in view.
    #[allow(clippy::cast_possible_truncation)] // positions relative to the view are small
    fn present(&mut self) {
        self.present_rows(false);
    }

    pub(super) fn present_external(&mut self) {
        self.present_rows(true);
    }

    pub(super) fn shown_placeholders(&self) -> u32 {
        let missing = self.shown.iter().filter(|row| row.held.is_none()).count();
        u32::try_from(missing).expect("visible row count")
    }

    #[allow(clippy::cast_possible_truncation)] // row-local positions
    fn present_rows(&mut self, external: bool) {
        let old = std::mem::replace(&mut self.shown, std::mem::take(&mut self.shown_spare));
        // the two tables take turns: the one that comes in has at least the
        // room the one that goes out had, so a frame with more rows in view
        // than any before it grows a table once and not once for each
        self.shown.reserve(old.capacity());
        self.shown_view = self.viewport;
        if let Some(mut cursor) = self.view.cursor {
            let viewport = self.viewport;
            let mut y = self.view.top - self.view.scroll;
            while cursor.index() < self.view.end {
                let row = self.index.row(&cursor);
                self.shown.push(Shown {
                    id: row.id,
                    index: cursor.index(),
                    rect: Rect::new(viewport.x, viewport.y + y as f32, viewport.w, row.height),
                    held: if external
                        && row
                            .data
                            .needs_inline(self.keys().0, self.keys().1, self.atlas_epoch())
                    {
                        None
                    } else {
                        row.data.held.clone()
                    },
                });
                y += f64::from(row.height);
                if !self.index.skip(&mut cursor) {
                    break;
                }
            }
        }
        self.retire_shown(old);
    }

    /// Appends the rows of the last layout to the frame, clipped to the
    /// viewport: one slot per row, `Frame::draw` per chunk, and a
    /// placeholder quad as a transient instance for rows without a chunk.
    /// It draws what that layout presented, whatever `set_rows` did since.
    pub fn paint(&self, frame: &mut Frame) {
        self.paint_clipped(frame, self.shown_view);
    }

    /// Paints the full-width layout through an additional window-space clip.
    pub fn paint_clipped(&self, frame: &mut Frame, clip: Rect) {
        self.paint_clipped_with(frame, clip, |_, _, chunk, frame, slot| {
            frame.draw(chunk, slot);
        });
    }

    pub(crate) fn paint_clipped_with(
        &self,
        frame: &mut Frame,
        clip: Rect,
        mut draw: impl FnMut(&Self, u64, &ev_draw::chunk::Chunk, &mut Frame, ev_draw::frame::SlotId),
    ) {
        let viewport = self.shown_view.intersect(clip);
        if viewport.is_empty() {
            return;
        }
        for row in &self.shown {
            let clip = row.rect.intersect(viewport);
            // an empty clip means "unclipped" to a slot: a row that shows
            // nothing gets none
            if clip.is_empty() {
                continue;
            }
            let slot = frame.slot(Slot::new(Point::new(row.rect.x, row.rect.y), clip, 1.0));
            if let Some(held) = &row.held {
                draw(self, row.id, &held.chunk, frame, slot);
            } else {
                let rect = Rect::new(0.0, 0.0, row.rect.w, row.rect.h);
                frame.mid(Instance::quad(rect, PLACEHOLDER).radius(4.0), slot);
            }
        }
    }

    /// What is under a window point: the row, the hit id from its chunk (if
    /// any), and the point in row-local coordinates.
    ///
    /// It answers from the rows the last `layout` presented, never from
    /// the live index: whatever `set_rows` did since, the point lands on
    /// the row the reader saw there, with the hit regions of the chunk
    /// that was drawn. `SurfaceHit::present` tells whether the row is
    /// still in the current snapshot.
    pub fn hit(&self, point: Point) -> Option<SurfaceHit> {
        if !self.shown_view.contains(point) {
            return None;
        }
        let row = self.shown.iter().find(|r| point.y < r.rect.y + r.rect.h)?;
        let local = Point::new(point.x - row.rect.x, point.y - row.rect.y);
        Some(SurfaceHit {
            index: row.index,
            id: row.id,
            present: self.index.find(row.id).is_some(),
            hit: row.held.as_ref().and_then(|h| h.chunk.hit(local)),
            local,
        })
    }

    /// whether a hit's presented chunk has the current row's revision.
    /// call while consuming the hit, before another `layout` replaces the
    /// presented table. `SurfaceHit::present` still means id membership;
    /// this also rejects placeholders and retained chunks of an old revision.
    /// costs a binary search over presented rows and one indexed id lookup.
    pub fn hit_is_current(&self, hit: &SurfaceHit) -> bool {
        if !hit.present {
            return false;
        }
        let Ok(at) = self.shown.binary_search_by_key(&hit.index, |row| row.index) else {
            return false;
        };
        let shown = &self.shown[at];
        if shown.id != hit.id {
            return false;
        }
        let Some(held) = &shown.held else {
            return false;
        };
        self.index
            .find_cursor(hit.id)
            .is_some_and(|cursor| held.rev == self.index.row(&cursor).data.rev)
    }

    /// The rows the last layout presented, in order, with the chunks they
    /// drew: for the layout dump and the guides. Call it only when one is
    /// wanted; it costs O(rows in view).
    pub fn shown_rows(&self) -> impl Iterator<Item = ShownRow<'_>> {
        self.shown.iter().map(|s| ShownRow {
            id: s.id,
            index: s.index,
            rect: s.rect,
            chunk: s.held.as_ref().map(|h| &h.chunk),
            #[cfg(feature = "perf")]
            prepared_revision: s.held.as_ref().map(|h| h.rev),
            #[cfg(any(feature = "probe", feature = "perf"))]
            prepared_width: s.held.as_ref().map(|h| f32::from_bits(h.width)),
        })
    }

    /// The viewport of the last layout, in window coordinates.
    pub fn shown_viewport(&self) -> Rect {
        self.shown_view
    }

    /// The row at `index` of the current snapshot.
    pub fn row_at(&self, index: usize) -> Option<L::Row> {
        self.rows.as_ref()?.get(index)
    }

    /// The window rectangle a row was last presented at (it may reach
    /// outside the viewport), if the last layout showed it. Unlike
    /// [`Surface::row_rect`] it does not follow the scroll or the
    /// snapshot since.
    pub fn presented_rect(&self, id: u64) -> Option<Rect> {
        self.shown.iter().find(|r| r.id == id).map(|r| r.rect)
    }
}
