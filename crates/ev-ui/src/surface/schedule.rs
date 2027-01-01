//! Scheduling prepares on the pool, receiving their results, and dropping
//! chunks far from the view.
//!
//! a pass plans a bounded batch, visible rows first, then estimates
//! skipped by the picker, then neighbors alternating in the pixel reach.
//! a job is identified by its [`JobKey`] (id, revision, width and scale).
//! queued jobs that leave the window are cancelled. running jobs keep
//! their slots until a later pass consumes their results. moving between
//! priority tiers withdraws and requeues the same parked job, leaving a running job alone.
//!
//! The retention sweep visits at most [`SWEEP_CHUNKS`] index chunks per
//! frame and drops the retained chunks of those entirely outside the
//! retention window.
//!
//! Locks: a layout hands the pool one batch (every stale job to cancel,
//! every new job to queue, the chunks to free), which takes the pool's
//! queue lock once for each 256 operations, so a resize that makes
//! hundreds of jobs stale does not take it hundreds of times; absorbing
//! takes the result lock once. a visible wait checks the same queue under
//! that lock before parking. callbacks run after unlocking.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use ev_draw::geom::Scale;
use rustc_hash::FxHashSet;

use crate::frame_wake::{FrameWait, FrameWake};

use super::index::{Cursor, HeightIndex};
use super::pool::{Batch, JobOp, NO_HANDLE, PoolWake, Submission, Target, Withdrawal, Worker};
use super::state::{Entry, Held, HeldBox, JobKey, Out, Planned, Surface, View};
use super::{Prepare, PrepareCx, Row, RowList};

/// per-surface limits. room for a second batch lets a full resize replace
/// the previous queued jobs even before the cancellation results arrive.
/// completed jobs keep their slots until the UI adopts their results.
pub(super) const JOBS: usize = 512;
const OUTSTANDING: usize = 2 * JOBS;
const OVERSCAN_ROWS: u32 = 512;
const MEASURE_ROWS: usize = 128;

/// Index chunks the retention sweep visits per frame.
pub(super) const SWEEP_CHUNKS: usize = 16;

/// The priority of the jobs of a surface that is not shown: after every
/// job of one that is.
pub(super) const WARM_PRIO: u32 = 1 << 24;

/// A finished prepare, on its way from a worker to the UI thread. The
/// worker boxes the chunk, so installing it allocates nothing.
pub(super) struct Done {
    pub key: JobKey,
    pub watched: bool,
    /// absent if the prepare unwound
    pub prepared: Option<(f32, HeldBox)>,
}

/// a parked surface can return to a burst of completed work.
pub(super) const ADOPT_RESULTS: usize = 256;

/// The queue of finished prepares of one surface.
#[derive(Default)]
pub(super) struct Results {
    queue: Mutex<ResultQueue>,
    ready: AtomicBool,
    closed: AtomicBool,
}

#[derive(Default)]
struct ResultQueue {
    done: VecDeque<Done>,
    // keys still outstanding for this watch, even between empty queues.
    watched: FxHashSet<JobKey>,
    wake: Option<FrameWake>,
    // only the first matching result wakes the window. any matching
    // result adopted from that batch can change the visible scene.
    wait: Option<FrameWait>,
}

impl Results {
    /// a stale or offscreen job can arrive first. the pool callback still
    /// sees each empty-to-nonempty transition, but the view's wake belongs
    /// to the first *matching* job, even if that queue is already nonempty.
    pub fn push(&self, mut done: Done, wake: &PoolWake) {
        let (first, frame) = {
            let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            if self.closed.load(Ordering::Relaxed) {
                return;
            }
            done.watched = q.watched.remove(&done.key);
            let frame = if done.watched { q.wake.take() } else { None };
            if let Some(frame) = &frame {
                q.wait = Some(frame.wait());
            }
            q.done.push_back(done);
            self.ready.store(true, Ordering::Release);
            (q.done.len() == 1, frame)
        };
        if let Some(frame) = &frame
            && !self.closed.load(Ordering::Acquire)
        {
            frame.wake();
        }
        if first && !self.closed.load(Ordering::Acquire) {
            wake.first_result(frame.is_some());
        }
    }

