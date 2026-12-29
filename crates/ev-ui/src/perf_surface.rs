//! Perf cases for surfaces, under the `perf` feature. Run them with
//! `cargo run --release -p ev-ui --features perf --example perf_surface`.
//!
//! A frame sample is `layout`, `paint` and `NullRenderer::render`. Every
//! fixture is built before the first sample, so a sample measures only the
//! work its name states. Rows are one line of text at the viewport's width:
//! about 28 px, so a 1,680 px viewport shows about 60 rows.

// fixture arithmetic on counts far below any precision or width limit
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::color::{Paint, Palette, Rgba};
use ev_draw::frame::Frame;
use ev_draw::geom::{Point, Rect, Scale, Size};
use ev_draw::instance::Instance;
use ev_draw::render::{NullRenderer, Renderer};
use ev_draw::text::{
    DEFAULT_CACHE_BYTES, FixedShaper, FontId, Lines, ShapeCache, StyleRun, TextStyle,
};
use ev_gauge::{Case, Run};

use crate::surface::index::{HeightIndex, NewRow};
use crate::surface::{Anchor, Change, Pool, Prepare, PrepareCx, Prepared, Row, RowList, Surface};

/// The cases of this module, with p95 budgets in microseconds.
pub const CASES: &[Case] = &[
    Case::new("surface.steady", 15, steady),
    Case::new("surface.scroll", 30, scroll),
    Case::new("surface.warm_budget", 30, warm_budget),
    Case::new("surface.overscan_reversal", 30, overscan_reversal),
    Case::new("surface.scroll_cold", 2500, scroll_cold),
    Case::new("surface.cold_submit_only", 2500, cold_submit_only),
    Case::new("surface.append", 40, append),
    Case::new("surface.resize", 2500, resize),
    Case::new("surface.resize_reversal_w1", 3000, resize_reversal_w1),
    Case::new("surface.resize_reversal_w4", 3000, resize_reversal_w4),
    Case::new("surface.fold", 60, fold),
    Case::new("surface.set_rows_big", 200, set_rows_big),
    Case::new("surface.replace", 8000, replace),
    Case::new("surface.fill", 4000, fill),
    Case::new("surface.index", 5, index),
];

const ROWS: usize = 300_000;
/// Rows of a view that is replaced whole.
const LARGE: usize = 40_000;
const PAGE: usize = 1024;
const VIEW: Rect = Rect::new(0.0, 0.0, 600.0, 1680.0);
const BUDGET: Duration = Duration::from_millis(2);

#[derive(Clone)]
struct PerfRow(Arc<(u64, u32, u8)>);

impl Row for PerfRow {
    fn id(&self) -> u64 {
        self.0.0
    }

    fn rev(&self) -> u32 {
        self.0.1
    }

    fn depth(&self) -> u8 {
        self.0.2
    }
}

/// A persistent list of pages: a snapshot with a few changes copies a few
/// pages, as the application's row tree does.
#[derive(Clone)]
struct PerfList {
    pages: Arc<Vec<Arc<Vec<PerfRow>>>>,
    len: usize,
}

impl RowList for PerfList {
    type Row = PerfRow;

    fn len(&self) -> usize {
        self.len
    }

    fn get(&self, index: usize) -> Option<PerfRow> {
        self.pages.get(index / PAGE)?.get(index % PAGE).cloned()
    }
}

impl PerfList {
    fn new(n: usize, depth: impl Fn(u64) -> u8) -> Self {
        let rows: Vec<PerfRow> = (1..=n as u64)
            .map(|id| PerfRow(Arc::new((id, 0, depth(id)))))
            .collect();
        let pages = rows.chunks(PAGE).map(|c| Arc::new(c.to_vec())).collect();
        Self {
            pages: Arc::new(pages),
            len: n,
        }
    }

