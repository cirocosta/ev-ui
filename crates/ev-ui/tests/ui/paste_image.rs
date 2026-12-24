//! A copied image reaches the widget that asked for it, once, only while
//! that widget has the keyboard, and only when the clipboard has no text.

use crate::common;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use common::Rig;
use common::events::{key_char, key_down, key_up, pointer_down, pointer_move, pointer_up, scroll};
use common::field::{FIELD, style};
use ev_host::{Event, Key, Modifiers};
use ev_ui::{Id, Sizing, Style, TextFieldState, Ui};

type Seen = Rc<RefCell<Vec<ev_host::ClipboardImage>>>;

/// A window with a text field that takes pasted images and notes them.
fn rig(seen: &Seen) -> Rig {
    let seen = Rc::clone(seen);
    let mut state = TextFieldState::default();
    Rig::new(300.0, 100.0, 1.0, move |ui: &mut Ui| {
        ui.text_field(FIELD, &mut state, "", &style());
        ui.accept_pasted_image(FIELD);
        while let Some(image) = ui.take_pasted_image() {
            seen.borrow_mut().push(image);
        }
    })
}

fn images(seen: &Seen) -> Vec<Vec<u8>> {
    seen.borrow()
        .iter()
        .map(ev_host::ClipboardImage::to_vec)
        .collect()
}

fn focus(rig: &mut Rig) {
    rig.send(pointer_down(20.0, 10.0));
    rig.send(pointer_up(20.0, 10.0));
    rig.settle();
}

fn paste(rig: &mut Rig, byte: u8) {
    rig.script.host_mut().clipboard = None;
    rig.script.host_mut().clipboard_image = Some(vec![byte]);
    rig.send(key_char('v', Modifiers::META));
}

#[test]
fn text_after_an_image_in_one_frame_keeps_both() {
    let seen = Seen::default();
    let mut rig = rig(&seen);
    focus(&mut rig);
    paste(&mut rig, 1);
    rig.script.host_mut().clipboard = Some("words".into());
    rig.send(key_char('v', Modifiers::META));
    assert_eq!(rig.script.host().clipboard_image_reads, 1);
    assert!(rig.frame());
    let window = rig.script.window(rig.window).unwrap();
    assert_eq!(window.text_input().unwrap().text, "words");
    assert_eq!(images(&seen), [vec![1]]);
}

#[test]
fn a_copy_or_cut_supplies_later_pastes_but_preserves_earlier_images() {
    for (key, expected) in [('c', "abcabcabc"), ('x', "abcabc")] {
        let seen = Seen::default();
        let sink = seen.clone();
        let mut state = TextFieldState::default();
        state.set_text("abc");
        state.select(0, 3);
        let mut rig = Rig::new(300.0, 100.0, 1.0, move |ui| {
            ui.focus(FIELD);
            ui.accept_pasted_image(FIELD);
            ui.text_field(FIELD, &mut state, "", &style());
            sink.borrow_mut().extend(ui.drain_pasted_images_for(FIELD));
        });
        paste(&mut rig, 1);
        rig.send(key_char(key, Modifiers::META));
        rig.send(key_down(Key::Right));
        paste(&mut rig, 2);
        paste(&mut rig, 3);
        assert!(rig.frame());
        let window = rig.script.window(rig.window).unwrap();
        assert_eq!(window.text_input().unwrap().text, expected);
        assert_eq!(rig.script.host().clipboard_image_reads, 3);
        assert_eq!(images(&seen), [vec![1]]);
    }
}

#[test]
fn the_app_and_field_hook_can_claim_individual_pastes() {
    let seen = Seen::default();
    let sink = seen.clone();
    let mut state = TextFieldState::default();
    let mut rig = Rig::new(300.0, 100.0, 1.0, move |ui| {
        ui.focus(FIELD);
        ui.accept_pasted_image(FIELD);
        if let Some(key) = ui
            .events()
            .next()
            .filter(|e| matches!(e.event, Event::Key(_)))
        {
            key.consume();
        }
        ui.text_field_with_key(FIELD, &mut state, "", &style(), 2, |_| true);
        sink.borrow_mut().extend(ui.drain_pasted_images_for(FIELD));
    });
    for i in 1..=4 {
        paste(&mut rig, i);
    }
    assert!(rig.frame());
    assert_eq!(images(&seen), [vec![2], vec![4]]);
}

