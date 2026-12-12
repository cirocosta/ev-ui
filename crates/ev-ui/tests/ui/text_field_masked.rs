//! The masked mode of the text field: one bullet per grapheme cluster,
//! every motion and edit on the real text, nothing of the text given to
//! the clipboard, the input method or the layout dump.

use crate::common;

use common::events::{cancel_compose, commit_replacing, compose};
use common::field::*;
use ev_host::Key;

/// "e" and a combining acute, a family of three emoji joined, a flag, a
/// wide character, "x": five clusters in 33 bytes.
const MIXED: &str =
    "e\u{301}\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}\u{1f1e9}\u{1f1ea}\u{4e2d}x";
/// Where the clusters of `MIXED` start, and its end.
const CUTS: [usize; 6] = [0, 3, 21, 29, 32, 33];
const BULLET: char = '\u{2022}';

fn masked(text: &str) -> Field {
    let mut f = Field::single();
    f.state.borrow_mut().set_secret(true);
    f.focus();
    f.set(text, text.len(), text.len());
    f
}

fn clipboard(f: &Field) -> Option<String> {
    f.rig.script.host().clipboard.clone()
}

/// The width of what the selection paints.
fn selected_width(f: &Field) -> f32 {
    f.drawn.borrow().selection.iter().map(|r| r[2]).sum()
}

#[test]
fn a_cluster_is_one_bullet() {
    let mut f = masked(MIXED);
    f.state.borrow_mut().select(0, MIXED.len());
    f.send(ev_host::Event::Visibility(true));
    assert_eq!(selected_width(&f), 5.0 * CHAR);
    // the caret at the end stands after five bullets
    f.state.borrow_mut().select(MIXED.len(), MIXED.len());
    f.send(ev_host::Event::Visibility(true));
    let caret = f.drawn.borrow().caret.clone();
    assert!((caret[0][0] - Field::x_of(5)).abs() < 1.0, "{caret:?}");
}

#[test]
fn the_caret_moves_by_cluster_of_the_real_text() {
    let mut f = masked(MIXED);
    for pair in CUTS.windows(2).rev() {
        f.key(Key::Left);
        assert_eq!(f.selection(), (pair[0], pair[0]));
    }
    for cut in &CUTS[1..] {
        f.key(Key::Right);
        assert_eq!(f.selection(), (*cut, *cut));
    }
    // a selection extends by cluster too
    f.key(Key::Home);
    assert_eq!(f.selection(), (0, 0));
    f.key_with(Key::Right, SHIFT);
    f.key_with(Key::Right, SHIFT);
    assert_eq!(f.selection(), (0, CUTS[2]));
    assert_eq!(selected_width(&f), 2.0 * CHAR);
    // Cmd-Left and Cmd-Right go to the ends of the line
    f.key_with(Key::Right, META);
    assert_eq!(f.selection(), (MIXED.len(), MIXED.len()));
    f.key_with(Key::Left, META);
    assert_eq!(f.selection(), (0, 0));
}

#[test]
fn word_moves_do_not_show_where_the_words_are() {
    let mut f = masked("ab cd ef");
    f.key_with(Key::Left, ALT);
    assert_eq!(f.selection(), (0, 0), "to the edge, not to a word");
    f.key_with(Key::Right, ALT);
    assert_eq!(f.selection(), (8, 8));
    f.key(Key::Left);
    f.key_with(Key::Backspace, ALT);
    assert_eq!(f.text(), "f", "everything before the caret");
    // a double click selects all of it, revealed or not
    let mut f = masked("ab cd");
    f.press_at(Field::x_of(4) + 1.0, 8.0, 2, NONE);
    assert_eq!(f.selection(), (0, 5));
    f.state.borrow_mut().set_revealed(true);
    f.press_at(Field::x_of(1) + 1.0, 8.0, 2, NONE);
    assert_eq!(f.selection(), (0, 5));
}

#[test]
fn deleting_takes_whole_clusters() {
    let mut f = masked(MIXED);
    f.key(Key::Backspace);
    assert_eq!(f.text(), &MIXED[..CUTS[4]]);
    f.key(Key::Backspace);
    assert_eq!(f.text(), &MIXED[..CUTS[3]]);
    f.key(Key::Home);
    f.key(Key::Right);
    f.key(Key::Delete);
    // the family went in one step
    assert_eq!(f.text(), format!("e\u{301}{}", &MIXED[CUTS[2]..CUTS[3]]));
    // a selection over the combining pair deletes as one
    f.key_with(Key::Left, SHIFT);
    f.key(Key::Backspace);
    assert_eq!(f.text(), &MIXED[CUTS[2]..CUTS[3]]);
}

