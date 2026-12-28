//! The pointer in a text field: clicks, shift-click, double and triple
//! click, drags, drags past the edge, and the cursor.

// tests build their fixtures with plain arithmetic and formatting
#![allow(
    clippy::format_collect,
    clippy::cast_precision_loss,
    clippy::similar_names
)]

use crate::common;

use common::events::{pointer_down_n, pointer_move, pointer_up_n, pointer_with, resized, scroll};
use common::field::*;
use ev_host::{Cursor, Event, Modifiers, PointerKind};
use ev_ui::TextFieldState;
use std::time::Duration;

fn field(text: &str) -> Field {
    let mut f = Field::new();
    f.focus();
    f.set(text, 0, 0);
    f
}

fn long() -> String {
    "aaaa ".repeat(20)
}

#[test]
fn a_click_places_the_caret_at_the_nearest_boundary() {
    let mut f = field("hello world");
    // the left half of the fourth character is before it, the right half after
    f.click_at(Field::x_of(3) + 1.0, Field::y_of(0));
    assert_eq!(f.selection(), (3, 3));
    f.click_at(Field::x_of(3) + 4.0, Field::y_of(0));
    assert_eq!(f.selection(), (4, 4));
    // past the end of the line: the end
    f.click_at(250.0, Field::y_of(0));
    assert_eq!(f.selection(), (11, 11));
    // the caret is drawn there, 1.5 px wide
    let caret = f.drawn.borrow().caret.clone();
    assert_eq!(caret.len(), 1);
    assert!((caret[0][0] - Field::x_of(11)).abs() < 1.0);
    assert!(
        (caret[0][2] - 2.0).abs() < 1e-3,
        "1.5 px at scale 1 snaps to 2"
    );
}

#[test]
fn a_click_at_a_soft_wrap_keeps_the_side_it_was_on() {
    // a word wider than the line breaks inside: 48 characters fit
    let text = "a".repeat(100);
    let mut f = field(&text);
    // past the end of the first visual line: the wrap point, upstream
    f.click_at(299.0, Field::y_of(0));
    assert_eq!(f.selection(), (48, 48));
    let up = f.drawn.borrow().caret[0];
    assert!((up[1] - PAD).abs() < 1e-3, "the caret is on the first line");
    assert!(up[0] > 280.0, "at the end of it");
    // the start of the second line: the same index, downstream
    f.click_at(Field::x_of(0) + 1.0, Field::y_of(1));
    assert_eq!(f.selection(), (48, 48));
    let down = f.drawn.borrow().caret[0];
    assert!(
        (down[1] - (PAD + LINE)).abs() < 1e-3,
        "the caret is on the second line"
    );
}

#[test]
fn shift_click_extends_from_the_anchor() {
    let mut f = field("hello world");
    f.click_at(Field::x_of(2) + 1.0, Field::y_of(0));
    f.press_at(Field::x_of(8) + 1.0, Field::y_of(0), 1, SHIFT);
    assert_eq!(f.selection(), (2, 8));
    f.press_at(Field::x_of(0) + 1.0, Field::y_of(0), 1, SHIFT);
    assert_eq!(
        f.selection(),
        (2, 0),
        "the anchor stays when the head crosses it"
    );
}

#[test]
fn double_click_selects_a_word_and_dragging_extends_by_words() {
    let mut f = field("hello big world");
    let at = (Field::x_of(7), Field::y_of(0));
    f.send(pointer_down_n(at.0, at.1, 2));
    assert_eq!(f.selection(), (6, 9), "the word under the pointer");
    // drag into the next word: both words, up to its end
    f.send(pointer_move(Field::x_of(11), Field::y_of(0)));
    assert_eq!(f.selection(), (6, 15));
    // and back before the word: down to its start, the origin word kept
    f.send(pointer_move(Field::x_of(1), Field::y_of(0)));
    assert_eq!(f.selection(), (9, 0));
    f.send(pointer_up_n(Field::x_of(1), Field::y_of(0), 2));
    assert_eq!(f.selection(), (9, 0));
}