#[test]
fn a_custom_widget_drains_only_unclaimed_images_after_declaration() {
    let seen = Seen::default();
    let sink = seen.clone();
    let mut rig = Rig::new(300.0, 100.0, 1.0, move |ui| {
        ui.focus(FIELD);
        ui.accept_pasted_image(FIELD);
        if let Some(key) = ui
            .events()
            .find(|event| matches!(event.event, Event::Key(_)))
        {
            key.consume();
        }
        assert!(ui.take_pasted_image_for(FIELD).is_none());
        ui.reserve(FIELD, ev_ui::Role::List, Sizing::GROW, Sizing::GROW);
        sink.borrow_mut().extend(ui.drain_pasted_images_for(FIELD));
        assert!(ui.take_pasted_image_for(FIELD).is_none());
    });
    paste(&mut rig, 1);
    paste(&mut rig, 2);
    assert!(rig.frame());
    assert_eq!(images(&seen), [vec![2]]);
    rig.send(Event::Visibility(true));
    assert!(rig.frame());
    assert_eq!(images(&seen), [vec![2]]);
}

const OTHER: Id = Id::new("other");

fn forward_after_first(seen: &Seen, to: Id) -> common::pre_input::Rig {
    let sink = seen.clone();
    let mut state = TextFieldState::default();
    let mut other = TextFieldState::default();
    let mut first = true;
    common::pre_input::Rig::new(
        move |ui| {
            ui.focus(FIELD);
            ui.text_field(FIELD, &mut state, "", &style());
            ui.text_field(OTHER, &mut other, "", &style());
            ui.accept_pasted_image(FIELD);
            ui.accept_pasted_image(OTHER);
            assert!(ui.take_pasted_image_for(OTHER).is_none());
            sink.borrow_mut().extend(ui.drain_pasted_images_for(FIELD));
        },
        Box::new(move |cx, _, event| {
            if matches!(event, Event::Key(_)) && !std::mem::take(&mut first) {
                cx.forward_field_input(to);
            }
        }),
    )
}

#[test]
fn forwarded_images_require_the_original_keyboard_owner() {
    for (to, expected) in [(OTHER, vec![vec![1]]), (FIELD, vec![vec![1], vec![2]])] {
        let seen = Seen::default();
        let mut rig = forward_after_first(&seen, to);
        rig.script.host_mut().clipboard_image = Some(vec![1]);
        rig.send(key_char('v', Modifiers::META));
        assert_eq!(rig.script.host().clipboard_image_reads, 1);
        rig.script.host_mut().clipboard_image = Some(vec![2]);
        rig.send(key_char('v', Modifiers::META));
        assert_eq!(
            rig.script.host().clipboard_image_reads,
            1 + u32::from(to == FIELD)
        );
        assert!(rig.frame());
        assert_eq!(images(&seen), expected);
        rig.send(Event::Visibility(true));
        assert!(rig.frame());
        assert_eq!(images(&seen), expected);
    }
}

#[test]
fn first_registration_cannot_authorize_an_earlier_forwarded_paste() {
    let register = Rc::new(Cell::new(false));
    let enabled = register.clone();
    let mut state = TextFieldState::default();
    let mut rig = common::pre_input::Rig::new(
        move |ui| {
            ui.focus(FIELD);
            ui.text_field(FIELD, &mut state, "", &style());
            if enabled.get() {
                ui.accept_pasted_image(FIELD);
            }
            assert!(ui.take_pasted_image_for(FIELD).is_none());
        },
        Box::new(|cx, target, event| {
            if matches!(event, Event::Key(_)) {
                assert_eq!(target, Some(FIELD));
                cx.forward_field_input(FIELD);
            }
        }),
    );
    rig.script.host_mut().clipboard_image = Some(vec![1]);
    rig.send(key_char('v', Modifiers::META));
    register.set(true);
    assert!(rig.frame());
    assert_eq!(rig.script.host().clipboard_image_reads, 0);
}

