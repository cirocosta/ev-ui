//! large draft interaction before the offscreen paragraphs are ready.

use crate::common::events::{
    commit_replacing, compose, key_down, key_down_with, pointer_down, pointer_move, pointer_up,
    resized, scroll, text_commit,
};
use crate::common::field::*;
use ev_host::{Event, Key};

// 23 characters fit per visual row at this width.
const PARAGRAPH: &str = "abcdefghijklmnopqrstuvwxyz0123456789\n";

fn restore(text: &str, at: usize) -> Field {
    let mut f = Field::new();
    f.focus();
    f.send(resized(150.0, 400.0, 1.0));
    f.state.borrow_mut().set_text(text);
    f.state.borrow_mut().select(at, at);
    f.rig.send(Event::Visibility(true));
    assert!(f.rig.frame());
    f
}

#[test]
fn the_first_frame_shapes_only_the_page_and_accepts_immediate_input() {
    let text = PARAGRAPH.repeat(4096);
    for (at, x, y) in [
        (0, 0.0, 0.0),
        (PARAGRAPH.len() * 2048 + 25, 2.0 * CHAR, 3.0 * LINE),
        (text.len(), 0.0, 3.0 * LINE),
    ] {
        let mut f = restore(&text, at);
        let stats = f.rig.stats();
        assert!(stats.texts_shaped <= 4, "shaped {}", stats.texts_shaped);
        assert_eq!(stats.texts_wrapped, stats.texts_shaped);
        assert!(f.rig.wants_frame());
        let caret = f.state.borrow().multiline_caret().unwrap();
        assert_eq!((caret.x, caret.y), (x, y));
        assert_eq!(f.text_input().unwrap().rect.y, PAD + y);

        f.rig.send(text_commit("!"));
        assert!(f.rig.frame());
        assert_eq!(f.selection(), (at + 1, at + 1));
        assert_eq!(&f.text()[at..=at], "!");
        let expected = f.text_input().unwrap();
        let first = f.drawn.borrow().caret[0];
        assert_eq!(expected.rect.y, first[1]);
        assert_eq!(first[0], PAD + x + CHAR);
        let mut frames = 0;
        while f.rig.frame() {
            assert!(f.rig.stats().texts_shaped <= 256);
            assert_eq!(f.text_input().unwrap(), expected);
            assert_eq!(f.drawn.borrow().caret[0], first);
            frames += 1;
            assert!(frames < 512);
        }
        assert!(frames > 0);
    }
}

#[test]
fn settling_a_draft_keeps_the_input_method_snapshot_until_the_caret_moves() {
    let at = PARAGRAPH.len() * 2048 + 25;
    let mut f = restore(&PARAGRAPH.repeat(4096), at);
    let id = f.rig.window;
    let updates = |f: &Field| f.rig.script.window(id).unwrap().text_input_updates();
    let count = updates(&f);
    let input = f.text_input().unwrap();
    assert!(f.rig.wants_frame());
    while f.rig.frame() {
        assert_eq!(f.text_input().unwrap(), input);
        assert_eq!(updates(&f), count);
    }

    // a real change to the projected caret still reaches the host.
    f.send(resized(300.0, 400.0, 1.0));
    assert_eq!(f.text_input().unwrap().rect.x, Field::x_of(25));
    assert_eq!(updates(&f), count + 1);

    // offsets relative to the same window still name the original text.
    let head = input.selection.1;
    f.send(commit_replacing("!", (head - 1, head)));
    assert_eq!(&f.text()[at - 1..=at], "!z");
    assert_eq!(f.selection(), (at, at));
    assert_eq!(updates(&f), count + 2);
}

#[test]
fn an_upward_drag_follows_the_new_row_even_when_scroll_offsets_cancel() {
    for n in [32, 4096] {
        let middle = PARAGRAPH.len() * (n / 2);
        let mut f = restore(&PARAGRAPH.repeat(n), middle + 25);
        let x = Field::x_of(1);
        let id = f.rig.window;
        f.rig.send(pointer_down(x, Field::y_of(2)));
        f.rig.send(pointer_move(x, PAD - 25.0));
        assert!(f.rig.script.frame_now(id));
        let prev = middle - PARAGRAPH.len();
        assert_eq!(f.selection(), (middle + 1, prev + 1));

        // one line of upward motion and one newly measured wrap above
        // the page can leave the same numerical scroll offset.
        f.rig.script.advance(std::time::Duration::from_millis(20));
        assert!(f.rig.script.frame_now(id));
        let target = prev - PARAGRAPH.len() + 23 + 1;
        assert_eq!(f.selection(), (middle + 1, target), "{n} paragraphs");
        assert_eq!(f.text_input().unwrap().rect.y, PAD);
    }
}