    /// A snapshot with the rows at `at` at a higher revision.
    fn bump(&self, at: &[usize]) -> Self {
        let mut pages = (*self.pages).clone();
        for &i in at {
            let page = Arc::make_mut(&mut pages[i / PAGE]);
            let old = &page[i % PAGE];
            page[i % PAGE] = PerfRow(Arc::new((old.id(), old.rev() + 1, old.depth())));
        }
        Self {
            pages: Arc::new(pages),
            len: self.len,
        }
    }

    /// A snapshot with one row added at the end.
    fn push(&self, id: u64) -> Self {
        let mut pages = (*self.pages).clone();
        let row = PerfRow(Arc::new((id, 0, 0)));
        match pages.last_mut() {
            Some(last) if last.len() < PAGE => Arc::make_mut(last).push(row),
            _ => pages.push(Arc::new(vec![row])),
        }
        Self {
            pages: Arc::new(pages),
            len: self.len + 1,
        }
    }

    fn last_id(&self) -> u64 {
        self.get(self.len - 1).map_or(0, |r| r.id())
    }
}

/// One line of text per row, over a background, with a hit region. Like an
/// application's painter it shapes through a shared cache, so a resize
/// breaks lines again and does not shape again.
struct PerfPrepare {
    shapes: ShapeCache,
}

impl Prepare for PerfPrepare {
    type Row = PerfRow;

    fn estimate(&self, _row: &PerfRow, _width: f32) -> f32 {
        26.0
    }

    fn prepare(&self, row: &PerfRow, cx: &mut PrepareCx<'_>) -> Prepared {
        let words = 4 + row.id() % 4;
        let text =
            &"word word word word word word word word "[..5 * usize::try_from(words).unwrap_or(1)];
        let style = TextStyle {
            font: FontId(0),
            size: 10.0,
            line_height: 12.0,
            paint: Paint::indexed(2),
            underline: false,
            strike: false,
            background: None,
        };
        let runs = [StyleRun {
            len: text.len() as u32,
            style,
        }];
        let shaped = self.shapes.shape(cx.shaper, text, &runs);
        let mut lines = Lines::default();
        shaped.wrap(Some(cx.width - 16.0), &mut lines);
        let height = lines.size.h + 16.0;
        let rect = Rect::new(0.0, 0.0, cx.width, height);
        cx.builder.back(Instance::quad(rect, Paint::indexed(1)));
        cx.builder.hit(rect, row.id());
        cx.builder.text(
            Point::new(8.0, 8.0),
            &shaped,
            &Arc::new(lines),
            cx.shaper,
            cx.atlas,
            cx.scale,
        );
        Prepared {
            height,
            chunk: cx.builder.finish(Size::new(cx.width, height), cx.arena),
        }
    }
}

fn base_list() -> &'static PerfList {
    static LIST: OnceLock<PerfList> = OnceLock::new();
    LIST.get_or_init(|| PerfList::new(ROWS, |_| 0))
}

/// The drawing side of a case.
struct Env {
    renderer: NullRenderer,
    frame: Frame,
    pool: Pool,
    surface: Surface<PerfList, PerfPrepare>,
    view: Rect,
}

impl Env {
    fn new(list: &PerfList, threads: usize) -> Self {
        let heap = Arc::new(HeapBlocks::new());
        let arena = Arena::new(heap.clone(), 1 << 16);
        let atlas = Atlas::default();
        let shaper = Arc::new(FixedShaper);
        let pool = if threads == 0 {
            Pool::inline(shaper, atlas.clone(), arena.clone())
        } else {
            let wake = Arc::new(|| {});
            Pool::new(threads, shaper, atlas.clone(), arena.clone(), wake)
        };
        let mut surface = Surface::new(
            Arc::new(PerfPrepare {
                shapes: ShapeCache::new(DEFAULT_CACHE_BYTES),
            }),
            &pool,
        );
        surface.set_rows(
            list.clone(),
            &[Change {
                old: 0..0,
                new: 0..list.len(),
            }],
        );
        Self {
            renderer: NullRenderer::new(arena, heap, atlas),
            frame: Frame::new(),
            pool,
            surface,
            view: VIEW,
        }
    }

