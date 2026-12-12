//! Pinch interception owns input before normal magnify routing or suppression.

use std::cell::Cell;
use std::rc::Rc;

use crate::common::events::{pointer_down, scroll};
use crate::common::field::{FIELD, single_style};
use crate::common::{self, pre_input::Rig};
use ev_draw::geom::Point;
use ev_host::{Event, Magnify, Modifiers, Time};
use ev_ui::{Id, Response, Role, Sizing, Style, TextFieldState};

const SURFACE: Id = Id::new("surface");

fn pinch(time: u64) -> Event {
    let mut event = Magnify::new(0.2, (20.0, 10.0));
    event.modifiers = Modifiers::SHIFT;
    event.time = Time::from_nanos(time);
    Event::Magnify(event)
}

#[test]
fn handled_pinch_uses_presented_target_and_updates_passive_input_without_a_frame() {
    let target = Rc::new(Cell::new(None));
    let seen = Rc::clone(&target);
    let passive = Rc::new(Cell::new((None, Modifiers::NONE)));
    let sample = Rc::clone(&passive);
    let mut state = TextFieldState::new();
    let mut rig = Rig::new(
        move |ui| {
            ui.text_field(FIELD, &mut state, "", &single_style());
            sample.set((ui.input().pointer, ui.input().modifiers));
        },
        Box::new(move |cx, target, event| {
            if matches!(event, Event::Magnify(_)) {
                seen.set(target);
                cx.handled();
            }
        }),
    );
    // no pointer move precedes the pinch; the hook sees the presented field,
    // while ordinary magnify routing uses the field's wheel viewport instead.
    rig.send(pinch(500));
    assert_eq!(target.get(), Some(FIELD));
    assert!(!rig.wants_frame());
    rig.send(Event::Visibility(true));
    assert!(rig.frame());
    assert_eq!(
        passive.get(),
        (Some(Point::new(20.0, 10.0)), Modifiers::SHIFT)
    );
    assert_eq!(rig.script.handler().stats().oldest_input, None);
    assert!(rig.app().events.is_empty());
}

#[test]
fn suppression_permanently_owns_a_queued_pinch() {
    let suppress = Rc::new(Cell::new(false));
    let scope = Rc::clone(&suppress);
    let leaked = Rc::new(Cell::new(false));
    let seen = Rc::clone(&leaked);
    let mut rig = Rig::new(
        move |ui| {
            if scope.get() {
                ui.without_input(|_| {});
            }
            seen.set(
                seen.get()
                    || ui
                        .events()
                        .any(|event| matches!(event.event, Event::Magnify(_))),
            );
            ui.reserve(
                SURFACE,
                Role::List,
                Sizing::Fixed(100.0),
                Sizing::Fixed(100.0),
            );
        },
        Box::new(|_, _, _| {}),
    );
    rig.send(pinch(500));
    suppress.set(true);
    rig.settle();
    assert!(
        !leaked.get(),
        "later declarations cannot see the owned pinch"
    );
    assert!(
        rig.app().events.is_empty(),
        "the app cannot receive the owned pinch"
    );
}

#[test]
fn handled_pinch_requests_and_times_only_an_explicit_visible_frame() {
    let calls = Rc::new(Cell::new(0));
    let called = Rc::clone(&calls);
    let mut rig = Rig::new(
        |ui| {
            ui.reserve(
                SURFACE,
                Role::List,
                Sizing::Fixed(100.0),
                Sizing::Fixed(100.0),
            );
        },
        Box::new(move |cx, _, event| {
            if matches!(event, Event::Magnify(_)) {
                called.set(called.get() + 1);
                cx.handled();
                cx.request_frame();
            }
        }),
    );
    rig.send(pinch(700));
    assert_eq!(calls.get(), 1);
    assert!(rig.wants_frame());
    assert!(rig.frame());
    assert_eq!(
        rig.script.handler().stats().oldest_input,
        Some(Time::from_nanos(700))
    );
    assert!(rig.app().events.is_empty());
}

#[test]
fn a_handled_pinch_cancels_the_visible_press_and_times_that_frame() {
    let response = Rc::new(Cell::new(None::<Response>));
    let seen = Rc::clone(&response);
    let mut rig = Rig::new(
        move |ui| {
            seen.set(Some(ui.clickable(
                SURFACE,
                Role::Button,
                "button",
                &Style::row().size(Sizing::Fixed(100.0), Sizing::Fixed(40.0)),
                |_, _| {},
            )));
        },
        Box::new(|cx, _, event| {
            if matches!(event, Event::Magnify(_)) {
                cx.handled();
            }
        }),
    );
    rig.send(pointer_down(20.0, 10.0));
    rig.settle();
    assert!(response.get().expect("response").pressed());
    rig.send(pinch(900));
    assert!(rig.wants_frame());
    assert!(rig.frame());
    let response = response.get().expect("response");
    assert!(!response.pressed() && !response.clicked() && response.drag().is_none());
    assert_eq!(
        rig.script.handler().stats().oldest_input,
        Some(Time::from_nanos(900))
    );
    assert!(rig.app().events.is_empty());
}

#[test]
fn ordinary_pinch_keeps_wheel_target_passive_input_and_timestamp() {
    let passive = Rc::new(Cell::new((None, Modifiers::NONE)));
    let sample = Rc::clone(&passive);
    let mut state = TextFieldState::new();
    let mut rig = common::Rig::new(400.0, 300.0, 1.0, move |ui| {
        ui.text_field(FIELD, &mut state, "", &single_style());
        sample.set((ui.input().pointer, ui.input().modifiers));
    });
    let event = pinch(1100);
    rig.send(event.clone());
    assert!(rig.frame());
    assert_eq!(rig.stats().oldest_input, Some(Time::from_nanos(1100)));
    assert_eq!(
        passive.get(),
        (Some(Point::new(20.0, 10.0)), Modifiers::SHIFT)
    );
    assert_eq!(rig.app().events.len(), 1);
    let target = rig.app().events[0].0;
    assert_ne!(
        target,
        Some(FIELD),
        "ordinary routing prefers the inner wheel viewport"
    );
    let Event::Magnify(expected) = event else {
        unreachable!()
    };
    assert!(matches!(&rig.app().events[0].1, Event::Magnify(actual) if *actual == expected));
    rig.send(scroll(20.0, 10.0, 0.0, 0.0));
    rig.settle();
    let app = rig.app();
    let wheel = app
        .events
        .iter()
        .find(|(_, event)| matches!(event, Event::Scroll(_)))
        .expect("wheel event");
    assert_eq!(wheel.0, target);
}
