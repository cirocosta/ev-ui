//! Focus moving while the input method composes: between two text fields,
//! to a node that takes no text, and between two nodes that describe
//! identical text input. The policy is to commit, as `AppKit` does when a
//! field loses focus: the old owner keeps the marked text as typed, the
//! host is told to end its composition, and the new owner starts clean.

use crate::common;

use std::cell::RefCell;
use std::rc::Rc;

use common::Rig;
use common::events::{
    cancel_compose, compose, key_char, key_down, pointer_down, pointer_up, text_commit,
};
use common::field::{BUTTON, META, single_style};
use ev_host::{Event, Host, Key, TextEvent, TextInput};
use ev_ui::{Id, Role, Sizing, Style, TextFieldHook, TextFieldState, Ui};

mod interception;
mod transactions;

#[test]
fn quit_wake_observes_queued_text_before_checking_receipt() {
    let mut fixture = two();
    fixture.click_a();
    fixture.rig.send(text_commit("last edit"));
    assert_eq!(
        Two::text(&fixture.a),
        "",
        "no frame has applied the commit yet"
    );
    let field = fixture.a.clone();
    let app = fixture.rig.app();
    app.drain_before_wake = true;
    app.on_wake = Some(Box::new(move |_| {
        assert_eq!(Two::text(&field), "last edit");
    }));
    fixture.rig.script.host().waker().wake();
    assert!(fixture.rig.script.wake_pending());
}

const A: Id = Id::new("a");
const B: Id = Id::new("b");

struct Two {
    rig: Rig,
    a: Rc<RefCell<TextFieldState>>,
    b: Rc<RefCell<TextFieldState>>,
}

/// Two single-line fields one above the other, and a button below them.
fn two() -> Two {
    two_with(Pass)
}

/// Leaves every event to the field.
struct Pass;

impl TextFieldHook for Pass {
    fn event(&mut self, _: usize, _: &Event, _: &mut TextFieldState) -> bool {
        false
    }
}

/// Like [`two`], with a hook on A.
fn two_with(mut hook: impl TextFieldHook + 'static) -> Two {
    let a = Rc::new(RefCell::new(TextFieldState::new()));
    let b = Rc::new(RefCell::new(TextFieldState::new()));
    let (sa, sb) = (a.clone(), b.clone());
    let style = single_style();
    let rig = Rig::new(300.0, 400.0, 1.0, move |ui: &mut Ui| {
        ui.text_field_with_hook(A, &mut sa.borrow_mut(), "a", &style, &mut hook);
        ui.text_field(B, &mut sb.borrow_mut(), "b", &style);
        let size = Style::row().size(Sizing::Fixed(80.0), Sizing::Fixed(30.0));
        ui.clickable(BUTTON, Role::Button, "go", &size, |_, _| {});
    });
    Two { rig, a, b }
}

impl Two {
    fn send(&mut self, event: Event) {
        self.rig.send(event);
        self.rig.settle();
    }

    fn click(&mut self, x: f32, y: f32) {
        self.send(pointer_down(x, y));
        self.send(pointer_up(x, y));
    }

    fn click_a(&mut self) {
        self.click(5.0, 5.0);
    }

    fn click_b(&mut self) {
        self.click(5.0, 30.0);
    }

    fn click_button(&mut self) {
        self.click(5.0, 55.0);
    }

    fn ends(&self) -> u32 {
        let w = self.rig.script.window(self.rig.window);
        w.map_or(0, ev_host::ScriptWindow::composition_ends)
    }

    fn input(&self) -> Option<TextInput> {
        let w = self.rig.script.window(self.rig.window);
        w.and_then(|w| w.text_input().cloned())
    }

    fn text(field: &Rc<RefCell<TextFieldState>>) -> String {
        field.borrow().text().to_owned()
    }

    /// Focuses A and composes `\u{304b}` in it.
    fn compose_in_a(&mut self) {
        self.click_a();
        self.send(compose("\u{304b}", (1, 1), None));
        assert_eq!(Self::text(&self.a), "\u{304b}");
        assert!(self.a.borrow().composition().is_some());
        assert_eq!(self.ends(), 0);
    }