    /// One frame: layout, paint and render. Returns the placeholders drawn.
    fn frame(&mut self, budget: Duration) -> u32 {
        let layout = self.surface.layout(self.view, Scale(2.0), budget);
        self.frame.begin(
            Size::new(self.view.w, self.view.h),
            Scale(2.0),
            Rgba::TRANSPARENT,
        );
        self.surface.paint(&mut self.frame);
        self.renderer.render(&self.frame, &Palette::default());
        layout.placeholders
    }

    /// Frames until nothing waits, running the inline pool in between.
    fn settle(&mut self) {
        for _ in 0..200 {
            let placeholders = self.frame(Duration::from_secs(10));
            let ran = self.pool.run_pending(usize::MAX);
            if placeholders == 0 && ran == 0 && self.pool.queued() == 0 {
                self.frame(Duration::from_secs(10));
                return;
            }
        }
    }

    fn anchor_at(&mut self, id: u64, offset: f32) {
        self.surface.scroll_to(Anchor::Row { id, offset });
    }
}

fn steady(run: &mut Run) {
    let mut env = Env::new(base_list(), 0);
    env.anchor_at(150_000, 0.0);
    env.settle();
    for _ in 0..300 {
        env.frame(Duration::ZERO);
    }
    for _ in 0..300 {
        run.sample(|| env.frame(Duration::ZERO));
    }
    run.note(
        "rows_in_view",
        f64::from(
            env.surface
                .layout(VIEW, Scale(2.0), Duration::ZERO)
                .rows_in_view
                .len() as u32,
        ),
    );
}

fn scroll(run: &mut Run) {
    warm_scroll(run, Duration::ZERO);
}

// a live frame can have time to prepare rows even when all are ready.
fn warm_budget(run: &mut Run) {
    warm_scroll(run, BUDGET);
}

fn warm_scroll(run: &mut Run, budget: Duration) {
    let mut env = Env::new(base_list(), 0);
    env.anchor_at(150_000, 0.0);
    // walk the path once, so every row on it is prepared and retained
    for _ in 0..320 {
        env.surface.scroll_by(40.0);
        env.settle();
    }
    env.anchor_at(150_000, 0.0);
    env.settle();
    for _ in 0..10 {
        env.surface.scroll_by(40.0);
        env.frame(budget);
    }
    env.anchor_at(150_000, 0.0);
    let before = env.surface.stats().prepares_inline;
    for _ in 0..300 {
        env.surface.scroll_by(40.0);
        assert_eq!(run.sample(|| env.frame(budget)), 0);
    }
    assert_eq!(env.surface.stats().prepares_inline, before);
    // 300 steps of 40 px over single-line rows of 28 px.
    let first = env.surface.shown_rows().next().expect("scrolled view");
    assert_eq!(first.id, 150_000 + 300 * 40 / 28);
}

// warm the view and four screens on either side. give the leading
// edge a fifth screen of work, then leave the pool parked so reversing
// direction must cancel queued jobs while the view stays warm.
fn overscan_reversal(run: &mut Run) {
    let mut env = Env::new(base_list(), 0);
    env.view.h = 40.0 * 28.0;
    env.anchor_at(150_000, 0.0);
    env.surface.set_reach(4.0, 4.0, 4.0);
    env.settle();
    env.surface.set_reach(3.0, 3.0, 10.0);

    // grow the queue and cancellation buffers at both extremes first.
    for delta in [16.0 * 28.0, -16.0 * 28.0] {
        env.surface.scroll_by(delta);
        assert_eq!(env.frame(Duration::ZERO), 0);
    }
    let before = env.surface.stats().jobs_dropped;
    let mut queued = 0;
    for _ in 0..10 {
        for delta in [28.0, -28.0] {
            for step in 1..=16 {
                env.surface.scroll_by(delta);
                assert_eq!(run.sample(|| env.frame(Duration::ZERO)), 0);
                let first = 150_000 + if delta > 0.0 { step } else { 16 - step };
                assert!(
                    env.surface
                        .shown_rows()
                        .map(|row| row.id)
                        .eq(first..first + 40)
                );
                queued += env.pool.queued();
            }
        }
    }
    let dropped = env.surface.stats().jobs_dropped - before;
    // the parked pool cancels 48 jobs at the bottom and 30 at the top.
    assert_eq!((queued, dropped), (9_800, 780));
    run.note("queued_sum", queued as f64);
    run.note("jobs_dropped", dropped as f64);
}