#[test]
fn a_click_lands_on_the_bullet_it_is_over() {
    let mut f = masked(MIXED);
    // the left half of the third bullet is before it, the right half after
    f.click_at(Field::x_of(2) + 1.0, 8.0);
    assert_eq!(f.selection(), (CUTS[2], CUTS[2]));
    f.click_at(Field::x_of(3) - 1.0, 8.0);
    assert_eq!(f.selection(), (CUTS[3], CUTS[3]));
    // a double click selects the whole line (see the word moves)
    let mut f = masked("ab cd");
    f.press_at(Field::x_of(4) + 1.0, 8.0, 2, NONE);
    assert_eq!(f.selection(), (0, 5));
}

#[test]
fn a_replacement_in_utf16_offsets_of_the_bullets_edits_the_right_bytes() {
    let mut f = masked(MIXED);
    // the host was told five bullets: the family is the second
    let told = f.text_input().expect("the field told the host");
    assert_eq!(told.text, BULLET.to_string().repeat(5));
    assert_eq!(told.selection, (5, 5));
    f.send(commit_replacing("Z", (1, 2)));
    assert_eq!(f.text(), format!("e\u{301}Z{}", &MIXED[CUTS[2]..]));
    // and the pair after the combining mark, from the flag to the end
    let mut f = masked(MIXED);
    f.send(commit_replacing("Q", (3, 5)));
    assert_eq!(f.text(), format!("{}Q", &MIXED[..CUTS[3]]));
}

#[test]
fn marked_text_is_published_as_bullets_and_commits_the_real_text() {
    let mut f = masked("ab");
    f.send(compose("k\u{304b}", (2, 2), None));
    assert_eq!(f.text(), "abk\u{304b}");
    let told = f.text_input().expect("the field told the host");
    assert_eq!(told.text, BULLET.to_string().repeat(4));
    assert_eq!(told.selection, (4, 4));
    // the input method replaces the marked range, named in bullets
    f.send(compose("\u{5b57}", (1, 1), Some((2, 4))));
    assert_eq!(f.text(), "ab\u{5b57}");
    f.send(cancel_compose());
    assert_eq!(f.text(), "ab");
    let told = f.text_input().expect("the field told the host");
    assert_eq!(told.text, BULLET.to_string().repeat(2));
}

#[test]
fn copy_and_cut_leave_the_clipboard_and_the_text_alone() {
    let mut f = masked("hunter2");
    f.rig.script.host_mut().clipboard = Some("before".to_owned());
    f.shortcut('a', META);
    f.shortcut('c', META);
    assert_eq!(clipboard(&f).as_deref(), Some("before"));
    f.shortcut('x', META);
    assert_eq!(clipboard(&f).as_deref(), Some("before"));
    // Cut does nothing: the text and the selection stay
    assert_eq!(f.text(), "hunter2");
    assert_eq!(f.selection(), (0, 7));
}

#[test]
fn paste_and_typing_work() {
    let mut f = masked("ab");
    f.rig.script.host_mut().clipboard = Some("secret".to_owned());
    f.shortcut('v', META);
    assert_eq!(f.text(), "absecret");
    f.type_text("!");
    assert_eq!(f.text(), "absecret!");
    f.shortcut('z', META);
    assert_eq!(f.text(), "absecret");
}

#[test]
fn nothing_but_bullets_reaches_the_host_or_the_dump() {
    let secret = "hunter2-\u{df}\u{1f511}";
    let mut f = masked(secret);
    f.type_text("pw");
    f.send(compose("Xy", (2, 2), None));
    let told = f.text_input().expect("the field told the host");
    assert!(told.text.chars().all(|c| c == BULLET), "{:?}", told.text);
    assert_eq!(clipboard(&f), None);
    let json = f.rig.driver().layout_json();
    for part in ["hunter", "2-", "pw", "Xy", "\u{df}", "\u{1f511}"] {
        assert!(!json.contains(part), "the dump has {part:?}");
    }
    assert!(json.contains(BULLET), "the dump has the bullets");
    // the same field unmasked does give the text to the input method:
    // the check can fail
    f.state.borrow_mut().set_secret(false);
    f.send(ev_host::Event::Visibility(true));
    assert!(f.text_input().expect("told").text.contains("hunter2"));
}

#[test]
fn switching_the_mask_shapes_again() {
    // the shaping of the frame the change shows in
    fn shaped(f: &mut Field) -> u32 {
        f.rig.send(ev_host::Event::Visibility(true));
        assert!(f.rig.frame());
        f.rig.stats().texts_shaped
    }
    let mut f = Field::single();
    f.focus();
    f.set("abc", 3, 3);
    assert_eq!(shaped(&mut f), 0, "a steady frame shapes nothing");
    f.state.borrow_mut().set_secret(true);
    assert_eq!(shaped(&mut f), 1, "masking shaped");
    assert!(f.rig.driver().layout_json().contains(BULLET));
    assert_eq!(shaped(&mut f), 0);
    f.state.borrow_mut().set_secret(false);
    assert_eq!(shaped(&mut f), 1, "unmasking shaped");
    assert!(!f.rig.driver().layout_json().contains(BULLET));
}

