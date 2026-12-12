//! The input method: dead keys, composition with an inner selection,
//! cancel, the accent menu, composition over a selection, and what the
//! field tells the host.

// tests build their fixtures with plain arithmetic and formatting
#![allow(
    clippy::format_collect,
    clippy::cast_precision_loss,
    clippy::similar_names
)]

use crate::common;

use common::events::{cancel_compose, commit_replacing, compose, pointer_down_n, pointer_up_n};
use common::field::*;
use ev_host::Key;

fn field(text: &str, anchor: usize, head: usize) -> Field {
    let mut f = Field::new();
    f.focus();
    f.set(text, anchor, head);
    f
}

fn composition_ends(f: &Field) -> u32 {
    f.rig
        .script
        .window(f.rig.window)
        .expect("window")
        .composition_ends()
}

#[test]
fn a_dead_key_marks_an_accent_and_the_next_key_commits_the_letter() {
    let mut f = field("caf", 3, 3);
    // the dead key: an acute accent is marked
    f.send(compose("\u{b4}", (1, 1), None));
    assert_eq!(f.text(), "caf\u{b4}");
    assert_eq!(f.state.borrow().composition(), Some((3, 5)));
    assert_eq!(
        f.selection(),
        (5, 5),
        "the caret is at the end of the marked text"
    );
    // then 'e': the input method commits the accented letter
    f.send(common::events::text_commit("\u{e9}"));
    assert_eq!(f.text(), "caf\u{e9}");
    assert_eq!(f.state.borrow().composition(), None);
    assert_eq!(f.selection(), (5, 5));
}

#[test]
fn a_multi_step_composition_with_inner_selection_commits_as_one_step() {
    let mut f = field("ab", 2, 2);
    f.type_text("c");
    let steps = f.state.borrow().undo_steps();
    f.send(compose("k", (1, 1), None));
    f.send(compose("\u{304b}", (1, 1), None));
    f.send(compose("\u{304b}\u{3093}", (2, 2), None));
    f.send(compose("\u{304b}\u{3093}\u{3058}", (3, 3), None));
    assert_eq!(f.text(), "abc\u{304b}\u{3093}\u{3058}");
    assert_eq!(f.state.borrow().composition(), Some((3, 12)));
    // the conversion candidate list selects the last two characters of
    // the marked text: offsets are UTF-16 units inside it
    f.send(compose("\u{304b}\u{3093}\u{3058}", (1, 3), None));
    assert_eq!(f.selection(), (6, 12));
    f.send(compose("\u{5b57}\u{5e55}", (0, 2), None));
    assert_eq!(f.text(), "abc\u{5b57}\u{5e55}");
    assert_eq!(f.selection(), (3, 9));
    f.send(common::events::text_commit("\u{5b57}\u{5e55}"));
    assert_eq!(f.text(), "abc\u{5b57}\u{5e55}");
    assert_eq!(f.selection(), (9, 9));
    assert_eq!(f.state.borrow().composition(), None);
    // typing before it joined one step, the composition is one more
    assert_eq!(f.state.borrow().undo_steps(), steps + 1);
    f.shortcut('z', META);
    assert_eq!(f.text(), "abc");
    assert_eq!(f.selection(), (3, 3));
}

#[test]
fn cancel_removes_the_marked_text() {
    let mut f = field("ab", 1, 1);
    f.send(compose("xyz", (3, 3), None));
    assert_eq!(f.text(), "axyzb");
    f.send(cancel_compose());
    assert_eq!(f.text(), "ab");
    assert_eq!(f.selection(), (1, 1));
    assert_eq!(f.state.borrow().composition(), None);
    // cancel with nothing marked does nothing
    f.send(cancel_compose());
    assert_eq!(f.text(), "ab");
}

#[test]
fn empty_commit_on_the_mark_preserves_undo_and_redo() {
    for terminal in [
        commit_replacing("", (1, 2)),
        common::events::text_commit(""),
    ] {
        let mut f = field("", 0, 0);
        f.type_text("a");
        f.send(commit_replacing("x", (1, 1)));
        f.shortcut('z', META);
        assert_eq!(f.text(), "a");
        f.send(compose("k", (1, 1), None));
        f.send(terminal);
        assert_eq!(f.text(), "a");
        assert_eq!(f.selection(), (1, 1));
        assert_eq!(f.state.borrow().composition(), None);
        assert_eq!(f.state.borrow().undo_steps(), 1);
        f.shortcut('z', META | SHIFT);
        assert_eq!(f.text(), "ax");
        f.shortcut('z', META);
        f.shortcut('z', META);
        assert_eq!(f.text(), "");
    }
}

