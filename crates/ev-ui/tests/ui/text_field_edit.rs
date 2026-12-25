//! Clipboard round trips through the host, and undo and redo with a
//! controlled clock.

// tests build their fixtures with plain arithmetic and formatting
#![allow(
    clippy::format_collect,
    clippy::cast_precision_loss,
    clippy::similar_names
)]

use crate::common;

use std::time::Duration;

use common::field::*;
use ev_host::{Key, code};
use ev_ui::TextFieldState;

fn field(text: &str, anchor: usize, head: usize) -> Field {
    let mut f = Field::new();
    f.focus();
    f.set(text, anchor, head);
    f
}

fn clipboard(f: &Field) -> Option<String> {
    f.rig.script.host().clipboard.clone()
}

fn set_clipboard(f: &mut Field, text: &str) {
    f.rig.script.host_mut().clipboard = Some(text.to_owned());
}

#[test]
fn copy_puts_the_selection_on_the_clipboard() {
    let mut f = field("hello world", 6, 11);
    f.shortcut('c', META);
    assert_eq!(clipboard(&f).as_deref(), Some("world"));
    assert_eq!(f.text(), "hello world");
    assert_eq!(f.selection(), (6, 11));
    // nothing selected: the clipboard keeps what it had
    f.set("hello world", 2, 2);
    f.shortcut('c', META);
    assert_eq!(clipboard(&f).as_deref(), Some("world"));
}

#[test]
fn copy_targeted_at_a_field_precedes_a_later_button_click() {
    let mut f = Field::with(style(), 1.0, true);
    f.focus();
    f.set("hello world", 6, 11);
    let button = f.rig.rect(BUTTON).unwrap();
    let (x, y) = (button.x + 5.0, button.y + 5.0);
    f.rig.send(common::events::key_char('c', META));
    f.rig.send(common::events::pointer_down(x, y));
    f.rig.send(common::events::pointer_up(x, y));
    f.rig.settle();
    assert_eq!(clipboard(&f).as_deref(), Some("world"));
}

#[test]
fn cut_copies_and_deletes() {
    let mut f = field("hello world", 0, 6);
    f.shortcut('x', META);
    assert_eq!(clipboard(&f).as_deref(), Some("hello "));
    assert_eq!(f.text(), "world");
    assert_eq!(f.selection(), (0, 0));
    f.shortcut('z', META);
    assert_eq!(f.text(), "hello world", "a cut is one undo step");
}

#[test]
fn paste_inserts_the_clipboard_over_the_selection() {
    let mut f = field("hello world", 0, 5);
    set_clipboard(&mut f, "howdy");
    f.shortcut('v', META);
    assert_eq!(f.text(), "howdy world");
    assert_eq!(f.selection(), (5, 5));
    // an empty clipboard pastes nothing
    f.rig.script.host_mut().clipboard = None;
    f.shortcut('v', META);
    assert_eq!(f.text(), "howdy world");
}

#[test]
fn paste_by_code_on_another_layout() {
    let mut f = field("", 0, 0);
    set_clipboard(&mut f, "\u{3042}");
    f.shortcut_coded('\u{43c}', code::V, META);
    assert_eq!(f.text(), "\u{3042}");
}

#[test]
fn paste_turns_carriage_returns_into_newlines() {
    let mut f = field("", 0, 0);
    set_clipboard(&mut f, "a\r\nb\rc");
    f.shortcut('v', META);
    assert_eq!(f.text(), "a\nb\nc");
}