    /// What must hold after the composition in A ended by a focus move to
    /// `b` (a field that holds focus now, or `None` for none).
    fn check_committed(&mut self, b_focused: bool) {
        assert_eq!(Self::text(&self.a), "\u{304b}", "A keeps the composed text");
        assert_eq!(self.a.borrow().composition(), None, "A committed it");
        assert_eq!(Self::text(&self.b), "", "B is empty");
        assert_eq!(self.b.borrow().composition(), None);
        assert_eq!(self.ends(), 1, "the host saw one end of composition");
        assert_eq!(self.input().is_some(), b_focused);
        // the input method's later text goes to the new owner only
        if b_focused {
            self.send(text_commit("x"));
            assert_eq!(Self::text(&self.b), "x");
            assert_eq!(Self::text(&self.a), "\u{304b}");
            self.send(compose("y", (1, 1), None));
            assert_eq!(Self::text(&self.b), "xy");
            assert_eq!(Self::text(&self.a), "\u{304b}");
        }
    }
}

#[test]
fn a_click_on_another_field_commits_the_composition_and_ends_it_at_the_host() {
    let mut t = two();
    t.compose_in_a();
    t.click_b();
    t.check_committed(true);
}

#[test]
fn tab_to_another_field_commits_the_composition_and_ends_it_at_the_host() {
    let mut t = two();
    t.compose_in_a();
    t.send(key_down(Key::Tab));
    t.check_committed(true);
}

#[test]
fn focus_leaving_to_a_node_without_text_commits_and_turns_input_off() {
    let mut t = two();
    t.compose_in_a();
    t.click_button();
    t.check_committed(false);
}

#[test]
fn escape_during_a_composition_still_cancels_it() {
    let mut t = two();
    t.compose_in_a();
    t.send(cancel_compose());
    assert_eq!(Two::text(&t.a), "");
    assert_eq!(t.ends(), 0, "no focus move, nothing to end");
}

#[test]
fn identical_text_input_in_two_nodes_still_updates_the_owner() {
    let same = TextInput {
        rect: ev_host::Rect {
            x: 1.0,
            y: 2.0,
            width: 3.0,
            height: 4.0,
        },
        text: "abc".into(),
        selection: (1, 1),
    };
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        for id in [A, B] {
            let style = Style::row().size(Sizing::Fixed(100.0), Sizing::Fixed(20.0));
            let r = ui.clickable(id, Role::TextField, "", &style, |_, _| {});
            if r.focused {
                ui.set_text_input(id, same.clone());
            }
        }
    });
    let counts = |rig: &Rig| {
        let w = rig.script.window(rig.window).expect("window");
        (w.text_input_updates(), w.composition_ends())
    };
    let before = counts(&rig);
    rig.send(pointer_down(10.0, 10.0));
    rig.send(pointer_up(10.0, 10.0));
    rig.settle();
    let first = counts(&rig);
    assert_eq!(first.0, before.0 + 1, "A took the input method");
    assert_eq!(first.1, before.1, "there was nobody to end");
    rig.send(pointer_down(10.0, 30.0));
    rig.send(pointer_up(10.0, 30.0));
    rig.settle();
    let second = counts(&rig);
    assert_eq!(
        second.0,
        first.0 + 1,
        "B took it, though the value is equal"
    );
    assert_eq!(second.1, first.1 + 1, "A's composition ended first");
}

#[test]
fn a_range_cannot_follow_focus_to_another_field_before_publication() {
    let mut t = two();
    t.a.borrow_mut().set_text("abc");
    t.b.borrow_mut().set_text("abc");
    t.click_a();
    assert_eq!(t.input().unwrap().text, "abc");
    t.rig.send(key_down(Key::Tab));
    t.rig.send(common::events::commit_replacing("X", (1, 2)));
    t.rig.settle();
    assert_eq!(Two::text(&t.a), "abc");
    assert_eq!(Two::text(&t.b), "abc");
    assert_eq!(t.ends(), 1);
    t.send(common::events::commit_replacing("Y", (1, 2)));
    assert_eq!(Two::text(&t.b), "aYc");
}

#[test]
fn a_mark_and_its_commit_cannot_follow_focus_in_the_same_batch() {
    for (replacement, updates) in [
        (None, false),
        (None, true),
        (Some((0, 1)), false),
        (Some((0, 1)), true),
    ] {
        let mut t = two();
        t.a.borrow_mut().set_text("abc");
        t.click_a();
        t.rig.send(compose("k", (1, 1), replacement));
        t.rig.send(key_down(Key::Tab));
        if updates {
            t.rig.send(compose("ka", (2, 2), None));
        }
        t.rig.send(text_commit("か"));
        t.rig.send(text_commit("!"));
        t.rig.settle();
        assert_eq!(Two::text(&t.a), "abc");
        assert_eq!(Two::text(&t.b), "!");
        assert_eq!(t.ends(), 1);
        assert!(
            !t.rig
                .app()
                .events
                .iter()
                .any(|(_, event)| matches!(event, Event::Text(..)))
        );
    }
}