#[test]
fn clear_empties_the_text_and_the_history() {
    let mut f = masked("");
    f.type_text("abc");
    f.key(Key::Left);
    f.type_text("d");
    assert!(f.state.borrow().undo_steps() > 0);
    f.state.borrow_mut().clear();
    f.send(ev_host::Event::Visibility(true));
    assert_eq!(f.text(), "");
    assert_eq!(f.state.borrow().undo_steps(), 0);
    f.shortcut('z', META);
    assert_eq!(f.text(), "", "undo brought nothing back");
}

#[test]
fn a_masked_field_is_secure_text_for_a_screen_reader_with_no_value() {
    let mut f = masked("hunter2");
    f.send(ev_host::Event::Visibility(true));
    let geo = f.rig.driver().geometry();
    let node = geo.get(FIELD).expect("the field's node");
    assert_eq!(node.role(), ev_ui::Role::SecureTextField);
    // what a screen reader can read: the placeholder, never the text
    assert_eq!(node.label(), "Message");
    assert!(node.focusable());
    f.state.borrow_mut().set_secret(false);
    f.send(ev_host::Event::Visibility(true));
    let geo = f.rig.driver().geometry();
    assert_eq!(geo.get(FIELD).expect("node").role(), ev_ui::Role::TextField);
}

#[test]
fn switching_the_mask_is_not_an_edit() {
    let f = masked("abc");
    let revision = f.state.borrow().revision();
    f.state.borrow_mut().set_secret(false);
    f.state.borrow_mut().set_secret(true);
    assert_eq!(f.state.borrow().revision(), revision);
}

#[test]
fn a_revealed_secret_draws_its_glyphs_and_keeps_every_other_protection() {
    // wide characters are 12 px and a bullet is 6
    let mut f = masked("\u{4e2d}\u{4e2d}");
    f.state.borrow_mut().select(0, 6);
    f.send(ev_host::Event::Visibility(true));
    assert_eq!(selected_width(&f), 2.0 * CHAR, "bullets");
    f.state.borrow_mut().set_revealed(true);
    f.send(ev_host::Event::Visibility(true));
    assert_eq!(selected_width(&f), 4.0 * CHAR, "the glyphs");
    // everything else is the secret's
    f.rig.script.host_mut().clipboard = Some("before".to_owned());
    f.shortcut('a', META);
    f.shortcut('c', META);
    f.shortcut('x', META);
    assert_eq!(clipboard(&f).as_deref(), Some("before"));
    assert_eq!(f.text(), "\u{4e2d}\u{4e2d}", "Cut deleted nothing");
    let told = f.text_input().expect("the field told the host");
    assert_eq!(
        told.text,
        BULLET.to_string().repeat(2),
        "bullets to the host"
    );
    let geo = f.rig.driver().geometry();
    assert_eq!(
        geo.get(FIELD).expect("node").role(),
        ev_ui::Role::SecureTextField
    );
    let json = f.rig.driver().layout_json();
    assert!(
        json.contains(BULLET) && !json.contains('\u{4e2d}'),
        "labels"
    );
}

#[test]
fn a_pasted_secret_is_not_kept_by_the_toolkit() {
    let mut f = masked("ab");
    f.rig.script.host_mut().clipboard = Some("secret".to_owned());
    f.shortcut('v', META);
    assert_eq!(f.text(), "absecret");
    f.key(Key::Left);
    assert_eq!(f.seen.borrow().clipboard, None, "no copy of the paste");
    // a field that is no secret keeps it for the next command, as before
    let mut f = Field::single();
    f.focus();
    f.rig.script.host_mut().clipboard = Some("plain".to_owned());
    f.shortcut('v', META);
    f.key(Key::Left);
    assert_eq!(f.seen.borrow().clipboard.as_deref(), Some("plain"));
}

/// A window with a secret field above a plain one; the secret one can
/// be taken away.
struct Pair {
    rig: crate::common::Rig,
    shown: std::rc::Rc<std::cell::Cell<bool>>,
}

fn pair() -> Pair {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    let shown = Rc::new(Cell::new(true));
    let (secret, plain) = (
        Rc::new(RefCell::new(ev_ui::TextFieldState::new())),
        Rc::new(RefCell::new(ev_ui::TextFieldState::new())),
    );
    secret.borrow_mut().set_secret(true);
    let flag = shown.clone();
    let rig = crate::common::Rig::new(300.0, 400.0, 1.0, move |ui| {
        let style = single_style();
        if flag.get() {
            ui.text_field(
                ev_ui::Id::new("secret"),
                &mut secret.borrow_mut(),
                "",
                &style,
            );
        }
        ui.text_field(ev_ui::Id::new("plain"), &mut plain.borrow_mut(), "", &style);
    });
    Pair { rig, shown }
}

