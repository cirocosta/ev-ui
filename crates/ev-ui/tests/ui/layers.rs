//! Paint order across layers, read back from the null renderer: the tree
//! is layer 0, each float starts a layer above it, and inside a layer the
//! order is back, mid (hover), fore (text), over (focus rings). Also
//! floats clipped to a node, and chunks rebuilt after an atlas epoch.

// slots hold small whole-number positions and clips, so exact compares are right
#![allow(clippy::float_cmp)]

use crate::common;

use std::cell::Cell;
use std::rc::Rc;

use common::Rig;
use common::events::{key_down, key_up, pointer_move};
use ev_draw::atlas::{Atlas, Bitmap, GlyphKey};
use ev_draw::color::{Paint, Rgba};
use ev_draw::frame::Slot;
use ev_draw::geom::{Point, Rect};
use ev_draw::instance::Instance;
use ev_draw::text::{FontId, TextStyle};
use ev_host::{Event, Key};
use ev_ui::{Align, Anchor, Id, Role, Side, Sizing, Style, Ui};

const LIST: Id = Id::new("list");
const ROW: Id = Id::new("row");
const LINK: Id = Id::new("link");
const MENU_FILL: Rgba = Rgba::new(10, 20, 30, 255);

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

fn drawn(rig: &Rig) -> Vec<(Instance, Slot)> {
    rig.driver().presenter().0.resolved().collect()
}

fn position(all: &[(Instance, Slot)], what: impl Fn(&Instance) -> bool) -> usize {
    all.iter()
        .position(|(i, _)| what(i))
        .unwrap_or_else(|| panic!("nothing matched in {} instances", all.len()))
}

fn is_ring(i: &Instance) -> bool {
    i.glyph_slot().is_none() && i.border_width() > 0.0
}

fn is_menu_fill(i: &Instance) -> bool {
    i.fill_paint() == Paint::Literal(MENU_FILL)
}

fn menu_style() -> Style {
    Style::column()
        .size(Sizing::Fixed(60.0), Sizing::Fixed(30.0))
        .fill(MENU_FILL)
}

#[test]
fn a_focus_ring_in_the_tree_is_covered_by_a_menu_above_it() {
    let mut rig = Rig::new(300.0, 200.0, 1.0, |ui: &mut Ui| {
        let button = Style::row().size(Sizing::Fixed(100.0), Sizing::Fixed(40.0));
        ui.clickable(Id::new("button"), Role::Button, "b", &button, |_, _| {});
        ui.floating(
            Id::new("menu"),
            Anchor::Point(Point::new(10.0, 10.0)),
            &menu_style(),
            |_| {},
        );
    });
    rig.send(key_down(Key::Tab));
    rig.send(key_up(Key::Tab));
    rig.settle();
    let all = drawn(&rig);
    let (under, over) = (position(&all, is_ring), position(&all, is_menu_fill));
    assert!(
        under < over,
        "the ring ({under}) is under the menu ({over})"
    );
}

#[test]
fn a_hover_highlight_in_a_menu_lies_under_its_text_and_over_its_fill() {
    let mut rig = Rig::new(300.0, 200.0, 1.0, |ui: &mut Ui| {
        ui.floating(
            Id::new("menu"),
            Anchor::Point(Point::new(10.0, 10.0)),
            &menu_style(),
            |ui| {
                let row = Style::row().size(Sizing::GROW, Sizing::Fixed(14.0));
                ui.clickable(Id::new("item"), Role::MenuItem, "item", &row, |ui, _| {
                    ui.label(Id::new("l"), "item", &text(), false);
                });
            },
        );
    });
    rig.send(pointer_move(20.0, 15.0));
    rig.settle();
    let hover = rig.driver().theme().hover;
    let all = drawn(&rig);
    let fill = position(&all, is_menu_fill);
    let light = position(&all, |i| {
        i.glyph_slot().is_none() && i.fill_paint() == hover
    });
    let glyph = position(&all, |i| i.glyph_slot().is_some());
    assert!(fill < light, "hover ({light}) over the menu fill ({fill})");
    assert!(light < glyph, "hover ({light}) under the text ({glyph})");
}

