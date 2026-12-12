//! A window with one grid, for the `grid_*` tests.
//!
//! The fixed-metrics shaper gives exact numbers. The font is 10 px, so a
//! narrow character advances 6 px and a wide one 12 px; with the line
//! height 1.4 a line is 14 px tall and its baseline is 10 px down. The
//! window is 300 x 200 logical pixels, so the grid is 50 columns by 14
//! rows, and cell (c, r) starts at (6c, 14r).

// each test file uses a different part of this shared module
#![allow(
    dead_code,
    clippy::cast_precision_loss,
    clippy::many_single_char_names,
    clippy::struct_field_names,
    clippy::unnecessary_wraps
)]

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::{Atlas, GlyphKey};
use ev_draw::frame::SlotId;
use ev_draw::instance::Instance;
use ev_draw::text::{FixedShaper, FontId, FontMetrics, ShapeCache, ShapedGlyph, Shaper, StyleRun};
use ev_host::Script;
use ev_ui::grid::{
    CursorShape, GridColors, GridCursor, GridEvent, GridLines, GridResponse, GridStyle, GridView,
    LineBuf, LineOrigin, attr,
};
use ev_ui::{Id, Sizing, Style, Ui};

use crate::common::{Rig, driver_shaped, events};

pub const CELL: f32 = 6.0;
pub const LINE: f32 = 14.0;
pub const FG: u32 = 0xc5_c8_c6;
pub const BG: u32 = 0x1d_1f_21;
pub const GRID: Id = Id::new("grid");

/// The fixed shaper, counting how many texts it is asked to shape.
pub struct Counting {
    pub shapes: AtomicUsize,
}

impl Shaper for Counting {
    fn font(&self, family: &str, weight: u16, italic: bool) -> FontId {
        FixedShaper.font(family, weight, italic)
    }

    fn metrics(&self, font: FontId) -> FontMetrics {
        FixedShaper.metrics(font)
    }

    fn shape(&self, text: &str, runs: &[StyleRun], out: &mut Vec<ShapedGlyph>) {
        self.shapes.fetch_add(1, Ordering::Relaxed);
        FixedShaper.shape(text, runs, out);
    }

    fn rasterize(&self, key: GlyphKey, out: &mut ev_draw::atlas::Bitmap) {
        FixedShaper.rasterize(key, out);
    }
}

/// A piece of a test line.
#[derive(Clone)]
pub struct Seg {
    pub col: u16,
    pub text: String,
    pub fg: u32,
    pub bg: u32,
    pub attrs: u8,
}

#[derive(Clone)]
pub struct TLine {
    pub id: u64,
    pub rev: u64,
    pub cells: u16,
    pub copy: u16,
    pub wraps: bool,
    pub segs: Vec<Seg>,
}

impl TLine {
    /// A line of one plain run.
    pub fn plain(id: u64, text: &str) -> Self {
        let cells = u16::try_from(wide_cells(text)).unwrap();
        Self {
            id,
            rev: 1,
            cells: 50,
            copy: cells,
            wraps: false,
            segs: vec![Seg {
                col: 0,
                text: text.into(),
                fg: FG,
                bg: BG,
                attrs: 0,
            }],
        }
    }

    pub fn wrapping(mut self) -> Self {
        self.wraps = true;
        self
    }

    pub fn with_seg(mut self, col: u16, text: &str, fg: u32, bg: u32, attrs: u8) -> Self {
        self.segs.push(Seg {
            col,
            text: text.into(),
            fg,
            bg,
            attrs,
        });
        self
    }
}

/// The cells a text takes: 2 for a wide character.
pub fn wide_cells(text: &str) -> usize {
    text.chars().map(|c| usize::from(width(c))).sum()
}

pub fn width(c: char) -> u8 {
    let n = u32::from(c);
    if (0x1100..=0x115f).contains(&n)
        || (0x2e80..=0xa4cf).contains(&n)
        || (0xac00..=0xd7a3).contains(&n)
        || (0xff00..=0xff60).contains(&n)
        || (0x1f300..=0x1faff).contains(&n)
    {
        2
    } else {
        1
    }
}

pub struct Lines {
    pub lines: Vec<TLine>,
    pub cursor: Option<GridCursor>,
    pub epoch: u64,
    pub style_rev: u64,
    pub fills: Cell<u64>,
    pub ids: Cell<u64>,
    pub origin: Option<LineOrigin>,
}

impl Lines {
    pub fn texts(texts: &[&str]) -> Self {
        Self {
            lines: texts
                .iter()
                .enumerate()
                .map(|(i, t)| TLine::plain(i as u64 + 1, t))
                .collect(),
            cursor: None,
            epoch: 0,
            style_rev: 0,
            fills: Cell::new(0),
            ids: Cell::new(0),
            origin: None,
        }
    }

