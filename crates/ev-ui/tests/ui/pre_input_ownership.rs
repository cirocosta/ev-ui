//! Ownership handoff ends presses and consumes input beyond the declaration
//! scope, including fields whose independent drag state is declared later.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::common::events::{
    at, compose, key_char, key_down, pointer_down, pointer_move, pointer_up, text_commit,
};
use crate::common::field::{FIELD, single_style};
use crate::common::pre_input::Rig;
use ev_host::{Event, Key, Modifiers, Time};
use ev_ui::{Id, Response, Role, Sizing, Style, TextFieldResponse, TextFieldState, Ui};

const BUTTON: Id = Id::new("button");

fn button(ui: &mut Ui) -> Response {
    ui.clickable(
        BUTTON,
        Role::Button,
        "button",
        &Style::row().size(Sizing::Fixed(100.0), Sizing::Fixed(40.0)),
        |_, _| {},
    )
}

#[test]
fn handled_release_cancels_the_old_press_after_suppression_ends() {
    let owner = Rc::new(Cell::new(false));
    let capture = Rc::clone(&owner);
    let suppress = Rc::clone(&owner);
    let seen = Rc::new(Cell::new(None));
    let record = Rc::clone(&seen);
    let mut rig = Rig::new(
        move |ui| {
            if suppress.get() {
                ui.without_input(|ui| record.set(Some(button(ui))));
            } else {
                record.set(Some(button(ui)));
            }
        },
        Box::new(move |cx, _, _| {
            if capture.get() {
                cx.handled();
            }
        }),
    );
    rig.send(pointer_down(20.0, 20.0));
    rig.settle();
    assert!(seen.get().expect("response").pressed());
    owner.set(true);
    rig.send(at(pointer_up(20.0, 20.0), 500));
    rig.send(Event::Visibility(true));
    assert!(rig.frame());
    owner.set(false);
    rig.send(Event::Visibility(true));
    rig.settle();
    let response = seen.get().expect("response");
    assert!(
        !response.pressed(),
        "the physical button has already come up"
    );
    assert!(!response.clicked() && response.drag().is_none());
    rig.send(pointer_move(70.0, 20.0));
    rig.send(Event::Visibility(true));
    rig.settle();
    assert!(seen.get().expect("response").drag().is_none());
}

struct Field {
    rig: Rig,
    owner: Rc<Cell<bool>>,
    suppress: Rc<Cell<bool>>,
    declare_state: Rc<Cell<bool>>,
    state: Rc<RefCell<TextFieldState>>,
    seen: Rc<Cell<Option<TextFieldResponse>>>,
}

impl Field {
    fn new() -> Self {
        let owner = Rc::new(Cell::new(false));
        let capture = Rc::clone(&owner);
        let suppress = Rc::new(Cell::new(false));
        let scope = Rc::clone(&suppress);
        let declare_state = Rc::new(Cell::new(true));
        let declare = Rc::clone(&declare_state);
        let state = Rc::new(RefCell::new(TextFieldState::new()));
        state.borrow_mut().set_text("abcdefghijklmnopqrstuvwxyz");
        let field = Rc::clone(&state);
        let seen = Rc::new(Cell::new(None));
        let record = Rc::clone(&seen);
        let rig = Rig::new(
            move |ui| {
                if scope.get() {
                    ui.without_input(|_| {});
                }
                if declare.get() {
                    record.set(Some(ui.text_field(
                        FIELD,
                        &mut field.borrow_mut(),
                        "",
                        &single_style(),
                    )));
                } else {
                    // retain the focus owner while the independent state is absent.
                    ui.reserve(FIELD, Role::TextField, Sizing::GROW, Sizing::Fixed(22.0));
                }
                ui.focus(FIELD);
            },
            Box::new(move |cx, _, _| {
                if capture.get() {
                    cx.handled();
                }
            }),
        );
        Self {
            rig,
            owner,
            suppress,
            declare_state,
            state,
            seen,
        }
    }

