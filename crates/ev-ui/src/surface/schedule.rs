//! Scheduling prepares on the pool, receiving their results, and dropping
//! chunks far from the view.
//!
//! a pass plans a bounded batch, visible rows first, then estimates
//! skipped by the picker, then neighbors alternating in the pixel reach.
//! a job is identified by its [`JobKey`] (id, revision, width and scale).
//! queued jobs that leave the window are cancelled. running jobs keep
//! their slots until a later pass consumes their results. moving between
//! priority tiers replaces a queued job only if its cancellation succeeds.
//!
//! The retention sweep visits at most [`SWEEP_CHUNKS`] index chunks per
//! frame and drops the retained chunks of those entirely outside the
//! retention window.
//!
//! Locks: a layout hands the pool one batch (every stale job to cancel,
//! every new job to queue, the chunks to free), which takes the pool's
//! queue lock once for each 256 operations, so a resize that makes
//! hundreds of jobs stale does not take it hundreds of times; absorbing
//! takes the result lock once. Both are held for pushes and pops only.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use ev_draw::geom::Scale;

use super::index::{Cursor, HeightIndex};
use super::pool::{Batch, NO_HANDLE, Submission, Target, Worker};
use super::state::{Entry, Held, HeldBox, JobKey, Out, Planned, Surface, View};
use super::{Prepare, PrepareCx, Row, RowList};

/// per-surface limits. room for a second batch lets a full resize replace
/// the previous queued jobs even before the cancellation results arrive.
/// completed jobs keep their slots until the UI adopts their results.
const JOBS: usize = 512;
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
    pub height: f32,
    pub held: HeldBox,
}

/// a parked surface can return to a burst of completed work.
const ADOPT_RESULTS: usize = 256;

#[derive(Default)]
struct ResultQueue {
    done: VecDeque<Done>,
}

/// The queue of finished prepares of one surface.
#[derive(Default)]
pub(super) struct Results {
    queue: Mutex<ResultQueue>,
    ready: AtomicBool,
}

impl Results {
    /// Queues a result; calls `wake` only when the queue was empty.
    pub fn push(&self, done: Done, wake: &(dyn Fn() + Send + Sync)) {
        let first = {
            let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            q.done.push_back(done);
            self.ready.store(true, Ordering::Release);
            q.done.len() == 1
        };
        if first {
            wake();
        }
    }