#[test]
fn an_accepted_mark_cannot_commit_into_the_next_owner() {
    let mut t = two();
    t.a.borrow_mut().set_text("abc");
    t.click_a();
    t.send(compose("k", (1, 1), Some((0, 1))));
    t.rig.send(key_down(Key::Tab));
    t.rig.send(text_commit("か"));
    t.rig.send(text_commit("!"));
    t.rig.settle();
    assert_eq!(Two::text(&t.a), "kbc");
    assert_eq!(Two::text(&t.b), "!");
    assert_eq!(t.ends(), 1);
}

#[test]
fn masking_a_state_before_moving_it_cannot_transfer_the_mark() {
    let mut t = two();
    t.a.borrow_mut().set_text("abc");
    t.click_a();
    t.send(compose("k", (1, 1), Some((1, 2))));
    t.a.borrow_mut().set_secret(true);
    t.a.swap(&t.b);
    t.send(key_down(Key::Tab));
    assert_eq!(t.input().unwrap().text, "•••");
    assert_eq!(t.b.borrow().composition(), None);
    assert_eq!(t.ends(), 1);
    t.send(text_commit("!"));
    assert_eq!(Two::text(&t.b), "ak!c");
}

#[test]
fn routing_plain_typing_to_a_field_does_not_redirect_a_mark_commit() {
    for (accepted, bounded, result) in [
        (false, false, "abc"),
        (false, true, "かbc"),
        (true, false, "kbc"),
        (true, true, "かbc"),
    ] {
        let mut t = two();
        t.a.borrow_mut().set_text("abc");
        t.click_a();
        if accepted {
            t.send(compose("k", (1, 1), Some((0, 1))));
        } else {
            t.a.borrow_mut().select(0, 1);
            t.send(Event::Visibility(true));
            t.rig.send(compose("k", (1, 1), None));
        }
        let build = &mut t.rig.app().build;
        let mut fields = std::mem::replace(build, Box::new(|_| {}));
        *build = Box::new(move |ui| {
            let trigger = ui
                .events()
                .position(|e| matches!(&e.event, Event::Key(k) if k.key == Key::char('f')));
            if let Some(trigger) = trigger {
                ui.events().nth(trigger).unwrap().consume();
                ui.route_field_input(B, trigger, bounded.then_some(trigger + 2));
            }
            fields(ui);
        });
        t.rig.send(common::events::key_down_with(
            Key::char('f'),
            ev_host::Modifiers::META,
        ));
        t.rig.send(text_commit("か"));
        t.rig.send(text_commit("!"));
        t.rig.settle();
        assert_eq!(Two::text(&t.a), result);
        assert_eq!(Two::text(&t.b), "!");
        assert_eq!(t.ends(), u32::from(!bounded));
        assert!(
            !t.rig
                .app()
                .events
                .iter()
                .any(|(_, event)| matches!(event, Event::Text(..)))
        );
    }
}

#[test]
fn a_new_implicit_composition_for_a_custom_target_reaches_the_application() {
    let mut t = two();
    t.click_a();
    t.rig.send(compose("k", (1, 1), None));
    t.rig.send(key_down(Key::Tab));
    t.rig.send(key_down(Key::Tab));
    t.rig.send(text_commit("か"));
    t.rig.send(compose("n", (1, 1), None));
    t.rig.send(text_commit("な"));
    // the application's sequence finished at the button before focus
    // returned to the original field.
    t.rig.send(key_down(Key::Tab));
    t.rig.settle();
    let events: Vec<_> = t
        .rig
        .app()
        .events
        .iter()
        .filter_map(|(target, event)| match event {
            Event::Text(text, _) => Some((*target, text)),
            _ => None,
        })
        .collect();
    assert!(matches!(events.as_slice(), [
        (Some(BUTTON), TextEvent::Compose { text: mark, .. }),
        (Some(BUTTON), TextEvent::Commit(commit))
    ] if mark == "n" && commit == "な"));
}

#[test]
fn an_evicted_mark_cannot_turn_its_commit_into_plain_typing() {
    for transfer in [true, false] {
        let mut t = two();
        t.a.borrow_mut().set_text("abc");
        t.click_a();
        t.rig.send(compose("k", (1, 1), Some((0, 1))));
        for _ in 0..4094 {
            t.rig.send(Event::FilesLeft);
        }
        t.rig.send(if transfer {
            key_down(Key::Tab)
        } else {
            Event::FilesLeft
        });
        t.rig.send(text_commit("か"));
        t.rig.send(text_commit("!"));
        t.rig.settle();
        assert_eq!(Two::text(&t.b), if transfer { "!" } else { "" });
        assert_eq!(Two::text(&t.a), if transfer { "abc" } else { "!abc" });
        assert_eq!(t.ends(), 1);
        assert!(
            !t.rig
                .app()
                .events
                .iter()
                .any(|(_, event)| matches!(event, Event::Text(..)))
        );
    }
}