    /// a result can arrive between layout's absorb and the decision to
    /// park. check for it while excluding concurrent pushes.
    pub fn watch(&self, keys: &[JobKey], frame: &FrameWake) {
        let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        q.watched.clear();
        q.watched.extend(keys);
        let ResultQueue { done, watched, .. } = &mut *q;
        let mut ready = false;
        for result in done {
            result.watched = watched.remove(&result.key);
            ready |= result.watched;
        }
        if ready {
            q.wake = None;
            q.wait = Some(frame.wait());
            drop(q);
            frame.wake();
        } else {
            q.wait = None;
            q.wake = Some(frame.clone());
        }
    }

    /// stop delivery before cancellation and take the unabsorbed results.
    pub fn close(&self) -> VecDeque<Done> {
        self.closed.store(true, Ordering::Release);
        let pending = {
            let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *q)
        };
        pending.done
    }

    pub fn pending(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    /// keep the ready receipt while a burst spans multiple passes. a
    /// producer only wakes on the transition from empty to nonempty.
    pub fn take(&self, into: &mut Vec<Done>, limit: usize) -> Option<FrameWait> {
        if limit == 0 || !self.pending() {
            return None;
        }
        let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        let count = q.done.len().min(limit);
        into.extend(q.done.drain(..count));
        self.ready.store(!q.done.is_empty(), Ordering::Release);
        // an intermediate layout can drain a stale row before a second
        // watched worker finishes during the same frame.
        if q.done.is_empty() && q.watched.is_empty() {
            q.wait.take()
        } else {
            q.wait.clone()
        }
    }
}

/// What the pool's workers need from a surface: the rows of its queued
/// jobs, parked under tokens, the painter, and the queue of results. A
/// token is owned by the surface from `park` until the job's result is
/// absorbed or the job is cancelled.
pub(super) struct Exchange<R, P> {
    prepare: Arc<P>,
    pub results: Results,
    parked: Mutex<Vec<Option<(R, JobKey)>>>,
}

impl<R, P> Exchange<R, P> {
    pub fn new(prepare: Arc<P>) -> Self {
        Self {
            prepare,
            results: Results::default(),
            parked: Mutex::new(Vec::new()),
        }
    }

    /// Parks `row` for the job `key` under a token from `free`, or a new
    /// one.
    pub fn park(&self, free: &mut Vec<u32>, row: R, key: JobKey) -> u32 {
        let mut parked = self.parked.lock().unwrap_or_else(PoisonError::into_inner);
        let token = free.pop().unwrap_or_else(|| {
            parked.push(None);
            u32::try_from(parked.len() - 1).unwrap_or(u32::MAX)
        });
        parked[token as usize] = Some((row, key));
        token
    }

    /// Drops the row of a job that will not run and returns its token.
    pub fn discard(&self, free: &mut Vec<u32>, token: u32) {
        let mut parked = self.parked.lock().unwrap_or_else(PoisonError::into_inner);
        parked[token as usize] = None;
        free.push(token);
    }
}

impl<R: Row, P: Prepare<Row = R>> Exchange<R, P> {
    /// consult the application outside the exchange lock. a parked row
    /// may already belong to a worker, so the caller also checks its handle.
    pub fn allows_inline(&self, token: u32) -> bool {
        let parked = self.parked.lock().unwrap_or_else(PoisonError::into_inner);
        let row = parked[token as usize].as_ref().map(|(row, _)| row.clone());
        drop(parked);
        row.is_some_and(|row| self.prepare.allow_inline(&row))
    }
}

impl<R: Row, P: Prepare<Row = R>> Target for Exchange<R, P> {
    fn run(&self, token: u32, w: &mut Worker<'_>) {
        if self.results.closed.load(Ordering::Acquire) {
            return;
        }
        let parked = {
            let mut parked = self.parked.lock().unwrap_or_else(PoisonError::into_inner);
            parked[token as usize].take()
        };
        let Some((row, key)) = parked else {
            return;
        };
        let mut cx = PrepareCx {
            builder: w.builder,
            shaper: w.shaper,
            atlas: w.atlas,
            arena: w.arena,
            scale: Scale(f32::from_bits(key.scale)),
            width: f32::from_bits(key.width),
        };
        // a failed job must release its token and wake the UI just like a success.
        let prepared = cx.run(&*self.prepare, &row).map(|row| {
            (
                row.height,
                Held::wrap(row.chunk, key.rev, key.width, key.scale),
            )
        });
        self.results.push(
            Done {
                key,
                prepared,
                watched: false,
            },
            w.wake,
        );
    }
}

