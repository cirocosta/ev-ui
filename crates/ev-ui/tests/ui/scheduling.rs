//! An idle window draws nothing: frames are counted through the scripted
//! host, which delivers one only if the driver asked for it.

use crate::common;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use common::Rig;
use common::events::{
    at, key_down, pointer_down, pointer_left, pointer_move, pointer_up, resized, scroll,
};
use ev_draw::geom::Point;
use ev_host::{Appearance, Command, Event, Host, Key, Time};
use ev_ui::{Anchor, Id, Response, Role, Sizing, Style, Ui};

const BUTTON: Id = Id::new("button");

fn button_style() -> Style {
    Style::row().size(Sizing::Fixed(100.0), Sizing::Fixed(40.0))
}

/// A window with one button at 0..100 x 0..40; the rest is empty.
fn one_button() -> Rig {
    Rig::new(400.0, 300.0, 1.0, |ui: &mut Ui| {
        ui.clickable(BUTTON, Role::Button, "b", &button_style(), |_, _| {});
    })
}

#[test]
fn a_window_that_receives_no_events_draws_no_frames() {
    let mut rig = one_button();
    let drawn = rig.frames();
    assert!(!rig.wants_frame());
    for _ in 0..10 {
        assert!(!rig.frame());
        rig.script.advance(Duration::from_millis(100));
    }
    assert_eq!(rig.frames(), drawn);
}

#[test]
fn a_pointer_move_over_a_non_interactive_area_draws_none() {
    let mut rig = one_button();
    for x in [150.0, 200.0, 250.0, 300.0] {
        rig.send(pointer_move(x, 200.0));
        assert!(!rig.wants_frame(), "moved to {x}");
    }
    assert_eq!(rig.settle(), 0);
}

#[test]
fn a_hover_change_draws_exactly_one_frame() {
    let mut rig = one_button();
    rig.send(pointer_move(50.0, 20.0));
    assert_eq!(rig.settle(), 1, "enter");
    rig.send(pointer_move(60.0, 25.0));
    rig.send(pointer_move(70.0, 30.0));
    assert_eq!(rig.settle(), 0, "moving inside changes no hover state");
    rig.send(pointer_move(300.0, 200.0));
    assert_eq!(rig.settle(), 1, "leave");
    rig.send(pointer_move(310.0, 210.0));
    assert_eq!(rig.settle(), 0);
}

#[test]
fn several_hover_changes_between_frames_draw_one_frame() {
    let mut rig = one_button();
    rig.send(pointer_move(50.0, 20.0));
    rig.send(pointer_move(300.0, 200.0));
    rig.send(pointer_move(50.0, 20.0));
    assert_eq!(rig.settle(), 1);
}

#[test]
fn leaving_the_window_while_hovering_draws_one() {
    let mut rig = one_button();
    rig.send(pointer_move(50.0, 20.0));
    rig.settle();
    rig.send(pointer_left());
    assert_eq!(rig.settle(), 1);
    rig.send(pointer_left());
    assert_eq!(rig.settle(), 0);
}

#[test]
fn press_and_release_draw_a_frame_each() {
    let mut rig = one_button();
    rig.send(pointer_move(50.0, 20.0));
    rig.settle();
    rig.send(pointer_down(50.0, 20.0));
    assert_eq!(rig.settle(), 1);
    rig.send(pointer_up(50.0, 20.0));
    assert_eq!(rig.settle(), 1);
}

#[test]
fn request_frame_animates_for_exactly_as_long_as_it_is_called() {
    let remaining = Rc::new(Cell::new(0u32));
    let calls = remaining.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        if calls.get() > 0 {
            calls.set(calls.get() - 1);
            ui.request_frame();
        }
    });
    remaining.set(3);
    rig.send(Event::Visibility(true));
    // three frames that ask for another, then one that does not
    assert_eq!(rig.settle(), 4);
    assert!(!rig.wants_frame());
    assert_eq!(rig.settle(), 0);
}

