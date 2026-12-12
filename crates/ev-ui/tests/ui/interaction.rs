//! Input through `Script`, `Driver` and `NullRenderer`: what a widget's
//! `Response` says, frame by frame.

use crate::common;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use common::events::{
    key_down, key_down_with, key_up, pointer_down, pointer_down_n, pointer_left, pointer_move,
    pointer_up, pointer_up_n, right_down, right_up, scroll,
};
use common::{Rig, TestApp};
use ev_host::{Event, Key, Modifiers};
use ev_ui::{Anchor, Id, Response, Role, Sizing, Style, Ui};

const A: Id = Id::new("a");
const B: Id = Id::new("b");
const MENU: Id = Id::new("menu");
const ITEM: Id = Id::new("item");
const LIST: Id = Id::new("list");
const SURFACE: Id = Id::new("surface");

/// The responses of the last frame, by node.
type Log = Rc<RefCell<Vec<Response>>>;

fn size(w: f32, h: f32) -> Style {
    Style::row().size(Sizing::Fixed(w), Sizing::Fixed(h))
}

/// Containers whose children the scenarios look up by the key they were
/// declared with: a node's full id is its key within the container's id.
const SCOPES: [Id; 6] = [
    Id::new("clip"),
    Id::within(Id::new("menu"), Id::new("sub")),
    Id::new("row"),
    Id::new("menu"),
    Id::new("list"),
    Id::new("viewport"),
];

fn last(log: &Log, id: Id) -> Response {
    *log.borrow()
        .iter()
        .rev()
        .find(|r| r.id == id || SCOPES.iter().any(|&s| r.id == Id::within(s, id)))
        .unwrap_or_else(|| panic!("no response for {id:?}"))
}

/// Two 100 x 40 buttons side by side: A over x 0..100, B over 100..200.
fn two_buttons() -> (Rig, Log) {
    let log: Log = Rc::default();
    let sink = log.clone();
    let rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        sink.borrow_mut().clear();
        ui.container(Id::new("row"), &Style::row(), |ui| {
            for id in [A, B] {
                let r = ui.clickable(id, Role::Button, "button", &size(100.0, 40.0), |_, _| {});
                sink.borrow_mut().push(r);
            }
        });
    });
    (rig, log)
}

#[test]
fn hover_enter_and_leave() {
    let (mut rig, log) = two_buttons();
    assert!(!last(&log, A).hovered);

    rig.send(pointer_move(50.0, 20.0));
    assert_eq!(rig.settle(), 1);
    assert!(last(&log, A).hovered && !last(&log, B).hovered);

    rig.send(pointer_move(150.0, 20.0));
    assert_eq!(rig.settle(), 1);
    assert!(!last(&log, A).hovered && last(&log, B).hovered);

    rig.send(pointer_left());
    assert_eq!(rig.settle(), 1);
    assert!(!last(&log, A).hovered && !last(&log, B).hovered);
}

#[test]
fn click_flags_frame_by_frame() {
    let (mut rig, log) = two_buttons();
    rig.send(pointer_move(50.0, 20.0));
    rig.settle();

    rig.send(pointer_down(50.0, 20.0));
    assert_eq!(rig.settle(), 1);
    let r = last(&log, A);
    assert!(r.hovered && r.pressed && !r.clicked, "{r:?}");

    rig.send(pointer_up(50.0, 20.0));
    assert_eq!(rig.settle(), 1);
    let r = last(&log, A);
    assert!(
        r.hovered && !r.pressed && r.clicked && !r.double_clicked,
        "{r:?}"
    );

    // a click lasts for one frame
    let (mut rig, log) = two_buttons();
    rig.send(pointer_down(50.0, 20.0));
    rig.send(pointer_up(50.0, 20.0));
    rig.settle();
    assert!(last(&log, A).clicked);
    rig.send(pointer_move(60.0, 20.0));
    rig.settle();
    rig.send(pointer_move(70.0, 20.0));
    rig.send(pointer_move(150.0, 20.0));
    rig.settle();
    assert!(!last(&log, A).clicked);
}