/// Every positive, unfolded row in the interval passed `Entry::ready`.
/// Gaps carry no such guarantee. Zero-height estimates still go through
/// measurement. Heights, reach and the remaining budget are always live.
#[derive(Default)]
pub(super) struct ReadySpan {
    rows: Range<usize>,
    gaps: bool,
    pub(super) revision: u64,
    key: (u32, u32, u64),
}

impl ReadySpan {
    pub(super) fn covers(&self, view: &View, revision: u64, key: (u32, u32, u64)) -> bool {
        let span = view.range();
        !view.sampled
            && self.revision == revision
            && self.key == key
            && self.rows.start <= span.start
            && self.rows.end >= span.end
    }

    pub(super) fn overlaps(&self, change: Range<usize>) -> bool {
        self.rows.start < change.end && change.start < self.rows.end
    }

    fn extend(&mut self, from: usize, index: usize) {
        // only extend from a known edge. next_positive and previous_positive
        // cross only hidden or zero-height rows.
        if index < from {
            if from != self.rows.start {
                return;
            }
            self.rows.start = index;
        } else {
            if from + 1 != self.rows.end {
                return;
            }
            self.rows.end = index + 1;
        }
        self.gaps |= index.abs_diff(from) != 1;
    }
}

/// Where the retention sweep stands.
#[derive(Default)]
pub(super) struct Sweep {
    active: bool,
    chunk: usize,
    /// Rows before `chunk`.
    start: usize,
    lo: usize,
    hi: usize,
}

impl Sweep {
    /// Starts over at the first chunk.
    pub fn restart(&mut self) {
        self.chunk = 0;
        self.start = 0;
    }

    /// The row where the next chunk to visit begins.
    pub fn row(&self) -> usize {
        self.start
    }

    /// Continues at `chunk`, which has `start` rows before it.
    pub fn move_to(&mut self, chunk: usize, start: usize) {
        self.chunk = chunk;
        self.start = start;
    }
}

/// What the walk around the view needs, borrowed from the surface so the
/// index can stay borrowed beside it.
struct Planner<'a, L: RowList, P: Prepare<Row = L::Row>> {
    rows: &'a L,
    index: &'a mut HeightIndex<Entry>,
    exchange: &'a Arc<Exchange<L::Row, P>>,
    outstanding: &'a mut rustc_hash::FxHashMap<JobKey, Out>,
    failed: &'a mut rustc_hash::FxHashMap<JobKey, u32>,
    previous_measurements: Range<usize>,
    admission: Option<&'a Range<usize>>,
    tokens: &'a mut Vec<u32>,
    batch: &'a mut Batch,
    planned: &'a mut Vec<Planned>,
    pass: u32,
    width: u32,
    scale: u32,
    epoch: u64,
    wanted: usize,
    blocked: bool,
}