#[test]
fn a_wheel_step_and_click_use_the_actual_lines_on_both_sides_of_the_page() {
    let text = PARAGRAPH.repeat(4096);
    let middle = PARAGRAPH.len() * 2048;
    for (head, lines, target) in [
        (middle + 25, 1.0, middle - PARAGRAPH.len() * 2 + 23),
        (0, -5.0, PARAGRAPH.len() * 2 + 23),
        (0, -1_000_000.0, text.len() - PARAGRAPH.len() * 2 + 23),
    ] {
        let mut f = restore(&text, head);
        f.rig.send(scroll(50.0, 20.0, 0.0, lines * LINE));
        f.rig.send(pointer_down(Field::x_of(1), Field::y_of(0)));
        assert!(f.rig.frame());
        assert_eq!(f.selection(), (target + 1, target + 1), "{lines} lines");
        assert!(f.rig.stats().texts_shaped < 150);
    }
}

#[test]
fn a_click_after_a_queued_document_jump_hits_the_displayed_page() {
    for n in [8, 4096] {
        let mut f = restore(&"a\n".repeat(n), 0);
        f.rig.send(key_down_with(Key::Down, META));
        f.rig.send(pointer_down(Field::x_of(1), Field::y_of(0)));
        assert!(f.rig.frame());
        assert_eq!(f.selection(), (1, 1));
        assert_eq!(f.state.borrow().scroll_offset(), 0.0);
        assert!(f.rig.stats().texts_shaped < 150);
    }
}

#[test]
fn measuring_a_queued_jump_above_the_page_keeps_the_same_hit_row() {
    for n in [32, 4096] {
        let mut f = restore(&PARAGRAPH.repeat(n), 12 * PARAGRAPH.len());
        f.rig.send(key_down_with(Key::Up, META));
        f.rig.send(pointer_down(Field::x_of(1), Field::y_of(0)));
        assert!(f.rig.frame());
        // the first visible line starts at the soft wrap in paragraph 10.
        let at = 10 * PARAGRAPH.len() + 23 + 1;
        assert_eq!(f.selection(), (at, at));
        assert_eq!(f.state.borrow().multiline_caret().unwrap().y, 0.0);
    }
}

#[test]
fn editing_after_a_queued_jump_keeps_the_displayed_hit_row() {
    for n in [32, 4096] {
        let mut f = restore(&PARAGRAPH.repeat(n), 12 * PARAGRAPH.len());
        f.rig.send(key_down_with(Key::Up, META));
        f.rig.send(text_commit("!"));
        f.rig.send(pointer_down(Field::x_of(1), Field::y_of(0)));
        assert!(f.rig.frame());
        // one extra byte in paragraph zero, no change in its wrapped height.
        let at = 10 * PARAGRAPH.len() + 23 + 1 + 1;
        assert_eq!(f.selection(), (at, at), "{n} paragraphs");
        assert_eq!(f.state.borrow().multiline_caret().unwrap().y, 0.0);
        assert_eq!(f.text_input().unwrap().rect.y, PAD);
    }
}

#[test]
fn edits_before_a_click_preserve_the_painted_row_through_wheel_steps() {
    let len = PARAGRAPH.len();
    for n in [32, 4096] {
        for (cut, added, before) in [(0, "!", false), (0, "x\ny", true), (2, "?", false)] {
            let mut f = restore(&PARAGRAPH.repeat(n), 12 * len);
            let wheel = || scroll(50.0, 20.0, 0.0, -LINE);
            if before {
                f.rig.send(wheel());
            }
            if cut == 0 {
                f.rig.send(key_down_with(Key::Up, META));
                f.rig.send(text_commit(added));
            } else {
                let mut state = f.state.borrow_mut();
                state.select(0, cut * len);
                state.insert(added);
            }
            if !before {
                f.rig.send(wheel());
            }
            f.rig.send(pointer_down(Field::x_of(1), Field::y_of(0)));
            assert!(f.rig.frame());
            // one wheel step exposes paragraph 11. track its first byte
            // even if an edit above the page changes the hard line count.
            let hit = (11 - cut) * len + added.len() + 1;
            assert_eq!(f.selection(), (hit, hit), "{n} paragraphs, {added:?}");
            assert_eq!(f.text_input().unwrap().rect.y, PAD);
        }
    }
}