#[test]
fn empty_commit_beside_the_mark_deletes_the_named_text() {
    let mut f = field("abcd", 1, 2);
    f.send(compose("k", (1, 1), None));
    f.send(commit_replacing("", (3, 4)));
    assert_eq!(f.text(), "akc");
    f.shortcut('z', META);
    assert_eq!(f.text(), "akcd");
    f.shortcut('z', META);
    assert_eq!(f.text(), "abcd");
}

#[test]
fn composing_over_a_selection_replaces_it() {
    let mut f = field("abcdef", 4, 1);
    f.send(compose("\u{3084}", (1, 1), None));
    assert_eq!(f.text(), "a\u{3084}ef");
    assert_eq!(f.state.borrow().composition(), Some((1, 4)));
    f.send(common::events::text_commit("\u{3084}"));
    assert_eq!(f.text(), "a\u{3084}ef");
    // one step restores what the composition replaced
    f.shortcut('z', META);
    assert_eq!(f.text(), "abcdef");
    assert_eq!(f.selection(), (4, 1));
    f.shortcut('z', META | SHIFT);
    assert_eq!(f.text(), "a\u{3084}ef");
}

#[test]
fn undo_during_preedit_restores_the_original_selection_and_ends_the_native_mark() {
    let mut f = field("", 0, 0);
    f.type_text("a");
    f.key_with(Key::Left, SHIFT);
    f.send(compose("界", (1, 1), None));
    assert_eq!(f.state.borrow().composition(), Some((0, 3)));
    let before = composition_ends(&f);

    f.shortcut('z', META);
    assert_eq!(f.text(), "a");
    assert_eq!(f.selection(), (1, 0));
    assert_eq!(f.state.borrow().composition(), None);
    assert_eq!(composition_ends(&f), before + 1);
    assert!(f.text_input().is_some());

    f.shortcut('z', META | SHIFT);
    assert_eq!(f.text(), "界");
    assert_eq!(f.selection(), (3, 3));
    assert_eq!(f.state.borrow().composition(), None);
    assert_eq!(composition_ends(&f), before + 1);

    f.shortcut('z', META);
    f.send(compose("字", (1, 1), None));
    f.shortcut('z', META | SHIFT);
    assert_eq!(
        f.text(),
        "字",
        "the new composition replaces the redo branch"
    );
    assert_eq!(f.state.borrow().composition(), None);
    assert_eq!(composition_ends(&f), before + 2);
}

#[test]
fn oversized_ime_input_preserves_the_text_it_would_replace() {
    let oversized = "日本語";
    for (preedit, event) in [
        (false, compose(oversized, (0, 3), None)),
        (true, compose(oversized, (0, 3), None)),
        (true, common::events::text_commit(oversized)),
        (true, commit_replacing(oversized, (1, 2))),
    ] {
        let mut f = Field::new();
        *f.state.borrow_mut() = ev_ui::TextFieldState::bounded(8);
        f.focus();
        f.set("abcdef", 4, 1);
        if preedit {
            f.send(compose("界", (1, 1), None));
            assert_eq!(f.text(), "a界ef");
        }
        let before = composition_ends(&f);

        f.send(event);

        assert_eq!(f.text(), "abcdef");
        assert!(f.state.borrow_mut().take_limit_hit());
        assert_eq!(f.selection(), (4, 1));
        assert_eq!(f.state.borrow().composition(), None);
        assert_eq!(f.state.borrow().undo_steps(), 0);
        assert_eq!(composition_ends(&f), before + 1);
        let input = f.text_input().expect("the field still owns input");
        assert_eq!(input.text, "abcdef");
        assert_eq!(input.selection, (4, 1));
    }
}

#[test]
fn cancel_after_a_selection_keeps_it_deleted() {
    for terminal in [
        cancel_compose(),
        commit_replacing("", (1, 2)),
        common::events::text_commit(""),
    ] {
        let mut f = field("abcdef", 4, 1);
        f.send(compose("鍵", (1, 1), None));
        f.send(terminal);
        assert_eq!(f.text(), "aef");
        assert_eq!(f.selection(), (1, 1));
        assert_eq!(f.state.borrow().undo_steps(), 1);
        f.shortcut('z', META);
        assert_eq!(f.text(), "abcdef");
        assert_eq!(f.selection(), (4, 1));
        f.shortcut('z', META | SHIFT);
        assert_eq!(f.text(), "aef");
        assert_eq!(f.selection(), (1, 1));
    }
}