#[test]
fn the_response_carries_last_frames_rectangle() {
    let (mut rig, log) = two_buttons();
    // the first frame had no frame before it
    assert!(last(&log, B).rect.is_none());
    rig.send(pointer_move(1.0, 1.0));
    rig.settle();
    let r = last(&log, B);
    let rect = r.rect.expect("rect");
    assert_eq!((rect.x, rect.y, rect.w, rect.h), (100.0, 0.0, 100.0, 40.0));
}

#[test]
fn early_responses_share_scopes_rectangles_and_input_suppression() {
    let log: Log = Rc::default();
    let suppressed = Rc::new(Cell::new(false));
    let (sink, underlay) = (log.clone(), suppressed.clone());
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        sink.borrow_mut().clear();
        let declare = |ui: &mut Ui| {
            ui.container(Id::new("row"), &Style::row(), |ui| {
                for _ in 0..2 {
                    sink.borrow_mut().push(ui.response(A));
                }
                let declared =
                    ui.clickable(A, Role::Button, "button", &size(100.0, 40.0), |_, _| {});
                sink.borrow_mut().push(declared);
            });
        };
        if underlay.get() {
            ui.without_input(declare);
        } else {
            declare(ui);
        }
    });
    rig.send(pointer_down(50.0, 20.0));
    rig.send(pointer_up(50.0, 20.0));
    rig.settle();
    for r in log.borrow().iter() {
        assert_eq!(r.id, Id::within(Id::new("row"), A));
        assert!(r.clicked && r.hovered && r.focused, "{r:?}");
        let rect = r.rect.expect("last presented rectangle");
        assert_eq!((rect.x, rect.y, rect.w, rect.h), (0.0, 0.0, 100.0, 40.0));
    }
    suppressed.set(true);
    rig.send(pointer_down(50.0, 20.0));
    rig.send(pointer_up(50.0, 20.0));
    rig.settle();
    for r in log.borrow().iter() {
        assert!(
            !r.clicked && !r.hovered && !r.focused && !r.pressed,
            "{r:?}"
        );
        assert_eq!(r.clicks, 0);
        assert!(r.drag().is_none());
        assert!(r.rect.is_some());
    }
}

#[test]
fn down_and_up_inside_one_frame_make_one_click() {
    let (mut rig, log) = two_buttons();
    rig.send(pointer_down(50.0, 20.0));
    rig.send(pointer_up(50.0, 20.0));
    assert_eq!(rig.settle(), 1, "one frame for both events");
    let r = last(&log, A);
    assert!(r.clicked && !r.pressed, "{r:?}");
}

#[test]
fn two_clicks_in_one_frame_on_two_nodes() {
    let (mut rig, log) = two_buttons();
    rig.send(pointer_down(50.0, 20.0));
    rig.send(pointer_up(50.0, 20.0));
    rig.send(pointer_down(150.0, 20.0));
    rig.send(pointer_up(150.0, 20.0));
    rig.settle();
    assert!(last(&log, A).clicked && last(&log, B).clicked);
}

#[test]
fn press_and_leave_makes_no_click() {
    let (mut rig, log) = two_buttons();
    rig.send(pointer_down(50.0, 20.0));
    rig.settle();
    rig.send(pointer_move(150.0, 20.0));
    rig.settle();
    // the press holds; the pointer is over B but A captured it
    let (a, b) = (last(&log, A), last(&log, B));
    assert!(a.pressed && !a.hovered, "{a:?}");
    assert!(!b.hovered && !b.pressed, "{b:?}");

    rig.send(pointer_up(150.0, 20.0));
    rig.settle();
    let (a, b) = (last(&log, A), last(&log, B));
    assert!(!a.clicked && !a.pressed, "{a:?}");
    assert!(!b.clicked, "{b:?}");
    assert!(b.hovered, "capture ends with the button: {b:?}");
}