fn scroll_cold(run: &mut Run) {
    let mut env = Env::new(base_list(), 4);
    env.anchor_at(1, 0.0);
    env.frame(BUDGET);
    let (mut placeholders, mut cold_frames) = (0u64, 0u64);
    let frames = 300u64;
    for _ in 0..frames {
        env.surface.scroll_by(2000.0);
        let seen = run.sample(|| env.frame(BUDGET));
        placeholders += u64::from(seen);
        cold_frames += u64::from(seen > 0);
        // a display refresh between frames, so workers get ahead
        std::thread::sleep(Duration::from_millis(2));
    }
    run.note(
        "placeholders_per_frame",
        placeholders as f64 / frames as f64,
    );
    run.note(
        "frames_with_placeholders",
        cold_frames as f64 / frames as f64,
    );
}

// An inline pool with no worker steps separates scheduling churn from
// result adoption. The row anchors are explicit: the two indexes must
// visit the same viewport even if their estimated heights differ.
fn cold_submit_only(run: &mut Run) {
    let mut env = Env::new(base_list(), 0);
    env.anchor_at(1, 0.0);
    env.frame(Duration::ZERO);
    let frames = 300;
    let (mut queued_sum, mut queued_max, mut placeholders) = (0usize, 0usize, 0u64);
    for step in 1..=frames {
        env.anchor_at(1 + step * 80, 0.0);
        placeholders += u64::from(run.sample(|| env.frame(Duration::ZERO)));
        let queued = env.pool.queued();
        queued_sum += queued;
        queued_max = queued_max.max(queued);
    }
    let stats = env.surface.stats();
    run.note("pool_adopted", stats.prepares_pool as f64);
    run.note("inline_prepares", stats.prepares_inline as f64);
    run.note("jobs_dropped", stats.jobs_dropped as f64);
    run.note("queued_max", queued_max as f64);
    run.note("queued_sum", queued_sum as f64);
    run.note(
        "placeholders_per_frame",
        placeholders as f64 / frames as f64,
    );
    run.note(
        "final_first_id",
        env.surface.shown_rows().next().map_or(0, |row| row.id) as f64,
    );
}

fn append(run: &mut Run) {
    let mut list = base_list().clone();
    let mut env = Env::new(&list, 0);
    env.surface.scroll_to(Anchor::Tail);
    env.settle();
    for (step, next_id) in (0..320).zip(1_000_000u64..) {
        let (grown, changes) = append_step(&list, next_id);
        if step < 20 {
            env.surface.set_rows(grown.clone(), &changes);
            env.frame(BUDGET);
        } else {
            run.sample(|| {
                env.surface.set_rows(grown.clone(), &changes);
                env.frame(BUDGET)
            });
        }
        list = grown;
    }
}

/// One row appended and the previous last row's revision bumped.
fn append_step(list: &PerfList, id: u64) -> (PerfList, [Change; 2]) {
    let n = list.len();
    let bumped = list.bump(&[n - 1]).push(id);
    let changes = [
        Change {
            old: n - 1..n,
            new: n - 1..n,
        },
        Change {
            old: n..n,
            new: n..n + 1,
        },
    ];
    debug_assert_eq!(bumped.last_id(), id);
    (bumped, changes)
}