#[test]
fn the_accent_menu_replaces_the_letter_it_follows() {
    let mut f = field("", 0, 0);
    f.type_text("e");
    // the field told the host its text is "e": the menu replaces (0, 1)
    assert_eq!(f.text_input().map(|t| t.text), Some("e".to_owned()));
    f.send(commit_replacing("\u{e8}", (0, 1)));
    assert_eq!(f.text(), "\u{e8}");
    assert_eq!(f.selection(), (2, 2));
    // after astral text: UTF-16 offsets, not bytes
    f.set("\u{1f600}e", 5, 5);
    assert_eq!(f.text_input().map(|t| t.selection), Some((3, 3)));
    f.send(commit_replacing("\u{e9}", (2, 3)));
    assert_eq!(f.text(), "\u{1f600}\u{e9}");
    assert_eq!(f.selection(), (6, 6));
}

#[test]
fn a_composition_can_name_the_range_it_replaces() {
    let mut f = field("abc", 3, 3);
    f.send(compose("X", (1, 1), Some((1, 3))));
    assert_eq!(f.text(), "aX");
    assert_eq!(f.state.borrow().composition(), Some((1, 2)));
    // and again, over exactly the marked range, keeps one composition
    f.send(compose("YZ", (2, 2), Some((1, 2))));
    assert_eq!(f.text(), "aYZ");
    f.send(common::events::text_commit("YZ"));
    f.shortcut('z', META);
    assert_eq!(f.text(), "abc");
}

#[test]
fn a_commit_without_a_composition_inserts_at_the_selection() {
    let mut f = field("hello", 1, 3);
    f.type_text("ipp");
    assert_eq!(f.text(), "hipplo");
    assert_eq!(f.selection(), (4, 4));
}

#[test]
fn an_empty_composition_is_a_cancel() {
    let mut f = field("ab", 1, 1);
    f.send(compose("x", (1, 1), None));
    f.send(compose("", (0, 0), None));
    assert_eq!(f.text(), "ab");
    assert_eq!(f.state.borrow().composition(), None);
}

#[test]
fn losing_focus_keeps_the_marked_text() {
    let mut f = Field::with(style(), 1.0, true);
    f.focus();
    f.send(compose("xy", (2, 2), None));
    assert_eq!(f.state.borrow().composition(), Some((0, 2)));
    // a click on the button below the field
    f.send(pointer_down_n(20.0, 30.0, 1));
    f.send(pointer_up_n(20.0, 30.0, 1));
    assert!(!f.response().focused);
    assert_eq!(f.text(), "xy");
    assert_eq!(f.state.borrow().composition(), None);
}

#[test]
fn the_host_is_told_the_caret_rectangle_and_utf16_offsets() {
    // 'a', an emoji (two UTF-16 units, 12 px wide), 'b'
    let mut f = field("a\u{1f600}b", 5, 5);
    let input = f.text_input().expect("a focused field describes itself");
    assert_eq!(input.text, "a\u{1f600}b");
    assert_eq!(input.selection, (3, 3));
    assert!(
        (input.rect.x - (PAD + CHAR + 2.0 * CHAR)).abs() < 1e-3,
        "{:?}",
        input.rect
    );
    assert!((input.rect.y - PAD).abs() < 1e-3);
    assert!((input.rect.height - LINE).abs() < 1e-3);
    // a backwards selection of the emoji: head before anchor
    f.set("a\u{1f600}b", 5, 1);
    let input = f.text_input().expect("described");
    assert_eq!(input.selection, (3, 1));
    // the rectangle is the selection's start
    assert!((input.rect.x - (PAD + CHAR)).abs() < 1e-3);
}

#[test]
fn the_rectangle_follows_lines_and_scrolling() {
    let text: String = (0..20).map(|i| format!("line {i}\n")).collect();
    let mut f = field(&text, 0, 0);
    f.key_with(Key::Down, META);
    let input = f.text_input().expect("described");
    let scroll = f.state.borrow().scroll_offset();
    assert!(scroll > 0.0);
    // the caret is on the last line, which is the field's last visible one
    assert!(
        (input.rect.y - (PAD + 3.0 * LINE)).abs() < 1e-3,
        "{:?}",
        input.rect
    );
}