#[test]
fn an_animation_runs_one_frame_per_refresh() {
    let remaining = Rc::new(Cell::new(0u32));
    let calls = remaining.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        if calls.get() > 0 {
            calls.set(calls.get() - 1);
            ui.request_frame();
        }
    });
    // every refresh draws one frame, and asks for the next while calls last
    remaining.set(2);
    rig.send(Event::Visibility(true));
    assert!(rig.frame());
    assert!(rig.wants_frame());
    assert!(rig.frame());
    assert!(rig.wants_frame());
    assert!(rig.frame());
    assert!(!rig.wants_frame());
}

#[test]
fn paint_can_ask_for_another_frame() {
    let remaining = Rc::new(Cell::new(0u32));
    let calls = remaining.clone();
    let mut rig = one_button();
    rig.app().paint = Some(Box::new(move |cx| {
        if calls.get() > 0 {
            calls.set(calls.get() - 1);
            cx.request_frame();
        }
    }));
    remaining.set(2);
    rig.send(Event::Visibility(true));
    assert_eq!(rig.settle(), 3);
}

#[test]
fn a_wake_that_returns_true_draws_one_frame() {
    let mut rig = one_button();
    rig.app().wake_result = true;
    rig.script.host().waker().wake();
    assert!(rig.script.wake_pending());
    assert_eq!(rig.app().wakes, 1);
    assert_eq!(rig.settle(), 1);
}

#[test]
fn a_wake_that_returns_false_draws_none() {
    let mut rig = one_button();
    rig.script.host().waker().wake();
    rig.script.host().waker().wake();
    assert!(rig.script.wake_pending());
    assert_eq!(rig.app().wakes, 1, "wakes coalesce");
    assert_eq!(rig.settle(), 0);
}

#[test]
fn a_resize_or_a_scale_change_draws_one_frame() {
    let mut rig = one_button();
    rig.send(resized(500.0, 300.0, 1.0));
    assert_eq!(rig.settle(), 1);
    rig.send(resized(500.0, 300.0, 2.0));
    assert_eq!(rig.settle(), 1);
}

#[test]
fn an_appearance_change_draws_a_frame_and_one_after_its_delivery() {
    let mut rig = one_button();
    rig.script.set_appearance(Appearance::Dark);
    // the event goes to the app after the first frame, which asks for the
    // frame that shows what the app did with it
    assert_eq!(rig.settle(), 2);
    assert!(matches!(
        rig.app().events[0].1,
        Event::Appearance(Appearance::Dark)
    ));
}

#[test]
fn an_event_delivered_to_the_app_draws_a_frame_and_one_after_its_delivery() {
    let mut rig = one_button();
    rig.send(key_down(Key::Escape));
    assert_eq!(rig.settle(), 2);
    assert_eq!(rig.app().events.len(), 1);
    // a wheel over nothing is the app's too
    rig.send(scroll(300.0, 200.0, 0.0, -10.0));
    assert_eq!(rig.settle(), 2);
}

#[test]
fn a_command_draws_one_frame() {
    let mut rig = one_button();
    rig.script.command(Command::Menu(3));
    assert_eq!(rig.settle(), 1);
    assert_eq!(rig.app().commands, [Command::Menu(3)]);
}

#[test]
fn becoming_hidden_draws_nothing() {
    let mut rig = one_button();
    rig.send(Event::Visibility(false));
    assert_eq!(rig.settle(), 0);
}