impl<L: RowList, P: Prepare<Row = L::Row>> Planner<'_, L, P> {
    /// old attempts on one edge can exhaust the retry budget before
    /// the other edge reaches a current failure. bridge that gap with
    /// the key until its stamp is inside the active interval.
    fn carry_failures(&mut self, eligible: &Range<usize>, active: &Range<usize>) -> bool {
        let mut count = 0;
        for (key, seen) in &mut *self.failed {
            if (key.width, key.scale) == (self.width, self.scale)
                && let Some(at) = self.index.find_cursor(key.id)
                && eligible.contains(&at.index())
                && !active.contains(&at.index())
            {
                let row = self.index.row(&at);
                if !row.hidden && row.data.rev == key.rev {
                    *seen = self.pass;
                    count += 1;
                }
            }
        }
        // once a full batch is waiting, keep new attempts inside the
        // active interval. only work already in flight can add to it.
        count >= JOBS
    }

    fn visible(&mut self, view: &View, base: u32, revision: u64, ready: &mut ReadySpan) {
        let key = (self.width, self.scale, self.epoch);
        if ready.covers(view, revision, key) {
            return;
        }

        // only an unsampled view visits *every* positive row.
        let mut complete = !view.sampled;
        for pick in &view.rows {
            // a full queue limits admission, not the lifetime of a
            // current failure beyond the last admitted row.
            if self.wanted >= JOBS && self.failed.is_empty() {
                break;
            }
            let row = self.index.row(&pick.cursor);
            if !row.data.ready(self.width, self.scale, self.epoch) {
                complete = false;
                self.plan_missing(&pick.cursor, base, row.id, row.data.rev);
            }
        }
        let span = view.range();
        ready.revision = revision;
        ready.key = key;
        ready.gaps = span.len() != view.rows.len();
        ready.rows = if complete { span } else { 0..0 };
    }

    /// return each admitted key once, even if a worker already owns it.
    fn plan_missing(&mut self, at: &Cursor, prio: u32, id: u64, rev: u32) -> Option<JobKey> {
        let index = at.index();
        let key = JobKey {
            id,
            rev,
            width: self.width,
            scale: self.scale,
        };
        if let Some(seen) = self.failed.get_mut(&key) {
            *seen = self.pass;
            // a revision flip can restore a failed key without its stamp.
            self.index.mark_failed(at, (self.width, self.scale));
            return None;
        }
        // a formerly skipped row can move onto a pixel center without
        // leaving the window. remember it while the walk visits it.
        if self
            .index
            .failed_in(at, &self.previous_measurements, (self.width, self.scale))
        {
            self.failed.insert(key, self.pass);
            return None;
        }
        if self.wanted >= JOBS || self.admission.is_some_and(|span| !span.contains(&index)) {
            return None;
        }
        if let Some(out) = self.outstanding.get_mut(&key) {
            if out.seen == self.pass {
                return None;
            }
            self.wanted += 1;
            out.seen = self.pass;
            // demote a former visible job too. retaining its priority
            // would put old overscan ahead of newly visible rows.
            let tier = |p: u32| (p >= WARM_PRIO, (p % WARM_PRIO).min(2));
            if tier(prio) == tier(out.prio) {
                return Some(key);
            }
            self.batch.withdrawals.push(Withdrawal::Detach(out.handle));
            self.batch.jobs.push(JobOp::Reprice {
                handle: out.handle,
                prio,
            });
            self.planned.push(Planned { key, prio });
            return Some(key);
        }
        self.wanted += 1;
        if self.outstanding.len() >= OUTSTANDING {
            self.blocked = true;
            return None;
        }
        let above = if L::READS_ABOVE {
            self.index.above_of(at)
        } else {
            None
        };
        let row = self.rows.get_at(index, above)?;
        let token = self.exchange.park(self.tokens, row, key);
        self.outstanding.insert(
            key,
            Out {
                handle: NO_HANDLE,
                token,
                prio,
                seen: self.pass,
            },
        );
        self.batch.jobs.push(JobOp::New(Submission {
            prio,
            target: Arc::clone(self.exchange) as Arc<dyn Target>,
            token,
        }));
        self.planned.push(Planned { key, prio });
        Some(key)
    }

    /// the index is the cursor. each adopted height advances the first
    /// missing measurement. a parked pool revisits the same bounded batch
    /// without rotating its jobs or admitting the entire run.
    fn measure(&mut self, span: &Range<usize>, base: u32, waiting: &mut Vec<JobKey>) -> bool {
        let key = (self.width, self.scale);
        if span.is_empty() || self.wanted >= JOBS {
            return false;
        }
        let Some(mut at) = self.index.unmeasured(span.start, key) else {
            return false;
        };
        if at.index() >= span.end {
            return false;
        }
        let mut repaired = false;
        for _ in 0..MEASURE_ROWS {
            // a skipped estimate can grow even when no row has a rectangle.
            // the visible survey already watches any duplicate keys.
            let row = self.index.row(&at);
            let (id, rev) = (row.id, row.data.rev);
            if row.data.ready(self.width, self.scale, self.epoch) {
                // a failed resize can leave a ready chunk at the restored width.
                self.index.edit_measured(&at, None, None, key);
                repaired = true;
            } else if let Some(key) = self.plan_missing(&at, base + 1, id, rev) {
                waiting.push(key);
            } else {
                // a revision flip can restore a failed key. repair the
                // summary in the same bounded walk.
                let current = JobKey {
                    id,
                    rev,
                    width: self.width,
                    scale: self.scale,
                };
                if self.failed.contains_key(&current) {
                    repaired = true;
                }
            }
            if self.wanted >= JOBS
                || !self.index.next_unmeasured(&mut at, key)
                || at.index() >= span.end
            {
                return false;
            }
        }
        // no worker will wake us for a batch of already settled rows.
        repaired
    }

    fn overscan(
        &mut self,
        view: &View,
        base: u32,
        down: bool,
        reach: Range<f64>,
        retained: Range<usize>,
        ready: &mut ReadySpan,
    ) {
        let (Some(first), Some(last)) = (view.rows.first(), view.rows.last()) else {
            return;
        };
        // a skipped row moving into overscan can have its only failure
        // record in the previous measurement window. visit it before
        // that window advances, even if visible jobs filled the queue.
        let track_failures = !self.failed.is_empty()
            || (!self.previous_measurements.is_empty() && self.index.has_failed_measurements());
        let (mut above, mut below) = (first.cursor, last.cursor);
        let mut top = first.top;
        let mut bottom = last.top + f64::from(self.index.row(&below).height);
        let mut above_count = 0;
        let mut below_count = 0;
        let mut above_open = top > reach.start;
        let mut below_open = bottom < reach.end;
        if ready.gaps && !ready.rows.is_empty() {
            // the two indexed edges suffice only if they cover both
            // reaches. gaps make row distance differ from visit count.
            if self.index.exact_heights()
                && (ready.rows.start <= retained.start
                    || self.index.top(ready.rows.start) <= reach.start)
                && (ready.rows.end >= retained.end || self.index.top(ready.rows.end) >= reach.end)
            {
                return;
            }
        } else if !ready.rows.is_empty() {
            // either side can spend half the budget. start with the
            // shorter reach so the second can usually use the remainder.
            let low = ready.rows.start.max(retained.start);
            let high = ready.rows.end.min(retained.end) - 1;
            let top_first = top - reach.start <= reach.end - bottom;
            let mut limit = OVERSCAN_ROWS / 2;
            for up in [top_first, !top_first] {
                if up {
                    let to = low.max(above.index().saturating_sub(limit as usize));
                    self.index.walk_dense(&mut above, to, &mut top, reach.start);
                    above_count = u32::try_from(first.cursor.index() - above.index()).unwrap();
                    above_open = top > reach.start && above.index() > retained.start;
                    if !above_open {
                        limit = OVERSCAN_ROWS - above_count;
                    }
                } else {
                    let to = high.min(below.index() + limit as usize);
                    self.index
                        .walk_dense(&mut below, to, &mut bottom, reach.end);
                    below_count = u32::try_from(below.index() - last.cursor.index()).unwrap();
                    below_open = bottom < reach.end && below.index() < retained.end - 1;
                    if !below_open {
                        limit = OVERSCAN_ROWS - below_count;
                    }
                }
            }
        }
        while above_count + below_count < OVERSCAN_ROWS
            && (above_open || below_open)
            && (self.wanted < JOBS || track_failures)
        {
            // the nearer row wins. travel direction breaks ties.
            let take_below = below_open
                && (!above_open
                    || below_count < above_count
                    || (below_count == above_count && down));
            let (from, at, row, distance) = if take_below {
                let from = below.index();
                if !self.index.next_positive(&mut below) || below.index() >= retained.end {
                    below_open = false;
                    continue;
                }
                let row = self.index.row(&below);
                bottom += f64::from(row.height);
                below_count += 1;
                below_open = bottom < reach.end;
                (from, &below, row, below_count)
            } else {
                let from = above.index();
                if !self.index.previous_positive(&mut above) || above.index() < retained.start {
                    above_open = false;
                    continue;
                }
                let row = self.index.row(&above);
                top -= f64::from(row.height);
                above_count += 1;
                above_open = top > reach.start;
                (from, &above, row, above_count)
            };
            if row.data.ready(self.width, self.scale, self.epoch) {
                ready.extend(from, at.index());
            } else {
                self.plan_missing(
                    at,
                    base + 1 + ring(distance, take_below == down),
                    row.id,
                    row.data.rev,
                );
            }
        }
    }
}