#[test]
fn an_edit_at_the_first_visible_byte_stays_on_that_row() {
    let len = PARAGRAPH.len();
    for n in [32, 4096] {
        let mut f = restore(&PARAGRAPH.repeat(n), 12 * len);
        let first = 10 * len + 23;
        f.state.borrow_mut().select(first, first);
        f.rig.send(text_commit("x\ny"));
        f.rig.send(pointer_down(Field::x_of(1), Field::y_of(0)));
        assert!(f.rig.frame());
        assert_eq!(f.selection(), (first + 1, first + 1));
        assert_eq!(f.text_input().unwrap().rect.y, PAD);
    }
}

#[test]
fn a_click_after_replacing_the_whole_draft_starts_on_the_new_first_row() {
    for n in [4096, 32] {
        let old = PARAGRAPH.repeat(n);
        let at = 12 * PARAGRAPH.len();
        for (lines, replace_selection) in [(24, false), (24, true), (512, false)] {
            let mut f = restore(&old, at);
            let new = PARAGRAPH.repeat(lines);
            if replace_selection {
                f.state.borrow_mut().select(0, old.len());
                f.rig.send(text_commit(&new));
            } else {
                f.state.borrow_mut().set_text(&new);
                f.state.borrow_mut().select(at, at);
            }
            f.rig.send(pointer_down(Field::x_of(1), Field::y_of(0)));
            assert!(f.rig.frame());
            assert_eq!(f.selection(), (1, 1), "{n} to {lines} paragraphs");
            assert_eq!(f.state.borrow().scroll_offset(), 0.0);
            assert_eq!(f.text_input().unwrap().rect.y, PAD);
            if replace_selection {
                f.state.borrow_mut().undo_step();
                assert_eq!(f.text(), old);
                assert_eq!(f.selection(), (0, old.len()));
            }
        }
    }
}

#[test]
fn a_passive_replacement_still_reveals_the_selection_from_the_previous_page() {
    let len = PARAGRAPH.len();
    let mut f = restore(&PARAGRAPH.repeat(32), 12 * len);
    f.state.borrow_mut().set_text(&PARAGRAPH.repeat(24));
    f.state.borrow_mut().select(11 * len, 11 * len);
    f.rig.send(Event::Visibility(true));
    assert!(f.rig.frame());
    assert_eq!(f.state.borrow().multiline_caret().unwrap().y, LINE);
}

#[test]
fn edits_at_both_ends_preserve_the_row_between_them() {
    for n in [32, 4096] {
        let mut f = restore(&PARAGRAPH.repeat(n), 12 * PARAGRAPH.len());
        f.rig.send(key_down_with(Key::Up, META));
        f.rig.send(text_commit("A\n"));
        f.rig.send(key_down_with(Key::Down, META));
        f.rig.send(text_commit("B"));
        f.rig.send(pointer_down(Field::x_of(1), Field::y_of(0)));
        assert!(f.rig.frame());
        let hit = 10 * PARAGRAPH.len() + 23 + 2 + 1;
        assert_eq!(f.selection(), (hit, hit));
    }
}

#[test]
fn queued_wheel_steps_move_the_hit_target_before_the_edit_reveals_its_caret() {
    for n in [8, 4096] {
        let text = "a\n".repeat(n);
        for (at, steps, hit) in [
            (0, &[-LINE][..], 4),
            (0, &[-LINE, -LINE], 6),
            (0, &[-2.0 * LINE, LINE], 4),
            (10, &[LINE], 3),
            (10, &[LINE, -LINE], 5),
        ] {
            let mut f = restore(&text, at);
            f.rig.send(text_commit("!"));
            for &step in steps {
                f.rig.send(scroll(50.0, 20.0, 0.0, step));
            }
            f.rig.send(pointer_down(Field::x_of(1), Field::y_of(0)));
            assert!(f.rig.frame());
            assert_eq!(f.selection(), (hit, hit), "{n} lines, {steps:?} at {at}");
            assert_eq!(f.state.borrow().multiline_caret().unwrap().y, 0.0);
            assert_eq!(f.text_input().unwrap().rect.y, PAD);
            assert!(f.rig.stats().texts_shaped < 150);
        }
    }
}

