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