#[test]
fn double_click_takes_the_word_under_either_half_of_its_last_letter() {
    let mut f = field("hello big world");
    let y = Field::y_of(0);
    for x in [Field::x_of(8) + 1.0, Field::x_of(9) - 1.0] {
        f.send(pointer_down_n(x, y, 2));
        assert_eq!(f.selection(), (6, 9), "pressed at {x}");
        // the last half letter of the word before it is that word too
        f.send(pointer_move(Field::x_of(5) - 1.0, y));
        assert_eq!(f.selection(), (9, 0), "dragged from {x}");
        // left of the line is still its first word
        f.send(pointer_move(-20.0, y));
        assert_eq!(f.selection(), (9, 0));
        f.send(pointer_up_n(-20.0, y, 2));
    }
}

#[test]
fn double_click_on_a_decomposed_last_letter_takes_the_whole_word() {
    // the accent is a scalar of its own in the cell of its letter
    let mut f = field("go cafe\u{301} now");
    let y = Field::y_of(0);
    for x in [Field::x_of(6) + 1.0, Field::x_of(7) - 1.0] {
        f.send(pointer_down_n(x, y, 2));
        assert_eq!(f.state.borrow().selected_text(), "cafe\u{301}");
        f.send(pointer_up_n(x, y, 2));
    }
}

#[test]
fn double_click_past_a_soft_wrap_stays_on_its_line() {
    // the hyphen ends the first visual line without a hanging space
    let text = format!("{}-{}", "a".repeat(40), "b".repeat(20));
    let mut f = field(&text);
    f.send(pointer_down_n(290.0, Field::y_of(0), 2));
    assert_eq!(f.selection(), (40, 41));
    f.send(pointer_up_n(290.0, Field::y_of(0), 2));
    f.send(pointer_down_n(Field::x_of(0) + 1.0, Field::y_of(1), 2));
    assert_eq!(f.selection(), (41, 61));
}

#[test]
fn triple_click_selects_a_paragraph_and_dragging_extends_by_paragraphs() {
    let mut f = field("one two\nthree four\nfive");
    f.send(pointer_down_n(Field::x_of(2), Field::y_of(1), 3));
    assert_eq!(f.selection(), (8, 19), "the paragraph with its newline");
    f.send(pointer_move(Field::x_of(2), Field::y_of(2)));
    assert_eq!(f.selection(), (8, 23));
    f.send(pointer_move(Field::x_of(2), Field::y_of(0)));
    assert_eq!(f.selection(), (19, 0));
    f.send(pointer_up_n(Field::x_of(2), Field::y_of(0), 3));
    // the fourth click starts over with a caret
    f.send(pointer_down_n(Field::x_of(2), Field::y_of(0), 4));
    assert_eq!(f.selection(), (2, 2));
}

#[test]
fn dragging_selects_across_wrapped_lines() {
    let text = long();
    let mut f = field(&text);
    f.send(pointer_down_n(Field::x_of(2) + 1.0, Field::y_of(0), 1));
    f.send(pointer_move(Field::x_of(10) + 1.0, Field::y_of(1)));
    assert_eq!(f.selection(), (2, 55));
    let rects = f.drawn.borrow().selection.clone();
    assert_eq!(rects.len(), 2, "one rectangle per visual line");
    // the first runs from character 2 to the end of its line, the second
    // from the start of the next to character 10
    assert!((rects[0][0] - Field::x_of(2)).abs() < 1e-3);
    assert!((rects[0][1] - PAD).abs() < 1e-3);
    assert!((rects[1][0] - PAD).abs() < 1e-3);
    assert!((rects[1][1] - (PAD + LINE)).abs() < 1e-3);
    assert!((rects[1][2] - 10.0 * CHAR).abs() < 1e-3);
    f.send(pointer_up_n(Field::x_of(10) + 1.0, Field::y_of(1), 1));
    // after the release, moving does nothing
    f.send(pointer_move(Field::x_of(20), Field::y_of(1)));
    assert_eq!(f.selection(), (2, 55));
}