#[test]
fn returning_to_the_pressed_node_before_release_clicks() {
    // a wobble inside the drag threshold (3 px) is not a drag
    let (mut rig, log) = two_buttons();
    rig.send(pointer_down(99.0, 20.0));
    rig.send(pointer_move(101.5, 20.0));
    rig.send(pointer_move(98.0, 20.0));
    rig.send(pointer_up(98.0, 20.0));
    rig.settle();
    assert!(last(&log, A).clicked);
}

#[test]
fn a_drag_that_ends_on_the_pressed_node_does_not_click() {
    let (mut rig, log) = two_buttons();
    rig.send(pointer_down(50.0, 20.0));
    rig.send(pointer_move(52.0, 20.0));
    rig.settle();
    assert!(last(&log, A).drag.is_none(), "2 px is below the threshold");
    rig.send(pointer_move(80.0, 20.0));
    rig.settle();
    assert!(last(&log, A).drag.is_some(), "30 px is a drag");
    // back over the node, still a drag: the release is not a click
    rig.send(pointer_move(55.0, 20.0));
    rig.send(pointer_up(55.0, 20.0));
    rig.settle();
    let a = last(&log, A);
    assert!(!a.clicked && a.clicks == 0, "{a:?}");
    assert!(a.drag.expect("the ending drag").ended);
}

#[test]
fn two_clicks_between_frames_count_twice() {
    let (mut rig, log) = two_buttons();
    rig.send(pointer_down(50.0, 20.0));
    rig.send(pointer_up(50.0, 20.0));
    rig.send(pointer_down_n(50.0, 20.0, 2));
    rig.send(pointer_up_n(50.0, 20.0, 2));
    rig.settle();
    let a = last(&log, A);
    assert_eq!(a.clicks(), 2);
    assert!(a.clicked() && a.double_clicked());
    // used up by the frame
    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(last(&log, A).clicks(), 0);
}

#[test]
fn a_double_click_needs_the_same_node_twice() {
    let (mut rig, log) = two_buttons();
    // the host counts the second press as a double click, but it is on B
    rig.send(pointer_down(50.0, 20.0));
    rig.send(pointer_up(50.0, 20.0));
    rig.send(pointer_down_n(150.0, 20.0, 2));
    rig.send(pointer_up_n(150.0, 20.0, 2));
    rig.settle();
    let (a, b) = (last(&log, A), last(&log, B));
    assert_eq!((a.clicks(), b.clicks()), (1, 1));
    assert!(!a.double_clicked() && !b.double_clicked());
}

#[test]
fn a_drag_continues_outside_the_node() {
    let (mut rig, log) = two_buttons();
    rig.send(pointer_down(50.0, 20.0));
    rig.settle();
    assert!(last(&log, A).drag.is_none(), "no movement, no drag");

    rig.send(pointer_move(70.0, 25.0));
    rig.settle();
    let d = last(&log, A).drag.expect("drag");
    assert_eq!((d.start.x, d.start.y), (50.0, 20.0));
    assert_eq!((d.current.x, d.current.y), (70.0, 25.0));
    assert_eq!((d.delta.x, d.delta.y), (20.0, 5.0));
    assert!(!d.ended);

    // far outside the window's nodes; the delta is since the last frame
    rig.send(pointer_move(250.0, 200.0));
    rig.send(pointer_move(300.0, 210.0));
    rig.settle();
    let d = last(&log, A).drag.expect("drag");
    assert_eq!((d.current.x, d.current.y), (300.0, 210.0));
    assert_eq!((d.delta.x, d.delta.y), (230.0, 185.0));
    assert!(last(&log, A).pressed);

    rig.send(pointer_up(300.0, 210.0));
    rig.settle();
    let r = last(&log, A);
    let d = r
        .drag
        .expect("the frame of the release still reports the drag");
    assert!(d.ended && !r.pressed && !r.clicked, "{r:?}");

    // and then it is gone
    rig.send(pointer_move(10.0, 10.0));
    rig.settle();
    assert!(last(&log, A).drag.is_none());
}

