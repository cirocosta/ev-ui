//! The keys of a text field, one behavior each, on plain text, combining
//! marks, emoji sequences and CJK.

// tests build their fixtures with plain arithmetic and formatting
#![allow(
    clippy::format_collect,
    clippy::cast_precision_loss,
    clippy::similar_names
)]

use crate::common;

use common::field::*;
use ev_host::{Key, code};

/// A focused field holding `text`, with the selection `(anchor, head)`.
fn field(text: &str, anchor: usize, head: usize) -> Field {
    let mut f = Field::new();
    f.focus();
    f.set(text, anchor, head);
    f
}

/// e with an acute accent (two scalars), a family of three (one cluster of
/// five scalars), a flag (two scalars), a CJK character.
const MIXED: &str = "e\u{301}\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}\u{1f1e9}\u{1f1ea}\u{4e2d}";
const CLUSTERS: [usize; 5] = [0, 3, 21, 29, 32];

#[test]
fn left_and_right_move_by_grapheme() {
    let mut f = field(MIXED, 0, 0);
    for &at in &CLUSTERS[1..] {
        f.key(Key::Right);
        assert_eq!(f.selection(), (at, at));
    }
    f.key(Key::Right);
    assert_eq!(f.selection(), (32, 32), "the end stays");
    for &at in CLUSTERS[..4].iter().rev() {
        f.key(Key::Left);
        assert_eq!(f.selection(), (at, at));
    }
    f.key(Key::Left);
    assert_eq!(f.selection(), (0, 0), "the start stays");
}

#[test]
fn left_and_right_collapse_a_selection_to_its_edge() {
    let mut f = field("abcdef", 4, 1);
    f.key(Key::Left);
    assert_eq!(f.selection(), (1, 1));
    f.set("abcdef", 1, 4);
    f.key(Key::Right);
    assert_eq!(f.selection(), (4, 4));
    f.set("abcdef", 4, 1);
    f.key(Key::Right);
    assert_eq!(f.selection(), (4, 4));
}

#[test]
fn shift_extends_by_grapheme_in_both_directions() {
    let mut f = field(MIXED, 3, 3);
    f.key_with(Key::Right, SHIFT);
    assert_eq!(f.selection(), (3, 21));
    f.key_with(Key::Left, SHIFT);
    f.key_with(Key::Left, SHIFT);
    assert_eq!(
        f.selection(),
        (3, 0),
        "the anchor stays, the head crosses it"
    );
    assert_eq!(f.state.borrow().selected_text(), "e\u{301}");
}

#[test]
fn alt_arrows_move_by_word() {
    let mut f = field("hello, world  foo", 0, 0);
    f.key_with(Key::Right, ALT);
    assert_eq!(f.selection(), (5, 5), "to the end of the word");
    f.key_with(Key::Right, ALT);
    assert_eq!(f.selection(), (12, 12), "skips the comma and the space");
    f.key_with(Key::Right, ALT);
    assert_eq!(f.selection(), (17, 17));
    f.key_with(Key::Left, ALT);
    assert_eq!(f.selection(), (14, 14), "to the start of the word");
    f.key_with(Key::Left, ALT);
    assert_eq!(f.selection(), (7, 7));
    f.key_with(Key::Left, SHIFT | ALT);
    assert_eq!(f.selection(), (7, 0));
}

#[test]
fn words_of_cjk_and_emoji() {
    // each ideograph is a word of its own to the segmenter
    let mut f = field("\u{4f60}\u{597d} ok", 0, 0);
    f.key_with(Key::Right, ALT);
    assert_eq!(f.selection(), (3, 3));
    f.key_with(Key::Right, ALT);
    assert_eq!(f.selection(), (6, 6));
    f.key_with(Key::Right, ALT);
    assert_eq!(f.selection(), (9, 9));
}