    /// `n` numbered lines, ids from 1.
    pub fn numbered(n: usize) -> Self {
        let mut l = Self::texts(&[]);
        for i in 0..n {
            l.push(&format!("line {i}"));
        }
        l
    }

    pub fn push(&mut self, text: &str) {
        let id = self.lines.last().map_or(1, |l| l.id + 1);
        self.lines.push(TLine::plain(id, text));
    }

    /// Changes a line's text and revision.
    pub fn set(&mut self, i: usize, text: &str) {
        let l = &mut self.lines[i];
        *l = TLine {
            rev: l.rev + 1,
            ..TLine::plain(l.id, text)
        };
    }
}

impl GridLines for Lines {
    fn len(&self) -> usize {
        self.lines.len()
    }

    fn id(&self, i: usize) -> u64 {
        self.ids.set(self.ids.get() + 1);
        self.lines[i].id
    }

    fn origin(&self) -> Option<LineOrigin> {
        self.origin
    }

    fn revision(&self, i: usize) -> u64 {
        self.lines[i].rev
    }

    fn style_revision(&self) -> u64 {
        self.style_rev
    }

    fn epoch(&self) -> u64 {
        self.epoch
    }

    fn fill(&self, i: usize, out: &mut LineBuf) {
        self.fills.set(self.fills.get() + 1);
        let l = &self.lines[i];
        out.cells = l.cells;
        out.copy_cells = l.copy;
        out.wraps = l.wraps;
        for s in &l.segs {
            if s.text.is_ascii() {
                out.push_ascii(s.col, &s.text, s.fg, s.bg, s.attrs);
            } else {
                out.push_text(s.col, &s.text, s.fg, s.bg, s.attrs, |c| {
                    c.chars().next().map_or(1, width)
                });
            }
        }
    }

    fn cursor(&self) -> Option<GridCursor> {
        self.cursor
    }
}

/// What the last frame drew, in window coordinates `[x, y, w, h]`.
#[derive(Default, Clone)]
pub struct Drawn {
    /// Glyphs (instances with an atlas slot).
    pub glyphs: Vec<[f32; 4]>,
    /// Plain rectangles of the chunks' back and fore, with their fills.
    pub backs: Vec<([f32; 4], ev_draw::color::Paint)>,
    pub strokes: Vec<([f32; 4], ev_draw::color::Paint)>,
    pub mid: Vec<([f32; 4], ev_draw::color::Paint)>,
    pub over: Vec<([f32; 4], ev_draw::color::Paint)>,
    pub over_borders: Vec<[f32; 4]>,
}

pub struct Grid {
    pub rig: Rig,
    pub view: Rc<RefCell<GridView>>,
    pub lines: Rc<RefCell<Lines>>,
    pub drawn: Rc<RefCell<Drawn>>,
    pub response: Rc<RefCell<Option<GridResponse>>>,
    pub shaper: Arc<Counting>,
    pub atlas: Atlas,
}

pub fn style() -> GridStyle {
    GridStyle {
        family: "mono".into(),
        size: 10.0,
        line_height: 1.4,
    }
}

impl Grid {
    pub fn new(lines: Lines) -> Grid {
        Self::sized(300.0, 200.0, 1.0, lines)
    }

    pub fn sized(width: f32, height: f32, scale: f32, lines: Lines) -> Grid {
        Self::recording(width, height, scale, lines, true, None)
    }

    /// A grid whose frames are not recorded (recording allocates), for
    /// the allocation tests.
    pub fn quiet(lines: Lines) -> Grid {
        Self::recording(300.0, 200.0, 1.0, lines, false, None)
    }

    pub fn clipped(lines: Lines, clip: Rc<Cell<f32>>) -> Grid {
        Self::recording(300.0, 200.0, 1.0, lines, true, Some(clip))
    }

