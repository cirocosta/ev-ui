//! Scheduling prepares on the pool, receiving their results, and dropping
//! chunks far from the view.
//!
//! Each layout that changed something walks the rows around the view (the
//! reach: several view heights, more in the direction of travel) and gives
//! every row that is not ready a job, at a priority of its distance from
//! the view: rows in view first, then rows alternating above and below,
//! the direction of travel first. A job is identified by a [`JobKey`] (row
//! id, revision, width, scale). A job that the walk does not meet again is
//! stale (the row left the reach, its revision rose, the width changed) and
//! is cancelled if it still waits; one that already runs finishes and its
//! result is discarded. No key is ever submitted twice while its job
//! lives, whether it queues or runs. A row that comes into view while its
//! job waits at a lower priority gets a new job that replaces the old one
//! in the same batch, and only if the old one could be cancelled.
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

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use ev_draw::geom::Scale;
use rustc_hash::FxHashSet;

use crate::frame_wake::FrameWake;

use super::index::{Cursor, HeightIndex};
use super::pool::{Batch, NO_HANDLE, PoolWake, Submission, Target, Worker};
use super::state::{Entry, Held, HeldBox, JobKey, Out, Planned, Surface};
use super::{Prepare, PrepareCx, Row, RowList};

/// Index chunks the retention sweep visits per frame.
pub(super) const SWEEP_CHUNKS: usize = 16;

/// The priority of the jobs of a surface that is not shown: after every
/// job of one that is.
pub(super) const WARM_PRIO: u32 = 1 << 24;

/// A finished prepare, on its way from a worker to the UI thread. The
/// worker boxes the chunk, so installing it allocates nothing.
pub(super) struct Done {
    pub key: JobKey,
    /// absent if the prepare unwound
    pub prepared: Option<(f32, HeldBox)>,
}

/// The queue of finished prepares of one surface.
#[derive(Default)]
pub(super) struct Results {
    queue: Mutex<ResultQueue>,
    ready: AtomicBool,
    closed: AtomicBool,
}

#[derive(Default)]
struct ResultQueue {
    done: Vec<Done>,
    watched: FxHashSet<JobKey>,
    wake: Option<FrameWake>,
}

impl Results {
    /// a stale or offscreen job can arrive first. the pool callback still
    /// sees each empty-to-nonempty transition, but the view's wake belongs
    /// to the first *matching* job, even if that queue is already nonempty.
    pub fn push(&self, done: Done, wake: &PoolWake) {
        let (first, frame) = {
            let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            if self.closed.load(Ordering::Relaxed) {
                return;
            }
            let frame = if q.wake.is_some() && q.watched.contains(&done.key) {
                q.wake.take()
            } else {
                None
            };
            q.done.push(done);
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
        if q.done.iter().any(|done| q.watched.contains(&done.key)) {
            q.wake = None;
            drop(q);
            frame.wake();
        } else {
            q.wake = Some(frame.clone());
        }
    }

    /// stop delivery before cancellation. hand completions already in
    /// the queue to a worker with the surface's last batch of chunks.
    pub fn close(&self, spent: &mut Vec<HeldBox>) {
        self.closed.store(true, Ordering::Release);
        let pending = {
            let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *q)
        };
        spent.extend(
            pending
                .done
                .into_iter()
                .filter_map(|done| done.prepared.map(|(_, held)| held)),
        );
    }

