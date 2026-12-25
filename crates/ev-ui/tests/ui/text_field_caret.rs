//! Where the caret stands: at a line's start just before its insertion
//! point, clear of the first glyph (a placeholder's too) and in the
//! field's padding, not clipped by the viewport; elsewhere from its
//! insertion point on, clear of the glyph it follows. A press in the
//! padding still puts it at the start, and the input method is told the
//! rectangle that is drawn.

use crate::common;

use common::field::*;

/// Whether `rect` lies inside `clip` (a clip of no width is no clip).
fn inside(rect: [f32; 4], clip: [f32; 4]) -> bool {
    clip[2] <= 0.0
        || (rect[0] >= clip[0] - 1e-3
            && rect[0] + rect[2] <= clip[0] + clip[2] + 1e-3
            && rect[1] >= clip[1] - 1e-3
            && rect[1] + rect[3] <= clip[1] + clip[3] + 1e-3)
}

#[test]
fn at_the_start_the_caret_is_whole_and_ends_where_the_first_glyph_begins() {
    for scale in [1.0, 2.0] {
        for text in ["hello", ""] {
            let mut f = Field::with(style(), scale, false);
            f.focus();
            f.set(text, 0, 0);
            let drawn = f.drawn.borrow();
            let (caret, clip) = (drawn.caret[0], drawn.caret_clips[0]);
            // the text (or the placeholder) starts at the padding
            assert!(
                caret[0] + caret[2] <= PAD + 1e-3,
                "scale {scale} {text:?}: {caret:?} overlaps the first glyph at {PAD}"
            );
            assert!(caret[2] >= 1.0, "scale {scale}: {caret:?} is drawn");
            assert!(
                inside(caret, clip),
                "scale {scale} {text:?}: {caret:?} is cut by {clip:?}"
            );
        }
    }
}

#[test]
fn the_caret_stays_in_view_after_spaces_that_hang_past_the_edge() {
    // 292 px of text hold 48 characters. a space after them does not wrap
    let word = "a".repeat(48);
    for scale in [1.0, 1.5, 2.0] {
        let mut f = Field::with(style(), scale, false);
        f.focus();
        f.type_text(&word);
        for spaces in 0..4 {
            let drawn = f.drawn.borrow();
            let (caret, clip) = (drawn.caret[0], drawn.caret_clips[0]);
            assert!(
                inside(caret, clip),
                "scale {scale}, {spaces} spaces: {caret:?} is cut by {clip:?}"
            );
            assert!(caret[0] >= Field::x_of(47), "still at the line's end");
            let told = f.text_input().expect("described").rect;
            assert!((told.x - caret[0]).abs() < 1e-3, "{told:?} vs {caret:?}");
            drop(drawn);
            f.type_text(" ");
        }
        // the hidden spaces still count for the text and the selection
        assert_eq!(f.selection(), (52, 52));
        f.type_text("b");
        let caret = f.drawn.borrow().caret[0];
        assert!((caret[0] - Field::x_of(1)).abs() < 0.5, "on the next line");
    }
}

/// Checks that the application, the input method and the painter get the
/// same caret, on visual line `line` at the window's `x`.
#[track_caller]
fn check_caret(f: &Field, scale: f32, x: f32, line: usize) {
    let public = f.state.borrow().multiline_caret().expect("one caret");
    assert!((public.x + PAD - x).abs() < 1e-3, "{public:?} for {x}");
    assert_eq!(public.y + PAD, Field::y_of(line) - LINE / 2.0);
    let drawn = f.drawn.borrow();
    let caret = drawn.caret[0];
    assert!(inside(caret, drawn.caret_clips[0]), "{caret:?}");
    // the painter snaps to device pixels, and ends at a line's start
    let pixel = 1.0 / scale + 1e-3;
    let painted = if public.x < 0.5 { x - caret[2] } else { x };
    assert!((caret[0] - painted).abs() <= pixel, "{caret:?} for {x}");
    assert!((caret[1] - PAD - public.y).abs() <= pixel, "{caret:?}");
    let told = f.text_input().expect("described").rect;
    assert_eq!([told.x, told.y, told.width, told.height], caret);
}