/// The priority of the `k`th row (from 1) away from the view.
fn ring(k: u32, favored: bool) -> u32 {
    if favored { 2 * k - 1 } else { 2 * k }
}

impl<L: RowList, P: Prepare<Row = L::Row>> Surface<L, P> {
    /// reserve slots for the view, then missing measurements, then
    /// overscan. cancel queued jobs outside the resulting window.
    pub(super) fn schedule(&mut self, base: u32, retained: Range<usize>) {
        self.pass = self.pass.wrapping_add(1);
        let (width, scale) = self.keys();
        let epoch = self.atlas_epoch();
        self.waiting.clear();
        self.replan = false;
        if let Some(rows) = self.rows.as_ref() {
            if self.measurement_key != (width, scale) {
                self.measurement_key = (width, scale);
                self.measurement_window = 0..0;
            }
            let previous_measurements = self.measurement_window.clone();
            // even an ordinary view owns its failed attempts. a resize
            // can turn a visible row into a skipped estimate many batches
            // beyond the current measurement cursor.
            let eligible = if self.view.measure.is_empty() {
                self.view.range()
            } else {
                self.view.measure.clone()
            };
            self.replan = self.index.enter_measurements(
                &mut self.measurement_window,
                &eligible,
                MEASURE_ROWS,
                |row| {
                    self.failed.contains_key(&JobKey {
                        id: row.id,
                        rev: row.data.rev,
                        width,
                        scale,
                    })
                },
            );
            let mut planner = Planner {
                rows,
                index: &mut self.index,
                exchange: &self.exchange,
                outstanding: &mut self.outstanding,
                failed: &mut self.failed,
                previous_measurements,
                admission: None,
                tokens: &mut self.tokens,
                batch: &mut self.batch,
                planned: &mut self.planned,
                pass: self.pass,
                width,
                scale,
                epoch,
                wanted: 0,
                blocked: false,
            };
            self.limit_to_window =
                self.replan && planner.carry_failures(&eligible, &self.measurement_window);
            if self.limit_to_window {
                planner.admission = Some(&self.measurement_window);
            }
            let view_h = f64::from(self.viewport.h);
            let (down, reach) = (self.moving_down, &self.reach);
            let pixels = |views: f32| f64::from(views.clamp(0.0, reach.retain)) * view_h;
            let up_px = pixels(reach.above + if down { 0.0 } else { reach.bonus });
            let down_px = pixels(reach.below + if down { reach.bonus } else { 0.0 });
            planner.visible(
                &self.view,
                base,
                self.external.index_revision(),
                &mut self.ready_span,
            );
            if !self.view.measure.is_empty() {
                self.replan |= planner.measure(&self.measurement_window, base, &mut self.waiting);
            }
            planner.overscan(
                &self.view,
                base,
                down,
                self.view.scroll - up_px..self.view.scroll + view_h + down_px,
                retained,
                &mut self.ready_span,
            );
            self.replan |= planner.blocked;
        }
        // jobs the walk did not meet are stale
        self.failed.retain(|_, seen| *seen == self.pass);
        for (key, out) in &self.outstanding {
            if out.seen != self.pass {
                self.batch.withdrawals.push(Withdrawal::Cancel(out.handle));
                self.cancel_keys.push(*key);
            }
        }
        self.submit_jobs();
        // a successful cancellation makes room now. a full set of
        // running or completed jobs instead needs a worker receipt.
        if self.replan && self.outstanding.len() == OUTSTANDING {
            self.replan = false;
            self.waiting.clear();
            self.waiting.extend(self.outstanding.keys().copied());
        }
        // a newly hidden tab must demote its queued jobs even when
        // its geometry, rows and worker receipts are unchanged.
        self.warm_dirty = self.replan || (base != WARM_PRIO && !self.outstanding.is_empty());
    }