#[test]
fn replacing_the_text_ends_the_previous_drag() {
    let line = "abcdefghijklmnopqrst\n";
    let text = line.repeat(512);
    let x = Field::x_of(1);
    let y = Field::y_of(0);
    let selections = [false, true].map(|moved| {
        let mut f = field(&text);
        f.key_with(ev_host::Key::Down, META);
        f.send(pointer_down_n(Field::x_of(9), y, 1));
        let at = text.len() - 3 * line.len() + 9;
        assert_eq!(f.selection(), (at, at));

        f.state.borrow_mut().set_text("abcdefg");
        f.state.borrow_mut().select(0, 0);
        if moved {
            f.rig.send(pointer_move(x, y));
        }
        f.send(pointer_up_n(x, y, 1));
        let selection = f.selection();
        f.click_at(x, y);
        assert_eq!(f.selection(), (1, 1));
        selection
    });
    assert_eq!(selections, [(0, 0); 2]);
}

#[test]
fn replacing_the_text_stops_edge_scrolling_while_held() {
    let mut f = field(&"old\n".repeat(20));
    let x = Field::x_of(1);
    f.send(pointer_down_n(x, Field::y_of(0), 1));
    f.rig.send(pointer_move(x, 200.0));
    assert!(f.rig.frame());
    assert!(f.rig.wants_frame());

    f.state.borrow_mut().set_text("abcdefg");
    assert!(f.rig.frame());
    assert_eq!(f.selection(), (7, 7));
    assert!(!f.rig.wants_frame());
}

#[test]
fn editing_and_rejected_replacements_keep_the_drag() {
    let mut f = Field::new();
    *f.state.borrow_mut() = ev_ui::TextFieldState::bounded(8);
    f.focus();
    f.set("abcdefg", 0, 0);
    let y = Field::y_of(0);
    f.send(pointer_down_n(Field::x_of(3), y, 1));
    f.state.borrow_mut().insert("!");
    f.send(pointer_move(Field::x_of(5), y));
    assert_eq!(f.selection(), (3, 5));

    f.state.borrow_mut().set_text("too large");
    assert!(f.state.borrow_mut().take_limit_hit());
    f.send(pointer_up_n(Field::x_of(1), y, 1));
    assert_eq!(f.text(), "abc!defg");
    assert_eq!(f.selection(), (3, 1));
}

#[test]
fn dragging_past_the_bottom_edge_scrolls_while_held() {
    let text: String = (0..20).map(|i| format!("line {i}\n")).collect();
    let mut f = field(&text);
    // the field shows four lines
    assert!((f.rect().h - (4.0 * LINE + 2.0 * PAD)).abs() < 1e-3);
    f.send(pointer_down_n(Field::x_of(2), Field::y_of(0), 1));
    let before = f.state.borrow().scroll_offset();
    f.rig.send(pointer_move(Field::x_of(2), 200.0));
    // the first frame notices the pointer; the ones after it scroll
    assert!(f.rig.frame());
    let mut last = before;
    let mut head = 0;
    for _ in 0..6 {
        assert!(f.rig.frame(), "the held pointer keeps asking for frames");
        let now = f.state.borrow().scroll_offset();
        assert!(now > last, "scrolled further: {last} -> {now}");
        last = now;
        let (_, h) = f.selection();
        assert!(h >= head, "the head follows the scroll");
        head = h;
    }
    assert!(head > 14, "the selection grew with the scroll");
    // the release ends it
    f.rig.send(pointer_up_n(Field::x_of(2), 200.0, 1));
    f.rig.settle();
    assert!(!f.rig.wants_frame());
    let held = f.state.borrow().scroll_offset();
    f.advance(std::time::Duration::from_millis(100));
    assert_eq!(f.state.borrow().scroll_offset(), held);
}

#[test]
fn dragging_past_the_top_edge_scrolls_up() {
    let text: String = (0..20).map(|i| format!("line {i}\n")).collect();
    let mut f = field(&text);
    f.key_with(ev_host::Key::Down, META);
    assert!(f.state.borrow().scroll_offset() > 0.0);
    let start = f.state.borrow().scroll_offset();
    f.send(pointer_down_n(Field::x_of(2), Field::y_of(3), 1));
    f.rig.send(pointer_move(Field::x_of(2), -50.0));
    for _ in 0..4 {
        f.rig.frame();
    }
    assert!(f.state.borrow().scroll_offset() < start);
}