    fn start_drag(&mut self) {
        self.rig.send(pointer_down(10.0, 10.0));
        self.rig.send(pointer_move(34.0, 10.0));
        self.rig.settle();
        assert_eq!(
            self.state.borrow().selection(),
            (1, 5),
            "ordinary consumed pointer routing survives"
        );
    }

    fn assert_no_drag_after_release(&mut self) {
        let selection = self.state.borrow().selection();
        let scroll = self.state.borrow().scroll_offset();
        self.rig.send(pointer_move(100.0, 10.0));
        self.rig.send(Event::Visibility(true));
        assert!(self.rig.frame());
        assert_eq!(
            self.state.borrow().selection(),
            selection,
            "a move without a physical press cannot extend selection"
        );
        self.rig.send(pointer_move(500.0, 10.0));
        self.rig.send(Event::Visibility(true));
        assert!(self.rig.frame());
        assert_eq!(self.state.borrow().selection(), selection);
        assert_eq!(self.state.borrow().scroll_offset(), scroll);
        assert!(
            !self.rig.wants_frame(),
            "the canceled drag cannot keep edge-scrolling"
        );
    }
}

#[test]
fn an_empty_scope_owns_pointer_and_escape_before_a_later_field() {
    let mut field = Field::new();
    let selection = field.state.borrow().selection();
    field.rig.send(pointer_down(10.0, 10.0));
    field.rig.send(pointer_move(70.0, 10.0));
    field.rig.send(key_down(Key::Escape));
    field.suppress.set(true);
    field.rig.settle();
    assert_eq!(
        field.state.borrow().selection(),
        selection,
        "scope-owned pointer cannot reach a later field"
    );
    assert!(
        !field.seen.get().expect("field").escaped,
        "scope-owned Escape cannot escape through a later field"
    );
    assert!(field.rig.app().events.is_empty());
}

#[test]
fn an_empty_scope_owns_escape_before_a_later_field() {
    let mut field = Field::new();
    field.rig.send(key_down(Key::Escape));
    field.suppress.set(true);
    field.rig.settle();
    assert!(!field.seen.get().expect("field").escaped);
}

#[test]
fn handled_release_ends_an_active_field_drag_across_suppression() {
    let mut field = Field::new();
    field.start_drag();
    field.owner.set(true);
    field.suppress.set(true);
    field.rig.send(pointer_up(34.0, 10.0));
    field.rig.send(Event::Visibility(true));
    field.rig.settle();
    field.owner.set(false);
    field.suppress.set(false);
    field.assert_no_drag_after_release();
}

#[test]
fn handled_release_ends_a_field_drag_even_if_ownership_ends_before_build() {
    let mut field = Field::new();
    field.start_drag();
    field.owner.set(true);
    field.rig.send(pointer_up(34.0, 10.0));
    // an owner can open and dismiss in one input batch, without a focus change
    // or any suppressed declaration between Down and this ordinary Move.
    field.owner.set(false);
    field.assert_no_drag_after_release();
}

#[test]
fn a_later_declared_field_observes_the_ownership_cancellation() {
    let mut field = Field::new();
    field.start_drag();
    field.owner.set(true);
    field.declare_state.set(false);
    field.rig.send(pointer_up(34.0, 10.0));
    field.rig.send(Event::Visibility(true));
    field.rig.settle();
    field.owner.set(false);
    field.declare_state.set(true);
    field.assert_no_drag_after_release();
}

#[test]
fn ordinary_consumed_pointer_events_still_finish_a_field_drag() {
    let mut field = Field::new();
    field.start_drag();
    field.rig.send(pointer_up(52.0, 10.0));
    field.rig.settle();
    assert_eq!(field.state.borrow().selection(), (1, 8));
    field.assert_no_drag_after_release();
}