/// A feed of 200 x 100, a clickable to its right, and a float anchored
/// inside the feed's corner that sticks out of it by 30 x 10.
fn clipped(hovered: Rc<Cell<bool>>) -> Rig {
    Rig::new(400.0, 200.0, 1.0, move |ui: &mut Ui| {
        ui.container(Id::new("row"), &Style::row(), |ui| {
            let feed = Style::row().size(Sizing::Fixed(200.0), Sizing::Fixed(100.0));
            ui.container(Id::new("feed"), &feed, |_| {});
            let beside = Style::row().size(Sizing::Fixed(100.0), Sizing::Fixed(100.0));
            let seen = hovered.clone();
            ui.clickable(
                Id::new("beside"),
                Role::Button,
                "b",
                &beside,
                move |_, r| {
                    seen.set(r.hovered);
                },
            );
            let corner = Anchor::Inside {
                id: Id::new("feed"),
                x: Align::End,
                y: Align::End,
                offset: Point::new(30.0, 10.0),
            };
            ui.floating_clipped(
                Id::new("jump"),
                corner,
                Id::new("feed"),
                &Style::column()
                    .size(Sizing::Fixed(80.0), Sizing::Fixed(30.0))
                    .fill(MENU_FILL),
                |_| {},
            );
        });
    })
}

#[test]
fn a_float_clipped_to_a_node_draws_inside_its_rectangle_only() {
    let rig = clipped(Rc::new(Cell::new(false)));
    // inside the feed's corner, shifted out by the offset
    let at = rig.rect(Id::new("jump")).expect("the float is laid out");
    assert_eq!([at.x, at.y, at.w, at.h], [150.0, 80.0, 80.0, 30.0]);
    let all = drawn(&rig);
    let (_, slot) = all
        .iter()
        .find(|(i, _)| is_menu_fill(i))
        .expect("the float's fill is drawn");
    assert_eq!(slot.clip, [0.0, 0.0, 200.0, 100.0]);
}

#[test]
fn a_clipped_float_blocks_input_only_inside_its_clip() {
    let hovered = Rc::new(Cell::new(false));
    let mut rig = clipped(hovered.clone());
    // under the float's part outside the feed: the clickable gets it
    rig.send(pointer_move(215.0, 90.0));
    rig.settle();
    assert!(hovered.get(), "the clipped part must not block");
    // under the float's part inside the feed: the float blocks it
    rig.send(pointer_move(190.0, 90.0));
    rig.settle();
    assert!(!hovered.get());
}

/// A list with a painted button on its first row, scrolled to the shared
/// offset. The second cell has the focused node of the last build.
#[allow(clippy::type_complexity)]
fn linked_row(cached: bool) -> (Rig, Rc<Cell<f32>>, Rc<Cell<Option<Id>>>) {
    let (offset, focused) = (Rc::new(Cell::new(0.0)), Rc::new(Cell::new(None)));
    let (to, seen) = (offset.clone(), focused.clone());
    let fixed = |w, h| Style::column().size(Sizing::Fixed(w), Sizing::Fixed(h));
    let list = move |ui: &mut Ui| {
        ui.scroll(LIST, &fixed(100.0, 50.0), |ui| {
            ui.container(ROW, &fixed(100.0, 20.0), |_| {});
            ui.container(Id::new("rest"), &fixed(100.0, 200.0), |_| {});
        });
        let anchor = Anchor::Inside {
            id: Id::within(LIST, ROW),
            x: Align::Start,
            y: Align::Start,
            offset: Point::default(),
        };
        ui.painted_button(LINK, "link", anchor, (LIST, None), &fixed(40.0, 20.0));
    };
    let rig = Rig::new(200.0, 200.0, 1.0, move |ui: &mut Ui| {
        seen.set(ui.focused());
        ui.set_scroll_offset(LIST, to.get());
        if cached {
            ui.cached(Id::new("range"), 0, list);
        } else {
            list(ui);
        }
    });
    (rig, offset, focused)
}

#[test]
fn a_painted_button_in_a_cached_range_takes_keys_again_once_it_fits() {
    let (mut rig, offset, focused) = linked_row(true);
    let mut tab = |to| {
        offset.set(to);
        rig.send(Event::Visibility(true));
        rig.settle();
        rig.send(key_down(Key::Tab));
        rig.settle();
        rig.send(Event::Visibility(true));
        rig.settle();
        focused.get()
    };
    assert_eq!(tab(0.0), Some(LINK), "it fits");
    assert_eq!(tab(10.0), None, "the top edge cuts it");
    assert_eq!(tab(0.0), Some(LINK), "it fits again");
}