/// Draws the frames of a held drag until the driver is idle, and checks
/// that nothing but the blink of the caret, every 500 ms, asks for more.
fn hold(f: &mut Field) {
    f.rig.settle();
    let ticks = (0..30).filter(|_| {
        f.rig.script.advance(Duration::from_millis(16));
        f.rig.frame()
    });
    assert!(ticks.count() <= 1, "a still pointer draws no frames");
}

#[test]
fn a_press_held_in_the_padding_draws_no_frames_without_text_to_scroll_to() {
    for single in [false, true] {
        let mut f = if single {
            Field::single()
        } else {
            Field::new()
        };
        f.focus();
        f.set("hello", 0, 0);
        // the padding above, below, before and after the text
        for (x, y) in [(20.0, 1.0), (20.0, 21.0), (1.0, 11.0), (299.0, 11.0)] {
            f.rig.send(pointer_down_n(x, y, 1));
            hold(&mut f);
            f.send(pointer_up_n(x, y, 1));
        }
    }
}

#[test]
fn a_drag_held_past_an_edge_stops_drawing_at_the_end_of_the_text() {
    let text: String = (0..20).map(|i| format!("line {i}\n")).collect();
    let mut f = field(&text);
    f.send(pointer_down_n(Field::x_of(2), Field::y_of(0), 1));
    f.rig.send(pointer_move(Field::x_of(2), 200.0));
    hold(&mut f);
    assert_eq!(f.state.borrow().scroll_offset(), 17.0 * LINE);
    assert_eq!(f.selection(), (2, text.len()));
    // the same press goes on in the other direction
    f.rig.send(pointer_move(Field::x_of(4), -200.0));
    hold(&mut f);
    assert_eq!(f.state.borrow().scroll_offset(), 0.0);
    assert_eq!(f.selection(), (2, 4));
}

#[test]
fn a_drag_held_past_an_edge_of_a_single_line_stops_at_its_ends() {
    let mut f = Field::single();
    f.focus();
    f.set(&"abcde".repeat(20), 0, 0);
    f.rig
        .send(pointer_down_n(Field::x_of(2), Field::y_of(0), 1));
    f.rig.send(pointer_move(340.0, Field::y_of(0)));
    hold(&mut f);
    // the text and the room for the caret, less the viewport
    let end = 100.0 * CHAR + 2.0 - 292.0;
    assert_eq!(f.state.borrow().scroll_offset(), end);
    assert_eq!(f.selection(), (2, 100));
    // the same press at another width, and then in the other direction
    for (width, x) in [(200.0, 240.0), (400.0, 440.0)] {
        f.send(resized(width, 400.0, 1.0));
        f.rig.send(pointer_move(x, Field::y_of(0)));
        hold(&mut f);
        assert_eq!(f.state.borrow().scroll_offset(), end + 300.0 - width);
        assert_eq!(f.selection(), (2, 100));
    }
    f.rig.send(pointer_move(-40.0, Field::y_of(0)));
    hold(&mut f);
    assert_eq!(f.state.borrow().scroll_offset(), 0.0);
    assert_eq!(f.selection(), (2, 0));
}

#[test]
fn a_drag_held_past_the_bottom_reaches_the_end_of_a_draft_still_measuring() {
    // every estimate is one row short, so the end moves away meanwhile
    let line = format!("{}\n", "abcdefghij".repeat(6));
    let text = line.repeat(1500);
    let mut f = Field::new();
    f.focus();
    f.state.borrow_mut().set_text(&text);
    f.state.borrow_mut().select(0, 0);
    f.rig.send(Event::Visibility(true));
    assert!(f.rig.frame());
    assert!(f.rig.wants_frame(), "the rest is not measured yet");
    f.rig
        .send(pointer_down_n(Field::x_of(2), Field::y_of(0), 1));
    f.rig.send(pointer_move(Field::x_of(2), 9000.0));
    let mut drawn = 0;
    while f.rig.frame() {
        f.rig.script.advance(Duration::from_millis(16));
        drawn += 1;
        assert!(drawn < 5000, "the drag never ends");
    }
    hold(&mut f);
    assert_eq!(f.selection(), (2, text.len()));
    let end = (2.0 * 1500.0 + 1.0 - 4.0) * LINE;
    assert_eq!(f.state.borrow().scroll_offset(), end);
}