#[test]
fn double_click_comes_from_the_hosts_click_count() {
    let (mut rig, log) = two_buttons();
    rig.send(pointer_down_n(50.0, 20.0, 1));
    rig.send(pointer_up_n(50.0, 20.0, 1));
    rig.settle();
    let r = last(&log, A);
    assert!(r.clicked && !r.double_clicked);

    rig.send(pointer_down_n(50.0, 20.0, 2));
    rig.send(pointer_up_n(50.0, 20.0, 2));
    rig.settle();
    let r = last(&log, A);
    assert!(r.clicked && r.double_clicked, "{r:?}");
}

#[test]
fn the_secondary_button_clicks_without_pressing() {
    let (mut rig, log) = two_buttons();
    rig.send(right_down(50.0, 20.0));
    rig.settle();
    assert!(!last(&log, A).pressed);
    rig.send(right_up(50.0, 20.0));
    rig.settle();
    let r = last(&log, A);
    assert!(r.secondary_clicked && !r.clicked, "{r:?}");
}

#[test]
fn a_press_that_misses_every_node_does_nothing() {
    let (mut rig, log) = two_buttons();
    rig.send(pointer_down(300.0, 200.0));
    rig.send(pointer_up(300.0, 200.0));
    rig.settle();
    assert!(!last(&log, A).clicked && !last(&log, B).clicked);
}

#[test]
fn losing_window_focus_cancels_a_press() {
    let (mut rig, log) = two_buttons();
    rig.send(pointer_down(50.0, 20.0));
    rig.settle();
    rig.send(Event::Focus(false));
    rig.settle();
    rig.send(pointer_up(50.0, 20.0));
    rig.settle();
    let r = last(&log, A);
    assert!(!r.pressed && !r.clicked, "{r:?}");
}

#[test]
fn tab_walks_focusable_nodes_in_order_and_wraps() {
    let (mut rig, log) = two_buttons();
    let focused = |log: &Log| (last(log, A).focused, last(log, B).focused);
    assert_eq!(focused(&log), (false, false));

    rig.send(key_down(Key::Tab));
    rig.settle();
    assert_eq!(focused(&log), (true, false));
    rig.send(key_down(Key::Tab));
    rig.settle();
    assert_eq!(focused(&log), (false, true));
    rig.send(key_down(Key::Tab));
    rig.settle();
    assert_eq!(focused(&log), (true, false), "wraps");

    let shift = |rig: &mut Rig| {
        rig.send(key_down_with(Key::Tab, Modifiers::SHIFT));
        rig.settle();
    };
    shift(&mut rig);
    assert_eq!(focused(&log), (false, true), "backward wraps");
    shift(&mut rig);
    assert_eq!(focused(&log), (true, false));
    assert!(rig.app().events.is_empty(), "Tab is the toolkit's");
}

#[test]
fn shift_tab_from_nothing_starts_at_the_last_node() {
    let (mut rig, log) = two_buttons();
    rig.send(key_down_with(Key::Tab, Modifiers::SHIFT));
    rig.settle();
    assert!(last(&log, B).focused);
}

#[test]
fn a_click_focuses_and_a_click_elsewhere_lets_go() {
    let (mut rig, log) = two_buttons();
    rig.send(pointer_down(150.0, 20.0));
    rig.send(pointer_up(150.0, 20.0));
    rig.settle();
    assert!(last(&log, B).focused);
    rig.send(pointer_down(350.0, 250.0));
    rig.send(pointer_up(350.0, 250.0));
    rig.settle();
    assert!(!last(&log, B).focused);
}

#[test]
fn enter_and_space_click_the_focused_node() {
    let (mut rig, log) = two_buttons();
    rig.send(key_down(Key::Tab));
    rig.settle();
    rig.send(key_down(Key::Enter));
    rig.settle();
    assert!(last(&log, A).clicked);
    rig.send(key_up(Key::Enter));
    assert_eq!(rig.settle(), 0, "a key up changes nothing");
    rig.send(key_down(Key::Space));
    rig.settle();
    assert!(last(&log, A).clicked);
    assert!(rig.app().events.is_empty(), "the widget took the keys");
}

