//! IME transactions that start or finish before a new frame is built.

use super::*;
use common::events::{commit_replacing, key_down_with};

fn back_tab() -> Event {
    key_down_with(Key::Tab, ev_host::Modifiers::SHIFT)
}

#[test]
fn a_rejected_update_cannot_swallow_the_next_mark() {
    let mut t = two();
    t.click_a();
    t.send(compose("k", (1, 1), None));
    t.rig.send(compose("ka", (2, 2), None));
    t.rig.send(key_down(Key::Tab));
    t.rig.send(text_commit("か"));
    t.rig.send(back_tab());
    t.rig.send(compose("n", (1, 1), None));
    t.rig.settle();
    assert_eq!(Two::text(&t.a), "kn");
    assert_eq!(Two::text(&t.b), "");
    assert_eq!(t.a.borrow().composition(), Some((1, 2)));
    assert_eq!(t.ends(), 0);
    t.send(text_commit("な"));
    assert_eq!(Two::text(&t.a), "kな");
}

#[test]
fn a_later_rejection_cannot_retire_an_earlier_mark_before_its_commit() {
    let mut t = two();
    t.click_a();
    t.send(compose("k", (1, 1), None));
    t.rig.send(text_commit("か"));
    t.rig.send(key_down(Key::Tab));
    t.rig.send(compose("n", (1, 1), None));
    t.rig.send(back_tab());
    t.rig.send(text_commit("な"));
    t.rig.settle();
    assert_eq!(Two::text(&t.a), "か");
    assert_eq!(Two::text(&t.b), "");
    assert_eq!(t.a.borrow().composition(), None);
}

fn overlay(replay: bool) -> Two {
    let mut t = two();
    t.a.borrow_mut().set_text("abc");
    t.click_a();
    if replay {
        let build = &mut t.rig.app().build;
        let mut fields = std::mem::replace(build, Box::new(|_| {}));
        *build = Box::new(move |ui| {
            if ui.events().any(|e| e.target == Some(BUTTON)) {
                ui.without_input_replaying_edits(&mut fields);
            } else {
                fields(ui);
            }
        });
    }
    t
}

#[test]
fn only_explicit_replay_can_apply_a_named_edit_before_blur() {
    for (replay, expected) in [(false, "abc"), (true, "aXc")] {
        let mut t = overlay(replay);
        t.rig.send(commit_replacing("X", (1, 2)));
        t.send(pointer_down(5.0, 55.0));
        assert_eq!(Two::text(&t.a), expected);
        assert!(
            t.rig
                .app()
                .events
                .iter()
                .all(|(_, e)| !matches!(e, Event::Text(..)))
        );
    }
}

#[test]
fn explicit_replay_finishes_the_published_mark_before_blur() {
    let mut t = overlay(true);
    t.send(compose("k", (1, 1), Some((1, 2))));
    t.rig.send(text_commit("か"));
    t.send(pointer_down(5.0, 55.0));
    assert_eq!(Two::text(&t.a), "aかc");
    assert_eq!(t.a.borrow().composition(), None);
}

#[test]
fn replay_maps_named_edits_through_earlier_selection_edits() {
    let mut t = overlay(true);
    t.a.borrow_mut().select(0, 1);
    t.send(Event::Visibility(true));
    t.rig.send(text_commit("!!"));
    t.rig.send(commit_replacing("X", (1, 2)));
    t.send(pointer_down(5.0, 55.0));
    assert_eq!(Two::text(&t.a), "!!Xc");
}

#[test]
fn replay_cannot_bypass_target_or_generation_checks() {
    for stale in [true, false] {
        let mut t = overlay(true);
        t.rig.send(compose("k", (1, 1), Some((1, 2))));
        if stale {
            t.a.borrow_mut().set_text("new");
        } else {
            t.rig.send(key_down(Key::Tab));
        }
        t.rig.send(text_commit("か"));
        t.send(pointer_down(5.0, 55.0));
        assert_eq!(Two::text(&t.a), if stale { "new" } else { "abc" });
        assert_eq!(Two::text(&t.b), "");
    }
}

fn custom() -> (Rig, Rc<RefCell<TextFieldState>>) {
    let field = Rc::new(RefCell::new(TextFieldState::new()));
    let b = field.clone();
    let style = single_style();
    let mut rig = Rig::new(300.0, 400.0, 1.0, move |ui| {
        let size = Style::row().size(Sizing::Fixed(100.0), Sizing::Fixed(20.0));
        if ui
            .clickable(A, Role::TextField, "", &size, |_, _| {})
            .focused
        {
            ui.set_text_input(
                A,
                TextInput {
                    rect: ev_host::Rect {
                        x: 1.0,
                        y: 2.0,
                        width: 3.0,
                        height: 4.0,
                    },
                    text: "abc".into(),
                    selection: (1, 1),
                },
            );
        }
        ui.text_field(B, &mut b.borrow_mut(), "", &style);
    });
    rig.send(pointer_down(5.0, 5.0));
    rig.send(pointer_up(5.0, 5.0));
    rig.settle();
    (rig, field)
}