#[test]
fn only_handled_input_that_requests_a_visible_frame_records_latency() {
    let visible = Rc::new(Cell::new(false));
    let request = Rc::clone(&visible);
    let mut rig = Rig::new(
        |_| {},
        Box::new(move |cx, _, _| {
            cx.handled();
            if request.get() {
                cx.request_frame();
            }
        }),
    );
    rig.send(at(pointer_down(20.0, 20.0), 100));
    assert!(!rig.wants_frame());
    rig.send(Event::Visibility(true));
    assert!(rig.frame());
    assert_eq!(
        rig.script.handler().stats().oldest_input,
        None,
        "invisible owned input cannot pollute a later frame"
    );
    visible.set(true);
    rig.send(at(pointer_up(20.0, 20.0), 500));
    assert!(rig.wants_frame());
    assert!(rig.frame());
    assert_eq!(
        rig.script.handler().stats().oldest_input,
        Some(Time::from_nanos(500))
    );
}

#[test]
fn a_scope_cancels_a_hidden_field_even_after_global_release() {
    let mut field = Field::new();
    field.start_drag();
    // the driver already released its press; the field has not built to see Up.
    field.rig.send(pointer_up(34.0, 10.0));
    field.declare_state.set(false);
    field.suppress.set(true);
    field.rig.settle();
    // the scope owned that queued Up, and the field state was absent throughout.
    field.suppress.set(false);
    field.declare_state.set(true);
    field.assert_no_drag_after_release();
}

#[test]
fn takeover_cancellation_requests_a_frame_and_records_the_release_time() {
    let owner = Rc::new(Cell::new(false));
    let capture = Rc::clone(&owner);
    let mut rig = Rig::new(
        |ui| {
            button(ui);
        },
        Box::new(move |cx, _, _| {
            if capture.get() {
                cx.handled();
            }
        }),
    );
    rig.send(pointer_down(20.0, 20.0));
    rig.settle();
    owner.set(true);
    rig.send(at(pointer_up(20.0, 20.0), 500));
    assert!(rig.wants_frame(), "cancellation changes the visible press");
    assert!(rig.frame());
    assert_eq!(
        rig.script.handler().stats().oldest_input,
        Some(Time::from_nanos(500))
    );
}

#[test]
fn takeover_preserves_composition_selection_text_and_focus() {
    let mut field = Field::new();
    field.start_drag();
    field.rig.send(compose("marked", (6, 0), None));
    field.rig.settle();
    let before = {
        let state = field.state.borrow();
        (
            state.text().to_owned(),
            state.selection(),
            state.composition(),
        )
    };
    assert!(before.2.is_some());
    field.owner.set(true);
    field.rig.send(pointer_up(34.0, 10.0));
    field.owner.set(false);
    field.rig.settle();
    let state = field.state.borrow();
    assert_eq!(
        (state.text(), state.selection(), state.composition()),
        (before.0.as_str(), before.1, before.2)
    );
    assert!(field.seen.get().expect("field").focused);
}

#[test]
fn takeover_preserves_the_fields_undo_history() {
    let mut field = Field::new();
    field.start_drag();
    let before = field.state.borrow().text().to_owned();
    field.rig.send(text_commit("edited"));
    field.rig.settle();
    assert_ne!(field.state.borrow().text(), before);
    field.owner.set(true);
    field.rig.send(pointer_up(34.0, 10.0));
    field.owner.set(false);
    field.rig.settle();
    field.rig.send(key_char('z', Modifiers::META));
    field.rig.settle();
    assert_eq!(field.state.borrow().text(), before);
}

