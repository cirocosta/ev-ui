//! Retained painting: what is shaped, wrapped and rebuilt again, and what
//! the frame draws.

use crate::common;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use common::Rig;
use common::events::{pointer_move, resized, scroll};
use ev_draw::atlas::{Bitmap, GlyphKey};
use ev_draw::color::Paint;
use ev_draw::text::{FixedShaper, FontId, FontMetrics, ShapedGlyph, Shaper, StyleRun, TextStyle};
use ev_host::Event;
use ev_ui::{Anchor, Id, Role, Sizing, Style, Theme, Ui};

const BAR: Id = Id::new("bar");
const BODY: Id = Id::new("body");
const LONG: Id = Id::new("long");
const LONG_FIXED: Id = Id::new("long-fixed");
const SHORT: Id = Id::new("short");
const STATUS: Id = Id::new("status");
const STATUS_TEXT: Id = Id::new("status-text");
const MENU: Id = Id::new("menu");

fn text() -> TextStyle {
    TextStyle {
        font: FontId(0),
        size: 10.0,
        line_height: 12.0,
        paint: Paint::indexed(3),
        underline: false,
        strike: false,
        background: None,
    }
}

#[derive(Default)]
struct Shared {
    status: RefCell<String>,
    bar_height: Cell<f32>,
    menu: Cell<bool>,
}

fn chrome(shared: Rc<Shared>) -> impl FnMut(&mut Ui) + 'static {
    let long = "word ".repeat(20);
    move |ui: &mut Ui| {
        let bar = Style::row()
            .layer()
            .size(Sizing::GROW, Sizing::Fixed(shared.bar_height.get()))
            .fill(Paint::indexed(5))
            .gap(4.0);
        ui.container(BAR, &bar, |ui| {
            for (i, name) in ["one", "two", "three"].into_iter().enumerate() {
                ui.button(Id::new("tab").with(i as u64), name);
            }
        });
        ui.container(BODY, &Style::column().grow(), |ui| {
            ui.label(LONG, &long, &text(), true);
            ui.container(
                Id::new("fixed"),
                &Style::column().width(Sizing::Fixed(200.0)),
                |ui| ui.label(LONG_FIXED, &long, &text(), true),
            );
            ui.label(SHORT, "short", &text(), true);
        });
        let status = Style::row()
            .layer()
            .size(Sizing::GROW, Sizing::Fixed(20.0))
            .fill(Paint::indexed(1));
        ui.container(STATUS, &status, |ui| {
            ui.label(STATUS_TEXT, &shared.status.borrow(), &text(), false);
        });
        if shared.menu.get() {
            ui.floating(
                MENU,
                Anchor::Point(ev_draw::geom::Point::new(10.0, 10.0)),
                &Style::column().fill(Paint::indexed(2)).pad(4.0),
                |ui| {
                    ui.clickable(
                        Id::new("item"),
                        Role::MenuItem,
                        "item",
                        &Style::row().size(Sizing::Fixed(80.0), Sizing::Fixed(20.0)),
                        |_, _| {},
                    );
                },
            );
        }
    }
}

fn rig() -> (Rig, Rc<Shared>) {
    let shared = Rc::new(Shared::default());
    shared.status.replace("ready".into());
    shared.bar_height.set(30.0);
    let rig = Rig::new(400.0, 300.0, 1.0, chrome(shared.clone()));
    (rig, shared)
}

/// Draws one more frame without changing anything.
fn again(rig: &mut Rig) {
    rig.send(Event::Visibility(true));
    assert_eq!(rig.settle(), 1);
}

#[test]
fn the_first_frame_shapes_and_builds_everything() {
    let (rig, _) = rig();
    let s = rig.stats();
    // three button labels, three body texts, the status text
    assert_eq!(s.texts_shaped, 7);
    assert_eq!(s.layers_rebuilt, 3);
    assert!(s.instances_emitted > 20);
    assert_eq!(rig.driver().geometry().len(), s.nodes as usize);
    let first = Rig::new(400.0, 300.0, 1.0, |ui: &mut Ui| {
        ui.label(Id::new("a"), "x", &text(), false);
    });
    assert_eq!(first.stats().texts_shaped, 1);
    assert_eq!(first.stats().layers_rebuilt, 1);
}

#[test]
fn a_second_identical_frame_shapes_nothing_and_rebuilds_nothing() {
    let (mut rig, _) = rig();
    again(&mut rig);
    let s = rig.stats();
    assert_eq!(s.texts_shaped, 0);
    assert_eq!(s.texts_wrapped, 0);
    assert_eq!(s.layers_rebuilt, 0);
    assert_eq!(s.instances_emitted, 0);
    assert_eq!(s.layers, 3, "root, bar, status");
    assert!(s.render.instances > 10, "the frame still draws everything");
}