#[test]
fn a_long_text_is_described_by_a_window_around_the_selection() {
    let text: String = (0..1000).map(|i| format!("l{i:04}\n")).collect();
    assert_eq!(text.len(), 6000);
    let f = field(&text, 3000, 3000);
    let input = f.text_input().expect("described");
    assert!(input.text.len() <= 4096, "{}", input.text.len());
    assert!(input.text.len() >= 2048);
    // the window and the offsets agree: the selection is the head's place
    let window = text
        .find(&input.text)
        .expect("the window is a piece of the text");
    let head: usize = input.text.encode_utf16().count().min(input.selection.1);
    let byte = input
        .text
        .char_indices()
        .nth(head)
        .map_or(input.text.len(), |(i, _)| i);
    assert_eq!(window + byte, 3000);
    assert_eq!(input.selection.0, input.selection.1);
}

#[test]
fn a_selection_inside_a_window_is_clamped_to_it() {
    let text = "x".repeat(10_000);
    let f = field(&text, 0, 10_000);
    let input = f.text_input().expect("described");
    assert!(input.text.len() <= 4096);
    assert!(input.selection.0 <= input.text.len() && input.selection.1 <= input.text.len());
}

#[test]
fn the_description_goes_when_focus_goes() {
    let mut f = Field::with(style(), 1.0, true);
    assert!(f.text_input().is_none(), "unfocused: nothing described");
    f.focus();
    assert!(f.text_input().is_some());
    f.send(pointer_down_n(20.0, 30.0, 1));
    f.send(pointer_up_n(20.0, 30.0, 1));
    assert!(f.text_input().is_none(), "the host is told there is none");
    // and it comes back with focus
    f.focus();
    assert!(f.text_input().is_some());
}

#[test]
fn the_description_follows_edits_and_moves() {
    let mut f = field("", 0, 0);
    f.type_text("ab");
    assert_eq!(
        f.text_input().map(|t| (t.text, t.selection)),
        Some(("ab".to_owned(), (2, 2)))
    );
    f.key(Key::Left);
    assert_eq!(f.text_input().map(|t| t.selection), Some((1, 1)));
    f.key_with(Key::Right, SHIFT);
    f.key_with(Key::Left, SHIFT);
    f.key_with(Key::Left, SHIFT);
    assert_eq!(f.text_input().map(|t| t.selection), Some((1, 0)));
}

#[test]
fn a_batched_ime_range_uses_the_hosts_window() {
    let original = format!("{}XYZ", "a".repeat(5000));
    let mut f = field(&original, original.len(), original.len());
    let input = f.text_input().unwrap();
    assert_eq!(input.text.len(), 2048);
    assert_eq!(&input.text[2045..], "XYZ");
    f.rig.send(common::events::text_commit("!"));
    f.rig.send(commit_replacing("Q", (2046, 2047)));
    f.rig.settle();
    let actual = f.text();
    assert_eq!(&actual[2044..2049], "aaaaa");
    assert_eq!(&actual[4998..], "aaXQZ!");
}

#[test]
fn batched_replacements_follow_the_original_text_through_ordered_edits() {
    let mut f = field("a😀bcde", 0, 0);
    f.rig.send(common::events::text_commit("界"));
    f.rig.send(commit_replacing("X", (1, 3)));
    f.rig.send(commit_replacing("YZ", (6, 7)));
    f.rig.send(compose("k", (1, 1), Some((4, 5))));
    f.rig.send(common::events::text_commit("か"));
    f.rig.settle();
    assert_eq!(f.text(), "界aXbかdYZ");
    assert_eq!(f.state.borrow().undo_steps(), 4);
    f.shortcut('z', META);
    assert_eq!(f.text(), "界aXbcdYZ");
}

#[test]
fn insertions_touching_a_range_stay_outside_it() {
    for (at, expected) in [(1, "a!Xde"), (3, "aX!de")] {
        let mut f = field("abcde", at, at);
        f.rig.send(common::events::text_commit("!"));
        f.rig.send(commit_replacing("X", (1, 3)));
        f.rig.settle();
        assert_eq!(f.text(), expected);
    }
}

#[test]
fn an_overlapping_range_is_rejected_without_losing_other_edits() {
    for event in [
        commit_replacing("X", (1, 4)),
        compose("X", (1, 1), Some((1, 4))),
    ] {
        let mut f = field("abcde", 2, 3);
        let before = composition_ends(&f);
        f.rig.send(common::events::text_commit("!!"));
        f.rig.send(event);
        f.rig.send(commit_replacing("Z", (4, 5)));
        f.rig.settle();
        assert_eq!(f.text(), "ab!!dZ");
        assert_eq!(f.state.borrow().composition(), None);
        assert_eq!(f.state.borrow().undo_steps(), 2);
        assert_eq!(composition_ends(&f), before + 1);
        assert_eq!(f.text_input().unwrap().text, "ab!!dZ");
    }
}