#[test]
fn cmd_arrows_go_to_the_visual_line_edges() {
    // 48 characters fit a line: the 5-character words wrap after 45
    let long = "aaaa ".repeat(20);
    let mut f = field(&long, 0, 0);
    f.key_with(Key::Right, META);
    assert_eq!(f.selection(), (45, 45), "the end of the first visual line");
    f.key_with(Key::Right, META);
    assert_eq!(f.selection(), (45, 45), "still there");
    f.key_with(Key::Left, META);
    assert_eq!(f.selection(), (0, 0));
    // from the middle of the second visual line
    f.set(&long, 50, 50);
    f.key_with(Key::Left, META);
    assert_eq!(f.selection(), (45, 45));
    f.key_with(Key::Right, META | SHIFT);
    assert_eq!(f.selection(), (45, 90));
}

#[test]
fn home_and_end_are_the_line_edges() {
    let mut f = field("one\ntwo three", 7, 7);
    f.key(Key::Home);
    assert_eq!(f.selection(), (4, 4));
    f.key(Key::End);
    assert_eq!(f.selection(), (13, 13));
    f.key_with(Key::Home, SHIFT);
    assert_eq!(f.selection(), (13, 4));
}

#[test]
fn up_and_down_keep_the_preferred_column() {
    let mut f = field("abcdef\nab\nabcdef", 6, 6);
    f.key(Key::Down);
    assert_eq!(f.selection(), (9, 9), "the short line's end");
    f.key(Key::Down);
    assert_eq!(
        f.selection(),
        (16, 16),
        "back to the column of the first line"
    );
    f.key(Key::Up);
    f.key(Key::Up);
    assert_eq!(f.selection(), (6, 6));
    f.key_with(Key::Down, SHIFT);
    assert_eq!(f.selection(), (6, 9));
}

#[test]
fn up_and_down_cross_soft_wraps() {
    let long = "aaaa ".repeat(20);
    let mut f = field(&long, 2, 2);
    f.key(Key::Down);
    assert_eq!(
        f.selection(),
        (47, 47),
        "the same column, one visual line down"
    );
    f.key(Key::Up);
    assert_eq!(f.selection(), (2, 2));
}

#[test]
fn up_on_the_first_line_and_down_on_the_last_go_to_the_ends() {
    let mut f = field("abc\ndef", 5, 5);
    f.key(Key::Up);
    f.key(Key::Up);
    assert_eq!(f.selection(), (0, 0));
    f.key(Key::Down);
    f.key(Key::Down);
    assert_eq!(f.selection(), (7, 7));
}

#[test]
fn cmd_up_and_down_go_to_the_document_ends() {
    let mut f = field("abc\ndef\nghi", 5, 5);
    f.key_with(Key::Up, META);
    assert_eq!(f.selection(), (0, 0));
    f.key_with(Key::Down, META);
    assert_eq!(f.selection(), (11, 11));
    f.key_with(Key::Up, META | SHIFT);
    assert_eq!(f.selection(), (11, 0));
}

#[test]
fn page_keys_move_by_the_visible_lines() {
    // the field shows 4 lines
    let text: String = (0..12).map(|i| format!("line{i}\n")).collect();
    let mut f = field(&text, 0, 0);
    f.key(Key::PageDown);
    assert_eq!(f.selection(), (24, 24), "four lines down");
    f.key(Key::PageUp);
    assert_eq!(f.selection(), (0, 0));
    f.key_with(Key::PageDown, SHIFT);
    assert_eq!(f.selection(), (0, 24));
    f.set(&text, 0, 0);
    for _ in 0..4 {
        f.key(Key::PageDown);
    }
    assert_eq!(f.selection().0, text.len(), "past the last line: the end");
}

#[test]
fn page_keys_count_whole_lines_at_fractional_heights() {
    let text = "a\n".repeat(20);
    for scale in [1.0, 1.5, 2.0] {
        let mut style = style();
        style.text.line_height = 10.9;
        style.max_lines = 3;
        let mut f = Field::with(style, scale, false);
        f.focus();
        f.set(&text, 0, 0);
        f.key(Key::PageDown);
        let down = f.selection();
        f.set(&text, 12, 12);
        f.key(Key::PageUp);
        assert_eq!((down, f.selection()), ((6, 6), (6, 6)), "{scale}x");
    }
}

