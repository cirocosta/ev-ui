//! A copied image reaches the widget that asked for it, once, only while
//! that widget has the keyboard, and only when the clipboard has no text.

use crate::common;

use std::cell::RefCell;
use std::rc::Rc;

use common::Rig;
use common::events::{key_char, key_up, pointer_down, pointer_up};
use common::field::{FIELD, style};
use ev_host::Modifiers;
use ev_ui::{TextFieldState, Ui};

type Seen = Rc<RefCell<Vec<ev_host::ClipboardImage>>>;

/// A window with a text field that takes pasted images and notes them.
fn rig(seen: &Seen) -> Rig {
    let seen = Rc::clone(seen);
    let mut state = TextFieldState::default();
    Rig::new(300.0, 100.0, 1.0, move |ui: &mut Ui| {
        ui.text_field(FIELD, &mut state, "", &style());
        ui.accept_pasted_image(FIELD);
        if let Some(image) = ui.take_pasted_image() {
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
        rig.send(key_up(ev_host::Key::Escape));
    }
    rig.settle();
    assert_eq!(rig.script.host().clipboard_image_reads, 1);
    assert!(seen.borrow().is_empty());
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
                if let Some(image) = ui.take_pasted_image_for(field) {
                    seen.borrow_mut().push(image);
                }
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