#[test]
fn invalid_replacements_do_not_round_into_other_text() {
    for range in [(0, 2), (3, 4), (5, 6)] {
        let mut f = field("a😀e\u{301}", 0, 0);
        let before = composition_ends(&f);
        f.send(commit_replacing("X", range));
        assert_eq!(f.text(), "a😀e\u{301}");
        assert_eq!(f.state.borrow().undo_steps(), 0);
        assert_eq!(composition_ends(&f), before + 1);
    }
}

#[test]
fn a_replacement_cannot_use_an_unpublished_rewrite() {
    let mut f = field("old", 1, 1);
    let before = composition_ends(&f);
    f.rig.send(commit_replacing("X", (0, 1)));
    f.state.borrow_mut().set_text("new");
    f.rig.settle();
    assert_eq!(f.text(), "new");
    assert_eq!(composition_ends(&f), before + 1);
    f.send(commit_replacing("N", (0, 1)));
    assert_eq!(f.text(), "New");
}

#[test]
fn a_rejected_mark_cannot_commit_at_the_caret_instead() {
    let mut f = field("abc", 1, 2);
    let before = composition_ends(&f);
    f.rig.send(common::events::text_commit("X"));
    f.rig.send(compose("k", (1, 1), Some((1, 2))));
    f.rig.send(compose("ka", (2, 2), None));
    f.rig.send(common::events::text_commit("か"));
    f.rig.send(common::events::text_commit("!"));
    f.rig.settle();
    assert_eq!(f.text(), "aX!c");
    assert_eq!(composition_ends(&f), before + 1);
}

#[test]
fn a_commit_naming_the_mark_is_the_same_undo_step() {
    let mut f = field("abc", 1, 2);
    f.send(compose("k", (1, 1), None));
    f.send(commit_replacing("か", (1, 2)));
    assert_eq!(f.text(), "aかc");
    f.shortcut('z', META);
    assert_eq!(f.text(), "abc");
    assert_eq!(f.selection(), (1, 2));
}

#[test]
fn an_explicit_commit_can_replace_text_beside_the_mark() {
    let mut f = field("abcd", 1, 2);
    f.send(compose("k", (1, 1), Some((1, 2))));
    assert_eq!(f.text(), "akcd");
    f.send(commit_replacing("X", (3, 4)));
    assert_eq!(f.text(), "akcX");
    f.shortcut('z', META);
    assert_eq!(f.text(), "akcd");
    f.shortcut('z', META);
    assert_eq!(f.text(), "abcd");
}

#[test]
fn a_provisional_mark_can_be_updated_and_committed_before_publication() {
    let mut f = field("abc", 1, 1);
    f.rig.send(compose("k", (1, 1), Some((1, 1))));
    f.rig.send(compose("か", (1, 1), None));
    f.rig.send(common::events::text_commit("仮"));
    f.rig.settle();
    assert_eq!(f.text(), "a仮bc");
    assert_eq!(f.state.borrow().undo_steps(), 1);
    f.shortcut('z', META);
    assert_eq!(f.text(), "abc");
}

#[test]
fn a_previous_publication_under_the_same_id_cannot_claim_a_range() {
    let mut f = field("abc", 1, 1);
    let other = field("xyz", 1, 1);
    let before = composition_ends(&f);
    f.rig.send(commit_replacing("X", (1, 2)));
    f.state.swap(&other.state);
    f.rig.settle();
    assert_eq!(f.text(), "xyz");
    assert_eq!(f.text_input().unwrap().text, "xyz");
    assert_eq!(composition_ends(&f), before + 1);
}

#[test]
fn an_adjacent_edit_must_not_split_a_new_cluster() {
    let mut f = field("ab", 1, 1);
    let before = composition_ends(&f);
    f.rig.send(common::events::text_commit("\u{301}"));
    f.rig.send(commit_replacing("X", (0, 1)));
    f.rig.settle();
    assert_eq!(f.text(), "a\u{301}b");
    assert_eq!(composition_ends(&f), before + 1);
}

fn host_mark(f: &Field) -> Option<(usize, usize)> {
    f.rig.script.window(f.rig.window).unwrap().marked_range()
}

#[test]
fn a_rebased_mark_is_named_again_in_the_new_description() {
    let mut f = field("abcde", 0, 0);
    f.rig.send(common::events::text_commit("!"));
    f.rig.send(compose("k", (1, 1), Some((2, 3))));
    f.rig.settle();
    assert_eq!(f.text(), "!abkde");
    assert_eq!(host_mark(&f), Some((3, 4)));
    let range = host_mark(&f);
    f.send(compose("か", (1, 1), range));
    f.type_text("か");
    assert_eq!(f.text(), "!abかde");
    assert_eq!(host_mark(&f), None);
    f.shortcut('z', META);
    assert_eq!(f.text(), "!abcde");
}