#[test]
fn a_layout_change_under_a_still_pointer_updates_hover() {
    let moved = Rc::new(Cell::new(false));
    let log: Rc<RefCell<Option<Response>>> = Rc::default();
    let (flag, sink) = (moved.clone(), log.clone());
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        if flag.get() {
            // the button slides under the pointer at (50, 20)
            let r = ui.clickable(BUTTON, Role::Button, "b", &button_style(), |_, _| {});
            *sink.borrow_mut() = Some(r);
        } else {
            ui.spacer(Sizing::Fixed(10.0), Sizing::Fixed(100.0));
            let r = ui.clickable(BUTTON, Role::Button, "b", &button_style(), |_, _| {});
            *sink.borrow_mut() = Some(r);
        }
    });
    rig.send(pointer_move(50.0, 20.0));
    assert_eq!(rig.settle(), 0, "nothing under the pointer yet");
    moved.set(true);
    rig.send(Event::Visibility(true));
    // hover is resolved against the new layout before the frame is
    // painted, so the frame that moves the button shows its overlay
    assert_eq!(rig.settle(), 1);
    let hover = ev_ui::Theme::dark(&ev_draw::text::FixedShaper).hover;
    let overlays = rig
        .driver()
        .presenter()
        .0
        .resolved()
        .filter(|(i, _)| i.fill_paint() == hover)
        .count();
    assert_eq!(overlays, 1);
    assert!(log.borrow().expect("response").rect.is_some());
}

#[test]
fn a_control_that_slides_under_a_still_pointer_learns_it_is_hovered() {
    let above = Rc::new(Cell::new(true));
    let seen: Rc<RefCell<Vec<bool>>> = Rc::default();
    let (flag, sink) = (above.clone(), seen.clone());
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        if flag.get() {
            ui.spacer(Sizing::Fixed(10.0), Sizing::Fixed(100.0));
        }
        let r = ui.control(BUTTON, Role::Button, "b", &button_style(), |_, _| {});
        sink.borrow_mut().push(r.hovered);
    });
    rig.send(pointer_move(50.0, 20.0));
    rig.settle();
    for (up, hovered) in [(false, true), (true, false)] {
        above.set(up);
        rig.send(Event::Visibility(true));
        // the frame that moves it still has the old answer, and a control
        // draws its own hover
        assert_eq!(rig.settle(), 2);
        assert_eq!(seen.borrow().last(), Some(&hovered));
    }
}

#[test]
fn a_control_that_leaves_the_pointer_when_hovered_lets_the_window_go_idle() {
    let mut rig = Rig::new(400.0, 300.0, 1.0, |ui: &mut Ui| {
        if ui.hovered() == Some(BUTTON) {
            ui.spacer(Sizing::Fixed(10.0), Sizing::Fixed(100.0));
        }
        ui.control(BUTTON, Role::Button, "b", &button_style(), |_, _| {});
    });
    rig.send(pointer_move(50.0, 20.0));
    // the frame for the pointer, and what hover may ask for by itself
    assert_eq!(rig.settle(), 5);
}

#[test]
fn a_node_that_shows_what_is_hovered_learns_that_it_is_gone() {
    let present = Rc::new(Cell::new(true));
    let seen = Rc::new(Cell::new(None));
    let (flag, sink) = (present.clone(), seen.clone());
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        sink.set(ui.hovered());
        if flag.get() {
            ui.control(BUTTON, Role::Button, "b", &button_style(), |_, _| {});
        }
    });
    rig.send(pointer_move(50.0, 20.0));
    rig.settle();
    assert_eq!(seen.get(), Some(BUTTON));
    present.set(false);
    rig.send(Event::Visibility(true));
    assert_eq!(rig.settle(), 2);
    assert_eq!(seen.get(), None);
}

#[test]
fn a_request_that_joins_a_hover_frame_gives_hover_its_frames_back() {
    let stable = Rc::new(Cell::new(false));
    let seen = Rc::new(Cell::new(None));
    let (flag, sink) = (stable.clone(), seen.clone());
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        sink.set(ui.hovered());
        if flag.get() || ui.hovered() == Some(BUTTON) {
            ui.spacer(Sizing::Fixed(10.0), Sizing::Fixed(100.0));
        }
        ui.control(BUTTON, Role::Button, "b", &button_style(), |_, _| {});
    });
    rig.send(pointer_move(50.0, 20.0));
    for _ in 0..4 {
        assert!(rig.frame());
    }
    // the next is the last that hover may ask for by itself
    assert!(rig.wants_frame());
    stable.set(true);
    rig.send(Event::Visibility(true));
    assert_eq!(rig.settle(), 2);
    assert_eq!(seen.get(), None);
}