#[test]
fn changing_one_label_reshapes_one_text_and_rebuilds_one_layer() {
    let (mut rig, shared) = rig();
    shared.status.replace("working".into());
    again(&mut rig);
    let s = rig.stats();
    assert_eq!(s.texts_shaped, 1);
    assert_eq!(s.layers_rebuilt, 1, "only the status layer");
    assert_eq!(s.texts_wrapped, 0);
    // and back to a steady frame
    again(&mut rig);
    assert_eq!(rig.stats().texts_shaped, 0);
    assert_eq!(rig.stats().layers_rebuilt, 0);
}

#[test]
fn a_hover_rebuilds_no_layer() {
    let (mut rig, _) = rig();
    let tab = rig.rect(Id::new("tab").with(2)).expect("tab");
    rig.send(pointer_move(tab.x + 2.0, tab.y + 2.0));
    assert_eq!(rig.settle(), 1);
    let s = rig.stats();
    assert_eq!(s.layers_rebuilt, 0);
    assert_eq!(s.instances_emitted, 1, "only the hover overlay");
    // moving to another button: still nothing rebuilt
    let other = rig.rect(Id::new("tab").with(1)).expect("tab");
    rig.send(pointer_move(other.x + 2.0, other.y + 2.0));
    rig.settle();
    assert_eq!(rig.stats().layers_rebuilt, 0);
    assert_eq!(rig.stats().texts_shaped, 0);
}

#[test]
fn a_resize_wraps_only_the_texts_whose_width_changed() {
    let (mut rig, _) = rig();
    rig.send(resized(500.0, 300.0, 1.0));
    assert_eq!(rig.settle(), 1);
    let s = rig.stats();
    assert_eq!(s.texts_shaped, 0);
    // LONG grows with the window; LONG_FIXED has the same width; SHORT
    // has room either way
    assert_eq!(s.texts_wrapped, 1);
}

#[test]
fn a_taller_bar_moves_the_layers_below_without_rebuilding_them() {
    let (mut rig, shared) = rig();
    shared.bar_height.set(50.0);
    again(&mut rig);
    let s = rig.stats();
    // the bar's own size changed and the body's texts moved with it (root
    // layer); the status layer only moved, so its chunk is drawn again
    assert_eq!(s.layers_rebuilt, 2);
    assert_eq!(s.texts_shaped, 0);
}

#[test]
fn a_theme_switch_rebuilds_no_chunk() {
    let (mut rig, _) = rig();
    let light = Theme::light(&FixedShaper);
    rig.driver_mut().set_theme(light);
    again(&mut rig);
    let s = rig.stats();
    assert_eq!(s.layers_rebuilt, 0);
    assert_eq!(s.texts_shaped, 0);
}

#[test]
fn a_float_opens_and_closes_without_touching_other_layers() {
    let (mut rig, shared) = rig();
    shared.menu.set(true);
    again(&mut rig);
    assert_eq!(rig.stats().layers_rebuilt, 1, "the float's own chunk");
    assert_eq!(rig.stats().layers, 4);
    again(&mut rig);
    assert_eq!(rig.stats().layers_rebuilt, 0);
    shared.menu.set(false);
    again(&mut rig);
    assert_eq!(rig.stats().layers_rebuilt, 0);
    assert_eq!(rig.stats().layers, 3);
}

#[test]
fn scrolling_rebuilds_no_chunk() {
    let mut rig = Rig::new(400.0, 300.0, 1.0, |ui: &mut Ui| {
        ui.scroll(
            Id::new("list"),
            &Style::column().size(Sizing::Fixed(100.0), Sizing::Fixed(60.0)),
            |ui| {
                for i in 0..10u64 {
                    ui.label(Id::new("row").with(i), "row", &text(), false);
                }
            },
        );
    });
    rig.send(scroll(10.0, 10.0, 0.0, -30.0));
    rig.settle();
    let s = rig.stats();
    assert_eq!(s.layers_rebuilt, 0, "the offset lives in the slot");
    assert_eq!(s.texts_shaped, 0);
}

#[test]
fn a_literal_fill_change_rebuilds_the_layer() {
    let color = Rc::new(Cell::new(0xff_u32));
    let shared = color.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        let fill = ev_draw::color::Rgba::hex(shared.get());
        ui.container(
            Id::new("box"),
            &Style::row()
                .layer()
                .size(Sizing::Fixed(10.0), Sizing::Fixed(10.0))
                .fill(fill),
            |_| {},
        );
    });
    color.set(0xff00);
    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(rig.stats().layers_rebuilt, 1);
    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(rig.stats().layers_rebuilt, 0);
}

