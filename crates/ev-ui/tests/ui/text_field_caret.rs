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