fn host_publication_survives_suppression(secret: bool) {
    let state = Rc::new(RefCell::new(TextFieldState::new()));
    state.borrow_mut().set_secret(secret);
    let field = Rc::clone(&state);
    let suppressed = Rc::new(Cell::new(false));
    let suppress = Rc::clone(&suppressed);
    let handover = Rc::new(Cell::new(false));
    let other = Rc::clone(&handover);
    let mut rig = Rig::new(
        move |ui| {
            let declare = |ui: &mut Ui| {
                let response = ui.text_field(FIELD, &mut field.borrow_mut(), "", &single_style());
                if suppress.get() {
                    assert!(!response.focused && !response.response.focused());
                }
            };
            if suppress.get() {
                ui.without_input(declare);
            } else {
                declare(ui);
            }
            button(ui);
            ui.focus(if other.get() { BUTTON } else { FIELD });
        },
        Box::new(|_, _, _| {}),
    );
    rig.send(compose("marked", (6, 0), None));
    rig.settle();
    let window = rig.script.window(rig.window).expect("window");
    let input = window
        .text_input()
        .cloned()
        .expect("input method published");
    let updates = window.text_input_updates();
    let ends = window.composition_ends();
    let secure = rig.script.host().secure_input();
    let secure_before = (secure.enables(), secure.disables(), secure.active());
    assert_eq!(secure_before.2, secret);
    let composition = state.borrow().composition();
    assert!(composition.is_some());
    suppressed.set(true);
    rig.send(Event::Visibility(true));
    rig.settle();
    let secure = rig.script.host().secure_input();
    assert_eq!(
        (secure.enables(), secure.disables(), secure.active()),
        secure_before,
        "suppression cannot change secure input for the actual focus owner"
    );
    let window = rig.script.window(rig.window).expect("window");
    assert_eq!(
        window.composition_ends(),
        ends,
        "suppression is not a host focus handover"
    );
    assert_eq!(window.text_input(), Some(&input));
    assert_eq!(
        window.text_input_updates(),
        updates,
        "unchanged publication stays retained"
    );
    assert_eq!(state.borrow().composition(), composition);
    handover.set(true);
    rig.send(Event::Visibility(true));
    rig.settle();
    let window = rig.script.window(rig.window).expect("window");
    assert_eq!(window.composition_ends(), ends + 1);
    assert_eq!(window.text_input(), None);
    assert_eq!(state.borrow().composition(), None);
    assert!(!rig.script.host().secure_input().active());
}

#[test]
fn suppression_preserves_host_composition_until_actual_focus_handover() {
    host_publication_survives_suppression(false);
}

#[test]
fn suppression_preserves_secure_host_input_until_actual_focus_handover() {
    host_publication_survives_suppression(true);
}

#[test]
fn an_unbuilt_down_cannot_restart_drag_after_an_owned_release() {
    let mut field = Field::new();
    field.rig.send(pointer_down(10.0, 10.0));
    field.owner.set(true);
    field.rig.send(pointer_up(34.0, 10.0));
    field.owner.set(false);
    field.rig.send(pointer_move(500.0, 10.0));
    field.rig.settle();
    // the ordinary Down can place the caret; the owned Up cannot click it.
    assert_eq!(field.state.borrow().selection(), (1, 1));
    let response = field.seen.get().expect("field").response;
    assert!(!response.clicked() && !response.pressed() && response.drag().is_none());
    field.assert_no_drag_after_release();
}

#[test]
fn a_fresh_ordinary_down_after_takeover_can_start_a_new_drag() {
    let mut field = Field::new();
    field.rig.send(pointer_down(10.0, 10.0));
    field.owner.set(true);
    field.rig.send(pointer_up(10.0, 10.0));
    field.owner.set(false);
    field.rig.send(pointer_down(34.0, 10.0));
    field.rig.send(pointer_move(52.0, 10.0));
    field.rig.settle();
    assert_eq!(field.state.borrow().selection(), (5, 8));
    field.rig.send(pointer_move(70.0, 10.0));
    field.rig.settle();
    assert_eq!(field.state.borrow().selection(), (5, 11));
    field.rig.send(pointer_up(82.0, 10.0));
    field.rig.settle();
    assert_eq!(field.state.borrow().selection(), (5, 13));
    field.assert_no_drag_after_release();
}

