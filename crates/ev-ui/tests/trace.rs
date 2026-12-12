//! A surface's rows in the layout dump and the guides: with tracing on the
//! dump lists each row with its text lines and shapes; tracing changes
//! nothing that is drawn; the guides add instances for rows. One test,
//! because `set_trace` is the process's.

#[path = "ui/common/mod.rs"]
mod common;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use common::Rig;
use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::chunk::set_trace;
use ev_draw::color::Paint;
use ev_draw::frame::Slot;
use ev_draw::geom::{Point, Rect, Size};
use ev_draw::instance::Instance;
use ev_draw::text::{FixedShaper, FontId, Lines, StyleRun, TextStyle, shape};
use ev_host::Event;
use ev_ui::surface::{Change, Pool, Prepare, PrepareCx, Prepared, Row, RowList, Surface};
use ev_ui::{Guides, Id, Style, SurfaceView, Ui};

const VIEW: Id = Id::new("list");

#[derive(Clone)]
struct R(u64);

impl Row for R {
    fn id(&self) -> u64 {
        self.0
    }

    fn rev(&self) -> u32 {
        0
    }

    fn depth(&self) -> u8 {
        0
    }
}

#[derive(Clone)]
struct List(Arc<Vec<R>>);

impl RowList for List {
    type Row = R;

    fn len(&self) -> usize {
        self.0.len()
    }

    fn get(&self, index: usize) -> Option<R> {
        self.0.get(index).cloned()
    }
}

/// A 40 point row: a background, and one line of text at (8, 6) in a
/// 12 point line (size 10: six wide a character).
struct Painter;

impl Prepare for Painter {
    type Row = R;

    fn estimate(&self, _: &R, _: f32) -> f32 {
        40.0
    }

    fn prepare(&self, row: &R, cx: &mut PrepareCx<'_>) -> Prepared {
        cx.builder.back(Instance::quad(
            Rect::new(0.0, 0.0, cx.width, 40.0),
            Paint::indexed(1),
        ));
        let style = TextStyle {
            font: FontId(0),
            size: 10.0,
            line_height: 12.0,
            paint: Paint::indexed(3),
            underline: false,
            strike: false,
            background: None,
        };
        let text = format!("row {}", row.0);
        let runs = [StyleRun {
            len: u32::try_from(text.len()).unwrap_or(0),
            style,
        }];
        let shaped = Arc::new(shape(&FixedShaper, &text, &runs));
        let mut lines = Lines::default();
        shaped.wrap(None, &mut lines);
        cx.builder.text(
            Point::new(8.0, 6.0),
            &shaped,
            &Arc::new(lines),
            cx.shaper,
            cx.atlas,
            cx.scale,
        );
        Prepared {
            height: 40.0,
            chunk: cx.builder.finish(Size::new(cx.width, 40.0), cx.arena),
        }
    }
}

struct Env {
    rig: Rig,
    pool: Rc<Pool>,
}

fn env(trace: bool, guides: Option<Guides>) -> Env {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 14);
    let atlas = Atlas::default();
    let pool = Rc::new(Pool::inline(
        Arc::new(FixedShaper),
        atlas.clone(),
        arena.clone(),
    ));
    let mut surface = Surface::new(Arc::new(Painter), &pool);
    surface.set_rows(
        List(Arc::new((1..=20).map(R).collect())),
        &[Change {
            old: 0..0,
            new: 0..20,
        }],
    );
    surface.scroll_to_top();
    let mut view = SurfaceView::new(VIEW, surface);
    view.set_describe(|row: &R| format!("test row {}", row.0));
    let view = Rc::new(RefCell::new(view));
    let v = view.clone();
    let on = Rc::new(Cell::new(trace));
    let mut rig = Rig::with_parts(
        200.0,
        100.0,
        1.0,
        (atlas, arena, heap),
        move |ui: &mut Ui| {
            ui.set_trace(on.get());
            ui.set_guides(guides);
            let v = v.clone();
            ui.container(Id::new("root"), &Style::row().grow(), move |ui| {
                v.borrow_mut().declare(ui);
            });
        },
    );
    let painted = view.clone();
    rig.app().paint = Some(Box::new(move |cx| painted.borrow_mut().paint(cx)));
    rig.send(Event::Visibility(true));
    let mut env = Env { rig, pool };
    for _ in 0..200 {
        env.pool.run_pending(usize::MAX);
        if !env.rig.frame() {
            break;
        }
    }
    env
}

fn drawn(env: &Env) -> Vec<(Instance, Slot)> {
    env.rig.driver().presenter().0.resolved().collect()
}

#[test]
fn rows_are_in_the_dump_with_tracing_and_tracing_draws_nothing_more() {
    set_trace(false);
    let off = env(false, None);
    set_trace(true);
    let on = env(true, None);
    assert_eq!(drawn(&off), drawn(&on), "tracing does not change the frame");
    assert!(
        !off.rig.driver().layout_json().contains("\"surface\""),
        "nothing is reported with tracing off"
    );

    let json = on.rig.driver().layout_json();
    let rows: Vec<&str> = json
        .lines()
        .filter(|l| l.contains("\"kind\":\"row\""))
        .collect();
    assert!(rows.len() >= 3, "{json}");
    assert!(rows[0].contains("\"name\":\"test row 1\""), "{}", rows[0]);
    assert!(rows[0].contains("\"rect\":[0,0,200,40]"), "{}", rows[0]);
    assert!(rows[1].contains("\"rect\":[0,40,200,40]"), "{}", rows[1]);
    // the text line of the first row: at (8, 6), twelve high, and the box
    let text = json
        .lines()
        .find(|l| l.contains("\"kind\":\"text\"") && l.contains("\"surface\""))
        .expect("a text line of a row");
    assert!(text.contains("\"rect\":[8,6,30,12]"), "{text}");
    assert!(text.contains("\"size\":10"), "{text}");
    assert!(
        json.lines()
            .any(|l| l.contains("\"kind\":\"box\"") && l.contains("[0,0,200,40]")),
        "the row's background is a box"
    );

    // the guides draw the rows too
    let plain = drawn(&on).len();
    let guided = env(true, Some(Guides::BASELINES | Guides::LEFTS));
    assert!(
        drawn(&guided).len() >= plain + 2 * 2,
        "a baseline and a tick per line"
    );
}
