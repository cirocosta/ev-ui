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

struct Forwarded {
    rig: common::pre_input::Rig,
    a: Rc<RefCell<TextFieldState>>,
    b: Rc<RefCell<TextFieldState>>,
}

#[derive(Clone, Copy, Debug)]
enum Opening {
    Normal,
    Secret,
    Overridden,
    Unrequested,
    Omitted,
    Rejected,
}

#[derive(Clone, Copy, Debug)]
enum Request {
    BeforeField,
    AfterField,
    AfterBuild,
}

const REQUESTS: [Request; 3] = [
    Request::BeforeField,
    Request::AfterField,
    Request::AfterBuild,
];

fn forwarded(reverse: bool, opening: Opening, timing: Request) -> Forwarded {
    use std::cell::Cell;
    let a = Rc::new(RefCell::new(TextFieldState::new()));
    let b = Rc::new(RefCell::new(if matches!(opening, Opening::Rejected) {
        TextFieldState::bounded(0)
    } else {
        TextFieldState::new()
    }));
    if matches!(
        opening,
        Opening::Secret | Opening::Overridden | Opening::Unrequested | Opening::Omitted
    ) {
        b.borrow_mut().set_text("秘密");
        b.borrow_mut().set_secret(true);
    }
    let (first, second) = (a.clone(), b.clone());
    let show = Rc::new(Cell::new(false));
    let shown = show.clone();
    let mut requested = false;
    let mut rig = common::pre_input::Rig::new(
        move |ui| {
            let request = shown.get() && !requested && !matches!(opening, Opening::Unrequested);
            if !shown.get() {
                ui.focus(A);
            } else if request && matches!(timing, Request::BeforeField) {
                ui.focus(B);
            }
            let declare_b = |ui: &mut Ui| {
                if shown.get() && !matches!(opening, Opening::Omitted) {
                    ui.text_field(B, &mut second.borrow_mut(), "", &single_style());
                }
            };
            if reverse {
                declare_b(ui);
            }
            ui.text_field(A, &mut first.borrow_mut(), "", &single_style());
            if !reverse {
                declare_b(ui);
            }
            if request && matches!(timing, Request::AfterField) {
                ui.focus(B);
            }
            requested |= request;
        },
        Box::new(move |cx, _, e| {
            if matches!(e, Event::Text(..)) && !show.replace(true) {
                cx.forward_field_input(B);
            }
        }),
    );
    rig.send(common::events::resized(400.0, 300.0, 1.0));
    rig.settle();
    assert_eq!(rig.script.handler().focused_node_id(), Some(A));
    assert!(
        rig.script
            .window(rig.window)
            .unwrap()
            .text_input()
            .is_some()
    );
    rig.app().next_after_build = Some(Box::new(move |cx| {
        if matches!(timing, Request::AfterBuild) && !matches!(opening, Opening::Unrequested) {
            cx.focus(B);
        }
        if matches!(opening, Opening::Overridden) {
            cx.focus(A);
        }
    }));
    rig.send(compose("n", (1, 1), None));
    assert!(rig.frame());
    let expected = if matches!(
        opening,
        Opening::Overridden | Opening::Unrequested | Opening::Omitted
    ) {
        A
    } else {
        B
    };
    assert_eq!(rig.script.handler().focused_node_id(), Some(expected));
    Forwarded { rig, a, b }
}

#[test]
fn a_tab_before_the_next_frame_cannot_take_the_forwarded_commit() {
    for timing in REQUESTS {
        for reverse in [false, true] {
            let Forwarded { mut rig, a, b } = forwarded(reverse, Opening::Normal, timing);
            let window = rig.script.window(rig.window).unwrap();
            let publication = (window.marked_range(), window.composition_ends());
            rig.send(key_down(Key::Tab));
            rig.send(text_commit("な"));
            rig.send(text_commit("!"));
            rig.settle();
            assert_eq!(
                Two::text(&a),
                "!",
                "{timing:?} reverse={reverse} first frame {publication:?}"
            );
            assert_eq!(Two::text(&b), "n");
            assert_eq!(b.borrow().composition(), None);
            assert_eq!(publication, (Some((0, 1)), 0));
        }
    }
}

#[test]
fn a_menu_command_or_close_can_drain_input_before_the_next_frame() {
    for close in [false, true] {
        let Forwarded { mut rig, a, b } = forwarded(false, Opening::Normal, Request::BeforeField);
        rig.send(key_down(Key::Tab));
        rig.send(text_commit("な"));
        rig.send(text_commit("!"));
        if close {
            rig.send(Event::CloseRequested);
        } else {
            rig.script.command(ev_host::Command::Menu(42));
        }
        assert_eq!(Two::text(&a), "!");
        assert_eq!(Two::text(&b), "n");
        assert_eq!(rig.script.window(rig.window).is_none(), close);
    }
}

#[test]
fn the_first_forwarded_publication_owns_its_ranges_immediately() {
    for stale in [false, true] {
        let Forwarded { mut rig, a, b } = forwarded(false, Opening::Normal, Request::BeforeField);
        rig.send(commit_replacing("な", (0, 1)));
        if stale {
            b.borrow_mut().set_text("new");
        }
        rig.send(text_commit("!"));
        rig.settle();
        assert_eq!(Two::text(&a), "");
        assert_eq!(Two::text(&b), if stale { "new!" } else { "な!" });
        assert_eq!(b.borrow().composition(), None);
    }
}