#[test]
fn keys_the_toolkit_does_not_use_reach_the_app_with_the_focused_id() {
    let (mut rig, _log) = two_buttons();
    rig.send(key_down(Key::Escape));
    rig.settle();
    rig.send(key_down(Key::Tab));
    rig.send(key_down(Key::char('x')));
    rig.settle();
    let events = &rig.app().events;
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].0, None);
    assert_eq!(events[1].0, Some(Id::within(Id::new("row"), A)));
}

#[test]
fn the_keys_of_a_frame_are_in_the_input() {
    let seen: Rc<RefCell<Vec<Key>>> = Rc::default();
    let sink = seen.clone();
    let mut rig = Rig::new(100.0, 100.0, 1.0, move |ui: &mut Ui| {
        // the frame after a delivery has none
        let keys: Vec<Key> = ui.input().keys.iter().map(|k| k.key).collect();
        if !keys.is_empty() {
            *sink.borrow_mut() = keys;
        }
    });
    rig.send(key_down(Key::char('a')));
    rig.send(key_down(Key::char('b')));
    rig.settle();
    assert_eq!(*seen.borrow(), [Key::char('a'), Key::char('b')]);
    rig.send(key_down(Key::char('c')));
    rig.settle();
    assert_eq!(*seen.borrow(), [Key::char('c')]);
}

#[test]
fn ui_focus_requests_focus() {
    let log: Log = Rc::default();
    let sink = log.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        sink.borrow_mut().clear();
        if ui.input().pressed(Key::char('f')) {
            ui.focus(B);
        }
        for id in [A, B] {
            let r = ui.clickable(id, Role::Button, "b", &size(50.0, 50.0), |_, _| {});
            sink.borrow_mut().push(r);
        }
    });
    rig.send(key_down(Key::char('f')));
    rig.settle();
    assert!(last(&log, B).focused);
}

#[test]
fn a_float_over_a_button_takes_the_click() {
    let log: Log = Rc::default();
    let sink = log.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        sink.borrow_mut().clear();
        let r = ui.clickable(A, Role::Button, "a", &size(100.0, 40.0), |_, _| {});
        sink.borrow_mut().push(r);
        ui.floating(
            MENU,
            Anchor::Point(ev_draw::geom::Point::new(50.0, 0.0)),
            &Style::column(),
            |ui| {
                let r = ui.clickable(ITEM, Role::MenuItem, "item", &size(100.0, 40.0), |_, _| {});
                sink.borrow_mut().push(r);
            },
        );
    });
    // 75, 20 is over both A and the menu item
    rig.send(pointer_move(75.0, 20.0));
    rig.settle();
    assert!(last(&log, ITEM).hovered && !last(&log, A).hovered);
    rig.send(pointer_down(75.0, 20.0));
    rig.send(pointer_up(75.0, 20.0));
    rig.settle();
    assert!(last(&log, ITEM).clicked && !last(&log, A).clicked);
    // where only A is, A answers
    rig.send(pointer_down(10.0, 20.0));
    rig.send(pointer_up(10.0, 20.0));
    rig.settle();
    assert!(last(&log, A).clicked);
}

#[test]
fn a_float_blocks_what_lies_below_even_where_it_is_empty() {
    let log: Log = Rc::default();
    let sink = log.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        sink.borrow_mut().clear();
        let r = ui.clickable(A, Role::Button, "a", &size(100.0, 40.0), |_, _| {});
        sink.borrow_mut().push(r);
        ui.floating(
            MENU,
            Anchor::Point(ev_draw::geom::Point::new(0.0, 0.0)),
            &size(100.0, 40.0),
            |_| {},
        );
    });
    rig.send(pointer_move(50.0, 20.0));
    rig.send(pointer_down(50.0, 20.0));
    rig.send(pointer_up(50.0, 20.0));
    rig.settle();
    let r = last(&log, A);
    assert!(!r.hovered && !r.clicked, "{r:?}");
}