#[test]
fn focus_that_a_modal_refuses_gives_hover_no_frames() {
    const OTHER: Id = Id::new("other");
    let seen = Rc::new(Cell::new(None));
    let focused = seen.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        focused.set(ui.focused());
        ui.control(OTHER, Role::Button, "o", &button_style(), |_, _| {});
        ui.focus(OTHER);
        let modal = Id::new("modal");
        let at = Anchor::Point(Point::new(0.0, 100.0));
        let hovered = ui.hovered() == Some(Id::within(modal, BUTTON));
        ui.modal(modal, at, &Style::column(), |ui| {
            if hovered {
                ui.spacer(Sizing::Fixed(10.0), Sizing::Fixed(100.0));
            }
            ui.control(BUTTON, Role::Button, "b", &button_style(), |_, _| {});
        });
    });
    rig.send(pointer_move(50.0, 120.0));
    assert_eq!(rig.settle(), 5);
    assert_eq!(seen.get(), None);
}

#[test]
fn focus_that_the_app_moves_gives_hover_its_frames_back() {
    const OTHER: Id = Id::new("other");
    let ask = Rc::new(Cell::new(false));
    let seen = Rc::new(Cell::new(None));
    let (asked, sink) = (ask.clone(), seen.clone());
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        let hovered = ui.hovered();
        sink.set(hovered);
        if asked.get() {
            ui.focus(OTHER);
        }
        if ui.focused() != Some(OTHER) && hovered == Some(BUTTON) {
            ui.spacer(Sizing::Fixed(10.0), Sizing::Fixed(100.0));
        }
        ui.control(BUTTON, Role::Button, "b", &button_style(), |_, _| {});
        ui.control(OTHER, Role::Button, "o", &button_style(), |_, _| {});
    });
    // focus in the last frame that hover may ask for
    rig.send(pointer_move(50.0, 20.0));
    for _ in 0..4 {
        assert!(rig.frame());
    }
    ask.set(true);
    rig.settle();
    assert_eq!(seen.get(), Some(BUTTON));
}

#[test]
fn a_press_on_nothing_draws_no_frame() {
    let mut rig = one_button();
    rig.send(pointer_down(300.0, 200.0));
    assert_eq!(rig.settle(), 0);
    rig.send(pointer_up(300.0, 200.0));
    assert_eq!(rig.settle(), 0);
}

#[test]
fn opening_a_window_draws_one_frame_however_many_resizes_arrive() {
    // the host asks for a frame on `Resized`; the open's own `Resized` and
    // the one the rig sends coalesce into one request, delivered as an
    // `Immediate` frame that leaves the clock where it was
    let rig = one_button();
    assert_eq!(rig.frames(), 1);
    assert!(!rig.wants_frame(), "the clock stops after one frame");
}

#[test]
fn the_oldest_input_of_a_frame_is_its_event_time() {
    let mut rig = one_button();
    assert_eq!(rig.stats().oldest_input, None);
    rig.send(at(pointer_move(50.0, 20.0), 5_000));
    // a second event that also changes interaction state is newer
    rig.send(at(pointer_down(50.0, 20.0), 9_000));
    assert_eq!(rig.settle(), 1);
    assert_eq!(rig.stats().oldest_input, Some(Time::from_nanos(5_000)));
    rig.send(pointer_up(50.0, 20.0));
    assert_eq!(rig.settle(), 1);
    // a move that changes nothing asks for no frame, so its time is
    // not the next frame's input
    rig.send(at(pointer_move(55.0, 22.0), 20_000));
    assert_eq!(rig.settle(), 0);
    rig.send(at(pointer_move(300.0, 200.0), 30_000));
    assert_eq!(rig.settle(), 1);
    assert_eq!(rig.stats().oldest_input, Some(Time::from_nanos(30_000)));
}