    fn recording(
        width: f32,
        height: f32,
        scale: f32,
        lines: Lines,
        record: bool,
        clip: Option<Rc<Cell<f32>>>,
    ) -> Grid {
        let heap = Arc::new(HeapBlocks::new());
        let arena = Arena::new(heap.clone(), 1 << 14);
        let atlas = Atlas::default();
        let shaper = Arc::new(Counting {
            shapes: AtomicUsize::new(0),
        });
        let view = Rc::new(RefCell::new(GridView::new(
            GRID,
            shaper.clone(),
            Arc::new(ShapeCache::default()),
            atlas.clone(),
            arena.clone(),
            style(),
        )));
        let lines = Rc::new(RefCell::new(lines));
        let response = Rc::new(RefCell::new(None));
        let (v, l, r) = (view.clone(), lines.clone(), response.clone());
        let build: Box<dyn FnMut(&mut Ui)> = Box::new(move |ui| {
            let lines = l.borrow();
            let declare = |ui: &mut Ui| *r.borrow_mut() = Some(v.borrow_mut().declare(ui, &*lines));
            if let Some(clip) = &clip {
                ui.container(
                    Id::new("viewport"),
                    &Style::column()
                        .size(Sizing::Fixed(clip.get()), Sizing::GROW)
                        .clip(),
                    |ui| {
                        ui.container(
                            Id::new("full"),
                            &Style::column().size(Sizing::Fixed(width), Sizing::GROW),
                            declare,
                        );
                    },
                );
            } else {
                declare(ui);
            }
        });
        let driver = driver_shaped(
            build,
            width,
            height,
            (atlas.clone(), arena, heap.clone()),
            shaper.clone(),
        );
        let script = Script::new(driver);
        let window = script.windows()[0];
        let mut rig = Rig { script, window };
        rig.send(events::resized(width, height, scale));
        let drawn = Rc::new(RefCell::new(Drawn::default()));
        let (v, l, d) = (view.clone(), lines.clone(), drawn.clone());
        rig.app().paint = Some(Box::new(move |cx| {
            v.borrow_mut().paint(cx, &*l.borrow());
            if !record {
                return;
            }
            let frame = cx.frame();
            let at = |i: &Instance, slot: SlotId| {
                let o = frame.slots()[slot.0 as usize].offset;
                [i.rect[0] + o[0], i.rect[1] + o[1], i.rect[2], i.rect[3]]
            };
            let mut out = d.borrow_mut();
            *out = Drawn::default();
            for span in frame.back() {
                for i in heap.read(span.range) {
                    out.backs.push((at(&i, span.slot), i.fill_paint()));
                }
            }
            for span in frame.fore() {
                for i in heap.read(span.range) {
                    if i.glyph_slot().is_some() {
                        out.glyphs.push(at(&i, span.slot));
                    } else {
                        out.strokes.push((at(&i, span.slot), i.fill_paint()));
                    }
                }
            }
            for (i, slot) in frame.mid_instances() {
                out.mid.push((at(i, *slot), i.fill_paint()));
            }
            for (i, slot) in frame.over_instances() {
                if i.border_width() > 0.0 {
                    out.over_borders.push(at(i, *slot));
                } else {
                    out.over.push((at(i, *slot), i.fill_paint()));
                }
            }
        }));
        let mut grid = Grid {
            rig,
            view,
            lines,
            drawn,
            response,
            shaper,
            atlas,
        };
        grid.settle();
        grid
    }

    pub fn settle(&mut self) {
        self.rig.settle();
    }

    /// Sends the event and draws the frames it asks for.
    pub fn send(&mut self, event: ev_host::Event) {
        self.rig.send(event);
        self.rig.settle();
    }

    /// Asks for a frame and draws it, as a changed snapshot does.
    pub fn refresh(&mut self) {
        self.rig.send(ev_host::Event::Visibility(true));
        self.rig.settle();
    }

    /// A click inside the grid: focuses it.
    pub fn focus(&mut self) {
        self.send(events::pointer_down(1.0, 1.0));
        self.send(events::pointer_up(1.0, 1.0));
        self.view.borrow_mut().clear_selection();
        self.refresh();
    }

    /// The window point at the middle of cell (`col`, `row`).
    pub fn at(col: u16, row: usize) -> (f32, f32) {
        (
            f32::from(col) * CELL + CELL / 2.0,
            row as f32 * LINE + LINE / 2.0,
        )
    }

    pub fn drag(&mut self, from: (u16, usize), to: (u16, usize)) {
        let (a, b) = (Self::at(from.0, from.1), Self::at(to.0, to.1));
        self.send(events::pointer_down(a.0, a.1));
        self.send(events::pointer_with(
            ev_host::PointerKind::Moved,
            b.0,
            b.1,
            1,
            ev_host::Modifiers::NONE,
        ));
        self.send(events::pointer_up(b.0, b.1));
    }

    pub fn events(&self) -> Vec<GridEvent> {
        self.view.borrow_mut().take_events().collect()
    }

    pub fn response(&self) -> GridResponse {
        self.response.borrow().clone().expect("a frame was built")
    }

    pub fn drawn(&self) -> Drawn {
        self.drawn.borrow().clone()
    }

    pub fn built(&self) -> u64 {
        self.view.borrow().stats().built
    }
}

pub fn cursor(line: usize, col: u16, shape: CursorShape) -> Option<GridCursor> {
    Some(GridCursor { line, col, shape })
}

pub fn default_colors() -> GridColors {
    GridColors {
        foreground: FG,
        background: BG,
        cursor: FG,
        selection: 0x5a_82_c8,
    }
}

pub const BOLD: u8 = attr::BOLD;