#[test]
fn a_scroll_claim_keeps_handle_capture_composition_and_the_release_point() {
    use crate::common::events::scroll;
    const SCROLL: Id = Id::new("scroll");
    for order in [0, 1, 2] {
        let state = Rc::new(RefCell::new(TextFieldState::new()));
        let field = state.clone();
        let seen = Rc::new(Cell::new(None::<Response>));
        let record = seen.clone();
        let sample = Rc::new(Cell::new((None, Modifiers::NONE, 0.0)));
        let sampled = sample.clone();
        let mut first = true;
        let mut rig = Rig::new(
            move |ui| {
                if std::mem::take(&mut first) {
                    ui.focus(FIELD);
                }
                ui.text_field(FIELD, &mut field.borrow_mut(), "", &single_style());
                sampled.set((
                    ui.input().pointer,
                    ui.input().modifiers,
                    ui.scroll_offset_of(SCROLL),
                ));
                ui.scroll(
                    SCROLL,
                    &Style::column().size(Sizing::Fixed(200.0), Sizing::Fixed(80.0)),
                    |ui| {
                        record.set(Some(ui.drag_handle(
                            BUTTON,
                            &Style::row().size(Sizing::Fixed(100.0), Sizing::Fixed(20.0)),
                        )));
                        ui.spacer(Sizing::GROW, Sizing::Fixed(240.0));
                    },
                );
            },
            Box::new(move |cx, _, event| {
                if let Event::Scroll(scroll) = event {
                    let owner = cx.geometry().wheel_target(ev_draw::geom::Point::new(
                        scroll.position.0,
                        scroll.position.1,
                    ));
                    assert_eq!(owner.map(|node| node.id()), Some(SCROLL));
                    cx.request_frame();
                    if order == 1 {
                        cx.handled();
                    }
                    cx.handled_preserving_press();
                    if order == 2 {
                        cx.handled();
                    }
                }
            }),
        );
        rig.send(compose("marked", (2, 5), None));
        rig.settle();
        let node = Id::within(SCROLL, BUTTON);
        let rect = rig.script.handler().geometry().rect(node).unwrap();
        let (x, y) = (rect.x + 10.0, rect.y + 10.0);
        rig.send(pointer_down(x, y));
        rig.send(pointer_move(x + 1.0, y));
        rig.settle();
        let mut wheel = scroll(x + 2.0, y, -30.0, 0.0);
        if let Event::Scroll(ref mut s) = wheel {
            s.modifiers = Modifiers::ALT;
        }
        rig.send(at(wheel, 500));
        rig.settle();
        let r = seen.get().unwrap();
        assert_eq!(r.pressed(), order == 0);
        assert_eq!(state.borrow().composition(), Some((0, 6)));
        assert_eq!(state.borrow().selection(), (2, 5));
        let (pointer, modifiers, offset) = sample.get();
        assert_eq!(pointer.unwrap().x, x + 2.0);
        assert_eq!(modifiers, Modifiers::ALT);
        assert_eq!(offset, 0.0, "claimed wheel never reaches the scroll owner");
        assert_eq!(
            rig.script.handler().stats().oldest_input,
            Some(Time::from_nanos(500))
        );
        rig.send(pointer_up(x + 4.0, y));
        rig.send(scroll(150.0, y + 30.0, -20.0, 0.0));
        // the end of a drag is reported for one frame
        assert!(rig.frame());
        let r = seen.get().unwrap();
        assert!(!r.clicked());
        if order == 0 {
            let drag = r.drag().unwrap();
            assert!(drag.ended);
            assert_eq!((drag.current.x, drag.current.y), (x + 4.0, y));
        } else {
            assert!(
                r.drag().is_none(),
                "a normal claim wins in either call order"
            );
        }
    }
}

#[test]
fn a_preserving_claim_for_other_input_still_cancels_capture() {
    let seen = Rc::new(Cell::new(None::<Response>));
    let record = seen.clone();
    let mut rig = Rig::new(
        move |ui| {
            record.set(Some(ui.drag_handle(
                BUTTON,
                &Style::row().size(Sizing::Fixed(100.0), Sizing::Fixed(40.0)),
            )));
        },
        Box::new(|cx, _, event| {
            if matches!(event, Event::Key(_)) {
                cx.handled_preserving_press();
            }
        }),
    );
    rig.send(pointer_down(10.0, 10.0));
    rig.send(pointer_move(20.0, 10.0));
    rig.settle();
    assert!(seen.get().unwrap().drag().is_some());
    rig.send(key_down(Key::Escape));
    rig.settle();
    let response = seen.get().unwrap();
    assert!(!response.pressed() && response.drag().is_none());
    rig.send(pointer_up(20.0, 10.0));
    rig.settle();
    assert!(!seen.get().unwrap().clicked());
}