#[test]
fn an_unchanged_frame_keeps_its_layout_with_a_painted_button_cut() {
    for cached in [false, true] {
        let (mut rig, offset, _) = linked_row(cached);
        // the offset, whether the button takes keys, and how often a frame
        // that changed the offset and the ones after it place the rows
        for (to, fits) in [(0.0, true), (10.0, false), (12.0, false), (0.0, true)] {
            let moved = offset.replace(to) != to;
            for calls in [u32::from(moved), 0, 0, 0] {
                let before = rig.script.handler().app().builds;
                rig.send(Event::Visibility(true));
                rig.settle();
                let driver = rig.script.handler();
                assert_eq!(driver.app().builds, before + 1, "one frame");
                let link = driver.geometry().get(LINK).unwrap();
                assert_eq!(link.focusable(), fits, "cached {cached} at {to}");
                assert_eq!(
                    driver.position_children_calls(LIST),
                    Some(calls),
                    "cached {cached} at {to}"
                );
            }
        }
    }
}

#[test]
fn a_clip_node_that_no_frame_knows_hides_the_float() {
    let rig = Rig::new(200.0, 100.0, 1.0, |ui: &mut Ui| {
        ui.floating_clipped(
            Id::new("jump"),
            Anchor::Point(Point::new(0.0, 0.0)),
            Id::new("missing"),
            &menu_style(),
            |_| {},
        );
    });
    let all = drawn(&rig);
    assert!(all.iter().all(|(i, _)| !is_menu_fill(i)));
}

#[test]
fn a_float_reaches_a_node_declared_after_it_before_the_window_goes_idle() {
    let y = Rc::new(Cell::new(20.0));
    let moving = y.clone();
    let mut rig = Rig::new(300.0, 200.0, 1.0, move |ui: &mut Ui| {
        let (tip, panel) = (Id::new("tip"), Id::new("panel"));
        let small = Style::row().size(Sizing::Fixed(40.0), Sizing::Fixed(10.0));
        ui.floating(tip, Anchor::below(panel), &small, |_| {});
        let to = Anchor::Point(Point::new(30.0, moving.get()));
        ui.floating(panel, to, &small, |_| {});
        // the panel slides to its place, and nothing else asks for frames
        if moving.get() < 90.0 {
            moving.set(moving.get() + 10.0);
            ui.request_frame();
        }
    });
    rig.settle();
    let geometry = rig.driver().geometry();
    let rect = |id| geometry.rect(Id::new(id)).expect("a float");
    assert_eq!(rect("panel"), Rect::new(30.0, 90.0, 40.0, 10.0));
    assert_eq!(rect("tip"), Rect::new(30.0, 100.0, 40.0, 10.0));
}

#[test]
fn a_chain_of_floats_declared_backwards_settles_by_itself() {
    let mut rig = Rig::new(300.0, 200.0, 1.0, |ui: &mut Ui| {
        let ids = ["a", "b", "c", "d"].map(Id::new);
        let style = Style::row().size(Sizing::Fixed(10.0), Sizing::Fixed(10.0));
        for pair in ids.windows(2) {
            ui.floating(pair[0], Anchor::below(pair[1]), &style, |_| {});
        }
        let at = Anchor::Point(Point::new(20.0, 30.0));
        ui.floating(ids[3], at, &style, |_| {});
    });
    rig.settle();
    let geometry = rig.driver().geometry();
    for (id, y) in [("a", 60.0), ("b", 50.0), ("c", 40.0), ("d", 30.0)] {
        let rect = geometry.rect(Id::new(id));
        assert_eq!(rect, Some(Rect::new(20.0, y, 10.0, 10.0)), "{id}");
    }
    // nothing moved since, so a frame asks for no other
    rig.send(Event::Visibility(true));
    assert_eq!(rig.settle(), 1);
}

/// Three floats that never settle: a goes beside b, b shows inside c and c
/// shows inside a; a hidden b sends a to where it shows c, which shows b
/// again.
fn floats_that_wait_for_each_other(ui: &mut Ui) {
    let [a, b, c] = ["a", "b", "c"].map(Id::new);
    let size = |w, h| Style::row().size(Sizing::Fixed(w), Sizing::Fixed(h));
    let beside = Anchor::Node {
        id: b,
        side: Side::Right,
        align: Align::End,
        offset: Point::new(-20.0, 40.0),
    };
    ui.floating(a, beside, &size(80.0, 40.0), |_| {});
    let at = Anchor::Point(Point::new(0.0, 70.0));
    ui.floating_clipped(b, at, c, &size(70.0, 30.0), |_| {});
    let at = Anchor::Point(Point::new(60.0, 0.0));
    ui.floating_clipped(c, at, a, &size(80.0, 50.0), |_| {});
}

