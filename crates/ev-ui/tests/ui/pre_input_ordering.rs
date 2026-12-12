//! Per-event press ownership preserves gesture order within one input batch.
//! Both fields are scoped, so neither a raw ID nor the hit target is enough.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::common::events::{pointer_down, pointer_move, pointer_up};
use crate::common::field::single_style;
use crate::common::pre_input::Rig;
use ev_host::Event;
use ev_ui::{Id, TextFieldResponse, TextFieldState};

const PANEL: Id = Id::new("panel");
const FIELDS: [Id; 2] = [Id::new("first"), Id::new("second")];

struct Pair {
    rig: Rig,
    owner: Rc<Cell<bool>>,
    states: [Rc<RefCell<TextFieldState>>; 2],
    seen: Rc<Cell<[Option<TextFieldResponse>; 2]>>,
}

impl Pair {
    fn new() -> Self {
        let states = std::array::from_fn(|_| {
            let mut state = TextFieldState::new();
            state.set_text("abcdefghijklmnopqrstuvwxyz");
            Rc::new(RefCell::new(state))
        });
        let fields = states.clone();
        let owner = Rc::new(Cell::new(false));
        let capture = Rc::clone(&owner);
        let seen = Rc::new(Cell::new([None; 2]));
        let record = Rc::clone(&seen);
        let rig = Rig::new(
            move |ui| {
                ui.scope(PANEL, |ui| {
                    let mut responses = [None; 2];
                    for i in 0..2 {
                        responses[i] = Some(ui.text_field(
                            FIELDS[i],
                            &mut fields[i].borrow_mut(),
                            "",
                            &single_style(),
                        ));
                    }
                    record.set(responses);
                });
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
            states,
            seen,
        }
    }

    fn selection(&self, field: usize) -> (usize, usize) {
        self.states[field].borrow().selection()
    }

    fn capture_up(&mut self) {
        self.owner.set(true);
        self.rig.send(pointer_up(52.0, 10.0));
        self.owner.set(false);
    }

    fn assert_released(&mut self) {
        let before = [self.selection(0), self.selection(1)];
        for response in self.seen.get() {
            let response = response.expect("declared field").response;
            assert!(
                !response.pressed()
                    && !response.clicked()
                    && response.drag().is_none_or(|drag| drag.ended)
            );
        }
        self.rig.send(pointer_move(600.0, 100.0));
        self.rig.send(Event::Visibility(true));
        self.rig.settle();
        assert_eq!([self.selection(0), self.selection(1)], before);
        assert!(!self.rig.wants_frame());
    }
}

#[test]
fn earlier_drag_history_survives_capture_but_later_unpressed_move_does_not() {
    let mut pair = Pair::new();
    pair.rig.send(pointer_down(10.0, 10.0));
    pair.rig.send(pointer_move(34.0, 10.0));
    pair.capture_up();
    pair.rig.send(pointer_move(500.0, 10.0));
    pair.rig.settle();
    assert_eq!(
        pair.selection(0),
        (1, 5),
        "keep the legitimate earlier Move"
    );
    assert_eq!(pair.selection(1), (26, 26));
    pair.assert_released();
}

#[test]
fn an_outside_drag_keeps_its_primary_owner_instead_of_the_hit_target() {
    let mut pair = Pair::new();
    pair.rig.send(pointer_down(10.0, 10.0));
    // the hit target is the second field; the primary press still belongs to first.
    pair.rig.send(pointer_move(34.0, 35.0));
    pair.rig.settle();
    assert_eq!(pair.selection(0), (1, 5));
    assert_eq!(pair.selection(1), (26, 26));
    let response = pair.seen.get()[0].expect("first field").response;
    assert!(response.pressed() && response.drag().is_some());
    pair.rig.send(pointer_up(52.0, 35.0));
    pair.rig.settle();
    assert_eq!(
        pair.selection(0),
        (1, 8),
        "ordinary outside Up keeps its final position"
    );
    pair.assert_released();
}

#[test]
fn an_ordinary_queued_up_keeps_its_final_selection() {
    let mut pair = Pair::new();
    pair.rig.send(pointer_down(10.0, 10.0));
    pair.rig.send(pointer_move(34.0, 35.0));
    pair.rig.send(pointer_up(52.0, 35.0));
    pair.rig.send(pointer_move(500.0, 10.0));
    pair.rig.settle();
    assert_eq!(pair.selection(0), (1, 8));
    assert_eq!(pair.selection(1), (26, 26));
    pair.assert_released();
}

fn fresh_gesture_after_capture(field: usize) {
    let mut pair = Pair::new();
    pair.rig.send(pointer_down(10.0, 10.0));
    pair.rig.send(pointer_move(34.0, 10.0));
    pair.capture_up();
    pair.rig.send(pointer_move(500.0, 10.0));
    let y = if field == 0 { 10.0 } else { 35.0 };
    pair.rig.send(pointer_down(34.0, y));
    pair.rig.send(pointer_move(52.0, y));
    pair.rig.send(pointer_up(70.0, y));
    pair.rig.send(pointer_move(500.0, y));
    pair.rig.settle();
    assert_eq!(pair.selection(field), (5, 11));
    if field == 0 {
        assert_eq!(pair.selection(1), (26, 26));
    } else {
        assert_eq!(
            pair.selection(0),
            (1, 5),
            "the first gesture ended at capture"
        );
    }
    pair.assert_released();
}

#[test]
fn a_fresh_same_field_gesture_after_capture_uses_only_its_new_down() {
    fresh_gesture_after_capture(0);
}

#[test]
fn a_fresh_other_field_gesture_after_capture_uses_only_its_new_down() {
    fresh_gesture_after_capture(1);
}