#[test]
fn a_changed_style_reshapes_and_an_unchanged_one_does_not() {
    let size = Rc::new(Cell::new(10.0f32));
    let shared = size.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        let style = TextStyle {
            size: shared.get(),
            ..text()
        };
        ui.label(Id::new("a"), "same text", &style, false);
    });
    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(rig.stats().texts_shaped, 0);
    size.set(12.0);
    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(rig.stats().texts_shaped, 1);
}

#[test]
fn only_small_labels_keep_their_shaping_across_a_short_absence() {
    for (label, reshapes) in [(String::from("here"), 0), ("x".repeat(512), 1)] {
        let shown = Rc::new(Cell::new(true));
        let flag = shown.clone();
        let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
            if flag.get() {
                ui.label(Id::new("a"), &label, &text(), false);
            }
        });
        shown.set(false);
        again(&mut rig);
        shown.set(true);
        again(&mut rig);
        assert_eq!(rig.stats().texts_shaped, reshapes);
    }
}

#[test]
fn a_color_change_repaints_the_text_without_shaping_it_again() {
    let color = Rc::new(Cell::new(3u8));
    let shared = color.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        let style = TextStyle {
            paint: Paint::indexed(shared.get()),
            ..text()
        };
        ui.label(Id::new("a"), "hello", &style, false);
    });
    color.set(9);
    rig.send(Event::Visibility(true));
    assert_eq!(rig.settle(), 1);
    let s = rig.stats();
    assert_eq!(s.texts_shaped, 0, "color is not part of the shaping key");
    assert_eq!(s.layers_rebuilt, 1, "but the layer's pixels changed");
    let all: Vec<_> = rig.driver().presenter().0.resolved().collect();
    assert_eq!(all.len(), 5, "one glyph per letter");
    assert!(
        all.iter().all(|(i, _)| i.fill_paint() == Paint::indexed(9)),
        "every glyph has the new color"
    );
}

/// A shaper that counts the calls the toolkit makes to the backend.
struct Counting(Arc<AtomicU32>);

impl Shaper for Counting {
    fn font(&self, family: &str, weight: u16, italic: bool) -> FontId {
        FixedShaper.font(family, weight, italic)
    }

    fn metrics(&self, font: FontId) -> FontMetrics {
        FixedShaper.metrics(font)
    }

    fn shape(&self, text: &str, runs: &[StyleRun], out: &mut Vec<ShapedGlyph>) {
        self.0.fetch_add(1, Ordering::SeqCst);
        FixedShaper.shape(text, runs, out);
    }

    fn rasterize(&self, key: GlyphKey, out: &mut Bitmap) {
        FixedShaper.rasterize(key, out);
    }
}

#[test]
fn toggling_a_decoration_repaints_the_text_without_shaping_it_again() {
    // the same label, text, font and color; only one decoration differs
    type Decoration = fn(&mut TextStyle, bool);
    let decorations: [(&str, Decoration); 3] = [
        ("underline", |s, on| s.underline = on),
        ("strike", |s, on| s.strike = on),
        ("background", |s, on| {
            s.background = on.then(|| Paint::indexed(6));
        }),
    ];
    for (name, set) in decorations {
        let on = Rc::new(Cell::new(false));
        let shared = on.clone();
        let calls = Arc::new(AtomicU32::new(0));
        let mut rig = Rig::with_shaper(
            400.0,
            300.0,
            1.0,
            Arc::new(Counting(calls.clone())),
            move |ui: &mut Ui| {
                let mut style = text();
                set(&mut style, shared.get());
                ui.label(Id::new("a"), "hello", &style, false);
            },
        );
        // what the frame draws besides glyphs: the decoration's quads
        let quads = |rig: &Rig| {
            rig.driver()
                .presenter()
                .0
                .resolved()
                .filter(|(i, _)| i.glyph_slot().is_none())
                .count()
        };
        let plain = quads(&rig);
        let before = calls.load(Ordering::SeqCst);
        assert!(before > 0, "the first frame shaped");
        for want in [plain + 1, plain] {
            on.set(!on.get());
            rig.send(Event::Visibility(true));
            assert_eq!(rig.settle(), 1, "{name}");
            let s = rig.stats();
            assert_eq!(s.texts_shaped, 0, "{name}: glyphs are reused");
            assert_eq!(
                calls.load(Ordering::SeqCst),
                before,
                "{name}: the backend was not asked again"
            );
            assert_eq!(s.layers_rebuilt, 1, "{name}: the layer was rebuilt");
            assert_eq!(quads(&rig), want, "{name}: the decoration is drawn");
        }
    }
}

