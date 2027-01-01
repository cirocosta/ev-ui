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
//! ordinary rows share a linear walk. the index skips zero-height runs
//! and locates dense samples. see the module contract for per-pass limits.

use std::sync::Arc;
use std::time::Duration;

use ev_draw::color::{Paint, PaletteIndex};
use ev_draw::frame::{Frame, Slot};
use ev_draw::geom::{Point, Rect, Scale, Size};
use ev_draw::instance::Instance;

use super::index::Cursor;
use super::schedule::{ADOPT_RESULTS, JOBS, WARM_PRIO};
use super::state::{Held, HeldBox, JobKey, Pick, Sampled, Shown, Surface};
use super::{Prepare, PrepareCx, RowList, ShownRow, SurfaceHit, SurfaceLayout};

/// Inline rounds per layout: each round can change heights, which can
/// bring other rows into view.
const MAX_ROUNDS: usize = 4;

/// the ordinary walk preserves even fractional rows. denser views seek
/// by pixel center, bounded by the physical height of the viewport.
const WALK_ROWS: usize = 512;

#[allow(clippy::cast_possible_truncation)] // window-local coordinate, as in the frame
fn window_y(origin: f32, top: f64, scroll: f64) -> f32 {
    origin + (top - scroll) as f32
}

fn sample_scale(scale: Scale) -> f64 {
    if scale.0.is_finite() && scale.0 > 0.0 {
        f64::from(scale.0)
    } else {
        1.0
    }
}