#[test]
fn the_retained_mark_moves_with_the_published_window() {
    let original = format!("{}XYZ", "a".repeat(5000));
    let mut f = field(&original, original.len(), original.len());
    f.send(compose("k", (1, 1), Some((2045, 2046))));
    assert_eq!(host_mark(&f), Some((2047, 2048)));
    let range = host_mark(&f);
    f.send(compose("か", (1, 1), range));
    f.type_text("か");
    assert_eq!(&f.text()[4998..], "aaかYZ");
    f.shortcut('z', META);
    assert_eq!(f.text(), original);
}

#[test]
fn a_mark_larger_than_the_window_is_kept_as_one_finished_edit() {
    let mut f = field("abc", 1, 2);
    let before = composition_ends(&f);
    let large = "x".repeat(5000);
    f.send(compose(&large, (5000, 5000), Some((1, 2))));
    assert_eq!(f.state.borrow().composition(), None);
    assert_eq!(host_mark(&f), None);
    assert_eq!(composition_ends(&f), before + 1);
    assert_eq!(f.text(), format!("a{large}c"));
    f.shortcut('z', META);
    assert_eq!(f.text(), "abc");
}

#[test]
fn a_long_preedit_can_use_both_halves_of_the_window() {
    for caret in [0, 3000] {
        let mut f = field(&"a".repeat(6000), 3000, 3000);
        let marked = "k".repeat(3000);
        f.send(compose(&marked, (caret, caret), None));
        let input = f.text_input().unwrap();
        let (from, to) = host_mark(&f).unwrap();
        assert!(input.text.len() <= 4096);
        assert_eq!(&input.text[from..to], marked);
        assert_eq!(input.selection, (from + caret, from + caret));
    }
}

#[test]
fn an_accepted_mark_does_not_survive_an_unpublished_rewrite() {
    let mut f = field("abc", 1, 2);
    f.send(compose("k", (1, 1), Some((1, 2))));
    let before = composition_ends(&f);
    f.rig.send(common::events::text_commit("か"));
    f.state.borrow_mut().set_text("new");
    f.rig.settle();
    assert_eq!(f.text(), "new");
    assert_eq!(composition_ends(&f), before + 1);
    f.type_text("!");
    assert_eq!(f.text(), "new!");
}

#[test]
fn an_accepted_mark_cannot_update_another_state_under_the_same_id() {
    let mut f = field("abc", 1, 2);
    let other = field("xyz", 1, 1);
    f.send(compose("k", (1, 1), Some((1, 2))));
    let before = composition_ends(&f);
    f.rig.send(compose("ka", (2, 2), None));
    f.rig.send(common::events::text_commit("か"));
    f.rig.send(common::events::text_commit("!"));
    f.state.swap(&other.state);
    f.rig.settle();
    assert_eq!(f.text(), "x!yz");
    assert_eq!(composition_ends(&f), before + 1);
    assert_eq!(host_mark(&f), None);
}

#[test]
fn a_mark_before_another_edited_paragraph_keeps_its_own_offsets() {
    let mut f = field("大阪\n雨", 0, 0);
    f.rig.send(commit_replacing("雪", (3, 4)));
    f.rig.send(compose("きょうと", (4, 4), Some((0, 2))));
    f.rig.settle();
    assert_eq!(f.text(), "きょうと\n雪");
    assert_eq!(host_mark(&f), Some((0, 4)));
    f.type_text("京都");
    assert_eq!(f.text(), "京都\n雪");
    f.shortcut('z', META);
    assert_eq!(f.text(), "大阪\n雪");
}

#[test]
fn a_swapped_out_mark_cannot_be_republished_under_the_same_id() {
    let mut f = field("abc", 1, 2);
    f.send(compose("k", (1, 1), Some((1, 2))));
    let other = field("xyz", 0, 1);
    f.state.swap(&other.state);
    f.send(ev_host::Event::Visibility(true));
    f.send(compose("q", (1, 1), Some((0, 1))));
    assert_eq!(f.text(), "qyz");
    assert_eq!(host_mark(&f), Some((0, 1)));
    let before = composition_ends(&f);
    f.state.swap(&other.state);
    f.send(ev_host::Event::Visibility(true));
    assert_eq!(f.text(), "akc");
    assert_eq!(host_mark(&f), None);
    assert_eq!(f.state.borrow().composition(), None);
    assert_eq!(composition_ends(&f), before + 1);
    assert_eq!(f.state.borrow().undo_steps(), 1);
    f.shortcut('z', META);
    assert_eq!(f.text(), "abc");
}