#[test]
fn a_diagnostic_overlay_passes_clicks_to_the_button_it_covers() {
    let log: Log = Rc::default();
    let sink = log.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        sink.borrow_mut().clear();
        let r = ui.clickable(A, Role::Button, "a", &size(100.0, 40.0), |_, _| {});
        sink.borrow_mut().push(r);
        ui.floating_decoration(
            MENU,
            Anchor::Point(ev_draw::geom::Point::new(0.0, 0.0)),
            &size(100.0, 40.0),
            |_| {},
        );
    });
    rig.send(pointer_down(50.0, 20.0));
    rig.send(pointer_up(50.0, 20.0));
    rig.settle();
    assert!(last(&log, A).clicked);
}

#[test]
fn a_clipped_node_is_not_hit_outside_its_clip() {
    let log: Log = Rc::default();
    let sink = log.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        sink.borrow_mut().clear();
        ui.container(Id::new("clip"), &size(100.0, 40.0).clip(), |ui| {
            // the button reaches 60 px beyond the clip
            let r = ui.clickable(A, Role::Button, "a", &size(100.0, 100.0), |_, _| {});
            sink.borrow_mut().push(r);
        });
    });
    rig.send(pointer_move(50.0, 70.0));
    rig.settle();
    assert!(!last(&log, A).hovered, "below the clip");
    rig.send(pointer_move(50.0, 20.0));
    rig.settle();
    assert!(last(&log, A).hovered);
}

fn scroll_app(log: &Log) -> impl FnMut(&mut Ui) + 'static {
    let sink = log.clone();
    move |ui: &mut Ui| {
        sink.borrow_mut().clear();
        ui.scroll(
            LIST,
            &Style::column().size(Sizing::Fixed(100.0), Sizing::Fixed(100.0)),
            |ui| {
                for i in 0..10u64 {
                    let r = ui.clickable(
                        A.with(i),
                        Role::ListItem,
                        "row",
                        &size(100.0, 30.0),
                        |_, _| {},
                    );
                    sink.borrow_mut().push(r);
                }
            },
        );
        let r = ui.reserve(
            SURFACE,
            Role::List,
            Sizing::Fixed(100.0),
            Sizing::Fixed(100.0),
        );
        sink.borrow_mut().push(r);
    }
}

#[test]
fn the_wheel_over_a_scroll_container_is_consumed() {
    let log: Log = Rc::default();
    let mut rig = Rig::new(400.0, 300.0, 1.0, scroll_app(&log));
    rig.send(scroll(50.0, 50.0, 0.0, -40.0));
    assert!(rig.settle() >= 1);
    assert!(rig.app().events.is_empty(), "the app never saw it");
    // responses carry the rectangle of the frame before
    rig.send(Event::Visibility(true));
    rig.settle();
    let item = last(&log, A.with(0));
    assert_eq!(item.rect.map(|r| r.y), Some(-40.0));
}

#[test]
fn the_wheel_at_the_limit_is_consumed_and_draws_nothing() {
    let log: Log = Rc::default();
    let mut rig = Rig::new(400.0, 300.0, 1.0, scroll_app(&log));
    rig.send(pointer_move(50.0, 50.0));
    rig.settle();
    rig.send(scroll(50.0, 50.0, 0.0, 40.0)); // already at the top
    assert_eq!(rig.settle(), 0);
    assert!(rig.app().events.is_empty());
}

#[test]
fn the_wheel_over_a_reserved_node_goes_to_the_app() {
    let log: Log = Rc::default();
    let mut rig = Rig::new(400.0, 300.0, 1.0, scroll_app(&log));
    // the surface is under the scroll container: y 100..200
    rig.send(scroll(50.0, 150.0, 0.0, -40.0));
    rig.settle();
    let TestApp { events, .. } = rig.app();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, Some(SURFACE));
    assert!(matches!(events[0].1, Event::Scroll(_)));
}

#[test]
fn a_pinch_over_a_reserved_node_goes_to_the_app_with_it_as_target() {
    let log: Log = Rc::default();
    let mut rig = Rig::new(400.0, 300.0, 1.0, scroll_app(&log));
    rig.send(Event::Magnify(ev_host::Magnify::new(0.2, (50.0, 150.0))));
    assert!(rig.settle() >= 1, "a pinch asks for a frame");
    let TestApp { events, .. } = rig.app();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, Some(SURFACE));
    assert!(matches!(events[0].1, Event::Magnify(m) if (m.amount - 0.2).abs() < 1e-6));
}