#[test]
fn an_edit_then_a_jump_prepares_the_final_caret_page() {
    for paragraphs in [8, 4096] {
        let text = PARAGRAPH.repeat(paragraphs);
        let at = paragraphs / 2 * PARAGRAPH.len() + 25;
        for click in [false, true] {
            let mut f = restore(&text, at);
            f.rig.send(text_commit("!"));
            f.rig.send(scroll(50.0, 20.0, 0.0, -1_000_000.0));
            // a later click targets the scrolled page. otherwise the
            // pending edit reveals its caret just as in a short field.
            let (head, y) = if click {
                f.rig.send(pointer_down(Field::x_of(1), Field::y_of(3)));
                (text.len() + 1, 3.0 * LINE)
            } else {
                (at + 1, 0.0)
            };
            assert!(f.rig.frame());
            assert_eq!(f.selection(), (head, head));
            assert_eq!(f.state.borrow().multiline_caret().unwrap().y, y);
            assert_eq!(f.text_input().unwrap().rect.y, PAD + y);
            assert!(f.rig.stats().texts_shaped < 150);
        }
    }
}

#[test]
fn revealing_a_cold_wrapped_paragraph_keeps_the_direction_of_the_jump() {
    let wrapped = "x".repeat(2300);
    for n in [32, 4096] {
        for (before, after, y) in [(0, 30, 0.0), (0, 3, 0.0), (8, 0, 3.0 * LINE)] {
            let text = format!("{}{wrapped}\n{}", "a\n".repeat(before), "a\n".repeat(n));
            let from = if before == 0 { 2301 + 2 * after } else { 0 };
            let mut f = restore(&text, from);
            // the destination is row 80 of a previously unseen paragraph.
            let at = before * 2 + 1841;
            f.state.borrow_mut().select(at, at);
            f.rig.send(Event::Visibility(true));
            assert!(f.rig.frame());
            assert_eq!(
                f.state.borrow().multiline_caret().unwrap().y,
                y,
                "{n} lines"
            );
            assert_eq!(f.text_input().unwrap().rect.y, PAD + y);
            assert!(f.rig.stats().texts_shaped < 150);
        }
    }
}

#[test]
fn jumps_and_paging_into_unprepared_rows_resolve_the_selection_first() {
    let text = PARAGRAPH.repeat(4096);
    let mut f = restore(&text, 0);
    let at = PARAGRAPH.len() * 3072 + 25;
    f.state.borrow_mut().select(at, at);
    assert!(f.state.borrow().multiline_caret().is_none());
    f.rig.send(key_down(Key::PageDown));
    assert!(f.rig.frame());
    let target = at + 2 * PARAGRAPH.len();
    assert_eq!(f.selection(), (target, target));
    let caret = f.state.borrow().multiline_caret().unwrap();
    assert_eq!((caret.x, caret.y), (2.0 * CHAR, 3.0 * LINE));
    f.rig.send(key_down(Key::PageUp));
    assert!(f.rig.frame());
    assert_eq!(f.selection(), (at, at));
}

#[test]
fn short_and_single_paragraph_drafts_stay_eager() {
    for (text, count) in [("a\nb\nc".to_owned(), 3), ("a".repeat(65_536), 1)] {
        let f = restore(&text, text.len());
        assert_eq!(f.rig.stats().texts_shaped, count);
        assert!(!f.rig.wants_frame());
    }
}

#[test]
fn an_uncapped_or_secret_field_measures_every_hard_line_at_once() {
    for secret in [false, true] {
        let mut style = style();
        if !secret {
            style.max_lines = u32::MAX;
        }
        let mut f = Field::with(style, 1.0, false);
        f.state.borrow_mut().set_secret(secret);
        // a trailing newline could reuse the initial blank paragraph.
        f.state.borrow_mut().set_text(&("a\n".repeat(300) + "z"));
        f.rig.send(Event::Visibility(true));
        assert!(f.rig.frame());
        assert_eq!(f.rig.stats().texts_shaped, 301);
        assert!(!f.rig.wants_frame());
    }
}

#[test]
fn resizing_a_restored_draft_keeps_the_caret_at_its_first_painted_row() {
    for n in [8, 4096] {
        let mut f = restore(&PARAGRAPH.repeat(n), PARAGRAPH.len());
        assert_eq!(f.state.borrow().scroll_offset(), 0.0);
        assert_eq!(f.state.borrow().multiline_caret().unwrap().y, 2.0 * LINE);
        assert_eq!(f.text_input().unwrap().rect.y, PAD + 2.0 * LINE);

        // the first paragraph wraps to three lines. widening it to one
        // line clamps the scroll, but reversing must recover the same row.
        for (width, y, scroll) in [
            (104.0, 2.0 * LINE, LINE),
            (300.0, LINE, 0.0),
            (104.0, 2.0 * LINE, LINE),
        ] {
            f.rig.send(resized(width, 400.0, 1.0));
            assert!(f.rig.frame());
            let caret = f.state.borrow().multiline_caret().unwrap();
            assert_eq!(caret.y, y, "{n} paragraphs at width {width}");
            assert_eq!(f.text_input().unwrap().rect.y, PAD + y);
            assert_eq!(f.drawn.borrow().caret[0][1], PAD + y);
            assert_eq!(f.state.borrow().scroll_offset(), scroll);
        }
    }
}

