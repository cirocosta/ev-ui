//! Perf cases of the grid, for `ev-gauge`, under the `perf` feature
//! (registered in `perf::CASES`).
//!
//! Every sample is one full frame through the driver (input, build,
//! layout, hash, paint, null render) with the fixed-metrics shaper and a
//! focused grid of 200 x 60 cells. The lines are built before the first
//! sample; what changes between samples (revisions, arriving lines) is
//! done outside the clock, since it stands for the data plane's work.

// fixture arithmetic on counts far below any precision or width limit
#![allow(clippy::cast_precision_loss)]

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::render::NullRenderer;
use ev_draw::text::{FixedShaper, ShapeCache};
use ev_gauge::Run;
use ev_host::{Event, Pointer, PointerKind, Script, Time, WindowId, WindowOptions};

use crate::grid::{CursorShape, GridCursor, GridLines, GridStyle, GridView, LineBuf, attr};
use crate::{App, Driver, Id, NullPresenter, PaintCx, Theme, Ui};

const SAMPLES: usize = 60;
const COLS: usize = 200;
const ROWS: usize = 60;
/// A 10 px font on the fixed shaper: 6 x 14 px cells.
const WIDTH: f32 = 6.0 * COLS as f32;
const HEIGHT: f32 = 14.0 * ROWS as f32;
const GRID: Id = Id::new("grid");

/// One line: 200 cells in four runs (plain, colored, bold, inverse).
struct PerfLine {
    id: u64,
    rev: u64,
    text: String,
}

fn line(id: u64, rev: u64) -> PerfLine {
    let mut text = String::with_capacity(COLS);
    let mut n = id.wrapping_mul(2_654_435_761).wrapping_add(rev * 97);
    while text.len() < COLS {
        n = n.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        text.push(char::from(b'a' + u8::try_from((n >> 33) % 26).unwrap_or(0)));
        if (n >> 40).is_multiple_of(6) && text.len() < COLS {
            text.push(' ');
        }
    }
    text.truncate(COLS);
    PerfLine { id, rev, text }
}

/// The lines of a grid: a window of `all` that slides as output arrives.
struct Source {
    all: Vec<Arc<PerfLine>>,
    start: usize,
    len: usize,
}

impl GridLines for Source {
    fn len(&self) -> usize {
        self.len
    }

    fn id(&self, at: usize) -> u64 {
        self.all[self.start + at].id
    }

    fn revision(&self, at: usize) -> u64 {
        self.all[self.start + at].rev
    }

    fn fill(&self, at: usize, out: &mut LineBuf) {
        let l = &self.all[self.start + at];
        let (a, b, c) = (COLS / 4, COLS / 2, 3 * COLS / 4);
        out.cells = u16::try_from(COLS).unwrap_or(0);
        out.copy_cells = out.cells;
        out.push_ascii(0, &l.text[..a], 0xc5_c8_c6, 0x1d_1f_21, 0);
        out.push_ascii(
            u16::try_from(a).unwrap_or(0),
            &l.text[a..b],
            0xcc_66_66,
            0x1d_1f_21,
            0,
        );
        out.push_ascii(
            u16::try_from(b).unwrap_or(0),
            &l.text[b..c],
            0xb5_bd_68,
            0x1d_1f_21,
            attr::BOLD,
        );
        out.push_ascii(
            u16::try_from(c).unwrap_or(0),
            &l.text[c..],
            0x1d_1f_21,
            0x81_a2_be,
            attr::INVERSE,
        );
    }

    fn cursor(&self) -> Option<GridCursor> {
        Some(GridCursor {
            line: self.len - 1,
            col: 7,
            shape: CursorShape::Block,
        })
    }
}

struct GridApp {
    view: GridView,
    source: Rc<RefCell<Source>>,
}

impl App for GridApp {
    fn build(&mut self, ui: &mut Ui) {
        let source = self.source.borrow();
        self.view.declare(ui, &*source);
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        let source = self.source.borrow();
        self.view.paint(cx, &*source);
    }
}

type Bench = Script<Driver<GridApp, NullPresenter>>;

struct Fixture {
    script: Bench,
    window: WindowId,
    source: Rc<RefCell<Source>>,
}