#[test]
fn the_wheel_over_nothing_goes_to_the_app_without_a_target() {
    let log: Log = Rc::default();
    let mut rig = Rig::new(400.0, 300.0, 1.0, scroll_app(&log));
    rig.send(scroll(300.0, 250.0, 0.0, -40.0));
    rig.settle();
    assert_eq!(rig.app().events[0].0, None);
}

#[test]
fn files_dropped_go_to_the_app_with_the_node_under_them() {
    let log: Log = Rc::default();
    let mut rig = Rig::new(400.0, 300.0, 1.0, scroll_app(&log));
    rig.send(Event::FilesDropped {
        position: (50.0, 150.0),
        paths: vec!["/tmp/x".into()],
    });
    rig.settle();
    assert_eq!(rig.app().events[0].0, Some(SURFACE));
}

#[test]
fn a_reserved_node_answers_like_a_button() {
    let log: Log = Rc::default();
    let mut rig = Rig::new(400.0, 300.0, 1.0, scroll_app(&log));
    rig.send(pointer_move(50.0, 150.0));
    rig.settle();
    assert!(last(&log, SURFACE).hovered);
    rig.send(pointer_down(50.0, 150.0));
    rig.send(pointer_up(50.0, 150.0));
    rig.settle();
    assert!(last(&log, SURFACE).clicked && last(&log, SURFACE).focused);
}

#[test]
fn the_text_button_widget_reports_flags_frame_by_frame() {
    let flags: Rc<RefCell<Vec<(bool, bool, bool)>>> = Rc::default();
    let sink = flags.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        let r = ui.button(Id::new("send"), "Send");
        sink.borrow_mut()
            .push((r.hovered(), r.pressed(), r.clicked()));
    });
    let center = {
        let r = rig.rect(Id::new("send")).expect("button rect");
        (r.x + r.w / 2.0, r.y + r.h / 2.0)
    };
    flags.borrow_mut().clear();
    rig.send(pointer_move(center.0, center.1));
    rig.settle();
    rig.send(pointer_down(center.0, center.1));
    rig.settle();
    rig.send(pointer_up(center.0, center.1));
    rig.settle();
    rig.send(pointer_left());
    rig.settle();
    assert_eq!(
        *flags.borrow(),
        [
            (true, false, false),
            (true, true, false),
            (true, false, true),
            (false, false, false),
        ]
    );
    let geo = rig.driver().geometry();
    let node = geo.get(Id::new("send")).expect("node");
    assert_eq!(node.role(), Role::Button);
    assert_eq!(node.label(), "Send");
    assert!(node.focusable());
}

#[test]
fn ids_in_scopes_do_not_collide() {
    let log: Log = Rc::default();
    let sink = log.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        sink.borrow_mut().clear();
        for i in 0..2u64 {
            ui.scope(Id::new("item").with(i), |ui| {
                let r = ui.button(Id::new("ok"), "OK");
                sink.borrow_mut().push(r);
            });
        }
    });
    rig.send(pointer_move(1.0, 1.0));
    rig.settle();
    let (first, second) = (log.borrow()[0], log.borrow()[1]);
    assert_ne!(first.id, second.id);
    let (a, b) = (first.rect.expect("first"), second.rect.expect("second"));
    assert!(b.y > a.y, "the two buttons are two nodes");
    // clicking the second reports on the second only
    let c = (b.x + 1.0, b.y + 1.0);
    rig.send(pointer_down(c.0, c.1));
    rig.send(pointer_up(c.0, c.1));
    rig.settle();
    assert!(last(&log, second.id).clicked && !last(&log, first.id).clicked);
}