#[test]
fn a_byte_limit_counts_the_newlines_the_field_keeps() {
    let mut f = Field::new();
    *f.state.borrow_mut() = TextFieldState::bounded(5);
    f.focus();
    // seven bytes on the clipboard, five in the field
    set_clipboard(&mut f, "a\r\nb\r\nc");
    f.shortcut('v', META);
    assert_eq!(f.text(), "a\nb\nc");
    assert!(!f.state.borrow_mut().take_limit_hit());

    f.set("", 0, 0);
    f.state.borrow_mut().insert("d\r\ne\r\nf");
    assert_eq!(f.text(), "d\ne\nf");
    assert!(!f.state.borrow_mut().take_limit_hit());

    // one byte too many is still refused whole
    f.shortcut('v', META);
    assert_eq!(f.text(), "d\ne\nf");
    assert!(f.state.borrow_mut().take_limit_hit());
    f.state.borrow_mut().insert("g");
    assert_eq!(f.text(), "d\ne\nf");
    assert!(f.state.borrow_mut().take_limit_hit());

    // the selection makes room for exactly what it held
    for (text, fits) in [("\r\n\r\n\r\n", true), ("\r\n\r\n\r\nx", false)] {
        f.set("abcde", 1, 4);
        set_clipboard(&mut f, text);
        f.shortcut('v', META);
        assert_eq!(f.text(), if fits { "a\n\n\ne" } else { "abcde" });
        assert_eq!(f.state.borrow_mut().take_limit_hit(), !fits);
    }
}

#[test]
fn a_single_line_field_pastes_newlines_as_spaces() {
    let mut f = Field::single();
    f.focus();
    set_clipboard(&mut f, "one\ntwo\r\nthree");
    f.shortcut('v', META);
    assert_eq!(f.text(), "one two three");
}

#[test]
fn copy_or_cut_then_paste_in_one_frame_sees_the_copy() {
    for (key, expected) in [('c', "abcabcdef"), ('x', "dabcef")] {
        let mut f = field("abcdef", 0, 3);
        // the host's clipboard is empty when the keys arrive
        f.rig.send(common::events::key_char(key, META));
        f.rig.send(common::events::key_down(Key::Right));
        f.rig.send(common::events::key_char('v', META));
        f.rig.settle();
        assert_eq!(f.text(), expected);
        assert_eq!(clipboard(&f).as_deref(), Some("abc"));
    }
}

#[test]
fn empty_copy_fallback_observes_event_order_and_respects_secret_fields() {
    use ev_ui::TextFieldHook;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    struct Hook(Rc<Cell<u32>>);
    impl TextFieldHook for Hook {
        fn event(&mut self, _: usize, _: &ev_host::Event, _: &mut TextFieldState) -> bool {
            false
        }

        fn copy_when_empty(&mut self, _: usize) -> Option<String> {
            self.0.set(self.0.get() + 1);
            Some("selected feed".into())
        }
    }

    let state = Rc::new(RefCell::new(TextFieldState::new()));
    let calls = Rc::new(Cell::new(0));
    let mut hook = Hook(calls.clone());
    let st = state.clone();
    let replay = Rc::new(Cell::new(false));
    let replaying = replay.clone();
    let mut rig = common::Rig::new(320.0, 180.0, 1.0, move |ui| {
        let mut declare = |ui: &mut ev_ui::Ui| {
            ui.text_field_with_hook(FIELD, &mut st.borrow_mut(), "", &style(), &mut hook);
        };
        if replaying.get() {
            ui.without_input_replaying_edits(declare);
        } else {
            declare(ui);
        }
    });
    rig.send(common::events::pointer_down_n(10.0, 10.0, 1));
    rig.send(common::events::pointer_up_n(10.0, 10.0, 1));
    rig.settle();

    // Copy then paste in one batch uses the fallback, not the host sample.
    rig.send(common::events::key_char('c', META));
    rig.send(common::events::key_char('v', META));
    rig.settle();
    assert_eq!(state.borrow().text(), "selected feed");
    assert_eq!(
        rig.script.host().clipboard.as_deref(),
        Some("selected feed")
    );
    assert_eq!(calls.get(), 1);

    // Nonempty field with no selection is still a no-op; a selection wins.
    rig.send(common::events::key_char('c', META));
    rig.settle();
    assert_eq!(calls.get(), 1);
    rig.send(common::events::key_char('a', META));
    rig.send(common::events::key_char('c', META));
    rig.settle();
    assert_eq!(calls.get(), 1);

    // Earlier text edits determine emptiness at the copy event, not final text.
    state.borrow_mut().set_text("");
    rig.send(common::events::text_commit("draft"));
    rig.send(common::events::key_char('c', META));
    rig.settle();
    assert_eq!(calls.get(), 1);
    rig.send(common::events::key_char('a', META));
    rig.send(common::events::key_down(Key::Backspace));
    rig.send(common::events::key_char('c', META));
    rig.settle();
    assert_eq!(calls.get(), 2);

    state.borrow_mut().set_secret(true);
    rig.send(common::events::key_char('c', META));
    rig.settle();
    assert_eq!(calls.get(), 2);

    // Private edit replay beneath a new overlay must not invoke an
    // application callback, even if Copy was targeted at this field.
    state.borrow_mut().set_secret(false);
    replay.set(true);
    rig.script.host_mut().clipboard = Some("host text".into());
    rig.send(common::events::key_char('c', META));
    rig.send(common::events::key_char('v', META));
    rig.settle();
    assert_eq!(calls.get(), 2);
}