#[test]
fn resize_uses_the_painted_lines_for_input_then_publishes_the_new_caret() {
    let text = PARAGRAPH.repeat(4096);
    let first = PARAGRAPH.len() * 3072;
    let mut f = restore(&text, first + 25);
    f.rig.send(resized(300.0, 400.0, 1.0));
    f.rig.send(pointer_down(Field::x_of(2), Field::y_of(3)));
    assert!(f.rig.frame());
    assert_eq!(f.selection(), (first + 25, first + 25));
    assert_eq!(f.text_input().unwrap().rect.x, Field::x_of(25));
    assert_eq!(f.drawn.borrow().caret[0][0], Field::x_of(25));
    f.rig.send(compose("界", (1, 1), None));
    assert!(f.rig.frame());
    assert_eq!(
        f.state.borrow().composition(),
        Some((first + 25, first + 28))
    );
    assert_eq!(f.text_input().unwrap().rect.x, Field::x_of(27));
    f.rig.send(resized(150.0, 400.0, 1.0));
    assert!(f.rig.frame());
    let input = f.text_input().unwrap();
    assert_eq!(input.rect.x, Field::x_of(4));
    while f.rig.frame() {
        assert_eq!(f.text_input().unwrap(), input);
    }
}

#[test]
fn hidden_windows_park_progress_and_resume_from_the_same_view() {
    let text = PARAGRAPH.repeat(4096);
    let mut f = restore(&text, text.len());
    let caret = f.state.borrow().multiline_caret().unwrap();
    f.rig.send(Event::Visibility(false));
    assert!(f.rig.frame());
    assert_eq!(f.rig.stats().texts_shaped, 0);
    assert!(!f.rig.wants_frame());
    f.rig.send(Event::Visibility(true));
    let mut shapes = 0;
    while f.rig.frame() {
        assert_eq!(f.state.borrow().multiline_caret().unwrap(), caret);
        shapes += f.rig.stats().texts_shaped;
        assert!(shapes <= 4097);
    }
    assert_eq!(shapes, 4094);
}

#[test]
fn fractional_line_heights_keep_complete_geometry_at_both_clip_edges() {
    let text = PARAGRAPH.repeat(4096);
    for line in [12.1, 13.7, 15.3, 20.18, 22.65] {
        let mut style = style();
        style.text.line_height = line;
        style.max_lines = 7;
        let mut f = Field::with(style, 1.5, false);
        f.focus();
        f.send(resized(150.0, 400.0, 1.5));
        f.state.borrow_mut().set_text(&text);
        for key in [2900, 4000, 1500, 3998] {
            let at = key * PARAGRAPH.len() + 2;
            f.state.borrow_mut().select(0, at);
            f.rig.send(Event::Visibility(true));
            assert!(f.rig.frame());
            assert!(f.drawn.borrow().selection.iter().any(|r| r[2] > 0.0));
            assert_eq!(f.selection(), (0, at));
        }
        f.rig.settle();
    }
}

#[test]
fn clicks_and_drags_reach_the_last_pixel_of_a_snapped_page_before_settling() {
    let text = "a\n".repeat(4096);
    // four lines take 56.5 points. the viewport snaps up to 57 at 1x
    // and stays at 56.5 at 2x.
    for (scale, hit) in [(2.0, 7), (1.5, 7), (1.0, 9)] {
        for drag in [true, false] {
            let mut style = style();
            style.text.line_height = 14.125;
            let mut f = Field::with(style, scale, false);
            f.focus();
            f.state.borrow_mut().set_text(&text);
            f.state.borrow_mut().select(0, 0);
            f.rig.send(Event::Visibility(true));
            assert!(f.rig.frame());
            assert_eq!(f.rig.stats().texts_shaped, 4);
            assert!(f.rig.wants_frame());

            let anchor = if drag {
                f.rig.send(pointer_down(Field::x_of(1), Field::y_of(0)));
                f.rig.send(pointer_move(Field::x_of(1), PAD + 59.0));
                f.rig.send(pointer_up(Field::x_of(1), PAD + 59.0));
                1
            } else {
                f.rig.send(pointer_down(Field::x_of(1), PAD + 56.5));
                hit
            };
            assert!(f.rig.frame());
            assert_eq!(f.selection(), (anchor, hit), "scale {scale}, drag {drag}");
            assert!(f.rig.stats().texts_shaped < 150);
        }
    }
}