    /// Moves the results into `into` (which must be empty), without a lock
    /// when there are none. The two vectors trade buffers, so neither
    /// side allocates once both have grown.
    pub fn take(&self, into: &mut Vec<Done>) {
        if !self.ready.load(Ordering::Acquire) {
            return;
        }
        let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        self.ready.store(false, Ordering::Relaxed);
        std::mem::swap(&mut q.done, into);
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
    /// a worker takes its parked row before it starts the prepare. consult
    /// application code only after releasing the exchange lock.
    pub fn can_inline(&self, token: u32) -> bool {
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
        self.results.push(Done { key, prepared }, w.wake);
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
    failed: &'a mut rustc_hash::FxHashMap<JobKey, u32>,
    tokens: &'a mut Vec<u32>,
    batch: &'a mut Batch,
    planned: &'a mut Vec<Planned>,
    cancel_keys: &'a mut Vec<(JobKey, bool)>,
    pass: u32,
    width: u32,
    scale: u32,
    epoch: u64,
}

impl<L: RowList, P: Prepare<Row = L::Row>> Planner<'_, L, P> {
    fn consider(&mut self, at: &Cursor, id: u64, entry: &Entry, prio: u32) {
        let index = at.index();
        if entry.ready(self.width, self.scale, self.epoch) {
            return;
        }
        let key = JobKey {
            id,
            rev: entry.rev,
            width: self.width,
            scale: self.scale,
        };
        if let Some(seen) = self.failed.get_mut(&key) {
            *seen = self.pass;
            return;
        }
        let mut moving = None;
        if let Some(out) = self.outstanding.get_mut(&key) {
            out.seen = self.pass;
            // a row that came into view, or a surface that came to the
            // front, moves up the queue
            let urgent = (prio == 0 && out.prio > 0) || (prio < WARM_PRIO && out.prio >= WARM_PRIO);
            if !urgent {
                return;
            }
            moving = Some(out.handle);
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
}

/// The priority of the `k`th row (from 1) away from the view.
fn ring(k: u32, favored: bool) -> u32 {
    if favored { 2 * k - 1 } else { 2 * k }
}

impl<L: RowList, P: Prepare<Row = L::Row>> Surface<L, P> {
    /// Gives every row around the view that is not ready a job, and
    /// cancels the jobs the walk did not meet.
    pub(super) fn schedule(&mut self, base: u32) {
        self.pass = self.pass.wrapping_add(1);
        let (width, scale) = self.keys();
        let epoch = self.atlas_epoch();
        if let (Some(first), Some(rows)) = (self.view.cursor, self.rows.as_ref()) {
            let mut planner = Planner {
                rows,
                index: &self.index,
                exchange: &self.exchange,
                outstanding: &mut self.outstanding,
                failed: &mut self.failed,
                tokens: &mut self.tokens,
                batch: &mut self.batch,
                planned: &mut self.planned,
                cancel_keys: &mut self.cancel_keys,
                pass: self.pass,
                width,
                scale,
                epoch,
            };
            let view_h = f64::from(self.viewport.h);
            let (down, reach) = (self.moving_down, &self.reach);
            let up_px = f64::from(reach.above + if down { 0.0 } else { reach.bonus }) * view_h;
            let down_px = f64::from(reach.below + if down { reach.bonus } else { 0.0 }) * view_h;
            let index = &self.index;

            // rows in view, first priority
            let mut cursor = first;
            let mut bottom = self.view.top - self.view.scroll;
            let mut last;
            loop {
                let row = index.row(&cursor);
                planner.consider(&cursor, row.id, row.data, base);
                bottom += f64::from(row.height);
                last = cursor;
                if !index.skip(&mut cursor) || cursor.index() >= self.view.end {
                    break;
                }
            }
            // rows below, then above, alternating by distance
            let (mut below, mut above) = (last, first);
            let mut above_edge = self.view.top - self.view.scroll;
            let (mut k_below, mut k_above) = (0u32, 0u32);
            let (mut more_below, mut more_above) = (true, true);
            while more_below || more_above {
                more_below = more_below && bottom < view_h + down_px && index.skip(&mut below);
                if more_below {
                    k_below += 1;
                    let row = index.row(&below);
                    planner.consider(&below, row.id, row.data, base + ring(k_below, down));
                    bottom += f64::from(row.height);
                }
                more_above = more_above && above_edge > -up_px && index.skip_back(&mut above);
                if more_above {
                    k_above += 1;
                    let row = index.row(&above);
                    planner.consider(&above, row.id, row.data, base + ring(k_above, !down));
                    above_edge -= f64::from(row.height);
                }
            }
        }
        // jobs the walk did not meet are stale
        self.failed.retain(|_, seen| *seen == self.pass);
        for (key, out) in &self.outstanding {
            if out.seen != self.pass {
                self.batch.cancels.push(out.handle);
                self.cancel_keys.push((*key, false));
            }
        }
        self.submit_jobs();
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
                self.external.index_changed();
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
    }
}
