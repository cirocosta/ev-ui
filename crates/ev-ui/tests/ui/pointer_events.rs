//! Every pointer button down and up reaches `Ui::events()` with its
//! button and target, consumed or not.

use crate::common;

use std::cell::RefCell;
use std::rc::Rc;

use common::Rig;
use common::events::{middle_down, middle_up, pointer_down, pointer_up, right_down, right_up};
use ev_host::{Button, Event, PointerKind};
use ev_ui::{Id, Response, Role, Sizing, Style, Ui};

const TAB: Id = Id::new("tab");
const SURFACE: Id = Id::new("surface");

/// A pointer button event as a frame listed it: kind, button, target,
/// consumed.
type Listed = (PointerKind, Option<Button>, Option<Id>, bool);

#[derive(Default)]
struct Seen {
    /// The response of `TAB` in every frame that had a click of any kind.
    clicked: Vec<Response>,
    listed: Vec<Listed>,
}

/// A clickable `TAB` at (0, 0, 100, 40) and a reserved `SURFACE` below
/// it, recording what each frame sees.
fn rig() -> (Rig, Rc<RefCell<Seen>>) {
    let seen: Rc<RefCell<Seen>> = Rc::default();
    let record = Rc::clone(&seen);
    let rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        let style = Style::row().size(Sizing::Fixed(100.0), Sizing::Fixed(40.0));
        let r = ui.clickable(TAB, Role::Button, "tab", &style, |_, _| {});
        ui.reserve(
            SURFACE,
            Role::List,
            Sizing::Fixed(100.0),
            Sizing::Fixed(40.0),
        );
        let mut seen = record.borrow_mut();
        if r.clicked() || r.secondary_clicked() || r.middle_clicked() {
            seen.clicked.push(r);
        }
        for e in ui.events() {
            if let Event::Pointer(p) = &e.event
                && matches!(p.kind, PointerKind::Down | PointerKind::Up)
            {
                seen.listed.push((p.kind, p.button, e.target, e.consumed()));
            }
        }
    });
    (rig, seen)
}

#[test]
fn a_middle_click_on_a_clickable_reports_middle_clicked() {
    let (mut rig, seen) = rig();
    rig.send(middle_down(50.0, 20.0));
    rig.send(middle_up(50.0, 20.0));
    rig.settle();
    let seen = seen.borrow();
    let [r] = seen.clicked.as_slice() else {
        panic!("one clicked frame, got {:?}", seen.clicked);
    };
    assert!(r.middle_clicked() && !r.clicked() && !r.secondary_clicked());
    let button = Some(Button::Other(2));
    assert_eq!(
        seen.listed,
        [
            (PointerKind::Down, button, Some(TAB), false),
            (PointerKind::Up, button, Some(TAB), false),
        ]
    );
}

#[test]
fn a_middle_press_released_elsewhere_is_not_a_click() {
    let (mut rig, seen) = rig();
    rig.send(middle_down(50.0, 20.0));
    rig.send(middle_up(300.0, 250.0));
    rig.settle();
    let clicked = seen.borrow().clicked.len();
    assert_eq!(clicked, 0);
}

#[test]
fn a_secondary_click_on_a_reserved_node_reaches_the_app_with_its_target() {
    let (mut rig, _) = rig();
    let rect = rig.rect(SURFACE).expect("reserved");
    let (x, y) = (rect.x + 5.0, rect.y + 5.0);
    rig.send(right_down(x, y));
    rig.send(right_up(x, y));
    rig.settle();
    let pointer: Vec<_> = rig
        .app()
        .events
        .iter()
        .filter_map(|(target, e)| match e {
            Event::Pointer(p) => Some((*target, p.kind, p.button)),
            _ => None,
        })
        .collect();
    assert_eq!(
        pointer,
        [
            (Some(SURFACE), PointerKind::Down, Some(Button::Right)),
            (Some(SURFACE), PointerKind::Up, Some(Button::Right)),
        ]
    );
    // the application asks for its own frame if it changes something
    assert!(!rig.wants_frame());
}

#[test]
fn a_primary_press_on_nothing_is_reported_without_a_frame() {
    let (mut rig, seen) = rig();
    seen.borrow_mut().listed.clear();
    rig.send(pointer_down(350.0, 250.0));
    rig.send(pointer_up(350.0, 250.0));
    assert!(!rig.wants_frame(), "an idle window stays idle");
    // the next frame lists them, unconsumed, with no target
    rig.send(right_down(350.0, 250.0));
    rig.settle();
    let left = Some(Button::Left);
    assert_eq!(
        seen.borrow().listed[..2],
        [
            (PointerKind::Down, left, None, false),
            (PointerKind::Up, left, None, false),
        ]
    );
}

#[test]
fn a_primary_click_on_a_widget_is_listed_as_consumed() {
    let (mut rig, seen) = rig();
    seen.borrow_mut().listed.clear();
    rig.send(pointer_down(50.0, 20.0));
    rig.send(pointer_up(50.0, 20.0));
    rig.settle();
    let left = Some(Button::Left);
    assert_eq!(
        seen.borrow().listed,
        [
            (PointerKind::Down, left, Some(TAB), true),
            (PointerKind::Up, left, Some(TAB), true),
        ]
    );
    // a consumed event does not go to the application
    assert!(
        rig.app()
            .events
            .iter()
            .all(|(_, e)| !matches!(e, Event::Pointer(_)))
    );
}