#[test]
fn forwarding_text_to_a_field_does_not_clear_an_earlier_image() {
    let seen = Seen::default();
    let mut rig = forward_after_first(&seen, FIELD);
    rig.script.host_mut().clipboard_image = Some(vec![1]);
    rig.send(key_char('v', Modifiers::META));
    rig.script.host_mut().clipboard = Some("next".into());
    rig.send(key_char('v', Modifiers::META));
    assert!(rig.frame());
    let window = rig.script.window(rig.window).unwrap();
    assert_eq!(window.text_input().unwrap().text, "next");
    assert_eq!(images(&seen), [vec![1]]);
}

#[test]
fn two_images_in_one_frame_arrive_in_order_once() {
    let seen = Seen::default();
    let mut rig = rig(&seen);
    focus(&mut rig);
    paste(&mut rig, 1);
    paste(&mut rig, 2);
    assert_eq!(rig.script.host().clipboard_image_reads, 2);
    assert!(rig.frame());
    assert_eq!(images(&seen), [vec![1], vec![2]]);
    rig.send(key_char('a', Modifiers::NONE));
    assert!(rig.frame());
    assert_eq!(seen.borrow().len(), 2);
}

#[test]
fn stopping_a_drain_early_leaves_the_rest_for_this_build() {
    let seen = Seen::default();
    let sink = seen.clone();
    let mut state = TextFieldState::default();
    let mut rig = Rig::new(300.0, 100.0, 1.0, move |ui| {
        ui.text_field(FIELD, &mut state, "", &style());
        ui.accept_pasted_image(FIELD);
        let mut sink = sink.borrow_mut();
        sink.extend(ui.drain_pasted_images_for(FIELD).take(1));
        sink.extend(ui.take_pasted_image_for(FIELD));
        sink.extend(ui.drain_pasted_images_for(FIELD));
        assert!(ui.take_pasted_image().is_none());
    });
    focus(&mut rig);
    for i in 1..=4 {
        paste(&mut rig, i);
    }
    assert!(rig.frame());
    assert_eq!(images(&seen), [vec![1], vec![2], vec![3], vec![4]]);
}

#[test]
fn a_pasted_image_is_taken_once_and_not_kept_for_later_frames() {
    let seen: Seen = Rc::default();
    let mut rig = rig(&seen);
    focus(&mut rig);
    assert_eq!(images(&seen).len(), 0, "nothing was pasted yet");
    rig.script.host_mut().clipboard_image = Some(vec![9, 8, 7]);
    rig.send(key_char('v', Modifiers::META));
    rig.settle();
    assert_eq!(images(&seen), vec![vec![9, 8, 7]]);
    // another frame, with no paste: the image is gone
    rig.send(key_char('a', Modifiers::NONE));
    rig.settle();
    assert_eq!(images(&seen).len(), 1);
}

#[test]
fn an_evicted_paste_does_not_leave_an_image_for_an_unrelated_event() {
    let seen: Seen = Rc::default();
    let mut rig = rig(&seen);
    focus(&mut rig);
    rig.script.host_mut().clipboard_image = Some(vec![1]);
    rig.send(key_char('v', Modifiers::META));
    for _ in 0..4096 {
        rig.send(key_up(Key::Escape));
    }
    rig.settle();
    assert_eq!(rig.script.host().clipboard_image_reads, 1);
    assert!(seen.borrow().is_empty());
}

#[test]
fn a_full_window_skips_new_images_until_eviction_frees_a_slot() {
    let seen = Seen::default();
    let mut rig = rig(&seen);
    focus(&mut rig);
    for i in 1..=17 {
        paste(&mut rig, i);
    }
    assert_eq!(rig.script.host().clipboard_image_reads, 16);
    for _ in 17..4096 {
        rig.send(key_up(Key::Escape));
    }
    paste(&mut rig, 18);
    assert!(rig.frame());
    let kept = (2..=16).chain([18]).map(|i| vec![i]).collect::<Vec<_>>();
    assert_eq!(images(&seen), kept);
}