fn edit_on_key(f: &mut Field, mut edit: impl FnMut(&mut ev_ui::TextFieldState) -> bool + 'static) {
    let state = f.state.clone();
    f.rig.app().build = Box::new(move |ui| {
        ui.text_field_with_key(FIELD, &mut state.borrow_mut(), "", &style(), 0, |s| edit(s));
    });
    f.rig.send(common::events::key_down(Key::F(2)));
}

fn marked_history() -> Field {
    let mut f = field("", 0, 0);
    f.type_text("abc");
    f.send(compose("鍵", (1, 1), Some((1, 2))));
    assert_eq!(f.text(), "a鍵c");
    assert_eq!(host_mark(&f), Some((1, 2)));
    f
}

fn check_interrupted_history(mut f: Field) {
    let marked = f.text();
    let mut inserted = marked.clone();
    inserted.insert(f.selection().1, '!');
    f.rig.send(commit_replacing("X", host_mark(&f).unwrap()));
    f.rig.settle();
    assert_eq!(f.text(), "aX!c");
    assert_eq!(host_mark(&f), None);
    for expected in [inserted.as_str(), &marked, "abc", ""] {
        f.shortcut('z', META);
        assert_eq!(f.text(), expected);
    }
    for expected in ["abc", &marked, &inserted, "aX!c"] {
        f.shortcut('z', META | SHIFT);
        assert_eq!(f.text(), expected);
    }
    assert_eq!(f.state.borrow().undo_steps(), 4);
}

#[test]
fn a_paste_before_a_named_commit_keeps_the_mark_in_history() {
    let mut f = marked_history();
    f.rig.script.host_mut().clipboard = Some("!".into());
    f.rig.send(common::events::key_char('v', META));
    check_interrupted_history(f);
}

#[test]
fn a_hook_insert_before_a_named_commit_keeps_the_mark_in_history() {
    let mut f = marked_history();
    let mut first = true;
    edit_on_key(&mut f, move |state| {
        if std::mem::take(&mut first) {
            state.insert("!");
            return true;
        }
        false
    });
    check_interrupted_history(f);
}

#[test]
fn an_interrupted_mark_keeps_its_utf8_bytes_with_either_host_unit() {
    for masked in [false, true] {
        let mut f = field("", 0, 0);
        f.state.borrow_mut().set_secret(masked);
        f.type_text("abc");
        f.send(compose("e\u{301}\u{1f511}", (4, 4), Some((1, 2))));
        assert_eq!(host_mark(&f), Some((1, if masked { 3 } else { 5 })));
        assert_eq!(f.text(), "ae\u{301}\u{1f511}c");
        f.rig.script.host_mut().clipboard = Some("!".into());
        f.rig.send(common::events::key_char('v', META));
        check_interrupted_history(f);
    }
}

#[test]
fn commands_interrupting_a_mark_keep_both_undo_steps() {
    use common::events::{key_char, key_down, key_down_with};

    for (event, after) in [
        (key_down(Key::Backspace), "ac"),
        (key_down(Key::Delete), "a鍵"),
        (key_char('k', CTRL), "a鍵"),
        (key_down_with(Key::Enter, SHIFT), "a鍵\nc"),
    ] {
        let mut f = marked_history();
        let ends = composition_ends(&f);
        f.send(event);
        assert_eq!(f.text(), after);
        assert_eq!(host_mark(&f), None);
        assert_eq!(composition_ends(&f), ends + 1);
        for expected in ["a鍵c", "abc"] {
            f.shortcut('z', META);
            assert_eq!(f.text(), expected);
        }
        for expected in ["a鍵c", after] {
            f.shortcut('z', META | SHIFT);
            assert_eq!(f.text(), expected);
        }
    }
}

#[test]
fn undoing_a_cut_inside_a_mark_restores_the_inner_selection() {
    let mut f = field("abc", 1, 2);
    f.send(compose("鍵盤", (0, 1), Some((1, 2))));
    f.shortcut('x', META);
    assert_eq!(f.text(), "a盤c");
    f.shortcut('z', META);
    assert_eq!(f.text(), "a鍵盤c");
    assert_eq!(f.selection(), (1, 4));
    f.shortcut('z', META);
    assert_eq!(f.text(), "abc");
    assert_eq!(f.selection(), (1, 2));
}