#[test]
fn floats_that_wait_for_each_other_let_the_window_go_idle() {
    let mut rig = Rig::new(300.0, 200.0, 1.0, floats_that_wait_for_each_other);
    rig.send(Event::Visibility(true));
    // the frame that was asked for, and one for each float
    assert_eq!(rig.settle(), 4);
    // a request that joins a frame of theirs gives them as many again
    rig.send(Event::Visibility(true));
    assert!(rig.frame());
    assert!(rig.frame());
    assert!(rig.wants_frame());
    rig.send(Event::Visibility(true));
    assert_eq!(rig.settle(), 4);
}

#[test]
fn focus_that_a_modal_refuses_gives_late_anchors_no_frames() {
    const FIELD: Id = Id::new("focused");
    let seen = Rc::new(Cell::new(None));
    let focused = seen.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        focused.set(ui.focused());
        let small = Style::row().size(Sizing::Fixed(10.0), Sizing::Fixed(10.0));
        ui.control(FIELD, Role::Button, "f", &small, |_, _| {});
        ui.focus(FIELD);
        floats_that_wait_for_each_other(ui);
        let at = Anchor::Point(Point::new(360.0, 260.0));
        ui.modal(Id::new("modal"), at, &small, |_| {});
    });
    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(seen.get(), None);
}

#[test]
fn focus_that_the_app_moves_gives_late_anchors_their_frames_back() {
    const FIELD: Id = Id::new("focused");
    let ask = Rc::new(Cell::new(false));
    let asked = ask.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        let focused = ui.focused() == Some(FIELD);
        let small = Style::row().size(Sizing::Fixed(10.0), Sizing::Fixed(10.0));
        ui.control(FIELD, Role::Button, "f", &small, |_, _| {});
        if asked.replace(false) {
            ui.focus(FIELD);
        }
        if !focused {
            floats_that_wait_for_each_other(ui);
        }
        ui.floating(
            Id::new("tip"),
            Anchor::below(Id::new("panel")),
            &small,
            |_| {},
        );
        let y = if focused { 90.0 } else { 20.0 };
        let at = Anchor::Point(Point::new(250.0, y));
        ui.floating(Id::new("panel"), at, &small, |_| {});
    });
    // use up the frames, as many as there are floats, and focus in the last
    rig.send(Event::Visibility(true));
    for _ in 0..5 {
        assert!(rig.frame());
    }
    ask.set(true);
    assert!(rig.frame());
    rig.settle();
    let y = |id| rig.rect(id).map(|r| r.y);
    assert_eq!(y(Id::new("panel")), Some(90.0));
    assert_eq!(y(Id::new("tip")), Some(100.0));
}

#[test]
fn a_layout_that_changes_with_every_frame_of_such_floats_goes_idle_too() {
    let button = Id::new("button");
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        // the control leaves the pointer when it is hovered, so its place
        // changes with every frame that the floats ask for
        let style = Style::row().size(Sizing::Fixed(390.0), Sizing::Fixed(40.0));
        if ui.hovered() == Some(button) {
            ui.spacer(Sizing::Fixed(10.0), Sizing::Fixed(100.0));
        }
        ui.control(button, Role::Button, "b", &style, |_, _| {});
        floats_that_wait_for_each_other(ui);
    });
    rig.send(common::events::pointer_move(300.0, 20.0));
    rig.settle();
}

/// An atlas of one tiny page, so that a few glyphs start a new epoch.
fn tiny() -> Atlas {
    Atlas::with_page_limit(32, 1)
}