    /// Hands the pool the cancels, submissions, reprices and spent chunks
    /// as one batch. A cancelled stale job is forgotten; a running job
    /// stays until its result arrives. Only successful operations change
    /// the handle or priority of a planned job.
    pub(super) fn submit_jobs(&mut self) {
        self.pool.apply(&mut self.batch);
        for (k, key) in self.cancel_keys.drain(..).enumerate() {
            if !self.batch.cancelled[k] {
                continue;
            }
            if let Some(out) = self.outstanding.remove(&key) {
                self.exchange.discard(&mut self.tokens, out.token);
                self.stats.jobs_dropped += 1;
            }
        }
        for (job, handle) in self.planned.drain(..).zip(self.batch.handles.drain(..)) {
            if handle != NO_HANDLE
                && let Some(out) = self.outstanding.get_mut(&job.key)
            {
                out.handle = handle;
                out.prio = job.prio;
            }
        }
    }

    /// the row walk can round away tiny heights that the index counts
    /// in whole chunks. stopping both walks at the same indexed bounds
    /// prevents evicting and requeuing the same overscan on every pass.
    pub(super) fn retained_rows(&self) -> Range<usize> {
        let (scroll, view_h) = (self.view.scroll, f64::from(self.viewport.h));
        let reach = f64::from(self.reach.retain) * view_h;
        let lo = self.index.row_at(scroll - reach).unwrap_or(0);
        let hi = self
            .index
            .row_at(scroll + view_h + reach)
            .map_or(0, |i| i + 1);
        let mut retained = lo..hi;
        // even a snapped-empty span can have measurements in progress.
        for span in [self.view.range(), self.view.measure.clone()] {
            if !span.is_empty() {
                retained.start = retained.start.min(span.start);
                retained.end = retained.end.max(span.end);
            }
        }
        retained
    }