#[test]
fn page_keys_count_wrapped_and_hard_lines() {
    // six additions can undershoot, overshoot or equal six times the height.
    for height in [12.1, 17.1, 10.9, 13.6875, 0.75] {
        for scale in [1.0, 1.5, 2.0] {
            let mut style = style();
            style.text.line_height = height;
            style.max_lines = 6;
            let mut f = Field::with(style, scale, false);
            f.click_at(PAD + 1.0, PAD + height * 0.5);
            for rows in [6, 3, 9] {
                // the fixture wraps after 48 glyphs. end partway along the
                // last line so landing on that line differs from reaching EOF.
                for (text, stride) in [
                    ("x".repeat(48 * (rows - 1) + 10), 48),
                    ("a\n".repeat(rows - 1) + "a", 2),
                ] {
                    let end = text.len();
                    f.set(&text, 0, 0);
                    f.key(Key::PageDown);
                    let down = f.selection();
                    f.set(&text, end, end);
                    f.key(Key::PageUp);
                    let to = end.min(6 * stride);
                    assert_eq!(
                        (down, f.selection()),
                        ((to, to), (end - to, end - to)),
                        "{rows} rows at {height}, {scale}x, stride {stride}"
                    );
                }
            }
        }
    }
}

#[test]
fn page_keys_use_the_short_page_before_a_queued_edit() {
    for (minimum, expected) in [(1, 18), (3, 16)] {
        let mut style = style();
        style.min_lines = minimum;
        let mut f = Field::with(style, 1.0, false);
        f.focus();
        f.set("a\n", 2, 2);
        f.rig.send(common::events::text_commit(&"a\n".repeat(10)));
        f.key(Key::PageUp);
        assert_eq!(f.selection(), (expected, expected), "minimum {minimum}");
    }
}

#[test]
fn backspace_and_delete_take_a_whole_cluster() {
    let mut f = field(MIXED, 32, 32);
    f.key(Key::Backspace);
    assert_eq!(f.text(), &MIXED[..29]);
    f.key(Key::Backspace);
    assert_eq!(f.text(), &MIXED[..21], "the flag goes whole");
    f.key(Key::Backspace);
    assert_eq!(f.text(), &MIXED[..3], "the family goes whole");
    f.key(Key::Backspace);
    assert_eq!(f.text(), "", "the letter and its accent go together");
    f.key(Key::Backspace);
    assert_eq!(f.text(), "");

    let mut f = field(MIXED, 3, 3);
    f.key(Key::Delete);
    assert_eq!(f.text(), format!("{}{}", &MIXED[..3], &MIXED[21..]));
    assert_eq!(f.selection(), (3, 3));
    let mut f = field("ab", 2, 2);
    f.key(Key::Delete);
    assert_eq!(f.text(), "ab", "nothing after the caret");
}

#[test]
fn deleting_a_selection_ignores_the_unit() {
    let mut f = field("hello world", 2, 8);
    f.key_with(Key::Backspace, ALT);
    assert_eq!(f.text(), "herld");
    assert_eq!(f.selection(), (2, 2));
}

#[test]
fn alt_backspace_and_delete_take_a_word() {
    let mut f = field("one two  three", 14, 14);
    f.key_with(Key::Backspace, ALT);
    assert_eq!(f.text(), "one two  ");
    f.key_with(Key::Backspace, ALT);
    assert_eq!(f.text(), "one ");
    let mut f = field("one two  three", 3, 3);
    f.key_with(Key::Delete, ALT);
    assert_eq!(f.text(), "one  three");
}

#[test]
fn cmd_backspace_deletes_to_the_line_start() {
    let mut f = field("first\nsecond line", 12, 12);
    f.key_with(Key::Backspace, META);
    assert_eq!(f.text(), "first\n line");
    f.key_with(Key::Backspace, META);
    assert_eq!(
        f.text(),
        "first line",
        "at a line start it takes the newline"
    );
    // a wrapped line: only back to the visual line's start
    let long = "aaaa ".repeat(20);
    let mut f = field(&long, 50, 50);
    f.key_with(Key::Backspace, META);
    assert_eq!(f.text(), format!("{}{}", &long[..45], &long[50..]));
}