#[test]
fn a_gap_in_wheel_history_keeps_the_right_paste_samples_after_eviction() {
    let verify = Rc::new(Cell::new(false));
    let check = verify.clone();
    let mut state = TextFieldState::default();
    let mut rig = Rig::new(300.0, 100.0, 1.0, move |ui| {
        ui.text_field(FIELD, &mut state, "", &style());
        ui.accept_pasted_image(FIELD);
        let size = Style::column().size(Sizing::Fixed(100.0), Sizing::Fixed(50.0));
        ui.scroll(Id::new("list"), &size, |_| {});
        if check.replace(false) {
            assert_eq!(ui.events().next().unwrap().order, 1);
            assert_eq!(ui.events().nth(1).unwrap().order, 3);
            assert_eq!(ui.clipboard_sample_at(3), None);
            assert_eq!(ui.clipboard_sample_at(4), Some("words"));
            assert_eq!(ui.clipboard_sample_at(4096), None);
            assert_eq!(state.text(), "words");
            let kept: Vec<_> = ui
                .drain_pasted_images_for(FIELD)
                .map(|i| i.to_vec())
                .collect();
            assert_eq!(kept, [vec![2], vec![3]]);
        }
    });
    focus(&mut rig);
    rig.send(pointer_move(50.0, 45.0));
    rig.send(Event::Visibility(true));
    rig.settle();
    verify.set(true);
    paste(&mut rig, 1);
    rig.send(key_up(Key::Escape));
    rig.send(scroll(50.0, 45.0, 0.0, 1.0));
    paste(&mut rig, 2);
    rig.script.host_mut().clipboard = Some("words".into());
    rig.send(key_char('v', Modifiers::META));
    for _ in 5..4096 {
        rig.send(key_up(Key::Escape));
    }
    paste(&mut rig, 3);
    rig.send(key_up(Key::Escape));
    assert!(rig.frame());
    assert!(!verify.get());
}

#[test]
fn text_on_the_clipboard_wins_over_an_image() {
    let seen: Seen = Rc::default();
    let mut rig = rig(&seen);
    focus(&mut rig);
    rig.script.host_mut().clipboard_image = Some(vec![1]);
    rig.script.host_mut().clipboard = Some("words".into());
    rig.send(key_char('v', Modifiers::META));
    rig.settle();
    assert_eq!(images(&seen).len(), 0);
    assert_eq!(rig.script.host().clipboard_image_reads, 0, "never read");
}

#[test]
fn the_image_is_not_read_while_the_widget_has_no_keyboard() {
    let seen: Seen = Rc::default();
    let mut rig = rig(&seen);
    rig.settle();
    rig.script.host_mut().clipboard_image = Some(vec![5]);
    rig.send(key_char('v', Modifiers::META));
    rig.settle();
    assert_eq!(images(&seen).len(), 0);
    assert_eq!(rig.script.host().clipboard_image_reads, 0);
}

/// Two fields side by side, each taking pasted images into its own list;
/// `right_registers` says whether the right one still takes images.
fn two_fields(left: &Seen, right: &Seen, right_registers: Rc<std::cell::Cell<bool>>) -> Rig {
    let (left, right) = (Rc::clone(left), Rc::clone(right));
    let (mut a, mut b) = (TextFieldState::default(), TextFieldState::default());
    let style = style();
    let half = ev_ui::Style::column().size(ev_ui::Sizing::Fixed(140.0), ev_ui::Sizing::FIT);
    Rig::new(300.0, 100.0, 1.0, move |ui: &mut Ui| {
        let row = ev_ui::Style::row().size(ev_ui::Sizing::GROW, ev_ui::Sizing::FIT);
        ui.container(ev_ui::Id::new("row"), &row, |ui| {
            for (id, state, seen, registers) in [
                (ev_ui::Id::new("left"), &mut a, &left, true),
                (
                    ev_ui::Id::new("right"),
                    &mut b,
                    &right,
                    right_registers.get(),
                ),
            ] {
                let mut field = id;
                ui.container(id.with(1), &half, |ui| {
                    ui.text_field(id, state, "", &style);
                    field = ui.scoped(id);
                });
                if registers {
                    ui.accept_pasted_image(field);
                }
                seen.borrow_mut().extend(ui.drain_pasted_images_for(field));
            }
        });
    })
}