#[test]
fn the_cursor_is_an_i_beam_over_the_field_only() {
    let mut f = Field::with(style(), 1.0, true);
    f.send(pointer_move(20.0, 10.0));
    let cursor = |f: &Field| {
        f.rig
            .script
            .window(f.rig.window)
            .map(ev_host::ScriptWindow::cursor)
    };
    assert_eq!(cursor(&f), Some(Cursor::IBeam));
    // over the button below it: the pointing hand
    f.send(pointer_move(20.0, 22.0 + 10.0));
    assert_ne!(cursor(&f), Some(Cursor::IBeam));
    f.send(pointer_move(250.0, 200.0));
    assert_eq!(cursor(&f), Some(Cursor::Arrow));
}

#[test]
fn a_secondary_press_does_not_move_the_caret() {
    let mut f = field("hello");
    f.send(pointer_with(
        PointerKind::Down,
        Field::x_of(2),
        Field::y_of(0),
        1,
        Modifiers::NONE,
    ));
    f.send(pointer_up_n(Field::x_of(2), Field::y_of(0), 1));
    assert_eq!(f.selection(), (2, 2));
    f.send(common::events::right_down(Field::x_of(4), Field::y_of(0)));
    f.send(common::events::right_up(Field::x_of(4), Field::y_of(0)));
    assert_eq!(f.selection(), (2, 2));
}

#[test]
fn a_click_lands_on_the_text_drawn_after_a_one_line_field_widens() {
    let mut f = Field::with(single_style(), 1.0, false);
    f.focus();
    f.type_text(&"abcde".repeat(20));
    // the pointer rests in the field, so the press is the next event
    let (at, y) = (100.0, Field::y_of(0));
    f.send(pointer_move(at, y));
    f.send(resized(400.0, 400.0, 1.0));
    // the caret is drawn after the hundred characters, so this is where
    // the first of them starts
    let start = f.drawn.borrow().caret[0][0] - 600.0;
    f.send(pointer_down_n(at, y, 1));
    f.send(pointer_up_n(at, y, 1));
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let under = ((at - start) / 6.0).round() as usize;
    assert_eq!(f.selection(), (under, under));
}

#[test]
fn a_wheel_moves_the_text_drawn_after_a_one_line_field_widens() {
    let mut f = Field::with(single_style(), 1.0, false);
    f.focus();
    f.type_text(&"abcde".repeat(20));
    f.send(resized(400.0, 400.0, 1.0));
    let before = f.drawn.borrow().caret[0][0];
    f.send(scroll(100.0, Field::y_of(0), 10.0, 0.0));
    assert_eq!(f.drawn.borrow().caret[0][0], before + 10.0);
}

#[test]
fn a_held_edge_drag_moves_on_the_first_frame_after_a_field_widens() {
    let mut f = Field::with(single_style(), 1.0, false);
    f.focus();
    f.type_text(&"abcde".repeat(20));
    f.rig.send(pointer_down_n(1.0, Field::y_of(0), 1));
    assert!(f.rig.frame());
    f.rig.send(resized(400.0, 400.0, 1.0));
    // the frame of the new size can still scroll by the old width
    assert!(f.rig.frame());
    let widest = 600.0 + 2.0 - 392.0;
    assert!(f.rig.frame());
    assert!(f.state.borrow().scroll_offset() < widest);
}

