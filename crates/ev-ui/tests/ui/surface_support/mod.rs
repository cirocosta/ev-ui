//! Fixtures shared by the surface tests: a row type, a `Vec`-backed row
//! list, a prepare that wraps text through `FixedShaper` (so heights depend
//! on width), and a rig that owns the renderer.
// each test binary uses a part of this module
#![allow(
    dead_code,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation
)]

use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::{Atlas, Bitmap, GlyphKey};
use ev_draw::color::{Paint, Palette, Rgba};
use ev_draw::frame::Frame;
use ev_draw::geom::{Point, Rect, Scale, Size};
use ev_draw::instance::Instance;
use ev_draw::render::{NullRenderer, Renderer};
use ev_draw::text::{FixedShaper, FontId, Lines, StyleRun, TextStyle, shape};
pub use ev_ui::surface::RowList;
use ev_ui::surface::{Change, Pool, Prepare, PrepareCx, Prepared, Row, Surface, SurfaceLayout};

pub const LINE: f32 = 12.0;
pub const PAD: f32 = 8.0;

#[derive(Debug)]
pub struct TestRow {
    pub id: u64,
    pub rev: u32,
    pub depth: u8,
    pub words: u32,
}

#[derive(Clone, Debug)]
pub struct R(pub Arc<TestRow>);

impl std::ops::Deref for R {
    type Target = TestRow;

    fn deref(&self) -> &TestRow {
        &self.0
    }
}

impl Row for R {
    fn id(&self) -> u64 {
        self.id
    }

    fn rev(&self) -> u32 {
        self.rev
    }

    fn depth(&self) -> u8 {
        self.depth
    }
}

#[derive(Clone)]
pub struct TestList(pub Arc<Vec<R>>);

impl RowList for TestList {
    type Row = R;

    fn len(&self) -> usize {
        self.0.len()
    }

    fn get(&self, index: usize) -> Option<R> {
        self.0.get(index).cloned()
    }
}

pub fn row(id: u64, depth: u8) -> R {
    R(Arc::new(TestRow {
        id,
        rev: 0,
        depth,
        words: 3 + u32::try_from(id * 7 % 30).unwrap(),
    }))
}

/// Rows with ids `1..=n`, all at depth 0.
pub fn rows(n: usize) -> TestList {
    TestList(Arc::new((1..=n as u64).map(|id| row(id, 0)).collect()))
}

/// The change that installs a first snapshot.
pub fn everything(list: &TestList) -> Vec<Change> {
    vec![Change {
        old: 0..0,
        new: 0..list.len(),
    }]
}

/// A snapshot with `extra` inserted at `at`, and its change.
pub fn insert(list: &TestList, at: usize, extra: Vec<R>) -> (TestList, Vec<Change>) {
    let mut rows = (*list.0).clone();
    let n = extra.len();
    rows.splice(at..at, extra);
    let change = Change {
        old: at..at,
        new: at..at + n,
    };
    (TestList(Arc::new(rows)), vec![change])
}

/// A snapshot without `range`, and its change.
pub fn remove(list: &TestList, range: Range<usize>) -> (TestList, Vec<Change>) {
    let mut rows = (*list.0).clone();
    rows.drain(range.clone());
    let change = Change {
        old: range.clone(),
        new: range.start..range.start,
    };
    (TestList(Arc::new(rows)), vec![change])
}

/// A snapshot where row `at` has a higher revision and more words.
pub fn grow(list: &TestList, at: usize, words: u32) -> (TestList, Vec<Change>) {
    let mut rows = (*list.0).clone();
    let old = &rows[at];
    rows[at] = R(Arc::new(TestRow {
        id: old.id,
        rev: old.rev + 1,
        depth: old.depth,
        words: old.words + words,
    }));
    let change = Change {
        old: at..at + 1,
        new: at..at + 1,
    };
    (TestList(Arc::new(rows)), vec![change])
}

/// Prepares a row as a background quad, a hit region and wrapped text.
/// Its estimate is deliberately off, so replacing it changes heights.
pub struct TextPrepare {
    /// (row id, revision, width) of every prepare, in order.
    pub log: Mutex<Vec<(u64, u32, u32)>>,
    /// Advanced by a millisecond-ish step per prepare, for budget tests.
    pub clock: Arc<AtomicU64>,
    pub step: Duration,
    /// Added to every estimate, for tests where estimates and prepared
    /// heights must differ everywhere.
    pub estimate_extra: f32,
}

impl TextPrepare {
    pub fn new() -> Self {
        Self {
            log: Mutex::new(Vec::new()),
            clock: Arc::new(AtomicU64::new(0)),
            step: Duration::ZERO,
            estimate_extra: 0.0,
        }
    }

    pub fn prepared(&self) -> Vec<u64> {
        self.log.lock().unwrap().iter().map(|e| e.0).collect()
    }
}

impl Prepare for TextPrepare {
    type Row = R;

    fn estimate(&self, row: &R, width: f32) -> f32 {
        let lines = (row.words as f32 * 30.0 / width.max(1.0)).ceil().max(1.0);
        lines * LINE + 2.0 * PAD + self.estimate_extra
    }

