//! Cancellation must follow the queued history of an already-built field drag.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::common::events::{key_down, pointer_down, pointer_move, pointer_up};
use crate::common::field::{FIELD, single_style};
use crate::common::pre_input::Rig;
use ev_host::{Event, Key};
use ev_ui::TextFieldState;

struct Field {
    rig: Rig,
    owner: Rc<Cell<bool>>,
    state: Rc<RefCell<TextFieldState>>,
}

impl Field {
    fn dragging() -> Self {
        let mut initial = TextFieldState::new();
        initial.set_text("abcdefghijklmnopqrstuvwxyz");
        let state = Rc::new(RefCell::new(initial));
        let shown = Rc::clone(&state);
        let owner = Rc::new(Cell::new(false));
        let capture = Rc::clone(&owner);
        let mut rig = Rig::new(
            move |ui| {
                ui.text_field(FIELD, &mut shown.borrow_mut(), "", &single_style());
            },
            Box::new(move |cx, _, _| {
                if capture.get() {
                    cx.handled();
                }
            }),
        );
        rig.send(pointer_down(10.0, 10.0));
        rig.send(pointer_move(34.0, 10.0));
        rig.settle();
        assert_eq!(state.borrow().selection(), (1, 5));
        Self { rig, owner, state }
    }

    fn capture(&mut self, event: Event) {
        self.owner.set(true);
        self.rig.send(event);
        self.owner.set(false);
    }

    fn assert_finished(&mut self, selection: (usize, usize)) {
        self.rig.settle();
        assert_eq!(self.state.borrow().selection(), selection);
        self.rig.send(pointer_move(500.0, 10.0));
        self.rig.send(Event::Visibility(true));
        self.rig.settle();
        assert_eq!(self.state.borrow().selection(), selection);
        assert!(!self.rig.wants_frame());
    }
}

#[test]
fn an_existing_drags_earlier_move_survives_later_capture() {
    let mut field = Field::dragging();
    field.rig.send(pointer_move(52.0, 10.0));
    field.capture(pointer_up(52.0, 10.0));
    field.rig.send(pointer_move(500.0, 10.0));
    field.assert_finished((1, 8));
}

#[test]
fn an_existing_drags_earlier_final_up_survives_later_capture() {
    let mut field = Field::dragging();
    field.rig.send(pointer_up(52.0, 10.0));
    field.capture(key_down(Key::Escape));
    field.assert_finished((1, 8));
}

#[test]
fn capture_without_earlier_pointer_history_cancels_the_existing_drag() {
    let mut field = Field::dragging();
    field.capture(pointer_up(52.0, 10.0));
    field.rig.send(pointer_move(500.0, 10.0));
    field.assert_finished((1, 5));
}

#[test]
fn ordinary_existing_drag_motion_and_final_up_keep_their_selection() {
    let mut field = Field::dragging();
    field.rig.send(pointer_move(52.0, 10.0));
    field.rig.send(pointer_up(70.0, 10.0));
    field.rig.send(pointer_move(500.0, 10.0));
    field.assert_finished((1, 11));
}

fn focus_handover(capture: bool) -> [(usize, usize); 2] {
    use ev_ui::Id;

    let states: [Rc<RefCell<TextFieldState>>; 2] = std::array::from_fn(|_| {
        let mut state = TextFieldState::new();
        state.set_text("abcdefghijklmnopqrstuvwxyz");
        Rc::new(RefCell::new(state))
    });
    let fields = states.clone();
    let owner = Rc::new(Cell::new(false));
    let capture_input = Rc::clone(&owner);
    let mut rig = Rig::new(
        move |ui| {
            for (i, state) in fields.iter().enumerate() {
                ui.text_field(
                    Id::new("field").with(i as u64),
                    &mut state.borrow_mut(),
                    "",
                    &single_style(),
                );
            }
        },
        Box::new(move |cx, _, _| {
            if capture_input.get() {
                cx.handled();
            }
        }),
    );
    rig.send(pointer_down(10.0, 10.0));
    rig.send(pointer_move(34.0, 10.0));
    rig.settle();
    assert_eq!(states[0].borrow().selection(), (1, 5));
    rig.send(pointer_move(52.0, 10.0));
    rig.send(pointer_up(70.0, 10.0));
    if capture {
        owner.set(true);
        rig.send(key_down(Key::Escape));
        owner.set(false);
    }
    // actual focus handover keeps its baseline ordering, with or without capture.
    rig.send(pointer_down(10.0, 35.0));
    rig.settle();
    let first = states[0].borrow().selection();
    rig.send(pointer_up(34.0, 35.0));
    rig.settle();
    assert_eq!(states[1].borrow().selection(), (1, 5));
    [first, states[1].borrow().selection()]
}

#[test]
fn actual_focus_handover_preserves_its_baseline_with_and_without_capture() {
    let ordinary = focus_handover(false);
    let captured = focus_handover(true);
    assert_eq!(captured, ordinary);
}