#[test]
fn a_restored_draft_keeps_its_own_scroll_under_the_wheel() {
    // the field shows a short text, and then a long one that was put away
    let mut f = Field::single();
    f.focus();
    f.type_text(&"abcde".repeat(20));
    let mut other = TextFieldState::new();
    other.set_text("short");
    std::mem::swap(&mut *f.state.borrow_mut(), &mut other);
    f.rig.send(ev_host::Event::Visibility(true));
    f.rig.settle();
    let end = other.scroll_offset();
    assert_eq!(end, 600.0 + 2.0 - 292.0);
    *f.state.borrow_mut() = other;
    f.send(scroll(100.0, Field::y_of(0), 10.0, 0.0));
    assert_eq!(f.state.borrow().scroll_offset(), end - 10.0);
}

#[test]
fn a_field_that_widens_to_fit_its_text_leaves_the_wheel_to_its_owner() {
    let mut f = Field::with(single_style(), 1.0, false);
    f.focus();
    f.type_text(&"abcde".repeat(20));
    f.send(resized(700.0, 400.0, 1.0));
    f.rig.app().events.clear();
    f.send(scroll(100.0, Field::y_of(0), 10.0, 0.0));
    assert_eq!(f.state.borrow().scroll_offset(), 0.0);
    let wheel = |(_, e): &(_, ev_host::Event)| matches!(e, ev_host::Event::Scroll(_));
    assert_eq!(f.rig.app().events.iter().filter(|e| wheel(e)).count(), 1);
}

fn nonprimary_release(secondary: bool, release_elsewhere: bool) {
    use common::events::{middle_down, middle_up, pointer_down, pointer_up, right_down, right_up};
    let mut widget = field("abcdefghijklmnopqrst");
    let at = |n| (Field::x_of(n) + 1.0, Field::y_of(0));
    let (x, y) = at(0);
    widget.send(pointer_down(x, y));
    let (x, y) = at(4);
    widget.send(pointer_move(x, y));
    assert_eq!(widget.selection(), (0, 4));
    let (down, up): (fn(f32, f32) -> Event, fn(f32, f32) -> Event) = if secondary {
        (right_down, right_up)
    } else {
        (middle_down, middle_up)
    };
    widget.send(down(x, y));
    let (x, y) = if release_elsewhere { at(8) } else { at(4) };
    widget.send(up(x, y));
    assert_eq!(widget.selection(), (0, 4));
    let (x, y) = at(10);
    widget.send(pointer_move(x, y));
    assert_eq!(widget.selection(), (0, 10));
    widget.send(pointer_up(x, y));
    let (x, y) = at(14);
    widget.send(pointer_move(x, y));
    assert_eq!(widget.selection(), (0, 10));
}
#[test]
fn nonprimary_release_secondary_same() {
    nonprimary_release(true, false);
}

#[test]
fn nonprimary_release_secondary_elsewhere() {
    nonprimary_release(true, true);
}

#[test]
fn nonprimary_release_middle_same() {
    nonprimary_release(false, false);
}

#[test]
fn nonprimary_release_middle_elsewhere() {
    nonprimary_release(false, true);
}

#[test]
fn nonprimary_release_control_primary_and_cancel() {
    use common::events::{pointer_down, pointer_up};
    let mut widget = field("abcdefghijklmnopqrst");
    let at = |n| (Field::x_of(n) + 1.0, Field::y_of(0));
    let (x, y) = at(0);
    widget.send(pointer_down(x, y));
    let (x, y) = at(4);
    widget.send(pointer_move(x, y));
    assert_eq!(widget.selection(), (0, 4));
    widget.send(pointer_up(x, y));
    let (x, y) = at(10);
    widget.send(pointer_move(x, y));
    assert_eq!(widget.selection(), (0, 4));
    let (x, y) = at(0);
    widget.send(pointer_down(x, y));
    let (x, y) = at(4);
    widget.send(pointer_move(x, y));
    assert_eq!(widget.selection(), (0, 4));
    widget.send(Event::Focus(false));
    widget.send(Event::Focus(true));
    let (x, y) = at(10);
    widget.send(pointer_move(x, y));
    assert_eq!(widget.selection(), (0, 4));
    widget.send(pointer_up(x, y));
    assert_eq!(widget.selection(), (0, 4));
}