    fn prepare(&self, row: &R, cx: &mut PrepareCx<'_>) -> Prepared {
        self.log
            .lock()
            .unwrap()
            .push((row.id, row.rev, cx.width.to_bits()));
        let nanos = u64::try_from(self.step.as_nanos()).unwrap();
        self.clock.fetch_add(nanos, Ordering::SeqCst);
        let text = format!("w{:03} ", row.id % 1000).repeat(row.words as usize);
        let style = TextStyle {
            font: FontId(0),
            size: 10.0,
            line_height: LINE,
            paint: Paint::indexed(2),
            underline: false,
            strike: false,
            background: None,
        };
        let runs = [StyleRun {
            len: u32::try_from(text.len()).unwrap(),
            style,
        }];
        let shaped = Arc::new(shape(cx.shaper, &text, &runs));
        let mut lines = Lines::default();
        shaped.wrap(Some(cx.width - 2.0 * PAD), &mut lines);
        let height = lines.size.h + 2.0 * PAD;
        let rect = Rect::new(0.0, 0.0, cx.width, height);
        cx.builder.back(Instance::quad(rect, Paint::indexed(1)));
        cx.builder.hit(rect, row.id);
        cx.builder.text(
            Point::new(PAD, PAD),
            &shaped,
            &Arc::new(lines),
            cx.shaper,
            cx.atlas,
            cx.scale,
        );
        let chunk = cx.builder.finish(Size::new(cx.width, height), cx.arena);
        Prepared { height, chunk }
    }
}

pub type TestSurface = Surface<TestList, TextPrepare>;

/// always exercise the operation. with `probe`, also count its index visits.
pub fn count_index_steps<L, P, T>(
    surface: &mut Surface<L, P>,
    work: impl FnOnce(&mut Surface<L, P>) -> T,
) -> (T, Option<u64>)
where
    L: RowList,
    P: Prepare<Row = L::Row>,
{
    #[cfg(feature = "probe")]
    surface.reset_index_steps();
    let result = work(surface);
    #[cfg(feature = "probe")]
    let steps = Some(surface.index_steps());
    #[cfg(not(feature = "probe"))]
    let steps = None;
    (result, steps)
}

/// The drawing side of a test: arena, atlas, renderer and frame.
pub struct Rig {
    pub arena: Arena,
    pub atlas: Atlas,
    pub renderer: NullRenderer,
    pub frame: Frame,
    pub prepare: Arc<TextPrepare>,
}

impl Rig {
    pub fn new() -> Self {
        Self::with(TextPrepare::new())
    }

    pub fn with(prepare: TextPrepare) -> Self {
        Self::with_atlas(prepare, Atlas::default())
    }

    pub fn with_atlas(prepare: TextPrepare, atlas: Atlas) -> Self {
        let heap = Arc::new(HeapBlocks::new());
        let arena = Arena::new(heap.clone(), 1 << 16);
        Self {
            renderer: NullRenderer::new(arena.clone(), heap, atlas.clone()),
            arena,
            atlas,
            frame: Frame::new(),
            prepare: Arc::new(prepare),
        }
    }

    pub fn inline_pool(&self) -> Pool {
        Pool::inline(
            Arc::new(FixedShaper),
            self.atlas.clone(),
            self.arena.clone(),
        )
    }

    pub fn thread_pool(&self, threads: usize, wake: Arc<dyn Fn() + Send + Sync>) -> Pool {
        Pool::new(
            threads,
            Arc::new(FixedShaper),
            self.atlas.clone(),
            self.arena.clone(),
            wake,
        )
    }

    pub fn surface(&self, pool: &Pool) -> TestSurface {
        let mut surface = Surface::new(Arc::clone(&self.prepare), pool);
        if self.prepare.step > Duration::ZERO {
            let clock = Arc::clone(&self.prepare.clock);
            surface.set_clock(Arc::new(move || {
                Duration::from_nanos(clock.load(Ordering::SeqCst))
            }));
        }
        surface
    }

    /// One frame: layout, paint and a render.
    pub fn frame(
        &mut self,
        surface: &mut TestSurface,
        view: Rect,
        budget: Duration,
    ) -> SurfaceLayout {
        let layout = surface.layout(view, Scale(2.0), budget);
        self.frame
            .begin(Size::new(view.w, view.h), Scale(2.0), Rgba::TRANSPARENT);
        surface.paint(&mut self.frame);
        self.renderer.render(&self.frame, &Palette::default());
        layout
    }
}

pub const VIEW: Rect = Rect {
    x: 0.0,
    y: 0.0,
    w: 400.0,
    h: 600.0,
};

pub const BIG: Duration = Duration::from_secs(10);

/// Lays out repeatedly, running the inline pool in between, until the
/// surface needs no more frames.
pub fn settle(rig: &mut Rig, surface: &mut TestSurface, pool: &Pool, view: Rect) -> SurfaceLayout {
    for _ in 0..50 {
        let layout = rig.frame(surface, view, Duration::ZERO);
        pool.run_pending(usize::MAX);
        if !layout.needs_frame && pool.queued() == 0 {
            return rig.frame(surface, view, Duration::ZERO);
        }
    }
    panic!("the surface did not settle");
}

/// Fills `atlas` with glyphs of a font nothing uses until it starts a new
/// epoch, which makes every chunk built before stale.
pub fn bump_epoch(atlas: &Atlas) {
    let before = atlas.epoch();
    for glyph in 0..100_000 {
        let key = GlyphKey {
            font: FontId(9),
            glyph,
            size_q: 120,
            subpixel: 0,
        };
        atlas.glyph(key, &mut |b: &mut Bitmap| {
            b.width = 16;
            b.height = 16;
            b.data.resize(256, 0xFF);
        });
        if atlas.epoch() != before {
            return;
        }
    }
    panic!("the atlas never started a new epoch");
}