#[test]
fn evicting_the_terminal_does_not_bind_later_typing_to_the_old_mark() {
    let mut t = two();
    t.a.borrow_mut().set_text("abc");
    t.click_a();
    t.send(compose("k", (1, 1), Some((0, 1))));
    t.rig.send(text_commit("か"));
    for _ in 0..4095 {
        t.rig.send(Event::FilesLeft);
    }
    t.rig.send(text_commit("!"));
    t.rig.settle();
    assert_eq!(Two::text(&t.a), "k!bc");
    assert_eq!(t.ends(), 1);
}

#[test]
fn an_implicit_mark_in_a_new_field_cannot_return_to_the_published_owner() {
    let mut t = two();
    t.click_a();
    t.rig.send(key_down(Key::Tab));
    t.rig.send(compose("k", (1, 1), None));
    t.rig.send(common::events::key_down_with(
        Key::Tab,
        ev_host::Modifiers::SHIFT,
    ));
    t.rig.send(text_commit("か"));
    t.rig.send(text_commit("!"));
    t.rig.settle();
    assert_eq!(Two::text(&t.a), "!");
    assert_eq!(Two::text(&t.b), "");
    assert_eq!(t.ends(), 1);
    assert!(
        !t.rig
            .app()
            .events
            .iter()
            .any(|(_, event)| matches!(event, Event::Text(..)))
    );
}

#[test]
fn an_unfinished_implicit_mark_cannot_outlive_a_focus_round_trip() {
    let mut t = two();
    t.click_a();
    t.rig.send(key_down(Key::Tab));
    t.rig.send(compose("k", (1, 1), None));
    t.rig.send(common::events::key_down_with(
        Key::Tab,
        ev_host::Modifiers::SHIFT,
    ));
    t.rig.settle();
    assert_eq!(t.ends(), 1);
    t.send(text_commit("!"));
    assert_eq!(Two::text(&t.a), "!");
    assert_eq!(Two::text(&t.b), "");
}

#[test]
fn an_implicit_mark_in_a_new_field_can_finish_there_before_publication() {
    let mut t = two();
    t.click_a();
    t.rig.send(key_down(Key::Tab));
    t.rig.send(compose("k", (1, 1), None));
    t.rig.send(text_commit("か"));
    t.rig.send(text_commit("!"));
    t.rig.settle();
    assert_eq!(Two::text(&t.a), "");
    assert_eq!(Two::text(&t.b), "か!");
}

#[test]
fn evicting_the_terminal_must_not_discard_a_new_native_mark() {
    let mut t = two();
    t.a.borrow_mut().set_text("abc");
    t.click_a();
    t.send(compose("k", (1, 1), Some((0, 1))));
    t.rig.send(text_commit("か"));
    for _ in 0..4095 {
        t.rig.send(Event::FilesLeft);
    }
    t.rig.send(compose("n", (1, 1), None));
    t.rig.settle();
    assert_eq!(Two::text(&t.a), "knbc");
    assert_eq!(t.a.borrow().composition(), Some((1, 2)));
    assert_eq!(t.ends(), 0, "the native mark now belongs to n");
    t.send(text_commit("な"));
    assert_eq!(Two::text(&t.a), "kなbc");
}

#[test]
fn handing_over_input_must_not_discard_a_new_native_mark() {
    let mut t = two();
    t.click_a();
    t.rig.send(key_down(Key::Tab));
    t.rig.send(compose("n", (1, 1), None));
    t.rig.settle();
    assert_eq!(t.b.borrow().composition(), Some((0, 1)));
    assert_eq!(t.ends(), 0, "the native mark now belongs to B");
    t.send(text_commit("な"));
    assert_eq!(Two::text(&t.b), "な");
}

/// Sends `events` and a click on B before one frame, with A focused.
fn send_then_click_b(f: &mut Two, events: impl IntoIterator<Item = Event>) {
    for event in events {
        f.rig.send(event);
    }
    f.rig.send(pointer_down(5.0, 30.0));
    f.rig.send(pointer_up(5.0, 30.0));
    f.rig.settle();
}