fn bump_epoch(atlas: &Atlas) {
    let before = atlas.epoch();
    for glyph in 0..10_000 {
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

#[test]
fn a_chunk_from_an_earlier_atlas_epoch_is_rebuilt() {
    let atlas = tiny();
    let mut rig = Rig::with_atlas(200.0, 100.0, 1.0, atlas.clone(), |ui: &mut Ui| {
        ui.label(Id::new("t"), "hello", &text(), false);
    });
    // a steady frame rebuilds nothing
    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(rig.stats().layers_rebuilt, 0);
    bump_epoch(&atlas);
    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(rig.stats().layers_rebuilt, 1, "the stale chunk is rebuilt");
    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(rig.stats().layers_rebuilt, 0, "and then it is steady again");
}

#[test]
fn an_app_draws_into_a_floats_layer_above_the_floats_fill() {
    let mut rig = Rig::new(300.0, 200.0, 1.0, |ui: &mut Ui| {
        ui.floating(
            Id::new("menu"),
            Anchor::Point(Point::new(10.0, 10.0)),
            &menu_style(),
            |_| {},
        );
    });
    let seen = Rc::new(std::cell::RefCell::new(Vec::new()));
    let log = Rc::clone(&seen);
    let mark = Rgba::new(250, 0, 0, 255);
    rig.app().paint = Some(Box::new(move |cx| {
        // the app's own paint lies under every float
        let slot = cx
            .frame()
            .slot(Slot::new(Point::default(), Rect::default(), 1.0));
        let quad = Instance::quad(Rect::new(12.0, 12.0, 4.0, 4.0), Paint::Literal(mark));
        cx.frame().mid(quad, slot);
    }));
    rig.app().paint_float = Some(Box::new(move |cx, float| {
        log.borrow_mut().push((float, cx.rect(float)));
        let slot = cx
            .frame()
            .slot(Slot::new(Point::default(), Rect::default(), 1.0));
        cx.frame().mid(
            Instance::quad(
                Rect::new(14.0, 14.0, 4.0, 4.0),
                Paint::Literal(Rgba::new(0, 250, 0, 255)),
            ),
            slot,
        );
    }));
    // a key redraws the window
    rig.send(key_down(Key::Tab));
    rig.send(key_up(Key::Tab));
    rig.settle();
    let all = drawn(&rig);
    let seen = seen.borrow();
    let (id, rect) = seen.last().expect("called for the float");
    assert_eq!(*id, Id::new("menu"));
    assert_eq!(rect.expect("its rect").w, 60.0);
    let app_mark = position(&all, |i| i.fill_paint() == Paint::Literal(mark));
    let fill = position(&all, is_menu_fill);
    let from_float = position(&all, |i| {
        i.fill_paint() == Paint::Literal(Rgba::new(0, 250, 0, 255))
    });
    assert!(app_mark < fill, "the app's paint is under the float");
    assert!(fill < from_float, "the float's own paint is above its fill");
}

#[test]
fn inherited_clip_floats_use_paired_current_or_previous_geometry() {
    use ev_host::Event;
    for later in [false, true] {
        let width = Rc::new(Cell::new(100.0));
        let viewport = width.clone();
        let mut rig = Rig::new(400.0, 200.0, 1.0, move |ui| {
            let parent = Id::new("viewport");
            let feed = Id::new("feed");
            let float = |ui: &mut Ui, target| {
                let anchor = Anchor::Inside {
                    id: target,
                    x: Align::End,
                    y: Align::Start,
                    offset: Point::new(-80.0, 10.0),
                };
                ui.floating_clipped(
                    Id::new("jump"),
                    anchor,
                    target,
                    &Style::column()
                        .size(Sizing::Fixed(80.0), Sizing::Fixed(30.0))
                        .fill(MENU_FILL),
                    |_| {},
                );
            };
            let clip = Style::column()
                .size(Sizing::Fixed(viewport.get()), Sizing::Fixed(100.0))
                .clip();
            let full = Style::column().size(Sizing::Fixed(200.0), Sizing::Fixed(100.0));
            if later {
                float(ui, Id::within(parent, feed));
                ui.floating(parent, Anchor::Point(Point::default()), &clip, |ui| {
                    ui.container(feed, &full, |_| {});
                });
            } else {
                ui.container(parent, &clip, |ui| {
                    ui.container(feed, &full, |_| {});
                    float(ui, feed);
                });
            }
        });
        rig.send(Event::Visibility(true));
        rig.settle();
        let clip_of = |rig: &Rig| {
            drawn(rig)
                .into_iter()
                .find(|(i, _)| is_menu_fill(i))
                .map(|(_, s)| s.clip)
        };
        assert_eq!(clip_of(&rig), Some([0.0, 0.0, 100.0, 100.0]));
        let full = rig.rect(Id::new("jump")).unwrap();
        assert_eq!([full.x, full.y, full.w, full.h], [40.0, 10.0, 80.0, 30.0]);
        assert!(
            rig.driver()
                .geometry()
                .wheel_target(Point::new(110.0, 20.0))
                .is_none()
        );
        width.set(60.0);
        rig.send(Event::Visibility(true));
        assert!(rig.frame());
        assert_eq!(
            clip_of(&rig),
            Some([0.0, 0.0, if later { 100.0 } else { 60.0 }, 100.0])
        );
        rig.send(Event::Visibility(true));
        rig.settle();
        assert_eq!(clip_of(&rig), Some([0.0, 0.0, 60.0, 100.0]));
        width.set(0.0);
        for _ in 0..2 {
            rig.send(Event::Visibility(true));
            rig.settle();
        }
        assert!(
            clip_of(&rig).is_none(),
            "an empty inherited clip draws no float slot"
        );
        assert!(
            rig.driver()
                .geometry()
                .wheel_target(Point::new(50.0, 20.0))
                .is_none()
        );
    }
}