    pub fn pending(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    /// keep the ready receipt while a burst spans multiple passes. a
    /// producer only wakes on the transition from empty to nonempty.
    pub fn take(&self, into: &mut Vec<Done>) {
        if !self.pending() {
            return;
        }
        let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        let count = q.done.len().min(ADOPT_RESULTS);
        into.extend(q.done.drain(..count));
        self.ready.store(!q.done.is_empty(), Ordering::Release);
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

impl<R: Row, P: Prepare<Row = R>> Target for Exchange<R, P> {
    fn run(&self, token: u32, w: &mut Worker<'_>) {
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
        let prepared = self.prepare.prepare(&row, &mut cx);
        let held = Held::wrap(prepared.chunk, key.rev, key.width, key.scale);
        let done = Done {
            key,
            height: prepared.height,
            held,
        };
        self.results.push(done, w.wake);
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
    index: &'a HeightIndex<Entry>,
    exchange: &'a Arc<Exchange<L::Row, P>>,
    outstanding: &'a mut rustc_hash::FxHashMap<JobKey, Out>,
    tokens: &'a mut Vec<u32>,
    batch: &'a mut Batch,
    planned: &'a mut Vec<Planned>,
    cancel_keys: &'a mut Vec<(JobKey, bool)>,
    pass: u32,
    width: u32,
    scale: u32,
    epoch: u64,
    wanted: usize,
    blocked: bool,
}

impl<L: RowList, P: Prepare<Row = L::Row>> Planner<'_, L, P> {
    fn consider(&mut self, at: &Cursor, prio: u32) {
        let index = at.index();
        let row = self.index.row(at);
        let (id, entry) = (row.id, row.data);
        if self.wanted >= JOBS || entry.ready(self.width, self.scale, self.epoch) {
            return;
        }
        let key = JobKey {
            id,
            rev: entry.rev,
            width: self.width,
            scale: self.scale,
        };
        let mut moving = None;
        if let Some(out) = self.outstanding.get_mut(&key) {
            if out.seen == self.pass {
                return;
            }
            self.wanted += 1;
            out.seen = self.pass;
            // demote a former visible job too. retaining its priority
            // would put old overscan ahead of newly visible rows.
            let tier = |p: u32| (p >= WARM_PRIO, (p % WARM_PRIO).min(2));
            if tier(prio) == tier(out.prio) {
                return;
            }
            moving = Some(out.handle);
        } else {
            self.wanted += 1;
            if self.outstanding.len() >= OUTSTANDING {
                self.blocked = true;
                return;
            }
        }
        let above = if L::READS_ABOVE {
            self.index.above_of(at)
        } else {
            None
        };
        let Some(row) = self.rows.get_at(index, above) else {
            return;
        };
        let replaces = moving.map(|handle| {
            // the old job is cancelled in the batch; the new one is queued
            // only if that worked, and takes its place when the pool answers
            self.batch.cancels.push(handle);
            self.cancel_keys.push((key, true));
            u32::try_from(self.batch.cancels.len() - 1).unwrap_or(u32::MAX)
        });
        let token = self.exchange.park(self.tokens, row, key);
        if replaces.is_none() {
            self.outstanding.insert(
                key,
                Out {
                    handle: NO_HANDLE,
                    token,
                    prio,
                    seen: self.pass,
                },
            );
        }
        self.batch.jobs.push(Submission {
            prio,
            target: Arc::clone(self.exchange) as Arc<dyn Target>,
            token,
            replaces,
        });
        self.planned.push(Planned {
            key,
            token,
            prio,
            replaces,
        });
    }

    /// the index is the cursor. each adopted height advances the first
    /// missing measurement. a parked pool revisits the same bounded batch
    /// without rotating its jobs or admitting the entire run.
    fn measure(&mut self, view: &View, base: u32) -> bool {
        let key = (self.width, self.scale);
        let span = &view.measure;
        if span.is_empty() {
            return false;
        }
        let Some(mut at) = self.index.unmeasured(span.start, key) else {
            return false;
        };
        if at.index() >= span.end {
            return false;
        }
        let before = self.wanted;
        for _ in 0..MEASURE_ROWS {
            self.consider(&at, base + 1);
            if self.wanted >= JOBS
                || !self.index.next_unmeasured(&mut at, key)
                || at.index() >= span.end
            {
                break;
            }
        }
        // the visible walk already owns any duplicate keys. only
        // additional measurement jobs need their own pending receipt.
        self.wanted > before
    }

    fn overscan(&mut self, view: &View, base: u32, down: bool, lo: f64, hi: f64) {
        let (Some(first), Some(last)) = (view.rows.first(), view.rows.last()) else {
            return;
        };
        let (mut above, mut below) = (first.cursor, last.cursor);
        let mut top = first.top;
        let mut bottom = last.top + f64::from(self.index.row(&below).height);
        let (mut up, mut dn) = (true, true);
        let mut remaining = OVERSCAN_ROWS;
        for k in 1..=OVERSCAN_ROWS {
            for favored in [true, false] {
                if remaining == 0 || self.wanted >= JOBS || !(up || dn) {
                    return;
                }
                let at = if favored == down {
                    dn = dn && bottom < hi && self.index.next_positive(&mut below);
                    if !dn {
                        continue;
                    }
                    bottom += f64::from(self.index.row(&below).height);
                    &below
                } else {
                    up = up && top > lo && self.index.previous_positive(&mut above);
                    if !up {
                        continue;
                    }
                    top -= f64::from(self.index.row(&above).height);
                    &above
                };
                self.consider(at, base + 1 + ring(k, favored));
                remaining -= 1;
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
    pub(super) fn schedule(&mut self, base: u32) {
        self.pass = self.pass.wrapping_add(1);
        let (width, scale) = self.keys();
        let epoch = self.atlas_epoch();
        self.measuring = false;
        self.replan = false;
        if let Some(rows) = self.rows.as_ref() {
            let mut planner = Planner {
                rows,
                index: &self.index,
                exchange: &self.exchange,
                outstanding: &mut self.outstanding,
                tokens: &mut self.tokens,
                batch: &mut self.batch,
                planned: &mut self.planned,
                cancel_keys: &mut self.cancel_keys,
                pass: self.pass,
                width,
                scale,
                epoch,
                wanted: 0,
                blocked: false,
            };
            let view_h = f64::from(self.viewport.h);
            let (down, reach) = (self.moving_down, &self.reach);
            let up_px = f64::from(reach.above + if down { 0.0 } else { reach.bonus }) * view_h;
            let down_px = f64::from(reach.below + if down { reach.bonus } else { 0.0 }) * view_h;
            for pick in &self.view.rows {
                if planner.wanted >= JOBS {
                    break;
                }
                planner.consider(&pick.cursor, base);
            }
            self.measuring = planner.measure(&self.view, base);
            planner.overscan(
                &self.view,
                base,
                down,
                self.view.scroll - up_px,
                self.view.scroll + view_h + down_px,
            );
            self.replan = planner.blocked;
        }
        // jobs the walk did not meet are stale
        for (key, out) in &self.outstanding {
            if out.seen != self.pass {
                self.batch.cancels.push(out.handle);
                self.cancel_keys.push((*key, false));
            }
        }
        self.submit_jobs();
        // a successful cancellation makes room now. a full set of
        // running or completed jobs instead needs a worker receipt.
        self.replan &= self.outstanding.len() < OUTSTANDING;
    }

    /// Hands the pool the cancels, the planned jobs and the spent chunks
    /// as one batch, and settles what it answered: a stale job that was
    /// cancelled is forgotten (one that already runs stays until its
    /// result arrives), a job that replaces another takes its place only
    /// if that one was cancelled, and a new job learns its handle.
    pub(super) fn submit_jobs(&mut self) {
        self.pool.apply(&mut self.batch);
        for (k, (key, replacement)) in self.cancel_keys.drain(..).enumerate() {
            if replacement || !self.batch.cancelled[k] {
                continue;
            }
            if let Some(out) = self.outstanding.remove(&key) {
                self.exchange.discard(&mut self.tokens, out.token);
                self.stats.jobs_dropped += 1;
            }
        }
        for (job, handle) in self.planned.drain(..).zip(self.batch.handles.drain(..)) {
            match job.replaces {
                None => {
                    if let Some(out) = self.outstanding.get_mut(&job.key) {
                        out.handle = handle;
                    }
                }
                Some(k) if self.batch.cancelled[k as usize] => {
                    if let Some(old) = self.outstanding.insert(
                        job.key,
                        Out {
                            handle,
                            token: job.token,
                            prio: job.prio,
                            seen: self.pass,
                        },
                    ) {
                        self.exchange.discard(&mut self.tokens, old.token);
                    }
                    self.stats.jobs_dropped += 1;
                }
                // the old job already runs and will deliver: the new job
                // was never queued
                Some(_) => self.exchange.discard(&mut self.tokens, job.token),
            }
        }
    }

    /// Plans the retention sweep for the current view.
    pub(super) fn plan_sweep(&mut self) {
        let (scroll, view_h) = (self.view.scroll, f64::from(self.viewport.h));
        let reach = f64::from(self.reach.retain) * view_h;
        let lo = self.index.row_at(scroll - reach).unwrap_or(0);
        let hi = self
            .index
            .row_at(scroll + view_h + reach)
            .map_or(0, |i| i + 1);
        self.sweep.lo = lo;
        self.sweep.hi = hi;
        self.sweep.active = self.stats.chunks_retained > 0;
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
    fn a_burst_of_results_wakes_once() {
        let arena = Arena::new(Arc::new(HeapBlocks::new()), 16);
        let results = Results::default();
        let wakes = AtomicUsize::new(0);
        let wake = || {
            wakes.fetch_add(1, Ordering::SeqCst);
        };
        let done = |id| Done {
            key: JobKey {
                id,
                rev: 0,
                width: 0,
                scale: 0,
            },
            height: 1.0,
            held: Held::wrap(
                ChunkBuilder::new().finish(Size::new(1.0, 1.0), &arena),
                0,
                0,
                0,
            ),
        };
        for id in 0..5 {
            results.push(done(id), &wake);
        }
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        let mut taken = Vec::new();
        results.take(&mut taken);
        assert_eq!(taken.len(), 5);
        // drained: the next result wakes again
        results.push(done(9), &wake);
        assert_eq!(wakes.load(Ordering::SeqCst), 2);
        let mut none = Vec::new();
        taken.clear();
        results.take(&mut taken);
        results.take(&mut none);
        assert_eq!((taken.len(), none.len()), (1, 0));

        for id in 0..=ADOPT_RESULTS as u64 {
            results.push(done(id), &wake);
        }
        taken.clear();
        results.take(&mut taken);
        assert_eq!(taken.len(), ADOPT_RESULTS);
        assert_eq!(taken[0].key.id, 0);
        assert!(results.pending());
        results.push(done(999), &wake);
        assert_eq!(wakes.load(Ordering::SeqCst), 3);
        results.take(&mut none);
        assert_eq!(none.len(), 2);
        assert_eq!(none[0].key.id, ADOPT_RESULTS as u64);
        assert!(!results.pending());
    }
}