/// A focused grid over `lines` lines of `all`, the window settled.
fn bench(all: Vec<Arc<PerfLine>>, lines: usize) -> Fixture {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 16);
    let atlas = Atlas::default();
    let renderer = NullRenderer::new(arena.clone(), heap, atlas.clone());
    let shaper = Arc::new(FixedShaper);
    let theme = Theme::dark(&*shaper);
    let source = Rc::new(RefCell::new(Source {
        all,
        start: 0,
        len: lines,
    }));
    let view = GridView::new(
        GRID,
        shaper.clone(),
        Arc::new(ShapeCache::default()),
        atlas.clone(),
        arena.clone(),
        GridStyle {
            family: "mono".into(),
            size: 10.0,
            line_height: 1.4,
        },
    );
    let options = WindowOptions {
        size: (WIDTH, HEIGHT),
        ..WindowOptions::default()
    };
    let driver = Driver::new(
        GridApp {
            view,
            source: source.clone(),
        },
        NullPresenter(renderer),
        shaper,
        atlas,
        arena,
        options,
        theme,
    );
    let mut script = Script::new(driver);
    let window = script.windows()[0];
    script.send(
        window,
        Event::Resized {
            size: (WIDTH, HEIGHT),
            scale: 2.0,
        },
    );
    settle(&mut script, window);
    // a press inside the grid focuses it
    for kind in [PointerKind::Down, PointerKind::Up] {
        script.send(
            window,
            Event::Pointer(Pointer {
                kind,
                position: (3.0, 3.0),
                button: Some(ev_host::Button::Left),
                clicks: 1,
                modifiers: ev_host::Modifiers::NONE,
                time: Time::default(),
            }),
        );
    }
    settle(&mut script, window);
    Fixture {
        script,
        window,
        source,
    }
}

fn settle(script: &mut Bench, window: WindowId) {
    while script.frame(window) {}
}

/// A frame that nothing asked for: the window becomes visible again, so
/// whatever the application changed since shows.
fn nudge(script: &mut Bench, window: WindowId) {
    script.send(window, Event::Visibility(true));
    script.frame(window);
}

fn screen(rev: u64) -> Vec<Arc<PerfLine>> {
    (1..=ROWS as u64)
        .map(|id| Arc::new(line(id, rev)))
        .collect()
}

fn built(f: &Fixture) -> u64 {
    f.script.handler().app().view.stats().built
}

/// A focused 200 x 60 grid that nothing happens to: no line is built.
pub fn steady(run: &mut Run) {
    let mut f = bench(screen(1), ROWS);
    for _ in 0..40 {
        nudge(&mut f.script, f.window);
    }
    let before = built(&f);
    for _ in 0..300 {
        run.sample(|| nudge(&mut f.script, f.window));
    }
    run.note("chunks_built", (built(&f) - before) as f64);
}

/// A full-screen redraw: every one of the 60 lines has a new revision, so
/// 60 chunks of 200 cells are built on the UI thread.
pub fn redraw(run: &mut Run) {
    // two screens' worth of revisions to alternate between
    let revisions: Vec<Vec<Arc<PerfLine>>> =
        (0..SAMPLES as u64 + 8).map(|r| screen(r + 1)).collect();
    let mut f = bench(revisions[0].clone(), ROWS);
    let before = built(&f);
    for (n, screen) in revisions.iter().enumerate() {
        f.source.borrow_mut().all.clone_from(screen);
        if n < 8 {
            nudge(&mut f.script, f.window);
            continue;
        }
        run.sample(|| nudge(&mut f.script, f.window));
    }
    let frames = revisions.len() as f64;
    run.note(
        "chunks_built_per_frame",
        (built(&f) - before) as f64 / frames,
    );
}

/// The view is at the bottom while 2,000 lines arrive per frame: the grid
/// builds only the 60 it shows.
pub fn scroll_burst(run: &mut Run) {
    const BATCH: usize = 2000;
    const HISTORY: usize = 5000;
    let frames = SAMPLES + 8;
    let total = HISTORY + frames * BATCH;
    let all: Vec<Arc<PerfLine>> = (0..total as u64)
        .map(|id| Arc::new(line(id + 1, 1)))
        .collect();
    let mut f = bench(all, HISTORY);
    let before = built(&f);
    for n in 0..frames {
        {
            let mut s = f.source.borrow_mut();
            s.start += BATCH;
        }
        if n < 8 {
            nudge(&mut f.script, f.window);
            continue;
        }
        run.sample(|| nudge(&mut f.script, f.window));
    }
    run.note(
        "chunks_built_per_frame",
        (built(&f) - before) as f64 / frames as f64,
    );
    run.note("lines_per_frame", BATCH as f64);
}