#[test]
fn a_custom_input_commit_cannot_follow_focus_into_a_field() {
    for settled in [false, true] {
        let (mut rig, b) = custom();
        rig.send(compose("k", (1, 1), Some((1, 2))));
        if settled {
            rig.settle();
        }
        rig.send(key_down(Key::Tab));
        rig.send(text_commit("か"));
        rig.send(text_commit("!"));
        rig.settle();
        assert_eq!(Two::text(&b), "!");
        assert_eq!(
            rig.app()
                .events
                .iter()
                .filter(|(_, e)| matches!(e, Event::Text(..)))
                .count(),
            usize::from(settled)
        );
    }
}

#[test]
fn a_custom_input_can_receive_its_own_sequence() {
    let (mut rig, b) = custom();
    rig.send(compose("k", (1, 1), Some((1, 2))));
    rig.send(text_commit("か"));
    rig.settle();
    assert_eq!(Two::text(&b), "");
    let events: Vec<_> = rig
        .app()
        .events
        .iter()
        .filter(|(_, e)| matches!(e, Event::Text(..)))
        .collect();
    assert!(matches!(
        events.as_slice(),
        [
            (Some(A), Event::Text(TextEvent::Compose { .. }, _)),
            (Some(A), Event::Text(TextEvent::Commit(_), _)),
        ]
    ));
}

#[test]
fn an_explicitly_forwarded_opener_can_precede_the_first_field_frame() {
    use std::cell::Cell;

    let show = Rc::new(Cell::new(false));
    let visible = show.clone();
    let state = Rc::new(RefCell::new(TextFieldState::new()));
    let b = state.clone();
    let mut rig = common::pre_input::Rig::new(
        move |ui| {
            if visible.get() {
                ui.focus(B);
                ui.text_field(B, &mut b.borrow_mut(), "", &single_style());
            }
        },
        Box::new(move |cx, _, e| {
            if matches!(e, Event::Text(..)) && !show.replace(true) {
                cx.forward_field_input(B);
            }
        }),
    );
    rig.send(compose("n", (1, 1), None));
    rig.settle();
    assert_eq!(state.borrow().composition(), Some((0, 1)));
    rig.send(text_commit("な"));
    rig.settle();
    assert_eq!(Two::text(&state), "な");
}

// group callbacks by the input method's terminal operations. a transaction
// can edit a field only if every callback belongs to the final focus. on
// rejection only the text already accepted in the previous frame survives.
fn check_batch(marked: bool, steps: &str) {
    let mut t = two();
    t.click_a();
    let mut callbacks = Vec::new();
    if marked {
        t.send(compose("k", (1, 1), None));
        callbacks.push((0, 'k'));
    }
    let mut focus = 0;
    for step in steps.chars() {
        match step {
            '>' => {
                t.rig.send(if focus == 0 {
                    key_down(Key::Tab)
                } else {
                    back_tab()
                });
                focus = 1 - focus;
            }
            'b' => {
                t.rig.send(pointer_down(5.0, 55.0));
                focus = 2;
            }
            _ => {
                callbacks.push((focus, step));
                t.rig.send(match step {
                    'm' => compose("m", (1, 1), None),
                    '!' => text_commit("!"),
                    '-' => cancel_compose(),
                    _ => unreachable!(),
                });
            }
        }
    }
    t.rig.settle();
    let mut text = [String::new(), String::new()];
    let mut marks = [None, None];
    let mut unclaimed = 0;
    for group in callbacks.split_inclusive(|(_, c)| matches!(c, '!' | '-')) {
        let (_, last) = group[group.len() - 1];
        if group.iter().all(|&(id, _)| id == focus) {
            let at = text[focus].len();
            if last != '-' {
                text[focus].push(last);
            }
            if matches!(last, 'm' | 'k') {
                marks[focus] = Some((at, at + 1));
            }
        } else if group[0].1 == 'k' {
            text[0].push('k');
        } else if group.len() == 1 && matches!(last, '!' | '-') {
            // unbound plain text at a blurred target goes to the application.
            unclaimed += 1;
        }
    }
    let actual = [Two::text(&t.a), Two::text(&t.b)];
    let live = [t.a.borrow().composition(), t.b.borrow().composition()];
    let delivered = t
        .rig
        .app()
        .events
        .iter()
        .filter(|(_, e)| matches!(e, Event::Text(..)))
        .count();
    assert_eq!(
        (actual, live, delivered),
        (text, marks, unclaimed),
        "marked={marked} steps={steps}"
    );
}

#[test]
fn short_ime_batches_agree_with_the_transaction_model() {
    fn visit(steps: &mut String) {
        for step in ['>', 'm', '!', '-', 'b'] {
            steps.push(step);
            check_batch(false, steps);
            check_batch(true, steps);
            if step != 'b' && steps.len() < 5 {
                visit(steps);
            }
            steps.pop();
        }
    }
    visit(&mut String::new());
}