/// A focused, with `text` and the caret at its end.
fn ready(text: &str) -> Two {
    ready_with(text, Pass)
}

fn ready_with(text: &str, hook: impl TextFieldHook + 'static) -> Two {
    let mut f = two_with(hook);
    f.click_a();
    f.a.borrow_mut().set_text(text);
    f.rig.script.host_mut().clipboard = Some("clip".into());
    f.send(key_down(Key::End));
    f.rig.app().events.clear();
    f
}

#[test]
fn commands_before_a_blur_run_in_the_field_they_were_aimed_at() {
    let mut f = ready("abc");
    let batch = [
        key_down(Key::Backspace),
        key_down(Key::Meta),
        key_char('v', META),
    ];
    send_then_click_b(&mut f, batch);
    assert_eq!(Two::text(&f.a), "abclip");
    assert_eq!(Two::text(&f.b), "");
    let events = f.rig.app().events.iter();
    let left = events.filter(|(_, e)| matches!(e, Event::Key(k) if k.key != Key::Meta));
    assert_eq!(left.count(), 0, "the field used every command");
    // later input belongs to the new owner
    f.send(text_commit("x"));
    assert_eq!(Two::text(&f.a), "abclip");
    assert_eq!(Two::text(&f.b), "x");

    // the paste takes the cut before it, and Tab blurs like a click
    let mut f = ready("word");
    for event in [
        key_char('a', META),
        key_char('x', META),
        key_char('v', META),
        key_char('v', META),
        key_down(Key::Tab),
    ] {
        f.rig.send(event);
    }
    f.rig.settle();
    assert_eq!(Two::text(&f.a), "wordword");
    assert_eq!(f.rig.script.host().clipboard.as_deref(), Some("word"));
}

#[test]
fn input_that_stays_out_of_a_blurred_field_ends_the_commands_before_it() {
    // deleting what the skipped input would have added is not an option,
    // so the second Backspace must not run
    for skipped in [
        text_commit("x"),
        compose("x", (1, 1), None),
        key_down(Key::Enter),
        key_down(Key::Escape),
        key_down(Key::F(5)),
    ] {
        let mut f = ready("abc");
        let batch = [key_down(Key::Backspace), skipped, key_down(Key::Backspace)];
        send_then_click_b(&mut f, batch);
        assert_eq!(Two::text(&f.a), "ab");
        assert_eq!(Two::text(&f.b), "");
    }
}

#[test]
fn commands_do_not_run_in_a_marked_secret_or_replaced_field_after_a_blur() {
    let mut f = two();
    f.compose_in_a();
    send_then_click_b(&mut f, [key_down(Key::Backspace)]);
    assert_eq!(Two::text(&f.a), "\u{304b}", "the mark is kept as typed");

    let mut f = ready("ab");
    f.a.borrow_mut().set_secret(true);
    f.send(key_down(Key::End));
    send_then_click_b(&mut f, [key_down(Key::Backspace)]);
    assert_eq!(Two::text(&f.a), "ab");

    let mut f = ready("ab");
    f.rig.send(key_down(Key::Backspace));
    *f.a.borrow_mut() = TextFieldState::new();
    f.a.borrow_mut().set_text("new");
    send_then_click_b(&mut f, []);
    assert_eq!(Two::text(&f.a), "new");
}

#[test]
fn a_hook_that_replaces_the_text_ends_the_commands_before_a_blur() {
    /// Puts "new" in the field at the first Backspace, or hides its text.
    struct Replace {
        done: bool,
        secret: bool,
    }
    impl TextFieldHook for Replace {
        fn event(&mut self, _: usize, event: &Event, state: &mut TextFieldState) -> bool {
            let backspace = matches!(event, Event::Key(k) if k.key == Key::Backspace);
            let first = backspace && !self.done;
            self.done |= first;
            if first && self.secret {
                state.set_secret(true);
            } else if first {
                state.set_text("new");
            }
            first
        }
    }
    for (secret, kept) in [(false, "new"), (true, "abc")] {
        for later in [
            vec![key_down(Key::Backspace)],
            vec![key_char('a', META), key_char('c', META)],
            vec![key_char('a', META), key_char('x', META)],
        ] {
            let mut f = ready_with(
                "abc",
                Replace {
                    done: false,
                    secret,
                },
            );
            let batch = std::iter::once(key_down(Key::Backspace)).chain(later);
            send_then_click_b(&mut f, batch);
            assert_eq!(Two::text(&f.a), kept);
            assert_eq!(f.rig.script.host().clipboard.as_deref(), Some("clip"));
        }
    }
}