fn resize(run: &mut Run) {
    let mut env = Env::new(base_list(), 4);
    env.anchor_at(150_000, 0.0);
    env.frame(Duration::from_secs(10));
    let (mut placeholders, mut prepared) = (0u64, 0u64);
    let frames = 300u32;
    for i in 0..frames {
        env.view = Rect {
            w: 600.0 + f32::from((i % 200) as u16),
            ..VIEW
        };
        let before = env.surface.stats().prepares_inline;
        placeholders += u64::from(run.sample(|| env.frame(BUDGET)));
        prepared += env.surface.stats().prepares_inline - before;
    }
    run.note(
        "placeholders_per_frame",
        placeholders as f64 / f64::from(frames),
    );
    run.note(
        "rows_reprepared_per_frame",
        prepared as f64 / f64::from(frames),
    );
}

fn resize_reversal_w1(run: &mut Run) {
    resize_reversal(run, 1);
}

fn resize_reversal_w4(run: &mut Run) {
    resize_reversal(run, 4);
}

/// The nearest-rank percentile of `values`, which it sorts.
fn percentile(values: &mut [u64], pct: usize) -> u64 {
    values.sort_unstable();
    let rank = (pct * values.len()).div_ceil(100).max(1);
    values.get(rank - 1).copied().unwrap_or(0)
}

/// The width changes every frame (every job in flight is stale) while the
/// scroll direction alternates every 10 frames (the rows to prepare
/// change sides). Beside the frame, it records per frame what the
/// scheduler phase took, how many times the UI thread took the pool's
/// queue lock, and how long it waited for it.
fn resize_reversal(run: &mut Run, workers: usize) {
    let mut env = Env::new(base_list(), workers);
    env.anchor_at(150_000, 0.0);
    env.frame(Duration::from_secs(10));
    let frames = 300u32;
    let (mut sched, mut locks, mut waits) = (Vec::new(), Vec::new(), Vec::new());
    let mut direction = 1.0;
    for i in 0..frames {
        if i % 10 == 0 {
            direction = -direction;
        }
        env.surface.scroll_by(direction * 400.0);
        env.view = Rect {
            w: 600.0 + f32::from((i % 200) as u16),
            ..VIEW
        };
        let (acquired, waited) = env.pool.ui_lock_counts();
        run.sample(|| env.frame(BUDGET));
        let (acquired_after, waited_after) = env.pool.ui_lock_counts();
        sched.push(env.surface.schedule_time().as_nanos() as u64);
        locks.push(acquired_after - acquired);
        waits.push(waited_after - waited);
    }
    let micros = |nanos: u64| nanos as f64 / 1000.0;
    run.note("sched_p99_us", micros(percentile(&mut sched, 99)));
    run.note(
        "sched_max_us",
        micros(sched.iter().copied().max().unwrap_or(0)),
    );
    run.note(
        "lock_acquisitions_mean",
        locks.iter().sum::<u64>() as f64 / f64::from(frames),
    );
    run.note("lock_acquisitions_p99", percentile(&mut locks, 99) as f64);
    run.note(
        "lock_acquisitions_max",
        locks.last().copied().unwrap_or(0) as f64,
    );
    run.note("lock_hold_max_us", micros(env.pool.ui_lock_hold_max()));
    run.note("lock_wait_p99_us", micros(percentile(&mut waits, 99)));
    run.note(
        "lock_wait_max_us",
        micros(waits.last().copied().unwrap_or(0)),
    );
}

fn fold(run: &mut Run) {
    // row 100,000 is a parent of the 50,000 rows after it
    let list = PerfList::new(ROWS, |id| u8::from((100_001..=150_000).contains(&id)));
    let mut env = Env::new(&list, 0);
    env.anchor_at(99_990, 0.0);
    env.settle();
    // prepare both states, so a toggle needs no prepare
    env.surface.set_folded(100_000, true);
    env.settle();
    env.surface.set_folded(100_000, false);
    env.settle();
    for step in 0..300 {
        let folded = step % 2 == 0;
        run.sample(|| {
            env.surface.set_folded(100_000, folded);
            env.frame(Duration::ZERO)
        });
    }
    run.note("hidden_rows", 50_000.0);
}

