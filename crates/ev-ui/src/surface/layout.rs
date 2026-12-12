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
//! ordinary rows share a linear walk. zero-height runs and sparse samples
//! use logarithmic seeks. see the module contract for the per-pass limits.

use std::sync::Arc;
use std::time::Duration;

use ev_draw::color::{Paint, PaletteIndex};
use ev_draw::frame::{Frame, Slot};
use ev_draw::geom::{Point, Rect, Scale, Size};
use ev_draw::instance::Instance;

use super::index::Cursor;
use super::schedule::WARM_PRIO;
use super::state::{Held, HeldBox, JobKey, Pick, Sampled, Shown, Surface};
use super::{Prepare, PrepareCx, Row, RowList, ShownRow, SurfaceHit, SurfaceLayout};

/// Inline rounds per layout: each round can change heights, which can
/// bring other rows into view.
const MAX_ROUNDS: usize = 4;

/// the ordinary walk preserves even fractional rows. denser views seek
/// by pixel center, bounded even if handed a synthetic giant viewport.
const WALK_ROWS: usize = 512;
const SAMPLE_ROWS: u32 = 4096;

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
    pub fn layout(&mut self, viewport: Rect, scale: Scale, budget: Duration) -> SurfaceLayout {
        self.sync_layout_inputs(viewport, scale);
        #[cfg(feature = "perf")]
        {
            self.schedule_time = Duration::ZERO;
        }
        if self.viewport.is_empty() {
            return self.collapse();
        }
        if !self.dirty {
            self.sweep_step();
            self.free_spent();
            return self.last.clone();
        }
        let scroll = self.settle();
        let scroll = self.prepare_visible(scroll, budget);
        let (visible, placeholders, unready) = self.survey();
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
        self.warm_dirty = self.replan;
        #[allow(clippy::cast_possible_truncation)] // the lossy f32 values are documented
        let layout = SurfaceLayout {
            needs_frame: unready > 0 || self.measuring || self.has_local_work(),
            content_height: self.index.total() as f32,
            scroll: scroll as f32,
            rows_in_view: self.view.range(),
            visible_rows: visible,
            placeholders,
        };
        // rows that wait for a prepare are tried again on the next frame
        self.dirty = layout.needs_frame;
        self.last = layout.clone();
        layout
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
    pub(crate) fn stage_reflow(&mut self, viewport: Rect, scale: Scale) {
        self.sync_layout_inputs(viewport, scale);
        let scroll = self.resolve_scroll();
        self.pick_view(scroll);
        self.dirty = true;
        self.schedule(0);
    }

    /// Checks the live atlas as well as the staged rows. A worker result
    /// does not change readiness until the next staging pass absorbs it.
    pub(crate) fn reflow_ready(&self) -> bool {
        self.survey().2 == 0
    }

    #[allow(clippy::cast_possible_truncation)] // same diagnostics as ordinary layout
    pub(crate) fn commit_reflow(&mut self) -> SurfaceLayout {
        let scroll = self.settle();
        self.pick_view(scroll);
        self.present();
        self.pool.apply(&mut self.batch);
        self.last = SurfaceLayout {
            needs_frame: self.measuring || self.has_local_work(),
            content_height: self.index.total() as f32,
            scroll: scroll as f32,
            rows_in_view: self.view.range(),
            visible_rows: u32::try_from(self.shown.len()).expect("visible row count"),
            placeholders: 0,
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
        self.view.clear();
        self.sampled = None;
        self.measuring = false;
        let old = std::mem::take(&mut self.shown);
        self.retire_shown(old);
        self.shown_view = Rect::default();
        self.dirty = true;
        self.last = SurfaceLayout {
            needs_frame: false,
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
        self.warm_dirty = self.replan;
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
        scroll
    }

    /// a retained receipt needs another pass even when all rows in
    /// view are ready and no more worker wakes are coming.
    pub(super) fn has_local_work(&self) -> bool {
        self.replan || self.exchange.results.pending()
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
            if let Some(cursor) = current {
                self.stats.prepares_pool += 1;
                self.install(&cursor, result.height, result.held);
            } else {
                self.stats.stale_results += 1;
                self.batch.spent.push(result.held);
            }
        }
        self.done = done;
    }

    /// Stores a prepared row: its height and its chunk.
    fn install(&mut self, cursor: &Cursor, height: f32, held: HeldBox) {
        self.external.index_changed();
        let height = if height.is_finite() {
            height.max(0.0)
        } else {
            0.0
        };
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

    /// pick positive spans once. a skipped interval can include estimates
    /// at either edge or even the whole list when its total is zero.
    pub(super) fn pick_view(&mut self, scroll: f64) {
        self.view.clear();
        self.view.scroll = scroll;
        if self.viewport.is_empty() {
            return;
        }
        let bottom = (scroll + f64::from(self.viewport.h)).min(self.index.total());
        if bottom <= scroll {
            self.view.measure = 0..self.index.len();
            return;
        }
        let Some(first) = self.index.cursor_at(scroll) else {
            return;
        };
        let top = self.index.top_of(&first);
        let mut cursor = first;
        let mut y = top;
        loop {
            self.view.rows.push(Pick { cursor, top: y });
            y += f64::from(self.index.row(&cursor).height);
            if y >= bottom || !self.index.next_positive(&mut cursor) {
                break;
            }
            if self.view.rows.len() == WALK_ROWS {
                self.sample_view(scroll, bottom);
                break;
            }
        }

        let mut span = self.view.range();
        if top >= scroll && span.start > 0 {
            let mut before = first;
            span.start = if self.index.previous_positive(&mut before) {
                before.index() + 1
            } else {
                0
            };
        }
        if let Some(last) = self.view.rows.last() {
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
    fn sample_view(&mut self, scroll: f64, bottom: f64) {
        self.view.sampled = true;
        self.view.rows.truncate(1);
        let scale = f64::from(self.scale.0);
        let origin = f64::from(self.viewport.y);
        let step = ((bottom - scroll) / f64::from(SAMPLE_ROWS)).max(1.0 / scale);
        let start = scroll + ((origin / step - 0.5).ceil() + 0.5) * step - origin;
        let samples = (0..SAMPLE_ROWS)
            .map(|k| start + f64::from(k) * step)
            .take_while(|y| *y < bottom);
        let mut end =
            self.view.rows[0].top + f64::from(self.index.row(&self.view.rows[0].cursor).height);
        for y in samples.chain([bottom.next_down()]) {
            if y < end {
                continue;
            }
            if let Some(cursor) = self.index.cursor_at(y)
                && self
                    .view
                    .rows
                    .last()
                    .is_none_or(|r| cursor.index() > r.cursor.index())
            {
                let top = self.index.top_of(&cursor);
                self.view.rows.push(Pick { cursor, top });
                end = top + f64::from(self.index.row(&cursor).height);
            }
        }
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
        let (width, scale) = self.keys();
        let epoch = self.atlas_epoch();
        let mut progressed = false;
        for blank in [true, false] {
            for i in 0..self.view.rows.len() {
                let cursor = self.view.rows[i].cursor;
                let row = self.index.row(&cursor);
                if row.data.needs_inline(width, scale, epoch) && row.data.held.is_none() == blank {
                    if *attempts == 0 {
                        return progressed;
                    }
                    *attempts -= 1;
                    let now = (self.clock)();
                    if now.saturating_sub(*started.get_or_insert(now)) >= budget {
                        return progressed;
                    }
                    progressed |= self.prepare_inline(&cursor);
                }
            }
        }
        progressed
    }

    /// Prepares the row at `cursor` now, unless a pool worker already
    /// builds the same key.
    fn prepare_inline(&mut self, cursor: &Cursor) -> bool {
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
        if let Some(out) = self.outstanding.get(&key) {
            // a queued job gives way; a running one will deliver
            if !self.pool.cancel(out.handle) {
                return false;
            }
            self.exchange.discard(&mut self.tokens, out.token);
            self.outstanding.remove(&key);
            self.stats.jobs_dropped += 1;
        }
        let mut cx = PrepareCx {
            builder: &mut self.builder,
            shaper: &*self.pool.shaper,
            atlas: &self.pool.atlas,
            arena: &self.pool.arena,
            scale: self.scale,
            width: self.viewport.w,
        };
        let prepared = self.prepare.prepare(&row, &mut cx);
        self.stats.prepares_inline += 1;
        let held = Held::wrap(prepared.chunk, key.rev, key.width, key.scale);
        self.install(cursor, prepared.height, held);
        true
    }

    /// Counts the rows drawn in view, those that draw a placeholder and
    /// those that are not ready.
    pub(super) fn survey(&self) -> (u32, u32, u32) {
        let (width, scale) = self.keys();
        let epoch = self.atlas_epoch();
        let (mut visible, mut placeholders, mut unready) = (0, 0, 0);
        for pick in &self.view.rows {
            let row = self.index.row(&pick.cursor);
            visible += 1;
            placeholders += u32::from(row.data.held.is_none());
            unready += u32::from(!row.data.ready(width, scale, epoch));
        }
        (visible, placeholders, unready)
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
            // both tables are ordered by index. a move can send one extra
            // reference to a worker, but never makes us rescan the table.
            while from < self.shown.len() && self.shown[from].index < shown.index {
                from += 1;
            }
            if !self.shown.get(from).is_some_and(|row| {
                row.index == shown.index && row.held.as_ref().is_some_and(|h| Arc::ptr_eq(h, &held))
            }) {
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

    #[allow(clippy::cast_possible_truncation)] // row-local positions
    fn present_rows(&mut self, external: bool) {
        let old = std::mem::replace(&mut self.shown, std::mem::take(&mut self.shown_spare));
        // the two tables take turns: the one that comes in has at least the
        // room the one that goes out had, so a frame with more rows in view
        // than any before it grows a table once and not once for each
        self.shown.reserve(old.capacity());
        self.shown_view = self.viewport;
        self.sampled = self.view.sampled.then(|| Sampled {
            revision: self.external.index_revision(),
            scroll: self.view.scroll,
            keys: self.keys(),
        });
        let viewport = self.viewport;
        for pick in &self.view.rows {
            let row = self.index.row(&pick.cursor);
            let y = pick.top - self.view.scroll;
            self.shown.push(Shown {
                id: row.id,
                index: pick.cursor.index(),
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

    /// a fractional input can land between device pixel centers. resolve
    /// its original row only while the exact presentation is still live.
    /// after a model change a gap cannot borrow a neighboring row's hit.
    #[allow(clippy::cast_possible_truncation)] // row-local coordinates
    fn sampled_row(&self, at: &Cursor) -> Option<Shown> {
        let sample = self.sampled.as_ref()?;
        if sample.revision != self.external.index_revision() {
            return None;
        }
        let row = self.index.row(at);
        let (width, scale) = sample.keys;
        if row.hidden || row.height <= 0.0 || !row.data.ready(width, scale, self.atlas_epoch()) {
            return None;
        }
        let rect = Rect::new(
            self.shown.first()?.rect.x,
            self.shown_view.y + (self.index.top_of(at) - sample.scroll) as f32,
            f32::from_bits(width),
            row.height,
        );
        (!rect.intersect(self.shown_view).is_empty()).then(|| Shown {
            id: row.id,
            index: at.index(),
            rect,
            held: row.data.held.clone(),
        })
    }

    /// What is under a window point: the row, the hit id from its chunk (if
    /// any), and the point in row-local coordinates.
    ///
    /// a point on a drawn row keeps the hit regions of the chunk the
    /// reader saw, even after `set_rows`. subpixel gaps in a sampled
    /// presentation resolve only against its unchanged index.
    /// `SurfaceHit::present` reports membership in the current snapshot.
    pub fn hit(&self, point: Point) -> Option<SurfaceHit> {
        if !self.shown_view.contains(point) {
            return None;
        }
        let sampled;
        let row = if let Some(row) = self.shown.iter().find(|r| r.rect.contains(point)) {
            row
        } else {
            let sample = self.sampled.as_ref()?;
            let y = sample.scroll + f64::from(point.y - self.shown_view.y);
            sampled = self.sampled_row(&self.index.cursor_at(y)?)?;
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
            return self.sampled.is_some()
                && self
                    .index
                    .find_cursor(hit.id)
                    .is_some_and(|at| at.index() == hit.index && self.sampled_row(&at).is_some());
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
        self.shown
            .iter()
            .find(|r| r.id == id)
            .map(|r| r.rect)
            .or_else(|| {
                self.sampled.as_ref()?;
                Some(self.sampled_row(&self.index.find_cursor(id)?)?.rect)
            })
    }
}