#[test]
fn each_of_two_fields_takes_the_image_while_it_has_the_keyboard() {
    let (left, right): (Seen, Seen) = (Rc::default(), Rc::default());
    let registers = Rc::new(std::cell::Cell::new(true));
    let mut rig = two_fields(&left, &right, Rc::clone(&registers));
    rig.settle();
    for (x, name) in [(20.0, "left"), (170.0, "right")] {
        rig.send(pointer_down(x, 10.0));
        rig.send(pointer_up(x, 10.0));
        rig.settle();
        rig.script.host_mut().clipboard_image = Some(vec![7]);
        rig.send(key_char('v', Modifiers::META));
        rig.settle();
        let (l, r) = (images(&left).len(), images(&right).len());
        match name {
            "left" => assert_eq!((l, r), (1, 0), "the left field took it"),
            _ => assert_eq!((l, r), (1, 1), "the right field took it"),
        }
    }
    // a focused field that stops taking images gets none, and no one
    // else takes the one it would have had
    registers.set(false);
    rig.settle();
    rig.script.host_mut().clipboard_image = Some(vec![8]);
    rig.send(key_char('v', Modifiers::META));
    rig.settle();
    assert_eq!((images(&left).len(), images(&right).len()), (1, 1));
}

#[test]
fn changing_focus_neither_retargets_nor_keeps_a_paste_for_later() {
    let (left, right) = (Seen::default(), Seen::default());
    let registers = Rc::new(Cell::new(true));
    let mut rig = two_fields(&left, &right, registers.clone());
    focus(&mut rig);
    paste(&mut rig, 1);
    rig.send(pointer_down(170.0, 10.0));
    rig.send(pointer_up(170.0, 10.0));
    paste(&mut rig, 2);
    assert!(rig.frame());
    assert!(left.borrow().is_empty());
    assert_eq!(images(&right), [vec![2]]);

    // registered on arrival, removed before the build, then restored.
    paste(&mut rig, 3);
    assert_eq!(rig.script.host().clipboard_image_reads, 3);
    registers.set(false);
    assert!(rig.frame());
    registers.set(true);
    rig.send(Event::Visibility(true));
    rig.settle();
    focus(&mut rig);
    assert!(left.borrow().is_empty());
    assert_eq!(images(&right), [vec![2]]);
}

#[test]
fn replay_checks_each_image_even_after_blur_and_a_consumed_last_paste() {
    let seen = Seen::default();
    let sink = seen.clone();
    let mut state = TextFieldState::default();
    let mut rig = Rig::new(300.0, 100.0, 1.0, move |ui| {
        let mut declare = |ui: &mut Ui| {
            ui.text_field(FIELD, &mut state, "", &style());
            ui.accept_pasted_image(FIELD);
            sink.borrow_mut().extend(ui.drain_pasted_images_for(FIELD));
        };
        if ui.events().any(|e| matches!(e.event, Event::Key(_))) {
            assert_ne!(ui.focused(), Some(FIELD));
            ui.events().nth(1).unwrap().consume();
            ui.events().nth(3).unwrap().consume();
            ui.without_input_replaying_edits(declare);
        } else {
            declare(ui);
        }
    });
    focus(&mut rig);
    for i in 1..=4 {
        paste(&mut rig, i);
    }
    rig.send(pointer_down(20.0, 75.0));
    rig.send(pointer_up(20.0, 75.0));
    assert!(rig.frame());
    assert_eq!(rig.script.host().clipboard_image_reads, 4);
    assert_eq!(images(&seen), [vec![1], vec![3]]);
}

#[test]
fn suppressed_pastes_cannot_escape_the_scope_or_survive_the_frame() {
    let mut state = TextFieldState::default();
    let mut rig = Rig::new(300.0, 100.0, 1.0, move |ui| {
        if ui.events().any(|e| matches!(e.event, Event::Key(_))) {
            ui.without_input(|ui| {
                ui.accept_pasted_image(FIELD);
                assert!(ui.take_pasted_image_for(FIELD).is_none());
            });
        }
        ui.text_field(FIELD, &mut state, "", &style());
        ui.accept_pasted_image(FIELD);
        assert!(ui.take_pasted_image_for(FIELD).is_none());
    });
    focus(&mut rig);
    paste(&mut rig, 1);
    paste(&mut rig, 2);
    assert!(rig.frame());
    rig.send(Event::Visibility(true));
    assert!(rig.frame());
    assert_eq!(rig.script.host().clipboard_image_reads, 2);
}