#[test]
fn every_caret_of_a_wrapped_line_agrees_about_spaces_past_its_edge() {
    use common::events::resized;
    use ev_host::Key;

    let text = format!("{}   b", "a".repeat(48));
    for scale in [1.0, 1.5, 2.0] {
        let mut f = Field::with(style(), scale, false);
        f.focus();
        // the caret keeps 2 px to the edge of 292 px of text
        let edge = PAD + 290.0;
        // the end of the text, then left over the wrap and the spaces
        f.set(&text, text.len(), text.len());
        check_caret(&f, scale, Field::x_of(1), 1);
        f.key(Key::Left);
        assert_eq!(f.selection(), (51, 51));
        check_caret(&f, scale, PAD, 1);
        // the same index at the end of the line above, before its spaces
        f.key(Key::Up);
        f.key(Key::End);
        assert_eq!(f.selection(), (51, 51));
        check_caret(&f, scale, Field::x_of(48), 0);
        for (at, x) in [(50, edge), (49, edge), (48, Field::x_of(48))] {
            f.key(Key::Left);
            assert_eq!(f.selection(), (at, at));
            check_caret(&f, scale, x, 0);
        }
        f.key(Key::Right);
        check_caret(&f, scale, edge, 0);
        // narrower lines hold 31 characters: 17 of the word are on the second
        f.send(resized(200.0, 400.0, scale));
        check_caret(&f, scale, Field::x_of(17), 1);
    }
}

#[test]
fn a_single_line_scrolls_to_a_caret_after_spaces() {
    let mut f = Field::single();
    f.focus();
    f.type_text(&"a".repeat(48));
    for n in 49..53_u8 {
        f.type_text(" ");
        let scroll = f.state.borrow().scroll_offset();
        assert_eq!(scroll, f32::from(n) * CHAR + 2.0 - 292.0);
        assert_eq!(
            f.drawn.borrow().caret[0][0],
            Field::x_of(usize::from(n)) - scroll
        );
    }
}

#[test]
fn a_press_in_the_padding_puts_the_caret_at_the_start() {
    let mut f = Field::new();
    f.focus();
    f.set("hello", 5, 5);
    f.click_at(1.0, Field::y_of(0));
    assert_eq!(f.selection(), (0, 0));
    f.click_at(Field::x_of(1) - 1.0, Field::y_of(0));
    assert_eq!(f.selection(), (1, 1), "the nearest boundary, as before");
}

#[test]
fn the_input_method_is_told_the_rectangle_that_is_drawn() {
    let mut f = Field::new();
    f.focus();
    f.set("hello", 0, 0);
    let input = f.text_input().expect("described");
    let caret = f.drawn.borrow().caret[0];
    assert!(
        (input.rect.x + input.rect.width - PAD).abs() < 1e-3 && input.rect.x >= 0.0,
        "{:?}",
        input.rect
    );
    assert!(
        (input.rect.x + input.rect.width - (caret[0] + caret[2])).abs() < 1e-3,
        "{:?} vs {caret:?}",
        input.rect
    );
}

#[test]
fn the_input_method_tracks_the_painted_caret_as_a_field_moves_and_wraps() {
    use common::events::{compose, resized};
    use ev_ui::{Sizing, TextFieldState};

    let mut state = TextFieldState::new();
    state.set_text(&"x".repeat(34));
    let mut rig = common::Rig::new(300.0, 400.0, 1.5, move |ui| {
        let width = ui.input().size.w;
        ui.spacer(Sizing::GROW, Sizing::Fixed(width / 3.0));
        ui.focus(FIELD);
        let mut field = style();
        field.padding.left = width / 24.0;
        ui.text_field(FIELD, &mut state, "", &field);
    });
    rig.send(compose("y", (1, 1), None));
    rig.settle();
    // the middle resize moves the field without changing the local
    // caret or text, so the host keeps the same composition.
    for width in [150.0, 152.0, 300.0] {
        rig.send(resized(width, 400.0, 1.5));
        assert!(rig.frame());
        let input = rig.script.window(rig.window).unwrap().text_input().unwrap();
        assert_eq!(input.selection, (35, 35));
        let (caret, slot) = rig
            .driver()
            .presenter()
            .0
            .resolved()
            .filter(|(i, _)| i.fill_paint() == style().caret)
            .last()
            .unwrap();
        let rect = input.rect;
        assert_eq!(rect.x, caret.rect[0] + slot.offset[0]);
        assert_eq!(rect.y, caret.rect[1] + slot.offset[1]);
        assert_eq!(rect.width, caret.rect[2]);
        assert_eq!(rect.height, caret.rect[3]);
        assert!(inside([rect.x, rect.y, rect.width, rect.height], slot.clip));
    }
}

#[test]
fn after_text_the_caret_starts_at_its_insertion_point() {
    let mut f = Field::new();
    f.focus();
    f.set("hello", 2, 2);
    let caret = f.drawn.borrow().caret[0];
    assert!(
        (caret[0] - Field::x_of(2)).abs() < 1e-3,
        "clear of the glyph it follows: {caret:?}"
    );
}