#[test]
fn a_deferred_copy_retires_the_staged_clipboard_text() {
    let mut frame = 0;
    let rig = common::Rig::new(320.0, 180.0, 1.0, move |ui| {
        match frame {
            0 => {
                ui.clipboard_set("on the pasteboard");
                ui.request_frame();
            }
            1 => {
                assert!(ui.clipboard_set_at("unpublished text", 0));
                assert_eq!(ui.clipboard_get(), Some("unpublished text"));
                assert!(ui.clipboard_request_at(1).is_some());
                assert!(!ui.clipboard_set_at("older input", 0));
                assert_eq!(ui.clipboard_get(), Some("on the pasteboard"));
                ui.request_frame();
            }
            _ => assert_eq!(ui.clipboard_get(), Some("on the pasteboard")),
        }
        frame += 1;
    });
    assert_eq!(
        rig.script.host().clipboard.as_deref(),
        Some("on the pasteboard")
    );
}

#[test]
fn a_round_trip_through_the_clipboard_keeps_clusters_whole() {
    let text = "e\u{301} \u{1f468}\u{200d}\u{1f469} \u{4e2d}";
    let mut f = field(text, 0, text.len());
    f.shortcut('x', META);
    assert_eq!(f.text(), "");
    f.shortcut('v', META);
    assert_eq!(f.text(), text);
    assert_eq!(f.selection(), (text.len(), text.len()));
}

/// Types `text` one frame at a time, `gap` apart.
fn type_each(f: &mut Field, text: &str, gap: Duration) {
    for c in text.chars() {
        f.type_text(&c.to_string());
        f.advance(gap);
    }
}

#[test]
fn typing_coalesces_until_a_pause() {
    let mut f = field("", 0, 0);
    type_each(&mut f, "abc", Duration::from_millis(100));
    f.advance(Duration::from_millis(600));
    type_each(&mut f, "de", Duration::from_millis(100));
    assert_eq!(f.text(), "abcde");
    assert_eq!(f.state.borrow().undo_steps(), 2);
    f.shortcut('z', META);
    assert_eq!(f.text(), "abc");
    f.shortcut('z', META);
    assert_eq!(f.text(), "");
    f.shortcut('z', META);
    assert_eq!(f.text(), "", "nothing left to undo");
    f.shortcut('z', META | SHIFT);
    assert_eq!(f.text(), "abc");
    f.shortcut('z', META | SHIFT);
    assert_eq!(f.text(), "abcde");
    assert_eq!(f.selection(), (5, 5));
}

#[test]
fn a_caret_move_ends_a_run_of_typing() {
    let mut f = field("", 0, 0);
    f.type_text("ab");
    f.key(Key::Left);
    f.key(Key::Right);
    f.type_text("c");
    assert_eq!(f.text(), "abc");
    f.shortcut('z', META);
    assert_eq!(f.text(), "ab");
    f.shortcut('z', META);
    assert_eq!(f.text(), "");
}

#[test]
fn a_different_kind_of_edit_is_a_step_of_its_own() {
    let mut f = field("", 0, 0);
    f.type_text("abc");
    f.key(Key::Backspace);
    f.type_text("d");
    assert_eq!(f.text(), "abd");
    f.shortcut('z', META);
    assert_eq!(f.text(), "ab");
    f.shortcut('z', META);
    assert_eq!(f.text(), "abc");
    f.shortcut('z', META);
    assert_eq!(f.text(), "");
}