#[test]
fn overlapping_floats_take_clicks_in_the_order_they_paint() {
    // a submenu declared between two items of its menu paints over the
    // later item, so it must take the click there too
    let log: Log = Rc::default();
    let sink = log.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        sink.borrow_mut().clear();
        ui.floating(
            MENU,
            Anchor::Point(ev_draw::geom::Point::new(0.0, 0.0)),
            &Style::column(),
            |ui| {
                let first = ui.clickable(A, Role::MenuItem, "a", &size(100.0, 30.0), |_, _| {});
                sink.borrow_mut().push(first);
                ui.floating(
                    Id::new("sub"),
                    Anchor::Point(ev_draw::geom::Point::new(50.0, 30.0)),
                    &Style::column(),
                    |ui| {
                        let r = ui.clickable(
                            ITEM,
                            Role::MenuItem,
                            "sub",
                            &size(100.0, 30.0),
                            |_, _| {},
                        );
                        sink.borrow_mut().push(r);
                    },
                );
                let later = ui.clickable(B, Role::MenuItem, "b", &size(100.0, 30.0), |_, _| {});
                sink.borrow_mut().push(later);
            },
        );
    });
    // 75, 40 is over the submenu item and the later menu item
    rig.send(pointer_move(75.0, 40.0));
    rig.send(pointer_down(75.0, 40.0));
    rig.send(pointer_up(75.0, 40.0));
    rig.settle();
    assert!(last(&log, ITEM).clicked, "the submenu is on top");
    assert!(!last(&log, B).clicked);
    // where only the later item is, it answers
    rig.send(pointer_down(10.0, 40.0));
    rig.send(pointer_up(10.0, 40.0));
    rig.settle();
    assert!(last(&log, B).clicked);
}

#[test]
fn an_immediate_handle_keeps_composition_and_delivers_subthreshold_motion() {
    use common::events::{compose, text_commit};
    use common::field;
    use ev_ui::TextFieldState;
    for moved in [false, true] {
        let state = Rc::new(RefCell::new(TextFieldState::default()));
        let field_state = state.clone();
        let response = Rc::new(RefCell::new(None::<Response>));
        let seen = response.clone();
        let mut first = true;
        let mut rig = Rig::new(300.0, 200.0, 1.0, move |ui| {
            if std::mem::take(&mut first) {
                ui.focus(field::FIELD);
            }
            ui.text_field(
                field::FIELD,
                &mut field_state.borrow_mut(),
                "",
                &field::style(),
            );
            *seen.borrow_mut() = Some(ui.drag_handle(A, &size(100.0, 20.0)));
        });
        rig.send(compose("ka", (1, 2), None));
        rig.settle();
        let composition = state.borrow().composition();
        let selection = state.borrow().selection();
        assert!(composition.is_some());
        let rect = rig.rect(A).unwrap();
        let (x, y) = (rect.x + 10.0, rect.y + 10.0);
        rig.send(pointer_down(x, y));
        if moved {
            rig.send(pointer_move(x + 1.0, y));
            rig.settle();
            let drag = response
                .borrow()
                .unwrap()
                .drag
                .expect("first pixel starts the handle");
            assert!(!drag.ended);
        }
        rig.send(pointer_up(x + 1.0, y));
        rig.settle();
        let r = response.borrow().unwrap();
        let drag = r.drag.expect("release reports even the first pixel");
        assert!(drag.ended && !r.clicked);
        assert_eq!(
            (drag.current.x - drag.start.x, drag.current.y - drag.start.y),
            (1.0, 0.0)
        );
        assert_eq!(state.borrow().composition(), composition);
        assert_eq!(state.borrow().selection(), selection);
        rig.send(text_commit("字"));
        rig.settle();
        assert_eq!(state.borrow().text(), "字");
        assert_eq!(
            rig.script
                .window(rig.window)
                .unwrap()
                .text_input()
                .unwrap()
                .text,
            "字"
        );
        for clicks in [1, 2] {
            rig.send(pointer_down_n(x, y, clicks));
            rig.send(pointer_up_n(x, y, clicks));
            rig.settle();
            let r = response.borrow().unwrap();
            assert!(r.clicked && r.drag.is_none());
            assert_eq!(r.double_clicked, clicks == 2);
        }
    }
}