/// The tables take turns. Grow geometrically only for a genuinely larger
/// selection; matching the other table must not double the incoming one.
/// Otherwise unequal capacities can chase each other without bound.
fn reserve_presentation(table: &mut Vec<Shown>, previous: usize, rows: usize) {
    debug_assert!(table.is_empty());
    let high_water = previous.max(table.capacity());
    let capacity = if rows > high_water {
        rows.max(high_water.saturating_mul(2)).max(4)
    } else {
        high_water
    };
    table.reserve_exact(capacity);
}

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
        let (scroll, claimed) = self.prepare_visible(scroll, budget);
        self.present();
        // the sweep judges chunks against the window of this layout: after a
        // snapshot that moved rows, the window of the last one is off by
        // as many rows as moved. it runs before the scheduler, so the chunks
        // it releases go to the pool in the scheduler's batch
        let retained = self.plan_sweep();
        self.sweep_step();
        #[cfg(feature = "perf")]
        let started = std::time::Instant::now();
        self.schedule(0, retained);
        #[cfg(feature = "perf")]
        {
            self.schedule_time = started.elapsed();
        }
        let (visible, placeholders, immediate) = self.frame_demand(claimed);
        let awaiting_worker = !self.waiting.is_empty();
        #[allow(clippy::cast_possible_truncation)] // the lossy f32 values are documented
        let layout = SurfaceLayout {
            needs_frame: immediate || awaiting_worker,
            awaiting_worker,
            content_height: self.index.total() as f32,
            scroll: scroll as f32,
            rows_in_view: self.view.range(),
            visible_rows: visible,
            placeholders,
        };
        self.dirty = immediate;
        self.reconsider_inline = budget.is_zero() && awaiting_worker;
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
        self.note_worker_progress(cx);
        if self.last.awaiting_worker {
            self.exchange.results.watch(&self.waiting, cx.frame_wake);
        } else if self.last.needs_frame {
            cx.request_frame();
        }
    }

    pub(crate) fn note_worker_progress(&self, cx: &mut crate::PaintCx<'_>) {
        // a staged reflow still draws the old rows until commit picks the new ones.
        if let Some(wait) = &self.adopted
            && self.view.staged_index.is_none()
            && cx.frame_wake.follows(wait)
        {
            *cx.row_progress = true;
        }
    }

    /// Hands the chunks a quiet frame's sweep released to the pool in the
    /// same frame: such a frame schedules nothing, so no other batch would
    /// carry them. Only spent chunks go this way; jobs and cancels wait for
    /// the scheduler, which reads their answers.
    fn free_spent(&mut self) {
        let batch = &self.batch;
        if !batch.spent.is_empty() && batch.jobs.is_empty() && batch.withdrawals.is_empty() {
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
        self.view.staged_index = Some(self.external.index_revision());
        self.dirty = true;
        self.schedule(0, self.retained_rows());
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
        if self.view.staged_index != Some(self.external.index_revision()) {
            return false;
        }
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
            needs_frame: !self.waiting.is_empty() || self.has_local_work(),
            awaiting_worker: !self.waiting.is_empty(),
            content_height: self.index.total() as f32,
            scroll: scroll as f32,
            rows_in_view: self.view.range(),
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

    /// relocate the published layout without disturbing a staged reflow.
    pub(crate) fn move_presentation(&mut self, rect: Rect, scale: Scale) -> Option<(u32, u32)> {
        let dx = rect.x - self.shown_view.x;
        let dy = rect.y - self.shown_view.y;
        self.shown_view.x = rect.x;
        self.shown_view.y = rect.y;
        if let Some(mut sample) = self.sampled
            && (dy != 0.0 || sample.grid != scale)
        {
            sample.grid = scale;
            if sample.revision == self.external.index_revision() {
                sample.fill_gaps = false;
                self.resample_held(&mut sample, dx);
                self.sampled = Some(sample);
                self.dirty = true;
                // shutdown uses these counts even if a later warm pass
                // removes every indexed reference to the shown chunks.
                self.last.visible_rows =
                    u32::try_from(self.shown.len()).expect("visible row count");
                self.last.placeholders = self.shown_placeholders();
                return Some((self.last.visible_rows, self.last.placeholders));
            }
            sample.fill_gaps = true;
            self.sampled = Some(sample);
        }
        if dx != 0.0 || dy != 0.0 {
            self.dirty = true;
            for row in &mut self.shown {
                row.rect.x += dx;
                row.rect.y = rect.y + row.local_y;
            }
        }
        None
    }

    /// a held sample can miss every pixel after a scale or origin change.
    /// reuse the chunks the reader saw. a newly exposed row may only use
    /// a retained chunk for the published layout, never the staged width.
    fn resample_held(&mut self, sample: &mut Sampled, dx: f32) {
        let first = self
            .shown
            .first()
            .expect("a sampled view has a leading row");
        let cursor = self.index.cursor(first.index);
        let (x, width) = (first.rect.x + dx, first.rect.w);
        let epoch = self.atlas_epoch();
        let mut old = self.shown.iter().peekable();
        let mut shown = std::mem::take(&mut self.shown_spare);
        self.sample_rows(
            self.shown_view,
            sample.grid,
            sample.scroll,
            cursor,
            |pick| {
                let index = pick.cursor.index();
                let row = self.index.row(&pick.cursor);
                while old.peek().is_some_and(|prior| prior.index < index) {
                    old.next();
                }
                let held = if let Some(prior) = old.next_if(|prior| prior.index == index) {
                    prior.held.clone()
                } else if row
                    .data
                    .ready(width.to_bits(), sample.scale.0.to_bits(), epoch)
                {
                    row.data.held.clone()
                } else {
                    // no displayed row can authorize a click in this gap.
                    sample.fill_gaps = true;
                    return;
                };
                let local_y = window_y(0.0, pick.top, sample.scroll);
                shown.push(Shown {
                    id: row.id,
                    index,
                    rect: Rect::new(x, self.shown_view.y + local_y, width, row.height),
                    local_y,
                    held,
                });
            },
        );
        let old = std::mem::replace(&mut self.shown, shown);
        self.retire_shown(old);
        self.free_spent();
    }

    /// Clears an empty presentation without preparing or scheduling rows.
    /// The anchor and indexed chunks remain for the next visible layout.
    #[allow(clippy::cast_possible_truncation)] // the lossy f32 values are documented
    pub(crate) fn collapse(&mut self) -> SurfaceLayout {
        self.view.clear();
        self.measurement_window = 0..0;
        self.limit_to_window = false;
        self.failed.clear();
        self.sampled = None;
        self.waiting.clear();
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
    /// one width and scale. use [`Self::needs_warm_pass`] after each call
    /// to keep warming a burst across bounded passes.
    pub fn warm(&mut self, size: Size, scale: Scale) {
        let viewport = Rect::new(self.viewport.x, self.viewport.y, size.w, size.h);
        self.sync_layout_inputs(viewport, scale);
        if !self.warm_dirty {
            return;
        }
        let scroll = self.settle();
        self.pick_view(scroll);
        self.schedule(WARM_PRIO, self.retained_rows());
        // the next visible layout must restore foreground priorities.
        self.dirty = true;
    }

    /// whether another [`Self::warm`] pass can make progress now. schedule
    /// it on a later turn while true. when false, wait for a pool wake or
    /// changed inputs. a worker may still own unfinished rows.
    ///
    /// the pool wakes on the first result in an empty queue. this stays
    /// true while results from the same burst remain buffered.
    pub fn needs_warm_pass(&self) -> bool {
        self.warm_dirty || self.exchange.results.pending()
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
    pub(super) fn prepare_visible(&mut self, mut scroll: f64, budget: Duration) -> (f64, bool) {
        let mut started = None;
        let mut attempts = WALK_ROWS;
        self.pick_view(scroll);
        for _ in 0..MAX_ROUNDS {
            if !self.inline_round(budget, &mut started, &mut attempts) {
                break;
            }
            scroll = self.settle();
            self.pick_view(scroll);
        }
        if (scroll - self.prev_scroll).abs() > f64::EPSILON {
            self.moving_down = scroll > self.prev_scroll;
            self.prev_scroll = scroll;
        }
        // a full walk can find only worker-owned blanks. another pass
        // cannot reach a lower-priority stale chunk until a worker finishes.
        (scroll, started.is_some())
    }

    /// a retained receipt needs another pass even when all rows in
    /// view are ready and no more worker wakes are coming.
    pub(super) fn has_local_work(&self) -> bool {
        self.replan || self.exchange.results.pending()
    }

    /// Installs the results the pool finished. A result is good only for
    /// the row's current revision and the current width and scale.
    pub(super) fn absorb(&mut self) {
        let early = std::mem::take(&mut self.adopted_early);
        self.adopt_results(ADOPT_RESULTS - early);
    }

    /// installs what is ready before a change replaces its rows. the next
    /// pass takes that much less, so a frame keeps its limit.
    pub(super) fn absorb_early(&mut self) {
        self.adopted_early += self.adopt_results(ADOPT_RESULTS - self.adopted_early);
    }

    fn adopt_results(&mut self, limit: usize) -> usize {
        let mut done = std::mem::take(&mut self.done);
        let mut wait = self.exchange.results.take(&mut done, limit);
        let count = done.len();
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
                    if result.watched
                        && let Some(receipt) = wait.take()
                    {
                        self.adopted = Some(receipt);
                    }
                    self.install(&cursor, height, held);
                }
                (Some(cursor), None) => self.record_failure(&cursor, key),
                (None, prepared) => {
                    self.stats.stale_results += 1;
                    if let Some((_, held)) = prepared {
                        self.batch.spent.push(held);
                    }
                }
            }
        }
        self.done = done;
        count
    }

    /// Stores a prepared row: its height and its chunk.
    fn install(&mut self, cursor: &Cursor, height: f32, held: HeldBox) {
        let height = if height.is_finite() {
            height.max(0.0)
        } else {
            0.0
        };
        let same_height =
            self.sampled.is_some() && self.index.row(cursor).height.to_bits() == height.to_bits();
        let i = cursor.index();
        self.advance_index_revision(same_height, i..i + 1);
        let entry = self.index.edit_measured(
            cursor,
            Some(height),
            Some(height > 0.0),
            (held.width, held.scale),
        );
        if let Some(old) = entry.held.take() {
            Self::forget(&mut self.stats, &old);
            self.batch.spent.push(old);
        }
        if height > 0.0 {
            Self::retain(&mut self.stats, &held);
            entry.held = Some(held);
        } else {
            // the measurement alone keeps an invisible row settled.
            self.batch.spent.push(held);
        }
        self.touch();
    }

    /// at an exact boundary include the preceding zero estimates.
    fn measurement_start(&self, mut first: Cursor, top: f64, scroll: f64) -> usize {
        if top < scroll {
            first.index()
        } else if self.index.previous_positive(&mut first) {
            first.index() + 1
        } else {
            0
        }
    }

    /// a snapped line exposes less than a device pixel. seek directly
    /// into the index, even when a stale hint used to cover the whole
    /// span and a worker has since grown rows beyond the page.
    pub(super) fn measure_line(&mut self, offset: f64) {
        let total = self.index.total();
        let scroll = offset.max(0.0);
        self.view.scroll = scroll.min(total);
        if scroll > total {
            // adoption shrank a provisional tail out of the page.
            return;
        }
        let start = if scroll > 0.0
            && let Some(first) = self.index.cursor_at(scroll.min(total.next_down()))
        {
            self.measurement_start(first, self.index.top_of(&first), scroll)
        } else {
            0
        };
        let limit = scroll + 1.0 / sample_scale(self.scale);
        let end = if limit >= total {
            self.index.len()
        } else {
            self.index.row_at(limit.next_down()).map_or(0, |at| at + 1)
        };
        self.view.measure = start..end;
    }

    /// pick positive spans once. a skipped interval can include estimates
    /// at either edge or even the whole list when its total is zero.
    pub(super) fn pick_view(&mut self, scroll: f64) {
        self.view.clear();
        self.view.scroll = scroll;
        if self.viewport.is_empty() {
            return;
        }
        let total = self.index.total();
        let bottom = (scroll + f64::from(self.viewport.h)).min(total);
        if bottom <= scroll {
            self.measure_line(scroll);
            return;
        }
        let Some(first) = self.index.cursor_at(scroll) else {
            return;
        };
        let (mut prefix, mut within) = self.index.top_parts(&first);
        let mut row_top = self.index.row_tops();
        let top = row_top(&first, prefix, within);
        let mut current = top;
        let mut cursor = first;
        loop {
            self.view.rows.push(Pick {
                cursor,
                top: current,
            });
            if !self
                .index
                .next_positive_top(&mut cursor, &mut prefix, &mut within)
            {
                break;
            }
            current = row_top(&cursor, prefix, within);
            if current >= bottom {
                break;
            }
            if self.view.rows.len() == WALK_ROWS {
                self.view.sampled = true;
                let mut rows = std::mem::take(&mut self.view.rows);
                rows.clear();
                self.sample_rows(self.viewport, self.scale, scroll, first, |pick| {
                    rows.push(pick);
                });
                self.view.rows = rows;
                break;
            }
        }

        // a logical page snaps both clip edges to device pixels. an
        // offset introduced by that rounding must not hide estimates
        // at the same edge. keep the original coordinates for drawing.
        let edge = |y| (window_y(self.viewport.y, y, scroll) * self.scale.0).round();
        let snapped = self.external_anchor
            && self.scale.0 > 0.0
            && edge(scroll).is_finite()
            && edge(bottom).is_finite();
        let mut span = self.view.range();
        if snapped && edge(0.0) >= edge(scroll) {
            span.start = 0;
        } else if span.start > 0 {
            span.start = self.measurement_start(first, top, scroll);
        }
        if bottom >= total || (snapped && edge(total) <= edge(bottom)) {
            // row and chunk sums can round differently. at the content
            // end even a positive row can round away before a zero run.
            span.end = self.index.len();
        } else if let Some(last) = self.view.rows.last() {
            let mut after = last.cursor;
            if last.top + f64::from(self.index.row(&after).height) <= bottom {
                span.end = if self.index.next_positive(&mut after) {
                    after.index()
                } else {
                    self.index.len()
                };
            }
        }
        if span.len() > self.view.rows.len() {
            self.view.measure = span;
        }
    }

    /// preserve both partially visible edge rows. interior seeks pick
    /// the row covering each device pixel center without altering its
    /// actual position. skip repeated samples inside a tall row.
    #[allow(clippy::cast_possible_truncation)] // sample at a window-space point
    fn sample_rows(
        &self,
        viewport: Rect,
        scale: Scale,
        scroll: f64,
        first: Cursor,
        mut emit: impl FnMut(Pick),
    ) {
        let mut last = Pick {
            cursor: first,
            top: self.index.top_of(&first),
        };
        emit(last);
        let bottom = (scroll + f64::from(viewport.h)).min(self.index.total());
        // cap the sampling grid at the renderer's longest texture side.
        let scale = sample_scale(scale);
        let scale = scale.min(f64::from(ev_draw::image::MAX_SIDE) / f64::from(viewport.h));
        // a center just below an edge in f64 can round onto it in f32.
        let first_center = |y: f32| {
            let pixel = (f64::from(y) * scale - 0.5).ceil() + 0.5;
            if ((pixel - 1.0) / scale) as f32 >= y {
                pixel - 1.0
            } else {
                pixel
            }
        };
        let mut pixel = first_center(viewport.y);
        for _ in 0..ev_draw::image::MAX_SIDE {
            // only seek when we would skip a center. adding the height
            // after the chunk prefix can round past the next row's top.
            let end = last.top + f64::from(self.index.row(&last.cursor).height);
            if first_center(window_y(viewport.y, end, scroll)) > pixel {
                let mut after = last.cursor;
                if !self.index.next_positive(&mut after) {
                    break;
                }
                let next = self.index.top_of(&after);
                pixel = pixel.max(first_center(window_y(viewport.y, next, scroll)));
            }
            let center = (pixel / scale) as f32;
            if center >= viewport.y + viewport.h
                || center > window_y(viewport.y, bottom, scroll)
                || !pixel.is_finite()
                || pixel + 1.0 <= pixel
            {
                break;
            }
            if center >= viewport.y
                && let Some(pick) =
                    self.sample_pick(viewport.y, scroll, center, last.cursor.index())
            {
                emit(pick);
                last = pick;
            }
            pixel += 1.0;
        }
        if let Some(cursor) = self.index.cursor_at(bottom.next_down())
            && last.cursor.index() < cursor.index()
        {
            let top = self.index.top_of(&cursor);
            emit(Pick { cursor, top });
        }
    }

    /// projected tops are monotone even when thousands of positive rows
    /// collapse to one point. the bottom rounds separately when adding
    /// the height to a projected top, so check the actual half-open span.
    fn sample_pick(&self, origin: f32, scroll: f64, y: f32, after: usize) -> Option<Pick> {
        let (mut cursor, mut top) = self
            .index
            .last_start(|top| window_y(origin, top, scroll) <= y)?;
        // several rows after the leading row can round to local zero.
        // stop at the last emitted index to exclude clipped predecessors.
        while cursor.index() > after {
            let start = window_y(origin, top, scroll);
            if y < start + self.index.row(&cursor).height {
                return Some(Pick { cursor, top });
            }
            // an earlier row's indexed top and end share the same
            // partial chunk. each adds at most one sibling per level,
            // rounding by half a step at most. allow two more steps
            // for adding the row height and subtracting the scroll.
            let depth = self.index.chunk_count().next_power_of_two().ilog2();
            let indexed = f64::from(depth + 2) * (top.next_up() - top);
            let spacing = |v: f32| f64::from(v.next_up() - v);
            let local = window_y(0.0, top, scroll);
            let margin = indexed + spacing(local.abs()) + spacing(start.abs().max(origin.abs()));
            if f64::from(y) - f64::from(start) > margin {
                return None;
            }
            // the next candidate must cover y at this start. another
            // miss therefore skips the whole group at this projected
            // top and moves to a distinct earlier one in the margin.
            if !self.index.previous_reaching(&mut cursor, start, y) {
                return None;
            }
            top = self.index.top_of(&cursor);
        }
        None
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
        attempts: &mut usize,
    ) -> bool {
        if budget.is_zero() {
            return false;
        }
        let (width, scale) = self.keys();
        let epoch = self.atlas_epoch();
        if self.ready_span.covers(
            &self.view,
            self.external.index_revision(),
            (width, scale, epoch),
        ) {
            return false;
        }
        let mut progressed = false;
        // if every row can draw, the blank pass leaves nothing to revisit.
        let mut needed = false;
        for blank in [true, false] {
            for i in 0..self.view.rows.len() {
                let cursor = self.view.rows[i].cursor;
                if self.limit_to_window
                    && self.measurement_key == (width, scale)
                    && !self.measurement_window.contains(&cursor.index())
                {
                    continue;
                }
                let row = self.index.row(&cursor);
                if !row.data.needs_inline(width, scale, epoch) {
                    continue;
                }
                needed = true;
                if row.data.held.is_none() == blank {
                    let key = JobKey {
                        id: row.id,
                        rev: row.data.rev,
                        width,
                        scale,
                    };
                    if self.failed_key(&cursor, key) {
                        continue;
                    }
                    if *attempts == 0
                        || started
                            .is_some_and(|start| (self.clock)().saturating_sub(start) >= budget)
                    {
                        return progressed;
                    }
                    *attempts -= 1;
                    progressed |= self.prepare_inline(&cursor, key, started);
                }
            }
            if !needed {
                break;
            }
        }
        progressed
    }

    /// Prepares the row at `cursor` now, unless a pool worker already
    /// builds the same key.
    fn prepare_inline(
        &mut self,
        cursor: &Cursor,
        key: JobKey,
        started: &mut Option<Duration>,
    ) -> bool {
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
            self.record_failure(cursor, key);
            return false;
        };
        self.stats.prepares_inline += 1;
        let held = Held::wrap(prepared.chunk, key.rev, key.width, key.scale);
        self.install(cursor, prepared.height, held);
        true
    }

    fn failed_key(&self, cursor: &Cursor, key: JobKey) -> bool {
        self.failed.contains_key(&key)
            || (self.measurement_key == (key.width, key.scale)
                && self
                    .index
                    .failed_in(cursor, &self.measurement_window, self.measurement_key))
    }

    fn record_failure(&mut self, cursor: &Cursor, key: JobKey) {
        // keep the old geometry but let the measurement cursor advance.
        self.index.mark_failed(cursor, (key.width, key.scale));
        self.stats.failed_prepares += 1;
        self.failed.insert(key, self.pass);
    }

    /// decide only after admission. external placement can expose a row
    /// outside the work window. a revision with a drawable chunk is always
    /// worker-only, even with a large inline budget.
    pub(super) fn frame_demand(&mut self, claimed: bool) -> (u32, u32, bool) {
        // the scheduler already recorded any skipped estimates to watch.
        let mut waiting = std::mem::take(&mut self.waiting);
        let mut immediate = self.has_local_work();
        let mut unadmitted = false;
        let (visible, placeholders) = self.survey(|key, inline| {
            if immediate {
                return;
            }
            let Some(out) = self.outstanding.get(&key) else {
                unadmitted = true;
                return;
            };
            if inline
                && claimed
                && self.exchange.allows_inline(out.token)
                && self.pool.can_cancel(out.handle)
            {
                immediate = true;
                return;
            }
            waiting.push(key);
        });
        // a full batch must make room first. a placement exposing a row
        // outside a smaller work window can schedule it next frame.
        immediate |= unadmitted && waiting.len() < JOBS;
        if immediate {
            waiting.clear();
        }
        self.waiting = waiting;
        (visible, placeholders, immediate)
    }

    /// count visible rows and placeholders. report the exact keys that
    /// could change those rows, including whether inline work could help.
    fn survey(&self, mut missing: impl FnMut(JobKey, bool)) -> (u32, u32) {
        let (width, scale) = self.keys();
        let epoch = self.atlas_epoch();
        if self.ready_span.covers(
            &self.view,
            self.external.index_revision(),
            (width, scale, epoch),
        ) {
            return (
                u32::try_from(self.view.rows.len()).expect("visible row count"),
                0,
            );
        }
        let (mut visible, mut placeholders) = (0, 0);
        for pick in &self.view.rows {
            let row = self.index.row(&pick.cursor);
            visible += 1;
            placeholders += u32::from(row.data.held.is_none());
            if !row.data.ready(width, scale, epoch) {
                let key = JobKey {
                    id: row.id,
                    rev: row.data.rev,
                    width,
                    scale,
                };
                if !self.failed_key(&pick.cursor, key) {
                    missing(key, row.data.needs_inline(width, scale, epoch));
                }
            }
        }
        (visible, placeholders)
    }

    /// hand references to workers unless the current table or the index
    /// still owns the chunk. a fractional move can replace every sample
    /// with no other work to drain the pool's retirement queue.
    fn retire_shown(&mut self, mut old: Vec<Shown>) {
        let mut from = 0;
        for shown in old.drain(..) {
            let Some(held) = shown.held else {
                continue;
            };
            // both tables are ordered. only seek for disappearing chunks.
            while from < self.shown.len() && self.shown[from].index < shown.index {
                from += 1;
            }
            let same = |h: &HeldBox| Arc::ptr_eq(h, &held);
            if self
                .shown
                .get(from)
                .is_some_and(|row| row.index == shown.index && row.held.as_ref().is_some_and(same))
            {
                continue;
            }
            let indexed = self
                .index
                .get(shown.index)
                .filter(|row| row.id == shown.id)
                .or_else(|| {
                    self.index
                        .find_cursor(shown.id)
                        .map(|at| self.index.row(&at))
                });
            if !indexed
                .and_then(|row| row.data.held.as_ref())
                .is_some_and(same)
            {
                self.batch.spent.push(held);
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
        let mut old = std::mem::replace(&mut self.shown, std::mem::take(&mut self.shown_spare));
        reserve_presentation(&mut self.shown, old.capacity(), self.view.rows.len());
        // The presentation tables already paid for this density. Let the
        // pick table share their high-water mark, so a later selection
        // within it need not grow during scroll.
        if self.shown.capacity() > self.view.rows.capacity() {
            self.view
                .rows
                .reserve_exact(self.shown.capacity() - self.view.rows.len());
        }
        self.shown_view = self.viewport;
        self.sampled = self.view.sampled.then(|| Sampled {
            revision: self.external.index_revision(),
            scroll: self.view.scroll,
            scale: self.scale,
            grid: self.scale,
            fill_gaps: false,
        });
        let viewport = self.viewport;
        // both tables are ordered. move matching references across frames
        // and leave replaced or disappearing chunks for retire_shown.
        let mut from = 0;
        for pick in &self.view.rows {
            let row = self.index.row(&pick.cursor);
            let index = pick.cursor.index();
            while from < old.len() && old[from].index < index {
                from += 1;
            }
            let local_y = window_y(0.0, pick.top, self.view.scroll);
            self.shown.push(Shown {
                id: row.id,
                index,
                rect: Rect::new(viewport.x, viewport.y + local_y, viewport.w, row.height),
                local_y,
                held: if external
                    && row
                        .data
                        .needs_inline(self.keys().0, self.keys().1, self.atlas_epoch())
                {
                    None
                } else if let Some(prior) = old.get_mut(from)
                    && prior.index == index
                    && let (Some(before), Some(now)) = (&prior.held, &row.data.held)
                    && Arc::ptr_eq(before, now)
                {
                    prior.held.take()
                } else {
                    row.data.held.clone()
                },
            });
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
        self.paint_clipped_with(frame, clip, true, |_, _, chunk, frame, slot| {
            frame.draw(chunk, slot);
        });
    }

    pub(crate) fn paint_clipped_with(
        &self,
        frame: &mut Frame,
        clip: Rect,
        reserve_batch: bool,
        mut draw: impl FnMut(&Self, u64, &ev_draw::chunk::Chunk, &mut Frame, ev_draw::frame::SlotId),
    ) {
        let viewport = self.shown_view.intersect(clip);
        if viewport.is_empty() {
            return;
        }
        // after a move the old index or a published chunk may be gone.
        // paint the gaps between held rows without inventing hit targets.
        if self.sampled.is_some_and(|s| s.fill_gaps) {
            let mut y = viewport.y;
            for row in &self.shown {
                let gap = Rect::new(viewport.x, y, viewport.w, row.rect.y - y).intersect(viewport);
                if !gap.is_empty() {
                    let slot = frame.slot(Slot::new(Point::default(), gap, 1.0));
                    frame.mid(Instance::quad(gap, PLACEHOLDER), slot);
                }
                y = y.max(row.rect.y + row.rect.h);
            }
        }
        // On the ordinary full-viewport path every held chunk is drawn.
        // A partial clip or a custom draw can emit much less; keep its
        // existing incremental growth rather than reserving unseen data
        // or repeatedly scanning a large clipped presentation.
        if reserve_batch && (clip == self.shown_view || viewport == self.shown_view) {
            frame.reserve_row_batch(
                self.shown.len(),
                self.shown
                    .iter()
                    .filter(|row| !row.rect.intersect(viewport).is_empty())
                    .map(|row| row.held.as_ref().map(|held| &held.chunk)),
            );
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

    /// a fractional input can land between device pixel centers. resolve
    /// its original row only while the exact presentation is still live.
    /// after a model change a gap cannot borrow a neighboring row's hit.
    fn sampled_row(&self, pick: Pick) -> Option<Shown> {
        let sample = self.sampled.as_ref()?;
        let first = self.shown.first()?;
        if sample.revision != self.external.index_revision() || pick.cursor.index() < first.index {
            return None;
        }
        let row = self.index.row(&pick.cursor);
        if row.hidden || row.height <= 0.0 {
            return None;
        }
        // even an unprepared estimate has geometry. the displayed rows
        // give its full width, which can extend beyond the viewport clip.
        let first = first.rect;
        let local_y = window_y(0.0, pick.top, sample.scroll);
        let rect = Rect::new(first.x, self.shown_view.y + local_y, first.w, row.height);
        // a prepared chunk that covered no sample cannot authorize an
        // action. only the immutable presented table carries that proof.
        (!rect.intersect(self.shown_view).is_empty()).then_some(Shown {
            id: row.id,
            index: pick.cursor.index(),
            rect,
            local_y,
            held: None,
        })
    }

    /// What is under a window point: the row, the hit id from its chunk (if
    /// any), and the point in row-local coordinates.
    ///
    /// a point on a drawn row keeps the hit regions of the chunk the
    /// reader saw, even after `set_rows`. subpixel gaps in a sampled
    /// presentation resolve only against its unchanged index and
    /// report a row position with no action id.
    /// `SurfaceHit::present` reports membership in the current snapshot.
    pub fn hit(&self, point: Point) -> Option<SurfaceHit> {
        self.resolve_hit(point, self.sampled.as_ref())
    }

    /// a row click needs a displayed row, even when that row has no
    /// matching hit region or has since left the current snapshot.
    pub(crate) fn shown_hit(&self, point: Point) -> Option<SurfaceHit> {
        self.resolve_hit(point, None)
    }

    fn resolve_hit(&self, point: Point, sample: Option<&Sampled>) -> Option<SurfaceHit> {
        if !self.shown_view.contains(point) {
            return None;
        }
        let sampled;
        // at a rounded overlap the last painted row wins, as in sample_pick.
        let row = if let Some(row) = self.shown.iter().rfind(|r| r.rect.contains(point)) {
            row
        } else {
            let sample = sample?;
            let pick = self.sample_pick(
                self.shown_view.y,
                sample.scroll,
                point.y,
                self.shown.first()?.index,
            )?;
            sampled = self.sampled_row(pick)?;
            sampled.rect.contains(point).then_some(&sampled)?
        };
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
    /// outside the viewport). includes logical subpixel positions
    /// while the underlying geometry is unchanged. use
    /// [`Surface::hit_is_current`] to check for a presented chunk.
    pub fn presented_rect(&self, id: u64) -> Option<Rect> {
        self.shown
            .iter()
            .find(|r| r.id == id)
            .map(|r| r.rect)
            .or_else(|| {
                self.sampled.as_ref()?;
                let cursor = self.index.find_cursor(id)?;
                let top = self.index.top_of(&cursor);
                Some(self.sampled_row(Pick { cursor, top })?.rect)
            })
    }
}

#[cfg(test)]
mod presentation_capacity_tests {
    use super::*;

    #[test]
    fn alternating_unequal_tables_stop_at_one_high_water_mark() {
        let mut shown = Vec::<Shown>::with_capacity(45);
        let mut spare = Vec::<Shown>::with_capacity(64);
        for _ in 0..8 {
            reserve_presentation(&mut shown, spare.capacity(), 40);
            assert_eq!(shown.capacity(), 64);
            std::mem::swap(&mut shown, &mut spare);
        }
        reserve_presentation(&mut shown, spare.capacity(), 65);
        assert_eq!(shown.capacity(), 128);
        reserve_presentation(&mut spare, shown.capacity(), 20);
        assert_eq!(spare.capacity(), 128);
    }

    #[test]
    fn initial_empty_presentation_does_not_reserve() {
        let mut table = Vec::<Shown>::new();
        reserve_presentation(&mut table, 0, 0);
        assert_eq!(table.capacity(), 0);
    }
}