impl Pair {
    fn click(&mut self, y: f32) {
        use crate::common::events::{pointer_down_n, pointer_move, pointer_up_n};
        self.rig.send(pointer_move(20.0, y));
        self.rig.send(pointer_down_n(20.0, y, 1));
        self.rig.send(pointer_up_n(20.0, y, 1));
        self.rig.settle();
    }

    fn counts(&self) -> (u32, u32, bool) {
        let c = self.rig.script.host().secure_input();
        (c.enables(), c.disables(), c.active())
    }
}

#[test]
fn secure_event_input_follows_the_keyboard_and_stays_balanced() {
    let mut p = pair();
    assert_eq!(p.counts(), (0, 0, false), "nothing typed yet");
    p.click(10.0);
    assert_eq!(p.counts(), (1, 0, true), "a secret field has the keyboard");
    // the keyboard goes to the plain field
    p.click(36.0);
    assert_eq!(p.counts(), (1, 1, false));
    // back, and the window stops being key
    p.click(10.0);
    assert_eq!(p.counts(), (2, 1, true));
    p.rig.send(ev_host::Event::Focus(false));
    p.rig.settle();
    assert_eq!(
        p.counts(),
        (2, 2, false),
        "a window that is not key holds none"
    );
    p.rig.send(ev_host::Event::Focus(true));
    p.rig.settle();
    assert_eq!(p.counts(), (3, 2, true), "and takes it back when it is");
    // the field goes away while it has the keyboard
    p.shown.set(false);
    p.rig.send(ev_host::Event::Visibility(true));
    p.rig.settle();
    assert_eq!(p.counts(), (3, 3, false));
}

#[test]
fn a_closed_window_gives_the_switch_back() {
    let mut p = pair();
    p.click(10.0);
    assert!(p.counts().2);
    let window = p.rig.window;
    ev_host::Host::close_window(p.rig.script.host_mut(), window);
    assert_eq!(p.counts(), (1, 1, false));
}

#[test]
fn queued_bullet_ranges_rebase_by_the_bytes_of_whole_clusters() {
    let prefix = "a".repeat(5000);
    let mut f = masked(&format!("{prefix}{MIXED}"));
    let input = f.text_input().unwrap();
    assert!(input.text.chars().all(|c| c == BULLET));
    let start = input.selection.1 - 5;
    f.rig.send(commit_replacing("ab", (start, start + 1)));
    f.rig
        .send(compose("k", (1, 1), Some((start + 1, start + 2))));
    f.rig.settle();
    assert_eq!(f.text(), format!("{prefix}abk{}", &MIXED[CUTS[2]..]));
    assert!(f.text_input().unwrap().text.chars().all(|c| c == BULLET));
    f.type_text("界");
    f.shortcut('z', META);
    assert_eq!(f.text(), format!("{prefix}ab{}", &MIXED[CUTS[1]..]));
}

#[test]
fn changing_mask_mode_invalidates_the_old_units() {
    // both offsets are valid in either mode, but name different letters.
    let mut f = masked("😀abc");
    f.rig.send(commit_replacing("X", (2, 3)));
    f.state.borrow_mut().set_secret(false);
    f.rig.settle();
    assert_eq!(f.text(), "😀abc");
    assert_eq!(f.text_input().unwrap().text, "😀abc");
}

#[test]
fn overlapping_replacements_in_a_full_batch_only_apply_once() {
    let mut f = masked(&"a".repeat(4096));
    for _ in 0..4096 {
        f.rig.send(commit_replacing("!", (4095, 4096)));
    }
    f.rig.settle();
    assert_eq!(f.state.borrow().undo_steps(), 1);
    assert_eq!(f.text(), format!("{}!", "a".repeat(4095)));
}

#[test]
fn a_mark_can_change_while_the_bullets_and_selection_stay_equal() {
    let mut f = masked("abc");
    let old = f.text_input().unwrap();
    f.send(compose("e\u{301}", (2, 2), Some((2, 3))));
    assert_eq!(f.text_input().unwrap(), old);
    let window = f.rig.script.window(f.rig.window).unwrap();
    assert_eq!(window.marked_range(), Some((2, 3)));
    let range = window.marked_range();
    f.send(compose("X", (1, 1), range));
    f.type_text("X");
    assert_eq!(f.text(), "abX");
    assert_eq!(
        f.rig.script.window(f.rig.window).unwrap().marked_range(),
        None
    );
}