fn set_rows_big(run: &mut Run) {
    let mut list = base_list().clone();
    let mut env = Env::new(&list, 0);
    env.anchor_at(150_000, 0.0);
    env.settle();
    for round in 0..100usize {
        // 1,000 rows spread over the list change revision
        let at: Vec<usize> = (0..1000).map(|k| 7 + k * 299 + round % 3).collect();
        let changes: Vec<Change> = at
            .iter()
            .map(|&i| Change {
                old: i..i + 1,
                new: i..i + 1,
            })
            .collect();
        let next = list.bump(&at);
        run.sample(|| env.surface.set_rows(next.clone(), &changes));
        list = next;
        env.frame(Duration::from_secs(10));
    }
    run.note("changes", 1000.0);
}

/// Two lists of `LARGE` rows without a row in common.
fn large_lists() -> [PerfList; 2] {
    [1, 2].map(|part| {
        let rows = (0..LARGE as u64).map(|id| PerfRow(Arc::new((id * 2 + part, 0, 0))));
        let rows: Vec<PerfRow> = rows.collect();
        let pages = rows.chunks(PAGE).map(|c| Arc::new(c.to_vec())).collect();
        PerfList {
            pages: Arc::new(pages),
            len: LARGE,
        }
    })
}

/// A snapshot with none of the rows of the last one, as when a view shows
/// another document.
fn replace(run: &mut Run) {
    let lists = large_lists();
    let mut env = Env::new(&lists[0], 0);
    env.settle();
    let all = [Change {
        old: 0..LARGE,
        new: 0..LARGE,
    }];
    for round in 1..60usize {
        let next = lists[round % 2].clone();
        run.sample(|| env.surface.set_rows(next, &all));
        env.frame(Duration::from_secs(10));
    }
    run.note("rows", LARGE as f64);
}

/// The same change through an empty surface, which `adopt` swaps in.
fn fill(run: &mut Run) {
    let lists = large_lists();
    let mut env = Env::new(&lists[0], 0);
    env.settle();
    let prepare = Arc::new(PerfPrepare {
        shapes: ShapeCache::new(DEFAULT_CACHE_BYTES),
    });
    let all = [Change {
        old: 0..LARGE,
        new: 0..LARGE,
    }];
    for round in 1..60usize {
        let next = lists[round % 2].clone();
        let mut built = Surface::new(prepare.clone(), &env.pool);
        run.sample(|| {
            built.fill(next, [], VIEW.w);
            env.surface.adopt(&mut built, &all);
        });
        env.frame(Duration::from_secs(10));
    }
    run.note("rows", LARGE as f64);
}

fn index(run: &mut Run) {
    static CLOCK: AtomicU64 = AtomicU64::new(0x9E37_79B9_7F4A_7C15);
    let mut index = HeightIndex::new();
    let rows = (0..1_000_000u64).map(|id| NewRow {
        id,
        height: 20.0 + (id % 17) as f32,
        depth: 0,
        data: (),
    });
    index.splice(0..0, rows, &mut Vec::new());
    let total = index.total();
    let next = || {
        // xorshift: cheap, deterministic, and not a pattern the cache likes
        let mut x = CLOCK.load(Ordering::Relaxed);
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        CLOCK.store(x, Ordering::Relaxed);
        x
    };
    // a sample is one query of a mix, 1,000 samples
    for k in 0..1000u64 {
        let r = next();
        let i = (r % 1_000_000) as usize;
        let sink = match k % 5 {
            0 => run.sample(|| index.top(i)).to_bits(),
            1 => run
                .sample(|| index.row_at((r % 1000) as f64 / 1000.0 * total))
                .map_or(0, |row| row as u64),
            2 => run
                .sample(|| index.find(i as u64))
                .map_or(0, |row| row as u64),
            3 => {
                run.sample(|| {
                    index.edit(&index.cursor(i), Some(20.0 + (r % 13) as f32), None);
                });
                0
            }
            _ => run.sample(|| {
                let mut c = index.cursor(i);
                for _ in 0..8 {
                    index.skip(&mut c);
                }
                c.index() as u64
            }),
        };
        std::hint::black_box(sink);
    }
    run.note("rows", 1_000_000.0);
}
