//! a callback taken by the application can no longer supply a mark.

use super::*;
use common::events::{commit_replacing, key_char, key_down_with};
use common::pre_input::Rig;
use ev_host::Modifiers;
use ev_ui::TextFieldHook;

#[derive(Clone, Copy, Debug)]
enum Claim {
    PreInput,
    Build,
    Field,
}

struct Fields {
    rig: Rig,
    a: Rc<RefCell<TextFieldState>>,
    b: Rc<RefCell<TextFieldState>>,
}

struct Hook(Claim, &'static str);

impl TextFieldHook for Hook {
    fn event(&mut self, _: usize, e: &Event, _: &mut TextFieldState) -> bool {
        matches!(self.0, Claim::Field)
            && matches!(e, Event::Text(TextEvent::Commit(t), _) if t == self.1)
    }
}

fn fields(claim: Claim, take: &'static str) -> Fields {
    let a = Rc::new(RefCell::new(TextFieldState::new()));
    a.borrow_mut().set_text("abc");
    a.borrow_mut().select(0, 0);
    let b = Rc::new(RefCell::new(TextFieldState::new()));
    let (first, second) = (a.clone(), b.clone());
    let mut focus = true;
    let takes = move |e: &Event| match e {
        Event::Text(TextEvent::Compose { text, .. } | TextEvent::Commit(text), _) => text == take,
        _ => false,
    };
    let intercept = move |cx: &mut ev_ui::EventCx, _, e: &Event| {
        if matches!(claim, Claim::PreInput) && takes(e) {
            cx.handled();
        }
    };
    let mut rig = Rig::new(
        move |ui| {
            if std::mem::take(&mut focus) {
                ui.focus(A);
            }
            for e in ui.events().filter(|e| takes(&e.event)) {
                assert!(!matches!(claim, Claim::PreInput));
                if matches!(claim, Claim::Build) {
                    e.consume();
                }
            }
            ui.text_field_with_hook(
                A,
                &mut first.borrow_mut(),
                "",
                &single_style(),
                &mut Hook(claim, take),
            );
            ui.text_field(B, &mut second.borrow_mut(), "", &single_style());
        },
        Box::new(intercept),
    );
    rig.send(common::events::resized(400.0, 300.0, 1.0));
    rig.settle();
    assert_eq!(rig.script.handler().focused_node_id(), Some(A));
    assert_eq!(a.borrow().selection(), (0, 0));
    Fields { rig, a, b }
}

fn selected_mark() -> Fields {
    let mut fields = fields(Claim::Build, "other");
    fields.rig.send(compose("鍵", (0, 1), Some((1, 2))));
    fields.rig.settle();
    assert_eq!(fields.a.borrow().selection(), (1, 4));
    fields
}

fn cross_focus(rig: &mut Rig, callback: Option<Event>) {
    rig.send(key_down(Key::Tab));
    if let Some(event) = callback {
        rig.send(event);
    }
    rig.send(key_down_with(Key::Tab, Modifiers::SHIFT));
}

#[test]
fn a_crossed_commit_cannot_change_an_earlier_delete() {
    for terminal in [None, Some(text_commit("か"))] {
        let Fields { mut rig, a, b } = selected_mark();
        rig.send(key_down(Key::Delete));
        cross_focus(&mut rig, terminal);
        rig.settle();
        assert_eq!(Two::text(&a), "ac");
        assert_eq!(Two::text(&b), "");
        assert_eq!(rig.script.window(rig.window).unwrap().composition_ends(), 1);
        rig.send(key_char('z', Modifiers::META));
        rig.settle();
        assert_eq!(Two::text(&a), "a鍵c");
        assert_eq!(a.borrow().selection(), (1, 4));
        rig.send(key_char('z', Modifiers::META));
        rig.settle();
        assert_eq!(Two::text(&a), "abc");
    }
}

#[test]
fn a_crossed_commit_cannot_change_an_earlier_cut() {
    for terminal in [None, Some(text_commit("か"))] {
        let Fields { mut rig, a, .. } = selected_mark();
        rig.send(key_char('x', Modifiers::META));
        cross_focus(&mut rig, terminal);
        rig.settle();
        assert_eq!(rig.script.host().clipboard.as_deref(), Some("鍵"));
        assert_eq!(Two::text(&a), "ac");
    }
}

#[test]
fn a_crossed_callback_retires_the_mark_at_its_own_position() {
    for callback in [
        cancel_compose(),
        text_commit("か"),
        commit_replacing("か", (1, 2)),
        compose("か", (1, 1), None),
        compose("か", (1, 1), Some((1, 2))),
    ] {
        for earlier in [true, false] {
            let Fields { mut rig, a, b } = selected_mark();
            if earlier {
                rig.send(key_down(Key::Delete));
            }
            cross_focus(&mut rig, Some(callback.clone()));
            if !earlier {
                rig.send(key_down(Key::Delete));
            }
            rig.settle();
            assert_eq!(
                Two::text(&a),
                if earlier { "ac" } else { "a鍵" },
                "{callback:?}"
            );
            assert_eq!(Two::text(&b), "");
            assert_eq!(a.borrow().composition(), None);
            assert!(
                !rig.app()
                    .events
                    .iter()
                    .any(|e| matches!(e, Event::Text(..)))
            );
        }
    }
}

#[test]
fn a_rolled_back_update_leaves_the_selection_until_the_crossing() {
    for replay in [false, true] {
        let Fields { mut rig, a, b } = selected_mark();
        if replay {
            let build = &mut rig.app().build;
            let mut original = std::mem::replace(build, Box::new(|_| {}));
            *build = Box::new(move |ui| ui.without_input_replaying_edits(&mut original));
        }
        rig.send(compose("か", (1, 1), None));
        rig.send(key_down(Key::Delete));
        cross_focus(&mut rig, Some(text_commit("花")));
        rig.send(text_commit("!"));
        rig.settle();
        assert_eq!(Two::text(&a), "a!c", "replay={replay}");
        assert_eq!(Two::text(&b), "");
    }
}

#[test]
fn a_crossing_can_end_a_mark_started_earlier_in_the_same_batch() {
    let Fields { mut rig, a, .. } = fields(Claim::Build, "other");
    rig.send(compose("鍵", (0, 1), Some((1, 2))));
    rig.send(compose("n", (1, 1), Some((0, 1))));
    cross_focus(&mut rig, Some(text_commit("な")));
    rig.send(text_commit("!"));
    rig.settle();
    assert_eq!(Two::text(&a), "a鍵!c");
    assert_eq!(a.borrow().composition(), None);
}

#[test]
fn only_a_pointer_after_the_crossing_moves_the_final_caret() {
    for earlier in [true, false] {
        let Fields { mut rig, a, .. } = selected_mark();
        let click = |rig: &mut Rig| {
            rig.send(pointer_down(5.0, 5.0));
            rig.send(pointer_up(5.0, 5.0));
        };
        if earlier {
            click(&mut rig);
        }
        cross_focus(&mut rig, Some(cancel_compose()));
        if !earlier {
            click(&mut rig);
        }
        rig.send(text_commit("!"));
        rig.settle();
        assert_eq!(Two::text(&a), if earlier { "a鍵!c" } else { "!a鍵c" });
    }
}

#[test]
fn an_evicted_terminal_still_precedes_the_first_retained_delete() {
    let Fields { mut rig, a, .. } = selected_mark();
    rig.send(text_commit("か"));
    for _ in 0..4095 {
        rig.send(Event::FilesLeft);
    }
    rig.send(key_down(Key::Delete));
    rig.settle();
    assert_eq!(Two::text(&a), "a鍵");
    assert_eq!(a.borrow().composition(), None);
}

#[test]
fn a_masked_state_moved_in_a_hook_cannot_lend_its_unpublished_mark() {
    let parked = selected_mark().a;
    parked.borrow_mut().set_secret(true);
    let Fields { mut rig, a, b } = fields(Claim::Build, "other");
    let second = b.clone();
    rig.app().build = Box::new(move |ui| {
        ui.text_field(A, &mut a.borrow_mut(), "", &single_style());
        ui.text_field_with_key(
            B,
            &mut second.borrow_mut(),
            "",
            &single_style(),
            1,
            |state| {
                std::mem::swap(state, &mut parked.borrow_mut());
                true
            },
        );
    });
    rig.send(key_down(Key::Tab));
    rig.send(key_down(Key::F(2)));
    rig.send(text_commit("!"));
    rig.settle();
    assert_eq!(Two::text(&b), "a鍵!c");
    let input = rig.script.window(rig.window).unwrap().text_input().unwrap();
    assert_eq!(input.text, "••••");
}

#[test]
fn changing_the_mask_finishes_a_mark_but_repeating_it_does_not() {
    let Fields { mut rig, a, .. } = selected_mark();
    a.borrow_mut().set_secret(false);
    assert_eq!(a.borrow().composition(), Some((1, 4)));
    assert_eq!(a.borrow().undo_steps(), 0);
    a.borrow_mut().set_secret(true);
    assert_eq!(a.borrow().composition(), None);
    assert_eq!(a.borrow().undo_steps(), 1);
    rig.send(text_commit("か"));
    rig.send(text_commit("!"));
    rig.settle();
    assert_eq!(Two::text(&a), "a鍵!c");
    for expected in ["a鍵c", "abc"] {
        rig.send(key_char('z', Modifiers::META));
        rig.settle();
        assert_eq!(Two::text(&a), expected);
    }
}

#[test]
fn changing_the_mask_without_new_input_ends_native_composition() {
    let Fields { mut rig, a, .. } = selected_mark();
    a.borrow_mut().set_secret(true);
    rig.send(Event::Visibility(true));
    rig.settle();
    let window = rig.script.window(rig.window).unwrap();
    assert_eq!(window.composition_ends(), 1);
    assert_eq!(window.marked_range(), None);
    assert_eq!(window.text_input().unwrap().text, "•••");
}

#[test]
fn a_hook_takes_plain_commits_but_the_field_handles_named_replacements() {
    struct TakePlain;
    impl TextFieldHook for TakePlain {
        fn event(&mut self, _: usize, event: &Event, _: &mut TextFieldState) -> bool {
            assert!(matches!(event, Event::Text(TextEvent::Commit(t), _) if t == "な"));
            true
        }
    }

    let Fields { mut rig, a, .. } = selected_mark();
    let first = a.clone();
    rig.app().build = Box::new(move |ui| {
        ui.text_field_with_hook(
            A,
            &mut first.borrow_mut(),
            "",
            &single_style(),
            &mut TakePlain,
        );
    });
    rig.send(commit_replacing("か", (1, 2)));
    rig.settle();
    assert_eq!(Two::text(&a), "aかc");
    assert_eq!(a.borrow().undo_steps(), 1);
    rig.send(compose("n", (1, 1), Some((1, 2))));
    rig.send(text_commit("な"));
    rig.settle();
    assert_eq!(Two::text(&a), "anc");
    assert_eq!(a.borrow().composition(), None);
}

#[test]
fn a_handled_opener_cannot_turn_its_commit_into_typing() {
    for tab in [false, true] {
        let Fields { mut rig, a, b } = fields(Claim::PreInput, "k");
        rig.send(compose("k", (1, 1), Some((1, 2))));
        assert!(!rig.wants_frame());
        if tab {
            rig.send(key_down(Key::Tab));
        }
        rig.send(text_commit("か"));
        rig.send(text_commit("!"));
        rig.settle();
        assert_eq!(Two::text(&a), if tab { "abc" } else { "!abc" });
        assert_eq!(Two::text(&b), if tab { "!" } else { "" });
        assert!(
            !rig.app()
                .events
                .iter()
                .any(|e| matches!(e, Event::Text(..)))
        );
    }
}

#[test]
fn consuming_a_named_opener_cannot_reuse_an_older_mark() {
    for claim in [Claim::Build, Claim::PreInput] {
        let Fields { mut rig, a, .. } = fields(claim, "n");
        rig.send(compose("k", (1, 1), Some((0, 1))));
        rig.settle();
        assert_eq!(Two::text(&a), "kbc");
        rig.send(compose("n", (1, 1), Some((1, 2))));
        rig.send(text_commit("な"));
        rig.settle();
        assert_eq!(Two::text(&a), "kbc", "{claim:?}");
        assert_eq!(a.borrow().composition(), None);
        assert_eq!(rig.script.window(rig.window).unwrap().marked_range(), None);
    }
}

fn check_terminal(claim: Claim) {
    let Fields { mut rig, a, .. } = fields(claim, "か");
    rig.send(compose("k", (1, 1), Some((1, 2))));
    rig.settle();
    assert_eq!(Two::text(&a), "akc");
    rig.send(text_commit("か"));
    if matches!(claim, Claim::PreInput) {
        assert!(!rig.wants_frame());
    }
    rig.send(text_commit("!"));
    rig.settle();
    assert_eq!(Two::text(&a), "ak!c", "{claim:?}");
    assert_eq!(a.borrow().composition(), None);
    assert_eq!(a.borrow().undo_steps(), 2);
    for expected in ["akc", "abc"] {
        rig.send(key_char('z', Modifiers::META));
        rig.settle();
        assert_eq!(Two::text(&a), expected);
    }
}

#[test]
fn pre_input_claims_the_terminal_only() {
    check_terminal(Claim::PreInput);
}

#[test]
fn build_claims_the_terminal_only() {
    check_terminal(Claim::Build);
}

#[test]
fn the_field_hook_claims_the_terminal_only() {
    check_terminal(Claim::Field);
}

#[test]
fn a_retired_native_commit_ends_the_mark_before_typing_or_a_frame() {
    for drain in ["typing", "frame", "flush"] {
        let Fields { mut rig, a, .. } = fields(Claim::Build, "other");
        rig.send(compose("k", (1, 1), Some((1, 2))));
        rig.settle();
        rig.script.retire_composition(rig.window);
        assert!(rig.wants_frame());
        if drain == "frame" {
            assert!(rig.frame());
        } else if drain == "flush" {
            let (driver, host) = rig.script.split_mut();
            driver.flush_pending_input(host);
        }
        if drain != "typing" {
            assert_eq!(a.borrow().composition(), None, "{drain}");
        }
        rig.send(text_commit("!"));
        rig.settle();
        assert_eq!(Two::text(&a), "ak!c", "{drain}");
        assert_eq!(a.borrow().undo_steps(), 2);
        for expected in ["akc", "abc"] {
            rig.send(key_char('z', Modifiers::META));
            rig.settle();
            assert_eq!(Two::text(&a), expected);
        }
    }
}

#[test]
fn a_retired_native_commit_ends_only_the_mark_at_its_queue_position() {
    struct Observe;
    impl TextFieldHook for Observe {
        fn event(&mut self, at: usize, e: &Event, state: &mut TextFieldState) -> bool {
            if !matches!(e, Event::Key(_)) {
                return false;
            }
            assert_eq!(state.composition(), (at == 0).then_some((1, 2)));
            true
        }
    }

    let Fields { mut rig, a, .. } = fields(Claim::Build, "other");
    rig.send(compose("k", (1, 1), Some((1, 2))));
    rig.settle();
    let first = a.clone();
    rig.app().build = Box::new(move |ui| {
        ui.text_field_with_hook(
            A,
            &mut first.borrow_mut(),
            "",
            &single_style(),
            &mut Observe,
        );
    });
    rig.send(key_down(Key::Right));
    rig.script.retire_composition(rig.window);
    rig.send(key_down(Key::Left));
    rig.send(compose("n", (1, 1), None));
    rig.settle();
    assert_eq!(Two::text(&a), "aknc");
    assert_eq!(a.borrow().composition(), Some((2, 3)));
    rig.send(text_commit("な"));
    rig.settle();
    assert_eq!(Two::text(&a), "akなc");
}

#[test]
fn flushing_a_claimed_terminal_finalizes_the_published_mark() {
    for native in [true, false] {
        let Fields { mut rig, a, .. } = fields(Claim::PreInput, "other");
        rig.send(compose("k", (1, 1), Some((1, 2))));
        rig.settle();
        if native {
            rig.script.retire_composition(rig.window);
        }
        rig.send(text_commit("other"));
        assert_eq!(rig.wants_frame(), native);
        let (driver, host) = rig.script.split_mut();
        driver.flush_pending_input(host);
        assert_eq!(a.borrow().composition(), None, "native={native}");
        assert_eq!(a.borrow().undo_steps(), 1);
        assert_eq!(rig.script.window(rig.window).unwrap().marked_range(), None);
        rig.send(text_commit("!"));
        rig.settle();
        assert_eq!(Two::text(&a), "ak!c");
    }
}

#[test]
fn flushing_intercepted_typing_without_a_mark_stays_idle() {
    let Fields { mut rig, .. } = fields(Claim::PreInput, "other");
    rig.app().build = Box::new(|_| panic!("no field input to drain"));
    rig.send(text_commit("other"));
    let (driver, host) = rig.script.split_mut();
    driver.flush_pending_input(host);
    assert!(!rig.wants_frame());
}

#[test]
fn an_intercepted_terminal_precedes_the_next_pointer_selection() {
    for native in [true, false] {
        for frame in [false, true] {
            let claim = if native {
                Claim::Build
            } else {
                Claim::PreInput
            };
            let Fields { mut rig, a, .. } = fields(claim, "other");
            rig.send(compose("k", (1, 1), Some((1, 2))));
            rig.settle();
            if native {
                rig.script.retire_composition(rig.window);
            } else {
                rig.send(text_commit("other"));
            }
            rig.send(pointer_down(5.0, 5.0));
            rig.send(pointer_up(5.0, 5.0));
            if frame {
                assert!(rig.frame());
                assert_eq!(a.borrow().selection(), (0, 0));
            }
            rig.send(text_commit("!"));
            rig.settle();
            assert_eq!(Two::text(&a), "!akc", "native={native} frame={frame}");
            assert_eq!(a.borrow().composition(), None);
        }
    }
}

#[test]
fn a_key_before_a_handled_commit_still_sees_the_live_mark() {
    let Fields { mut rig, a, .. } = fields(Claim::PreInput, "か");
    rig.send(compose("k", (1, 1), Some((1, 2))));
    rig.settle();
    let first = a.clone();
    rig.app().build = Box::new(move |ui| {
        ui.text_field_with_key(
            A,
            &mut first.borrow_mut(),
            "",
            &single_style(),
            0,
            |state| {
                assert_eq!(state.composition(), Some((1, 2)));
                true
            },
        );
    });
    rig.send(key_down(Key::Right));
    rig.send(text_commit("か"));
    rig.send(text_commit("!"));
    rig.settle();
    assert_eq!(Two::text(&a), "ak!c");
}

#[test]
fn an_intervening_claim_only_ends_its_own_mark() {
    for claim in [Claim::PreInput, Claim::Build, Claim::Field] {
        let Fields { mut rig, a, .. } = fields(claim, "か");
        rig.send(compose("k", (1, 1), Some((1, 2))));
        rig.send(text_commit("か"));
        rig.send(compose("n", (1, 1), None));
        rig.settle();
        assert_eq!(Two::text(&a), "aknc", "{claim:?}");
        assert_eq!(a.borrow().composition(), Some((2, 3)));
        assert_eq!(rig.script.window(rig.window).unwrap().composition_ends(), 0);
        rig.send(text_commit("な"));
        rig.settle();
        assert_eq!(Two::text(&a), "akなc");
    }
}

#[test]
fn replay_still_observes_a_consumed_opener() {
    let Fields { mut rig, a, .. } = fields(Claim::Build, "n");
    rig.send(compose("k", (1, 1), Some((0, 1))));
    rig.settle();
    let first = a.clone();
    rig.app().build = Box::new(move |ui| {
        for event in ui.events() {
            if matches!(event.event, Event::Text(TextEvent::Compose { .. }, _)) {
                event.consume();
            }
        }
        ui.without_input_replaying_edits(|ui| {
            assert!(ui.events().next().is_none());
            ui.text_field(A, &mut first.borrow_mut(), "", &single_style());
        });
    });
    rig.send(compose("n", (1, 1), Some((1, 2))));
    rig.send(text_commit("な"));
    rig.send(text_commit("!"));
    rig.settle();
    assert_eq!(Two::text(&a), "k!bc");
}

#[test]
fn an_eviction_cannot_forget_a_claim_between_callbacks() {
    let Fields { mut rig, a, .. } = fields(Claim::PreInput, "n");
    rig.send(compose("n", (1, 1), Some((1, 2))));
    rig.send(key_down(Key::Right));
    for _ in 0..4095 {
        rig.send(Event::FilesLeft);
    }
    rig.send(text_commit("な"));
    rig.send(text_commit("?"));
    rig.settle();
    assert_eq!(Two::text(&a), "?abc");
}

#[test]
fn a_trailing_claim_retires_the_mark_on_the_next_requested_frame() {
    for take in ["n", "か"] {
        let Fields { mut rig, a, .. } = fields(Claim::PreInput, take);
        rig.send(compose("k", (1, 1), Some((1, 2))));
        rig.settle();
        if take == "n" {
            rig.send(compose(take, (1, 1), None));
        } else {
            rig.send(text_commit(take));
        }
        assert!(!rig.wants_frame());
        rig.send(Event::Visibility(true));
        rig.settle();
        let window = rig.script.window(rig.window).unwrap();
        assert_eq!(window.composition_ends(), 1);
        assert_eq!(window.marked_range(), None);
        assert_eq!(a.borrow().composition(), None);
        rig.send(text_commit("!"));
        rig.settle();
        assert_eq!(Two::text(&a), "ak!c");
    }
}

#[test]
fn replay_skipping_a_shortcut_preserves_the_claim_before_it() {
    let Fields { mut rig, a, .. } = fields(Claim::PreInput, "か");
    rig.send(compose("k", (1, 1), Some((1, 2))));
    rig.settle();
    let first = a.clone();
    rig.app().build = Box::new(move |ui| {
        ui.without_input_replaying_edits(|ui| {
            ui.text_field(A, &mut first.borrow_mut(), "", &single_style());
        });
    });
    rig.send(text_commit("か"));
    rig.send(key_char('f', Modifiers::META));
    rig.send(text_commit("!"));
    rig.settle();
    assert_eq!(Two::text(&a), "ak!c");
}

#[test]
fn hiding_a_consumed_terminal_cannot_leave_the_old_mark_live() {
    let Fields { mut rig, a, .. } = fields(Claim::Build, "か");
    rig.send(compose("k", (1, 1), Some((1, 2))));
    rig.settle();
    let first = a.clone();
    rig.app().build = Box::new(move |ui| {
        let show = |ui: &mut Ui| {
            ui.text_field(A, &mut first.borrow_mut(), "", &single_style());
        };
        let taken = ui.events().any(|event| {
            if matches!(&event.event, Event::Text(TextEvent::Commit(t), _) if t == "か") {
                event.consume();
                true
            } else {
                false
            }
        });
        if taken {
            ui.without_input(show);
        } else {
            show(ui);
        }
    });
    rig.send(text_commit("か"));
    rig.settle();
    assert_eq!(a.borrow().composition(), None);
    rig.send(text_commit("!"));
    rig.settle();
    assert_eq!(Two::text(&a), "ak!c");
}

#[test]
fn a_later_scope_cannot_claim_an_edit_already_applied_by_the_field() {
    let Fields { mut rig, a, .. } = fields(Claim::Build, "other");
    let first = a.clone();
    rig.app().build = Box::new(move |ui| {
        ui.text_field(A, &mut first.borrow_mut(), "", &single_style());
        ui.without_input(|_| {});
    });
    rig.send(compose("k", (1, 1), Some((1, 2))));
    rig.settle();
    rig.send(text_commit("か"));
    rig.settle();
    assert_eq!(Two::text(&a), "aかc");
    assert_eq!(rig.script.window(rig.window).unwrap().composition_ends(), 0);
}