    /// Plans the retention sweep for the current view.
    pub(super) fn plan_sweep(&mut self) -> Range<usize> {
        let retained = self.retained_rows();
        self.sweep.lo = retained.start;
        self.sweep.hi = retained.end;
        self.sweep.active = self.stats.chunks_retained > 0;
        retained
    }

    /// Drops the retained chunks of a few index chunks outside the
    /// retention window.
    pub(super) fn sweep_step(&mut self) {
        if !self.sweep.active {
            return;
        }
        for _ in 0..SWEEP_CHUNKS {
            let sweep = &mut self.sweep;
            if sweep.chunk >= self.index.chunk_count() {
                sweep.active = false;
                sweep.restart();
                return;
            }
            let len = self.index.chunk_len(sweep.chunk);
            let outside = sweep.start + len <= sweep.lo || sweep.start >= sweep.hi;
            if outside && self.index.chunk_held(sweep.chunk) > 0 {
                // a quiet eviction leaves the index revision unchanged.
                if self.ready_span.overlaps(sweep.start..sweep.start + len) {
                    self.ready_span.rows = 0..0;
                }
                // eviction preserves indexed heights and all visible
                // chunks. a quiet sweep must keep the presentation valid.
                let (stats, spent) = (&mut self.stats, &mut self.batch.spent);
                self.index
                    .release_held(sweep.chunk, sweep.start, |_, entry| {
                        if let Some(held) = entry.held.take() {
                            Self::forget(stats, &held);
                            spent.push(held);
                        }
                        true
                    });
            }
            sweep.start += len;
            sweep.chunk += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use ev_draw::arena::{Arena, HeapBlocks};
    use ev_draw::chunk::ChunkBuilder;
    use ev_draw::geom::Size;

    use super::*;

    #[test]
    fn rings_alternate_with_the_favored_side_first() {
        let below: Vec<u32> = (1..=3).map(|k| ring(k, true)).collect();
        let above: Vec<u32> = (1..=3).map(|k| ring(k, false)).collect();
        assert_eq!((below, above), (vec![1, 3, 5], vec![2, 4, 6]));
    }

    #[test]
    fn a_window_pool_signals_once_even_if_the_host_drains_immediately() {
        use crate::frame_wake::FrameWakes;
        use crate::surface::Pool;
        use ev_draw::atlas::Atlas;
        use ev_draw::text::FixedShaper;
        use ev_host::Waker;

        let pending = Arc::new(AtomicBool::new(false));
        let signals = Arc::new(AtomicUsize::new(0));
        let count = signals.clone();
        let host = Waker::new(
            pending.clone(),
            Arc::new(move || {
                count.fetch_add(1, Ordering::Relaxed);
                // model the UI thread consuming the wake between two calls.
                pending.store(false, Ordering::Release);
            }),
        );
        let key = JobKey {
            id: 1,
            rev: 0,
            width: 0,
            scale: 0,
        };
        let done = || Done {
            key,
            watched: false,
            prepared: None,
        };
        let driver = FrameWakes::default();
        let frame = driver.begin(host.clone());
        let pool = Pool::try_for_window(
            0,
            Arc::new(FixedShaper),
            Atlas::default(),
            Arena::new(Arc::new(HeapBlocks::new()), 16),
            host,
        )
        .unwrap();
        let results = Results::default();
        results.watch(&[key], &frame);
        results.push(done(), &pool.shared().wake);
        assert!(driver.take());
        assert_eq!(signals.load(Ordering::Relaxed), 1);
        // without a waiting frame the window pool still wakes the host.
        let background = Results::default();
        background.push(done(), &pool.shared().wake);
        assert!(!driver.take());
        assert_eq!(signals.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn a_burst_of_results_wakes_once() {
        let arena = Arena::new(Arc::new(HeapBlocks::new()), 16);
        let results = Results::default();
        let wakes = Arc::new(AtomicUsize::new(0));
        let count = wakes.clone();
        let wake = PoolWake::Callback(Arc::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
        }));
        let done = |id| Done {
            watched: false,
            key: JobKey {
                id,
                rev: 0,
                width: 0,
                scale: 0,
            },
            prepared: Some((
                1.0,
                Held::wrap(
                    ChunkBuilder::new().finish(Size::new(1.0, 1.0), &arena),
                    0,
                    0,
                    0,
                ),
            )),
        };
        // a custom pool callback is independent of the driver's wake.
        let driver = crate::frame_wake::FrameWakes::default();
        let host = ev_host::Waker::new(Arc::default(), Arc::new(|| {}));
        let frame = driver.begin(host);
        let first = done(0);
        results.watch(&[first.key], &frame);
        results.push(first, &wake);
        for id in 1..5 {
            results.push(done(id), &wake);
        }
        assert!(driver.take());
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        let mut taken = Vec::new();
        assert!(results.take(&mut taken, ADOPT_RESULTS).is_some());
        assert_eq!(taken.len(), 5);
        assert!(taken[0].watched);
        assert!(taken[1..].iter().all(|result| !result.watched));
        // drained: the next result wakes again
        results.push(done(9), &wake);
        assert_eq!(wakes.load(Ordering::SeqCst), 2);
        let mut none = Vec::new();
        taken.clear();
        assert!(results.take(&mut taken, ADOPT_RESULTS).is_none());
        results.take(&mut none, ADOPT_RESULTS);
        assert_eq!((taken.len(), none.len()), (1, 0));

        for id in 0..=ADOPT_RESULTS as u64 {
            results.push(done(id), &wake);
        }
        taken.clear();
        results.take(&mut taken, ADOPT_RESULTS);
        assert_eq!(taken.len(), ADOPT_RESULTS);
        assert_eq!(taken[0].key.id, 0);
        assert!(results.pending());
        results.push(done(999), &wake);
        assert_eq!(wakes.load(Ordering::SeqCst), 3);
        results.take(&mut none, ADOPT_RESULTS);
        assert_eq!(none.len(), 2);
        assert_eq!(none[0].key.id, ADOPT_RESULTS as u64);
        assert!(!results.pending());
    }
}