#[test]
fn an_image_paste_blocks_only_later_empty_field_copy_fallbacks() {
    use ev_ui::TextFieldHook;

    struct CopyFeed;
    impl TextFieldHook for CopyFeed {
        fn event(&mut self, _: usize, _: &Event, _: &mut TextFieldState) -> bool {
            false
        }

        fn copy_when_empty(&mut self, _: usize) -> Option<String> {
            Some("feed".into())
        }
    }

    for (copy_first, image_present, unregister) in [
        (false, true, false),
        (true, true, false),
        (false, false, false),
        (false, true, true),
    ] {
        let seen = Seen::default();
        let sink = seen.clone();
        let mut state = TextFieldState::default();
        let mut hook = CopyFeed;
        let registers = Rc::new(Cell::new(true));
        let register = registers.clone();
        let mut rig = Rig::new(300.0, 100.0, 1.0, move |ui| {
            ui.focus(FIELD);
            if register.get() {
                ui.accept_pasted_image(FIELD);
            }
            ui.text_field_with_hook(FIELD, &mut state, "", &style(), &mut hook);
            sink.borrow_mut().extend(ui.drain_pasted_images_for(FIELD));
        });
        if copy_first {
            rig.send(key_char('c', Modifiers::META));
            paste(&mut rig, 1);
        } else {
            if image_present {
                paste(&mut rig, 1);
            } else {
                rig.script.host_mut().clipboard = None;
                rig.script.host_mut().clipboard_image = None;
                rig.send(key_char('v', Modifiers::META));
            }
            rig.send(key_char('c', Modifiers::META));
        }
        if unregister {
            // Receipt was sampled while registered, but this declaration
            // no longer accepts it.
            assert_eq!(rig.script.host().clipboard_image_reads, 1);
            registers.set(false);
        }
        assert!(rig.frame());
        if copy_first {
            // The earlier copy supplies the later paste, superseding the
            // image sample, just as an ordinary field selection would.
            assert_eq!(rig.script.host().clipboard.as_deref(), Some("feed"));
            assert_eq!(
                rig.script
                    .window(rig.window)
                    .unwrap()
                    .text_input()
                    .unwrap()
                    .text,
                "feed"
            );
            assert_eq!(images(&seen), [] as [Vec<u8>; 0]);
        } else if image_present && !unregister {
            assert_eq!(rig.script.host().clipboard, None);
            assert_eq!(images(&seen), [vec![1]]);
        } else {
            assert_eq!(rig.script.host().clipboard.as_deref(), Some("feed"));
            assert_eq!(images(&seen), [] as [Vec<u8>; 0]);
        }
    }
}

#[test]
fn a_forwarded_image_that_loses_focus_does_not_block_copy_fallback() {
    use common::field::BUTTON;
    use ev_ui::TextFieldHook;

    struct CopyFeed;
    impl TextFieldHook for CopyFeed {
        fn event(&mut self, _: usize, _: &Event, _: &mut TextFieldState) -> bool {
            false
        }
        fn copy_when_empty(&mut self, _: usize) -> Option<String> {
            Some("feed".into())
        }
    }

    let seen = Seen::default();
    let sink = seen.clone();
    let mut state = TextFieldState::default();
    let mut hook = CopyFeed;
    let mut rig = common::pre_input::Rig::new(
        move |ui| {
            ui.focus(FIELD);
            ui.accept_pasted_image(FIELD);
            ui.text_field_with_hook(FIELD, &mut state, "", &style(), &mut hook);
            sink.borrow_mut().extend(ui.drain_pasted_images_for(FIELD));
            ui.clickable(
                BUTTON,
                ev_ui::Role::Button,
                "elsewhere",
                &Style::row().size(Sizing::Fixed(80.0), Sizing::Fixed(30.0)),
                |_, _| {},
            );
        },
        Box::new(|cx, target, event| {
            if target == Some(FIELD) && matches!(event, Event::Key(_)) {
                cx.forward_field_input(FIELD);
            }
        }),
    );
    let rect = rig.script.handler().geometry().rect(BUTTON).unwrap();
    rig.script.host_mut().clipboard_image = Some(vec![1]);
    rig.send(key_char('v', Modifiers::META));
    rig.send(key_char('c', Modifiers::META));
    rig.send(pointer_down(rect.x + 5.0, rect.y + 5.0));
    rig.send(pointer_up(rect.x + 5.0, rect.y + 5.0));
    assert!(rig.frame());
    assert_eq!(rig.script.host().clipboard.as_deref(), Some("feed"));
    assert_eq!(images(&seen), [] as [Vec<u8>; 0]);
}