#[test]
fn ctrl_k_kills_to_the_paragraph_end() {
    let mut f = field("one two\nthree", 4, 4);
    f.shortcut('k', CTRL);
    assert_eq!(f.text(), "one \nthree");
    f.shortcut('k', CTRL);
    assert_eq!(f.text(), "one three", "at the end it takes the newline");
    f.set("end", 3, 3);
    f.shortcut('k', CTRL);
    assert_eq!(f.text(), "end");
}

#[test]
fn ctrl_k_takes_the_selection_like_every_other_delete() {
    // whichever end the caret is at
    for (anchor, head) in [(4, 7), (7, 4)] {
        let mut f = field("one two three", anchor, head);
        f.shortcut('k', CTRL);
        assert_eq!(f.text(), "one  three", "selected {anchor} to {head}");
        assert_eq!(f.selection(), (4, 4));
    }
}

#[test]
fn ctrl_k_over_lines_and_clusters_can_be_undone_and_redone() {
    let selected = format!("{MIXED}\n東京");
    let text = format!("pre {selected} post");
    let (head, anchor) = (4, 4 + selected.len());
    let mut f = field(&text, anchor, head);
    f.shortcut('k', CTRL);
    assert_eq!(
        (f.text().as_str(), f.selection()),
        ("pre  post", (head, head))
    );
    f.shortcut('z', META);
    assert_eq!((f.text(), f.selection()), (text, (anchor, head)));
    f.shortcut('z', META | SHIFT);
    assert_eq!(
        (f.text().as_str(), f.selection()),
        ("pre  post", (head, head))
    );
}

#[test]
fn cmd_a_selects_all_by_character_and_by_code() {
    let mut f = field("abc def", 1, 1);
    f.shortcut('a', META);
    assert_eq!(f.selection(), (0, 7));
    f.set("abc def", 1, 1);
    // a Cyrillic layout types a letter that is not Latin; the key is A's
    f.shortcut_coded('\u{444}', code::A, META);
    assert_eq!(f.selection(), (0, 7));
    // a Dvorak key at A's place does not type 'a'... and one at C's place
    // that types 'j' is not Copy
    f.set("abc def", 1, 1);
    f.shortcut_coded('j', code::C, META);
    assert_eq!(f.selection(), (1, 1));
}

#[test]
fn enter_submits_and_shift_or_alt_enter_insert_a_newline() {
    let mut f = field("ab", 1, 1);
    f.key(Key::Enter);
    assert!(f.response().submitted);
    assert_eq!(f.text(), "ab");
    f.key_with(Key::Enter, SHIFT);
    assert_eq!(f.text(), "a\nb");
    assert!(!f.response().submitted);
    f.key_with(Key::Enter, ALT);
    assert_eq!(f.text(), "a\n\nb");
    assert_eq!(f.selection(), (3, 3));
}

#[test]
fn cmd_enter_mode_inserts_a_newline_on_enter() {
    let style = TextFieldStyleExt::with_submit(Submit::CmdEnter);
    let mut f = Field::with(style, 1.0, false);
    f.focus();
    f.type_text("ab");
    f.key(Key::Enter);
    assert_eq!(f.text(), "ab\n");
    assert!(!f.response().submitted);
    f.key_with(Key::Enter, META);
    assert!(f.response().submitted);
    assert_eq!(f.text(), "ab\n");
}

#[test]
fn never_mode_only_inserts_newlines() {
    let style = TextFieldStyleExt::with_submit(Submit::Never);
    let mut f = Field::with(style, 1.0, false);
    f.focus();
    f.key(Key::Enter);
    f.key_with(Key::Enter, META);
    assert!(!f.response().submitted);
    assert_eq!(f.text(), "\n");
}

#[test]
fn a_single_line_field_has_no_newlines() {
    let mut f = Field::single();
    f.focus();
    f.type_text("ab");
    f.key_with(Key::Enter, SHIFT);
    assert_eq!(f.text(), "ab", "Shift-Enter does nothing");
    assert_eq!(f.app_events(), 1, "and the application gets it");
    f.key(Key::Enter);
    assert!(f.response().submitted);
    // a paste or a commit with newlines is flattened
    f.type_text("x\ny");
    assert_eq!(f.text(), "abx y");
}