#[test]
fn only_the_final_owner_publishes_a_forwarded_secret() {
    for timing in REQUESTS {
        for reverse in [false, true] {
            for opening in [
                Opening::Secret,
                Opening::Overridden,
                Opening::Unrequested,
                Opening::Omitted,
            ] {
                let Forwarded { mut rig, a, b } = forwarded(reverse, opening, timing);
                let accepted = matches!(opening, Opening::Secret);
                let window = rig.script.window(rig.window).unwrap();
                let input = window.text_input().unwrap().clone();
                assert_eq!(input.text, if accepted { "•••" } else { "" });
                assert_eq!(window.marked_range(), accepted.then_some((2, 3)));
                assert_eq!(
                    window.composition_ends(),
                    u32::from(!accepted),
                    "{timing:?} {opening:?}"
                );
                assert_eq!(rig.script.host().secure_input().active(), accepted);
                rig.settle();
                let settled = rig.script.window(rig.window).unwrap();
                assert_eq!(settled.composition_ends(), u32::from(!accepted));
                assert_eq!(settled.marked_range(), accepted.then_some((2, 3)));
                let current = settled.text_input().unwrap();
                if accepted {
                    assert_eq!(current, &input);
                } else {
                    // adding B above A moves A's caret in the new layout.
                    assert_eq!(current.text, input.text);
                    assert_eq!(current.selection, input.selection);
                }
                assert_eq!(rig.script.host().secure_input().active(), accepted);
                assert!(!rig.wants_frame());
                assert_eq!(
                    b.borrow().composition().is_some(),
                    accepted,
                    "{timing:?} {opening:?}"
                );
                assert!(
                    !rig.app()
                        .events
                        .iter()
                        .any(|e| matches!(e, Event::Text(..)))
                );
                if !accepted {
                    rig.send(text_commit("!"));
                    rig.settle();
                    assert_eq!(Two::text(&a), "!");
                }
            }
        }
    }
}

#[test]
fn a_rejected_forwarded_opener_leaves_no_native_mark() {
    for timing in REQUESTS {
        for reverse in [false, true] {
            let Forwarded { mut rig, b, .. } = forwarded(reverse, Opening::Rejected, timing);
            assert!(b.borrow_mut().take_limit_hit());
            let window = rig.script.window(rig.window).unwrap();
            assert_eq!(window.marked_range(), None);
            assert_eq!(window.composition_ends(), 1);
            rig.settle();
            assert_eq!(Two::text(&b), "");
            assert_eq!(b.borrow().composition(), None);
        }
    }
}

// group callbacks by the input method's terminal operations. a transaction
// can edit a field only if every callback belongs to the final focus. on
// rejection only the text already accepted in the previous frame survives.
fn check_batch(marked: Option<usize>, steps: &str, timing: Request, reverse: bool) {
    let mut callbacks = Vec::new();
    if let Some(id) = marked {
        callbacks.push((id, 'n'));
    }
    let mut focus = marked.unwrap_or(0);
    let mut events = Vec::new();
    for step in steps.chars() {
        match step {
            '>' => {
                events.push(if focus == 0 {
                    key_down(Key::Tab)
                } else {
                    back_tab()
                });
                focus = 1 - focus;
            }
            'b' => {
                events.push(pointer_down(5.0, 55.0));
                focus = 2;
            }
            _ => {
                callbacks.push((focus, step));
                events.push(match step {
                    'm' => compose("m", (1, 1), None),
                    '!' => text_commit("!"),
                    '-' => cancel_compose(),
                    _ => unreachable!(),
                });
            }
        }
    }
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
            if matches!(last, 'm' | 'n') {
                marks[focus] = Some((at, at + 1));
            }
        } else if group[0].1 == 'n' {
            text[group[0].0].push('n');
        } else if group.len() == 1 && matches!(last, '!' | '-') {
            // unbound plain text at a blurred target goes to the application.
            unclaimed += 1;
        }
    }
    let (a, b, delivered) = if marked == Some(1) {
        // B received its mark through pre_input exactly one frame ago.
        let Forwarded { mut rig, a, b } = forwarded(reverse, Opening::Normal, timing);
        for e in events {
            rig.send(e);
        }
        rig.settle();
        let count = rig
            .app()
            .events
            .iter()
            .filter(|e| matches!(e, Event::Text(..)))
            .count();
        (a, b, count)
    } else {
        let mut t = two();
        t.click_a();
        if marked.is_some() {
            t.send(compose("n", (1, 1), None));
        }
        for e in events {
            t.rig.send(e);
        }
        t.rig.settle();
        let count = t
            .rig
            .app()
            .events
            .iter()
            .filter(|(_, e)| matches!(e, Event::Text(..)))
            .count();
        (t.a, t.b, count)
    };
    let actual = [Two::text(&a), Two::text(&b)];
    let live = [a.borrow().composition(), b.borrow().composition()];
    assert_eq!(
        (actual, live, delivered),
        (text, marks, unclaimed),
        "marked={marked:?} steps={steps} timing={timing:?} reverse={reverse}"
    );
}

#[test]
fn short_ime_batches_agree_with_the_transaction_model() {
    fn visit(steps: &mut String) {
        for step in ['>', 'm', '!', '-', 'b'] {
            steps.push(step);
            for marked in [None, Some(0)] {
                check_batch(marked, steps, Request::BeforeField, false);
            }
            for timing in REQUESTS {
                for reverse in [false, true] {
                    check_batch(Some(1), steps, timing, reverse);
                }
            }
            if step != 'b' && steps.len() < 5 {
                visit(steps);
            }
            steps.pop();
        }
    }
    visit(&mut String::new());
}