#[test]
fn an_empty_or_refused_paste_preserves_the_live_mark() {
    let mut f = field("", 0, 0);
    *f.state.borrow_mut() = ev_ui::TextFieldState::bounded(5);
    f.set("abc", 1, 2);
    f.send(compose("鍵", (1, 1), Some((1, 2))));
    let ends = composition_ends(&f);
    for text in ["", "!"] {
        f.rig.script.host_mut().clipboard = Some(text.into());
        f.shortcut('v', META);
        assert_eq!(f.text(), "a鍵c");
        assert_eq!(f.state.borrow().undo_steps(), 0);
        assert_eq!(host_mark(&f), Some((1, 2)));
        assert_eq!(composition_ends(&f), ends);
    }
    assert!(f.state.borrow_mut().take_limit_hit());
    f.send(commit_replacing("X", (1, 2)));
    assert_eq!(f.text(), "aXc");
    f.shortcut('z', META);
    assert_eq!(f.text(), "abc");
}

#[test]
fn a_key_hook_cannot_transfer_a_queued_commit_to_a_parked_mark() {
    for handled in [true, false] {
        let mut f = field("xyz", 0, 1);
        f.send(compose("q", (1, 1), Some((0, 1))));
        let mut parked = field("abc", 1, 2);
        parked.send(compose("k", (1, 1), Some((1, 2))));
        let before = composition_ends(&f);
        edit_on_key(&mut f, move |state| {
            std::mem::swap(state, &mut parked.state.borrow_mut());
            handled
        });
        f.rig.send(common::events::text_commit("か"));
        f.rig.send(common::events::text_commit("!"));
        f.rig.settle();
        assert_eq!(f.text(), "ak!c");
        assert_eq!(host_mark(&f), None);
        assert_eq!(composition_ends(&f), before + 1);
    }
}

#[test]
fn a_key_hook_changing_mask_cannot_accept_the_old_continuation() {
    let mut f = field("abc", 1, 2);
    f.send(compose("k", (1, 1), Some((1, 2))));
    let before = composition_ends(&f);
    edit_on_key(&mut f, |state| {
        state.set_secret(true);
        false
    });
    f.rig.send(common::events::text_commit("か"));
    f.rig.send(common::events::text_commit("!"));
    f.rig.settle();
    assert_eq!(f.text(), "ak!c");
    assert_eq!(f.text_input().unwrap().text, "••••");
    assert_eq!(composition_ends(&f), before + 1);
}

#[test]
fn a_whole_text_reset_in_a_key_hook_invalidates_a_queued_composition() {
    let mut f = field("abc", 1, 2);
    edit_on_key(&mut f, |state| {
        state.set_text("new");
        true
    });
    f.rig.send(compose("k", (1, 1), None));
    f.rig.send(common::events::text_commit("か"));
    f.rig.send(common::events::text_commit("!"));
    f.rig.settle();
    assert_eq!(f.text(), "new!");
    assert_eq!(host_mark(&f), None);
}

#[test]
fn a_disjoint_insert_in_a_key_hook_keeps_the_queued_range_mapped() {
    let mut f = field("abc", 0, 0);
    edit_on_key(&mut f, |state| {
        state.insert("!");
        true
    });
    f.rig.send(commit_replacing("X", (2, 3)));
    f.rig.settle();
    assert_eq!(f.text(), "!abX");
}

#[test]
fn a_commit_hook_cannot_apply_an_old_mark_to_rewritten_text() {
    struct Rewrite(bool);
    impl ev_ui::TextFieldHook for Rewrite {
        fn event(
            &mut self,
            _: usize,
            event: &ev_host::Event,
            state: &mut ev_ui::TextFieldState,
        ) -> bool {
            if matches!(event, ev_host::Event::Text(ev_host::TextEvent::Commit(s), _) if s == "か")
            {
                state.set_text("new");
                return self.0;
            }
            false
        }
    }
    for handled in [false, true] {
        let mut f = field("abc", 1, 2);
        f.send(compose("k", (1, 1), Some((1, 2))));
        let before = composition_ends(&f);
        let state = f.state.clone();
        f.rig.app().build = Box::new(move |ui| {
            ui.text_field_with_hook(
                FIELD,
                &mut state.borrow_mut(),
                "",
                &style(),
                &mut Rewrite(handled),
            );
        });
        f.rig.send(common::events::text_commit("か"));
        f.rig.send(common::events::text_commit("!"));
        f.rig.settle();
        assert_eq!(f.text(), "new!");
        assert_eq!(composition_ends(&f), before + 1);
    }
}