#[test]
fn tab_moves_focus_unless_the_field_wants_tabs() {
    let mut f = Field::with(style(), 1.0, true);
    f.focus();
    f.key(Key::Tab);
    assert!(!f.response().focused, "focus moved on");
    assert_eq!(f.text(), "");

    let wants = TextFieldStyleExt::wants_tabs();
    let mut f = Field::with(wants, 1.0, true);
    f.focus();
    f.type_text("a");
    f.key(Key::Tab);
    assert!(f.response().focused);
    assert_eq!(f.text(), "a\t");
    // Shift-Tab is not a tab: it is left alone, and the toolkit does not
    // take it either while the field wants tabs
    f.key_with(Key::Tab, SHIFT);
    assert_eq!(f.text(), "a\t");
    assert!(f.response().focused);
}

#[test]
fn escape_is_reported() {
    let mut f = field("ab", 1, 1);
    f.key(Key::Escape);
    assert!(f.response().escaped);
    assert_eq!(f.text(), "ab");
}

#[test]
fn keys_the_field_does_not_handle_go_to_the_application() {
    let mut f = field("ab", 1, 1);
    f.key(Key::F(5));
    f.shortcut('s', META);
    f.key_with(Key::Left, CTRL | ALT);
    assert_eq!(f.app_events(), 3);
    assert_eq!(f.selection(), (1, 1));
    // and the frames' key lists had them
    assert_eq!(f.seen.borrow().keys.len(), 3);
}

#[test]
fn keys_the_field_handles_reach_neither_the_application_nor_input_keys() {
    let mut f = field("ab", 1, 1);
    f.rig.send(common::events::key_down(Key::Left));
    f.rig.send(common::events::key_down(Key::F(5)));
    f.rig.settle();
    assert_eq!(f.app_events(), 1, "only F5 was delivered");
    let keys: Vec<Key> = f.seen.borrow().keys.iter().map(|k| k.key).collect();
    assert_eq!(keys, vec![Key::F(5)], "Left was taken out of Input::keys");
}

#[test]
fn key_ups_and_modifier_keys_are_left_alone() {
    let mut f = field("ab", 1, 1);
    f.send(common::events::key_up(Key::Left));
    f.key(Key::Shift);
    assert_eq!(f.selection(), (1, 1));
}

#[test]
fn text_events_insert_and_keys_never_do() {
    let mut f = field("", 0, 0);
    // a plain character key that carried text but reached us as a Key: a
    // command at most, never an insertion
    f.send(common::events::key_char('x', NONE));
    assert_eq!(f.text(), "");
    f.type_text("x");
    assert_eq!(f.text(), "x");
}

/// Style builders the tests share.
struct TextFieldStyleExt;

impl TextFieldStyleExt {
    fn with_submit(submit: Submit) -> ev_ui::TextFieldStyle {
        ev_ui::TextFieldStyle { submit, ..style() }
    }

    fn wants_tabs() -> ev_ui::TextFieldStyle {
        ev_ui::TextFieldStyle {
            wants_tabs: true,
            ..style()
        }
    }
}

use ev_ui::Submit;

#[test]
fn enter_and_space_do_not_click_a_focused_field() {
    let mut f = field("ab", 1, 1);
    f.key(Key::Enter);
    assert!(!f.response().response.clicked());
    f.key(Key::Space);
    assert!(!f.response().response.clicked());
    assert_eq!(
        f.text(),
        "ab",
        "a Space key is a command, text comes as text"
    );
}

#[cfg(all(target_os = "linux", feature = "linux-preview"))]
#[test]
fn linux_control_navigates_and_deletes_words_and_reaches_document_edges() {
    let mut f = field("one two\nthree", 0, 0);
    f.key_with(Key::Right, CTRL);
    assert_eq!(f.selection(), (3, 3));
    f.key_with(Key::Left, CTRL | SHIFT);
    assert_eq!(f.selection(), (3, 0));
    f.key_with(Key::End, CTRL);
    assert_eq!(f.selection(), (13, 13));
    f.key_with(Key::Backspace, CTRL);
    assert_eq!(f.text(), "one two\n");
    f.key_with(Key::Home, CTRL);
    f.key_with(Key::Delete, CTRL);
    assert_eq!(f.text(), " two\n");
    assert_eq!(f.app_events(), 0);
}