#[test]
fn a_run_of_backspaces_is_one_step() {
    let mut f = field("abcdef", 6, 6);
    for _ in 0..3 {
        f.key(Key::Backspace);
    }
    assert_eq!(f.text(), "abc");
    f.shortcut('z', META);
    assert_eq!(f.text(), "abcdef");
    assert_eq!(f.selection(), (6, 6));
}

#[test]
fn undo_restores_the_selection_before_and_redo_the_one_after() {
    let mut f = field("abcd", 1, 3);
    f.type_text("X");
    assert_eq!(f.text(), "aXd");
    f.shortcut('z', META);
    assert_eq!(f.text(), "abcd");
    assert_eq!(f.selection(), (1, 3));
    f.shortcut('z', META | SHIFT);
    assert_eq!(f.text(), "aXd");
    assert_eq!(f.selection(), (2, 2));
}

#[test]
fn a_new_edit_drops_the_redo_steps() {
    let mut f = field("", 0, 0);
    f.type_text("a");
    f.advance(Duration::from_millis(600));
    f.type_text("b");
    f.shortcut('z', META);
    assert_eq!(f.text(), "a");
    f.type_text("c");
    f.shortcut('z', META | SHIFT);
    assert_eq!(f.text(), "ac", "nothing to redo");
}

#[test]
fn undo_works_on_another_layout_by_code() {
    let mut f = field("", 0, 0);
    f.type_text("a");
    f.shortcut_coded('\u{44f}', code::Z, META);
    assert_eq!(f.text(), "");
    f.shortcut_coded('\u{44f}', code::Z, META | SHIFT);
    assert_eq!(f.text(), "a");
}

#[test]
fn set_text_and_clear_forget_the_history() {
    let mut f = field("", 0, 0);
    f.type_text("abc");
    f.state.borrow_mut().set_text("fresh");
    assert_eq!(f.state.borrow().undo_steps(), 0);
    f.send(ev_host::Event::Visibility(true));
    f.shortcut('z', META);
    assert_eq!(f.text(), "fresh");
    f.state.borrow_mut().clear();
    assert!(f.state.borrow().is_empty());
}

#[test]
fn the_history_is_bounded() {
    let mut s = TextFieldState::new();
    // Shift-Enter style steps never join: a thousand is the most kept
    for i in 0..1100 {
        s.select(s.text().len(), s.text().len());
        s.insert(&format!("{i}\n"));
        // a caret move between steps keeps them apart
    }
    assert!(s.undo_steps() <= 1000, "{}", s.undo_steps());
    let big = "y".repeat(600 * 1024);
    let mut s = TextFieldState::new();
    for _ in 0..3 {
        s.select(s.text().len(), s.text().len());
        s.insert(&big);
    }
    assert!(s.undo_steps() <= 2, "{}", s.undo_steps());
}

#[test]
fn the_revision_rises_with_every_change_of_content() {
    let mut s = TextFieldState::new();
    let r0 = s.revision();
    s.insert("a");
    let r1 = s.revision();
    assert!(r1 > r0);
    s.select(0, 1);
    assert_eq!(s.revision(), r1, "a selection is not content");
    s.insert("b");
    assert!(s.revision() > r1);
}

#[test]
fn the_model_api_edits_the_text() {
    let mut s = TextFieldState::new();
    s.set_text("hello world");
    assert_eq!(s.selection(), (11, 11));
    s.select(0, 5);
    assert_eq!(s.selected_text(), "hello");
    s.insert("goodbye");
    assert_eq!(s.text(), "goodbye world");
    assert_eq!(s.selection(), (7, 7));
    // an offset inside a cluster moves to the cluster's start
    s.set_text("e\u{301}x");
    s.select(1, 2);
    assert_eq!(s.selection(), (0, 0));
    s.select(0, 99);
    assert_eq!(s.selection(), (0, 4));
}