#[test]
fn a_fill_and_a_border_change_that_xor_to_nothing_still_rebuild_the_layer() {
    use ev_draw::color::Rgba;
    // find two literal colors whose packed words differ in the one bit
    // that a border's palette index lands on when rotated by 21
    let color = |v: u8, channel: usize| {
        let mut c = [0u8, 0, 0, 255];
        c[channel] = v;
        Rgba::new(c[0], c[1], c[2], c[3])
    };
    let pair = (0..4)
        .flat_map(|ch| (1..=255u8).map(move |v| (ch, v)))
        .find(|&(ch, v)| (color(v, ch).pack() ^ color(0, ch).pack()) == 1 << 29)
        .expect("a channel holds bit 29");
    let (with, without) = (color(pair.1, pair.0), color(0, pair.0));
    let state = Rc::new(Cell::new(true));
    let flag = state.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        let (fill, border) = if flag.get() {
            (with, Paint::indexed(1))
        } else {
            (without, Paint::indexed(0))
        };
        let style = Style::row()
            .size(Sizing::Fixed(50.0), Sizing::Fixed(20.0))
            .layer()
            .fill(fill)
            .border(1.0, border);
        ui.container(Id::new("box"), &style, |_| {});
    });
    state.set(false);
    rig.send(Event::Visibility(true));
    assert_eq!(rig.settle(), 1);
    assert_eq!(rig.stats().layers_rebuilt, 1, "the pixels changed");
}

/// A tab with a scroll container, shown or hidden by the test; `retain`
/// is what an application does for an inactive tab.
fn tab_rig(shown: &Rc<Cell<bool>>, retain: &Rc<Cell<bool>>) -> Rig {
    let (shown, retain) = (shown.clone(), retain.clone());
    Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        if retain.get() {
            ui.retain_scope(Id::new("tab"));
        }
        if shown.get() {
            ui.container(Id::new("tab"), &Style::column(), |ui| {
                ui.scroll(
                    Id::new("list"),
                    &Style::column().size(Sizing::Fixed(100.0), Sizing::Fixed(100.0)),
                    |ui| {
                        for i in 0..10u64 {
                            let row = Style::row().size(Sizing::Fixed(100.0), Sizing::Fixed(30.0));
                            ui.container(Id::new("row").with(i), &row, |_| {});
                        }
                    },
                );
            });
        }
    })
}

fn first_row_y(rig: &Rig) -> Option<f32> {
    let list = Id::within(Id::new("tab"), Id::new("list"));
    rig.rect(Id::within(list, Id::new("row").with(0)))
        .map(|r| r.y)
}

fn frames_hidden(rig: &mut Rig, shown: &Cell<bool>, n: usize) {
    shown.set(false);
    for _ in 0..n {
        rig.send(Event::Visibility(true));
        rig.settle();
    }
    shown.set(true);
    rig.send(Event::Visibility(true));
    rig.settle();
}

#[test]
fn a_scroll_offset_survives_one_frame_with_its_scope_hidden() {
    let (shown, retain) = (Rc::new(Cell::new(true)), Rc::new(Cell::new(false)));
    let mut rig = tab_rig(&shown, &retain);
    rig.send(scroll(10.0, 10.0, 0.0, -40.0));
    rig.settle();
    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(first_row_y(&rig), Some(-40.0));
    frames_hidden(&mut rig, &shown, 1);
    assert_eq!(
        first_row_y(&rig),
        Some(-40.0),
        "one absent frame is not enough"
    );
}

#[test]
fn a_scroll_offset_is_dropped_after_two_hidden_frames_unless_the_scope_is_retained() {
    let (shown, retain) = (Rc::new(Cell::new(true)), Rc::new(Cell::new(false)));
    let mut rig = tab_rig(&shown, &retain);
    rig.send(scroll(10.0, 10.0, 0.0, -40.0));
    rig.settle();
    frames_hidden(&mut rig, &shown, 3);
    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(first_row_y(&rig), Some(0.0), "forgotten");

    // an inactive tab the application retains keeps its offset
    let (shown, retain) = (Rc::new(Cell::new(true)), Rc::new(Cell::new(true)));
    let mut rig = tab_rig(&shown, &retain);
    rig.send(scroll(10.0, 10.0, 0.0, -40.0));
    rig.settle();
    frames_hidden(&mut rig, &shown, 20);
    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(first_row_y(&rig), Some(-40.0), "retained");
}
