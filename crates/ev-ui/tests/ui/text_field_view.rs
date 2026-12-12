//! What a text field shows: height and scrolling, the placeholder, focus,
//! the caret and its blink, the selection, and what each change costs.

// tests build their fixtures with plain arithmetic and formatting
#![allow(
    clippy::format_collect,
    clippy::cast_precision_loss,
    clippy::similar_names
)]

use crate::common;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use common::events::{pointer_down_n, pointer_up_n, resized, scroll, text_commit};
use common::field::*;
use common::{Rig, path};
use ev_host::{Event, Key};
use ev_ui::{Id, Role, TextFieldState, Ui};

fn field(text: &str, anchor: usize, head: usize) -> Field {
    let mut f = Field::new();
    f.focus();
    f.set(text, anchor, head);
    f
}

fn lines(n: usize) -> String {
    (0..n).map(|i| format!("line {i}\n")).collect()
}

fn height_of(f: &Field) -> f32 {
    f.rect().h
}

#[test]
fn the_height_grows_from_min_to_max_lines_then_the_content_scrolls() {
    let mut f = Field::new();
    f.focus();
    let one = LINE + 2.0 * PAD;
    assert!(
        (height_of(&f) - one).abs() < 1e-3,
        "an empty field is one line"
    );
    f.type_text("a");
    f.key_with(Key::Enter, SHIFT);
    assert!((height_of(&f) - (one + LINE)).abs() < 1e-3, "two lines");
    for _ in 0..2 {
        f.type_text("b");
        f.key_with(Key::Enter, SHIFT);
    }
    assert!(
        (height_of(&f) - (one + 3.0 * LINE)).abs() < 1e-3,
        "four lines: the most"
    );
    assert_eq!(
        f.state.borrow().scroll_offset(),
        0.0,
        "all of the text is in view"
    );
    f.type_text("c");
    f.key_with(Key::Enter, SHIFT);
    assert!(
        (height_of(&f) - (one + 3.0 * LINE)).abs() < 1e-3,
        "still four lines"
    );
    assert!(
        f.state.borrow().scroll_offset() > 0.0,
        "the caret's line is kept in view"
    );
    // shrinking again
    f.shortcut('a', META);
    f.key(Key::Backspace);
    assert!((height_of(&f) - one).abs() < 1e-3);
    assert_eq!(f.state.borrow().scroll_offset(), 0.0);
}

#[test]
fn min_lines_sets_the_least_height() {
    let two = ev_ui::TextFieldStyle {
        min_lines: 3,
        ..style()
    };
    let f = Field::with(two, 1.0, false);
    assert!((height_of(&f) - (3.0 * LINE + 2.0 * PAD)).abs() < 1e-3);
}

#[test]
fn wrapping_makes_the_field_taller_and_a_resize_wraps_again() {
    let text = "aaaa ".repeat(20);
    let mut f = field(&text, 0, 0);
    // 48 characters fit in 292 px: 100 characters take three lines
    assert!((height_of(&f) - (3.0 * LINE + 2.0 * PAD)).abs() < 1e-3);
    f.send(resized(150.0, 400.0, 1.0));
    // 142 px fit 23 characters: five lines, but four is the most
    assert!((height_of(&f) - (4.0 * LINE + 2.0 * PAD)).abs() < 1e-3);
    assert!((f.rect().w - 150.0).abs() < 1e-3);
    f.send(resized(700.0, 400.0, 1.0));
    assert!(
        (height_of(&f) - (LINE + 2.0 * PAD)).abs() < 1e-3,
        "one line again"
    );
}

#[test]
fn a_resize_settles_in_a_frame_or_two() {
    let text = "aaaa ".repeat(20);
    let mut f = field(&text, 0, 0);
    f.rig.send(resized(150.0, 400.0, 1.0));
    let drawn = f.rig.settle();
    assert!(drawn <= 3, "{drawn} frames");
}

#[test]
fn the_caret_keeps_scrolling_to_where_it_is() {
    let mut f = field(&lines(12), 0, 0);
    let max = f.state.borrow().scroll_offset();
    assert_eq!(max, 0.0);
    f.key_with(Key::Down, META);
    let end = f.state.borrow().scroll_offset();
    assert!(end > 0.0);
    // the caret is on the last (empty) line, at the bottom of the viewport
    let caret = f.drawn.borrow().caret[0];
    assert!(
        (caret[1] + caret[3] - (f.rect().h - PAD)).abs() < 1.0,
        "{caret:?}"
    );
    f.key_with(Key::Up, META);
    assert_eq!(f.state.borrow().scroll_offset(), 0.0);
    // moving inside the view does not scroll it
    f.key_with(Key::Down, NONE);
    f.key_with(Key::Down, NONE);
    assert_eq!(f.state.borrow().scroll_offset(), 0.0);
}

#[test]
fn the_wheel_scrolls_a_field_that_overflows_and_is_left_alone_otherwise() {
    let mut f = field(&lines(12), 0, 0);
    f.send(scroll(50.0, 20.0, 0.0, -20.0));
    assert!((f.state.borrow().scroll_offset() - 20.0).abs() < 1e-3);
    f.send(scroll(50.0, 20.0, 0.0, 5.0));
    assert!((f.state.borrow().scroll_offset() - 15.0).abs() < 1e-3);
    f.send(scroll(50.0, 20.0, 0.0, 500.0));
    assert_eq!(
        f.state.borrow().scroll_offset(),
        0.0,
        "never past the start"
    );
    f.send(scroll(50.0, 20.0, 0.0, -5000.0));
    let max = f.state.borrow().scroll_offset();
    assert!((max - (13.0 * LINE - 4.0 * LINE)).abs() < 1.0, "{max}");
    assert_eq!(f.app_events(), 0, "the field took the wheel");
    // a field with nothing to scroll gives the wheel to the application
    let mut f = field("one line", 0, 0);
    f.send(scroll(50.0, 10.0, 0.0, -20.0));
    assert_eq!(f.app_events(), 1);
}

#[test]
fn a_single_line_field_scrolls_sideways() {
    let mut f = Field::single();
    f.focus();
    let text = "0123456789".repeat(10);
    f.set(&text, 0, 0);
    assert_eq!(f.state.borrow().scroll_offset(), 0.0);
    f.key_with(Key::Right, META);
    let scroll = f.state.borrow().scroll_offset();
    // 600 px of text and room for the caret, in 292 px
    assert!((scroll - (600.0 + 2.0 - 292.0)).abs() < 1.0, "{scroll}");
    assert!((height_of(&f) - (LINE + 2.0 * PAD)).abs() < 1e-3);
    let caret = f.drawn.borrow().caret[0];
    assert!(caret[0] < 300.0 && caret[0] > 280.0, "{caret:?}");
    f.key_with(Key::Left, META);
    assert_eq!(f.state.borrow().scroll_offset(), 0.0);
    // the wheel scrolls it too
    f.send(scroll_x(-30.0));
    assert!((f.state.borrow().scroll_offset() - 30.0).abs() < 1e-3);
}

fn scroll_x(dx: f32) -> Event {
    scroll(50.0, 10.0, dx, 0.0)
}

#[test]
fn a_click_in_a_scrolled_single_line_field_lands_on_the_text_under_it() {
    let mut f = Field::single();
    f.focus();
    let text = "0123456789".repeat(10);
    f.set(&text, 0, 0);
    f.key_with(Key::Right, META);
    let scroll = f.state.borrow().scroll_offset();
    f.click_at(PAD + 1.0, 10.0);
    let (at, _) = f.selection();
    let expected = (scroll / CHAR).round();
    assert!((at as f32 - expected).abs() <= 1.0, "{at} vs {expected}");
}

fn has_placeholder(f: &Field) -> bool {
    let geo = f.rig.driver().geometry();
    geo.iter()
        .any(|n| n.role() == Role::Label && n.label() == "Message")
}

#[test]
fn the_placeholder_shows_while_the_field_is_empty() {
    let mut f = Field::new();
    assert!(has_placeholder(&f));
    f.focus();
    assert!(has_placeholder(&f), "focus alone does not hide it");
    f.type_text("a");
    assert!(!has_placeholder(&f));
    f.key(Key::Backspace);
    assert!(has_placeholder(&f));
    // a composition is text: no placeholder
    f.send(common::events::compose("\u{b4}", (1, 1), None));
    assert!(!has_placeholder(&f));
    f.send(common::events::cancel_compose());
    assert!(has_placeholder(&f));
}

#[test]
fn the_node_is_a_text_field_with_its_label() {
    let f = Field::new();
    let geo = f.rig.driver().geometry();
    let node = geo.get(FIELD).expect("the field's node");
    assert_eq!(node.role(), Role::TextField);
    assert_eq!(node.label(), "Message");
    assert!(node.focusable());
    assert!(node.interactive());
}

#[test]
fn focus_in_and_out_show_and_hide_the_caret() {
    let mut f = Field::with(style(), 1.0, true);
    f.set("abc", 1, 1);
    assert!(
        f.drawn.borrow().caret.is_empty(),
        "no caret while unfocused"
    );
    assert!(!f.response().focused);
    f.focus();
    assert!(f.response().focused);
    assert_eq!(f.drawn.borrow().caret.len(), 1);
    // focus moves to the button
    f.send(pointer_down_n(20.0, 30.0, 1));
    f.send(pointer_up_n(20.0, 30.0, 1));
    assert!(!f.response().focused);
    assert_eq!(f.drawn.borrow().caret.len(), 0);
    // keys no longer edit it
    f.type_text("x");
    assert_eq!(f.text(), "abc");
    assert_eq!(f.app_events(), 1, "the text went to the application");
}

#[test]
fn the_caret_blinks_half_a_second_on_and_off_and_restarts_on_input() {
    let mut f = field("abc", 3, 3);
    let on = |f: &Field| f.drawn.borrow().caret.len();
    assert_eq!(on(&f), 1);
    f.advance(Duration::from_millis(520));
    assert_eq!(on(&f), 0, "off after 500 ms");
    f.advance(Duration::from_millis(500));
    assert_eq!(on(&f), 1, "on again after 1000 ms");
    f.advance(Duration::from_millis(500));
    assert_eq!(on(&f), 0);
    // an edit restarts it solid
    f.type_text("d");
    assert_eq!(on(&f), 1);
    f.advance(Duration::from_millis(520));
    assert_eq!(on(&f), 0);
    // and so does a move
    f.key(Key::Left);
    assert_eq!(on(&f), 1);
}

#[test]
fn the_blink_asks_for_timed_frames_and_never_spins() {
    let mut f = field("abc", 3, 3);
    let before = f.rig.frames();
    for _ in 0..50 {
        f.advance(Duration::from_millis(100));
    }
    let drawn = f.rig.frames() - before;
    assert!((9..=12).contains(&drawn), "{drawn} frames in five seconds");
    assert!(!f.rig.wants_frame());
    // an unfocused field has no timer at all
    let mut g = Field::new();
    let before = g.rig.frames();
    g.advance(Duration::from_secs(5));
    assert_eq!(g.rig.frames(), before);
}

#[test]
fn a_selection_has_no_caret_and_is_drawn_under_the_text() {
    let mut f = field("hello world", 0, 5);
    assert_eq!(f.drawn.borrow().caret.len(), 0);
    let rects = f.drawn.borrow().selection.clone();
    assert_eq!(rects.len(), 1);
    assert!((rects[0][0] - PAD).abs() < 1e-3);
    assert!((rects[0][1] - PAD).abs() < 1e-3);
    assert!((rects[0][2] - 5.0 * CHAR).abs() < 1e-3);
    assert!((rects[0][3] - LINE).abs() < 1e-3);
    // across paragraphs: one rectangle per line, the newline adds a little
    f.set("ab\ncd", 1, 4);
    let rects = f.drawn.borrow().selection.clone();
    assert_eq!(rects.len(), 3);
    assert!((rects[0][0] - (PAD + CHAR)).abs() < 1e-3, "{rects:?}");
    assert!(rects[1][0] > PAD + 2.0 * CHAR - 1e-3, "the newline's mark");
    assert!((rects[2][1] - (PAD + LINE)).abs() < 1e-3);
    assert!(
        (rects[2][2] - CHAR).abs() < 1e-3,
        "one character of the second line"
    );
}

#[test]
fn the_caret_is_snapped_to_device_pixels() {
    let mut f = Field::with(style(), 2.0, false);
    f.focus();
    f.set("hello", 3, 3);
    let c = f.drawn.borrow().caret[0];
    assert!(
        (c[2] - 1.5).abs() < 1e-3,
        "1.5 logical pixels: three device pixels"
    );
    for v in [c[0], c[1], c[3]] {
        assert!(
            (v * 2.0 - (v * 2.0).round()).abs() < 1e-3,
            "{v} is on a device pixel"
        );
    }
    let mut f = Field::with(style(), 1.0, false);
    f.focus();
    f.set("hello", 3, 3);
    let c = f.drawn.borrow().caret[0];
    assert!(
        (c[0] - c[0].round()).abs() < 1e-3,
        "on a whole pixel at scale 1"
    );
}

#[test]
fn a_border_insets_the_text() {
    let bordered = ev_ui::TextFieldStyle {
        border: Some((2.0, ev_draw::color::Paint::indexed(6))),
        ..style()
    };
    let mut f = Field::with(bordered, 1.0, false);
    f.click_at(30.0, 12.0);
    f.set("hello", 0, 0);
    assert!((height_of(&f) - (LINE + 2.0 * PAD + 4.0)).abs() < 1e-3);
    let c = f.drawn.borrow().caret[0];
    assert!((c[0] + c[2] - (PAD + 2.0)).abs() < 1e-3, "{c:?}");
}

#[test]
fn typing_one_character_shapes_once_and_rebuilds_one_chunk() {
    let mut f = field("hello world", 11, 11);
    f.rig.send(text_commit("!"));
    assert!(f.rig.frame());
    let s = f.rig.stats();
    assert_eq!(s.texts_shaped, 1, "{s:?}");
    assert_eq!(s.layers_rebuilt, 1, "{s:?}");
    assert_eq!(f.text(), "hello world!");
}

#[test]
fn moving_the_caret_or_the_selection_shapes_and_rebuilds_nothing() {
    let mut f = field("hello world", 11, 11);
    for (event, name) in [
        (common::events::key_down(Key::Left), "left"),
        (
            common::events::key_down_with(Key::Left, SHIFT),
            "shift-left",
        ),
        (common::events::key_down_with(Key::Left, ALT), "alt-left"),
        (common::events::key_down_with(Key::Up, META), "cmd-up"),
    ] {
        f.rig.send(event);
        assert!(f.rig.frame(), "{name} draws a frame");
        let s = f.rig.stats();
        assert_eq!(s.texts_shaped, 0, "{name}: {s:?}");
        assert_eq!(s.texts_wrapped, 0, "{name}: {s:?}");
        assert_eq!(s.layers_rebuilt, 0, "{name}: {s:?}");
    }
    // a click, a double click and a drag too
    f.rig.send(pointer_down_n(30.0, 10.0, 2));
    assert!(f.rig.frame());
    let s = f.rig.stats();
    assert_eq!((s.texts_shaped, s.layers_rebuilt), (0, 0), "{s:?}");
}

#[test]
fn a_move_draws_one_frame_and_typing_draws_one() {
    let mut f = field("hello", 5, 5);
    f.rig.send(common::events::key_down(Key::Left));
    assert_eq!(f.rig.settle(), 1);
    f.rig.send(text_commit("x"));
    assert_eq!(f.rig.settle(), 1);
}

#[test]
fn typing_in_a_long_draft_shapes_one_paragraph_and_builds_few_nodes() {
    let text = lines(1000);
    let mut f = field(&text, text.len() / 2, text.len() / 2);
    f.rig.send(text_commit("x"));
    assert!(f.rig.frame());
    let s = f.rig.stats();
    assert_eq!(s.texts_shaped, 1, "{s:?}");
    assert!(
        s.nodes < 24,
        "only the paragraphs in view are nodes: {}",
        s.nodes
    );
    assert_eq!(s.layers_rebuilt, 1, "{s:?}");
}

#[test]
fn editing_a_long_paragraph_paints_only_near_the_viewport() {
    // 48 glyphs per line, four lines in view plus bounded overscan.
    for bytes in [4096, 65536] {
        let mut f = field(&"a".repeat(bytes), bytes / 2, bytes / 2);
        f.rig.send(text_commit("x"));
        assert!(f.rig.frame());
        let s = f.rig.stats();
        assert!(s.instances_emitted < 48 * 24, "{bytes} bytes, {s:?}");
        assert!(s.render.instances < 48 * 24, "{bytes} bytes, {s:?}");
        assert_eq!(f.selection(), (bytes / 2 + 1, bytes / 2 + 1));
    }
}

#[test]
fn scrolling_a_long_paragraph_reuses_the_blocks_still_in_view() {
    let mut f = field(&"a".repeat(4096), 0, 0);
    f.send(scroll(50.0, 20.0, 0.0, -LINE));
    assert_eq!(f.rig.stats().layers_rebuilt, 0);
    f.send(scroll(50.0, 20.0, 0.0, -4.0 * LINE));
    let s = f.rig.stats();
    assert_eq!(s.layers_rebuilt, 1, "{s:?}");
    assert!(s.instances_emitted < s.render.instances, "{s:?}");
    // replace a character in the new block without reflowing its neighbor.
    f.state.borrow_mut().select(48 * 8, 48 * 8 + 1);
    f.send(text_commit("b"));
    let s = f.rig.stats();
    assert_eq!(s.layers_rebuilt, 1, "{s:?}");
    assert!(s.instances_emitted < s.render.instances, "{s:?}");
}

#[test]
fn selecting_a_long_paragraph_keeps_the_full_range_and_paints_nearby_rectangles() {
    let text = "a".repeat(4096);
    let mut f = field(&text, 0, 0);
    f.shortcut('a', META);
    assert_eq!(f.state.borrow().selected_text(), text);
    let count = f.drawn.borrow().selection.len();
    assert!((4..=8).contains(&count), "{count} selection rectangles");
}

#[test]
fn a_tall_field_only_submits_selection_and_marks_inside_the_window() {
    let mut style = style();
    style.max_lines = 2048;
    let selection = style.selection;
    let mut f = Field::with(style, 1.0, false);
    f.focus();
    let text = "a".repeat(65_536);
    f.state
        .borrow_mut()
        .set_marks(&[(0..text.len(), selection)], 3.0);
    f.set(&text, 0, text.len());
    for (height, rows, marks) in [(400.0, 29, 29), (117.0, 9, 8), (810.0, 58, 58)] {
        f.rig.send(resized(300.0, height, 1.0));
        assert!(f.rig.frame());
        let drawn = f.drawn.borrow();
        let marked = drawn.selection.iter().filter(|r| r[3] < LINE).count();
        assert_eq!(drawn.selection.len() - marked, rows, "height {height}");
        assert_eq!(marked, marks, "height {height}");
        assert_eq!(f.state.borrow().selected_text(), text);
    }
}

#[test]
fn replacing_a_long_paragraph_with_a_new_field_state_forgets_old_glyphs() {
    let mut f = Field::new();
    let mut first = None;
    for c in ["a", "b"] {
        *f.state.borrow_mut() = TextFieldState::new();
        f.set(&c.repeat(4096), 0, 0);
        let slot = f
            .rig
            .driver()
            .presenter()
            .0
            .resolved()
            .find_map(|(instance, _)| instance.glyph_slot())
            .expect("visible glyph");
        assert_ne!(first, Some(slot));
        first = Some(slot);
    }
}

#[test]
fn visible_field_blocks_follow_the_atlas_epoch_and_scale() {
    let atlas = ev_draw::atlas::Atlas::with_page_limit(64, 1);
    let mut state = TextFieldState::new();
    state.set_text(&"a".repeat(4096));
    state.select(8 * 48, 8 * 48);
    let mut rig = Rig::with_atlas(300.0, 400.0, 1.0, atlas.clone(), move |ui| {
        ui.text_field(FIELD, &mut state, "", &style());
    });
    let redraw = |rig: &mut Rig| {
        rig.send(Event::Visibility(true));
        rig.settle();
        rig.stats().layers_rebuilt
    };
    assert_eq!(redraw(&mut rig), 0);
    let instances = rig.stats().render.instances;
    crate::surface_support::bump_epoch(&atlas);
    assert!(redraw(&mut rig) > 0);
    assert_eq!(rig.stats().render.instances, instances);
    assert_eq!(redraw(&mut rig), 0);
    rig.send(resized(300.0, 400.0, 2.0));
    assert!(rig.frame());
    assert!(rig.stats().instances_emitted >= 48 * 4);
    assert_eq!(redraw(&mut rig), 0);
}

#[test]
fn a_new_field_block_that_rolls_the_atlas_keeps_earlier_glyphs_visible() {
    use ev_draw::atlas::{Atlas, GlyphKey};
    use ev_draw::text::FontId;

    let atlas = Atlas::with_page_limit(16, 1);
    let mut state = TextFieldState::new();
    state.set_text(&("a".repeat(8 * 48) + "b"));
    state.select(0, 0);
    let mut rig = Rig::with_atlas(300.0, 400.0, 1.0, atlas.clone(), move |ui| {
        ui.text_field(FIELD, &mut state, "", &style());
    });
    // the page holds two 6 x 10 masks. fill the other half so the
    // newly visible b evicts the a in the retained block.
    let epoch = atlas.epoch();
    let key = GlyphKey {
        font: FontId(9),
        glyph: 0,
        size_q: 40,
        subpixel: 0,
    };
    atlas.glyph(key, &mut |bitmap| {
        bitmap.width = 6;
        bitmap.height = 10;
        bitmap.data.resize(60, 255);
    });
    assert_eq!(atlas.epoch(), epoch);
    rig.send(scroll(30.0, 12.0, 0.0, -5.0 * LINE));
    assert!(rig.frame());
    assert_eq!(atlas.epoch(), epoch + 1);
    let glyphs = rig
        .driver()
        .presenter()
        .0
        .resolved()
        .filter_map(|(instance, _)| instance.glyph_slot());
    let mut count = 0;
    for slot in glyphs {
        assert_ne!(atlas.entry(slot).w, 0, "stale slot {slot:?}");
        count += 1;
    }
    assert_eq!(count, 8 * 48 + 1);
}

#[test]
fn fractional_scale_scroll_keeps_the_same_field_block() {
    let rebuilt = [style(), single_style()].map(|style| {
        let (dx, dy) = if style.single_line {
            (-1.0, 0.0)
        } else {
            (0.0, -1.0)
        };
        let mut f = Field::with(style, 1.5, false);
        f.set(&"a".repeat(65536), 0, 0);
        f.send(scroll(30.0, 12.0, dx, dy));
        assert!(f.state.borrow().scroll_offset() > 0.0);
        f.rig.stats().layers_rebuilt
    });
    assert_eq!(rebuilt, [0, 0], "vertical and horizontal");
}

#[test]
fn a_selection_can_reach_the_clip_after_the_slot_rounds_in_device_pixels() {
    for (len, size, at, offset) in [
        (1_048_576, 10.0, 1_000_000, 6_000_006.0),
        (65_536, 14.0, 62_383, 524_300.0 + 11.0 / 16.0),
    ] {
        let mut style = single_style();
        style.text.size = size;
        let mut f = Field::with(style, 1.5, false);
        f.set(&"x".repeat(len), at, at + 1);
        let dx = f.state.borrow().scroll_offset() - offset;
        f.send(scroll(12.0, 12.0, dx, 0.0));
        assert_eq!(f.state.borrow().scroll_offset(), offset);
        assert_eq!(f.drawn.borrow().selection.len(), 1, "offset {offset}");
        f.send(scroll(12.0, 12.0, -4.0, 0.0));
        assert!(f.drawn.borrow().selection.is_empty(), "offset {offset}");
    }
}

#[test]
fn scrolling_past_a_half_pixel_origin_keeps_the_line_clipped() {
    let mut style = single_style();
    style.padding = ev_ui::Edges::all(4.5);
    let mut f = Field::with(style, 1.0, false);
    f.set(&"x".repeat(65_536), 0, 0);
    // rounding +4.5 and -4.5 places the text one pixel farther left.
    f.send(scroll(50.0, 11.0, -9.0, 0.0));
    assert_eq!(f.rig.stats().layers_rebuilt, 1);
    assert!(f.rig.stats().render.instances < 1024);
    f.send(scroll(50.0, 11.0, -1.0, 0.0));
    assert_eq!(f.rig.stats().layers_rebuilt, 0);
}

#[test]
fn a_single_unwrapped_line_paints_near_the_horizontal_clip() {
    let text = "x".repeat(65536);
    let mut f = Field::single();
    f.focus();
    for at in [0, 2000, text.len()] {
        f.set(&text, at, at);
        assert!(f.rig.stats().render.instances < 1024, "{:?}", f.rig.stats());
        assert_eq!(f.selection(), (at, at));
    }
}

#[test]
fn dragging_near_the_end_of_an_unwrapped_line_selects_the_exact_bytes() {
    use common::events::{pointer_down, pointer_move};

    let mut f = Field::single();
    f.focus();
    let end = 65_536;
    f.set(&"a".repeat(end), end, end);
    let scroll = f.state.borrow().scroll_offset();
    assert!(scroll > CHAR * (end - 50) as f32);
    let x = |n: usize| Field::x_of(n) - scroll;
    f.send(pointer_down(x(end - 30), 11.0));
    for head in [end - 2, end - 45, end - 30] {
        f.send(pointer_move(x(head), 11.0));
        assert_eq!(f.selection(), (end - 30, head));
        assert_eq!(f.rig.stats().layers_rebuilt, 0);
    }
}

#[test]
fn the_first_frame_before_wrap_width_is_known_bounds_glyphs() {
    let mut state = TextFieldState::new();
    state.set_text(&"word ".repeat(14000));
    let driver = common::driver(
        Box::new(move |ui| {
            ui.text_field(FIELD, &mut state, "", &style());
        }),
        300.0,
        400.0,
    );
    let mut script = ev_host::Script::new(driver);
    let window = script.windows()[0];
    script.send(window, resized(300.0, 400.0, 1.0));
    assert!(script.frame(window));
    let instances = script.handler().stats().render.instances;
    assert!((40..1024).contains(&instances), "{instances} instances");
}

fn visible_field_glyphs(rig: &Rig) -> usize {
    rig.script
        .handler()
        .presenter()
        .0
        .resolved()
        .filter(|(glyph, slot)| {
            let [x, y, w, h] = slot.clip;
            glyph.glyph_slot().is_some()
                && !glyph
                    .rect()
                    .translate(slot.offset[0], slot.offset[1])
                    .intersect(ev_draw::geom::Rect::new(x, y, w, h))
                    .is_empty()
        })
        .count()
}

fn check_tall_field(paragraphs: usize, columns: usize) {
    let mut style = style();
    style.max_lines = 2048;
    let mut state = TextFieldState::new();
    state.set_text(&vec!["a".repeat(columns); paragraphs].join("\n"));
    state.select(0, 0);
    let root = Id::new("root");
    let offset = Rc::new(RefCell::new(0.0));
    let parent = Rc::clone(&offset);
    let mut rig = Rig::new(300.0, 400.0, 1.0, move |ui| {
        ui.set_scroll_offset(root, *parent.borrow());
        ui.scroll(root, &ev_ui::Style::column().grow(), |ui| {
            ui.text_field(FIELD, &mut state, "", &style);
        });
    });
    for scroll in [0.0, 1e6, 0.0] {
        *offset.borrow_mut() = scroll;
        rig.send(Event::Visibility(true));
        rig.settle();
        let field = rig.rect(path(&[root, FIELD])).unwrap();
        assert_eq!(field.y < 0.0, scroll > 0.0);
        assert_eq!(visible_field_glyphs(&rig), 29 * 48);
        let instances = rig.stats().render.instances;
        // at most one extra eight-line block at either edge.
        assert!(instances <= (29 + 16) * 48 + 1, "{instances} at {scroll}");
    }
}

#[test]
fn a_tall_field_skips_wrapped_paragraphs_above_and_below_the_clip() {
    check_tall_field(128, 480);
}

#[test]
fn a_tall_field_also_clips_many_short_paragraphs() {
    check_tall_field(128, 384);
    check_tall_field(1024, 48);
}

#[test]
fn short_paragraphs_share_a_chunk_when_the_whole_field_fits_again() {
    let mut style = style();
    style.max_lines = 64;
    let mut field = Field::with(style, 1.0, false);
    field.set(&vec!["a".repeat(48); 24].join("\n"), 0, 0);
    for height in [400.0, 100.0, 400.0] {
        field.send(resized(300.0, height, 1.0));
        if height > 100.0 {
            assert_eq!(visible_field_glyphs(&field.rig), 24 * 48);
            assert!(field.rig.stats().layers_rebuilt <= 2);
        } else {
            assert_eq!(visible_field_glyphs(&field.rig), 7 * 48);
            assert!(field.rig.stats().render.instances < 10 * 48);
        }
    }
}

#[test]
fn an_outer_horizontal_scroll_clips_a_wide_multiline_field() {
    let root = Id::new("root");
    let mut state = TextFieldState::new();
    state.set_text(&"x".repeat(65_536));
    let rig = Rig::new(300.0, 400.0, 1.0, move |ui| {
        ui.set_scroll_offset(root, 1e6);
        ui.scroll(root, &ev_ui::Style::row().grow(), |ui| {
            ui.text_field(FIELD, &mut state, "", &style());
        });
    });
    let field = rig.rect(path(&[root, FIELD])).unwrap();
    assert!(field.x < -390_000.0, "{field:?}");
    assert_eq!(visible_field_glyphs(&rig), 50);
    let instances = rig.stats().render.instances;
    assert!((40..1024).contains(&instances), "{instances} instances");
}

#[test]
fn an_outer_horizontal_scroll_clips_each_wrapped_row() {
    use ev_ui::{Sizing, Style};

    let root = Id::new("root");
    let wrapper = Id::new("wrapper");
    let mut state = TextFieldState::new();
    state.set_text(&"x".repeat(65_536));
    let offset = Rc::new(RefCell::new(1e6));
    let parent = Rc::clone(&offset);
    let mut rig = Rig::new(300.0, 400.0, 1.0, move |ui| {
        ui.set_scroll_offset(root, *parent.borrow());
        ui.scroll(root, &Style::row().grow(), |ui| {
            let wide = Style::column().size(Sizing::Fixed(98_312.0), Sizing::GROW);
            ui.container(wrapper, &wide, |ui| {
                ui.text_field(FIELD, &mut state, "", &style());
            });
        });
    });
    let field = rig.rect(path(&[root, wrapper, FIELD])).unwrap();
    assert_eq!(field.h, 4.0 * LINE + 2.0 * PAD);
    assert!(field.x < -98_000.0, "{field:?}");
    assert_eq!(visible_field_glyphs(&rig), 200);
    let instances = rig.stats().render.instances;
    assert!((180..2048).contains(&instances), "{instances} instances");
    *offset.borrow_mut() = -field.x - 1.0;
    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(visible_field_glyphs(&rig), 200);
    assert_eq!(rig.stats().layers_rebuilt, 0);
}

#[test]
fn a_draft_survives_the_field_being_hidden() {
    let state = Rc::new(RefCell::new(TextFieldState::new()));
    let show = Rc::new(RefCell::new(true));
    let (st, sh) = (state.clone(), show.clone());
    let mut rig = Rig::new(300.0, 200.0, 1.0, move |ui: &mut Ui| {
        if *sh.borrow() {
            ui.text_field(FIELD, &mut st.borrow_mut(), "Message", &style());
        }
    });
    rig.send(pointer_down_n(10.0, 10.0, 1));
    rig.send(pointer_up_n(10.0, 10.0, 1));
    rig.settle();
    rig.send(text_commit("draft"));
    rig.settle();
    *show.borrow_mut() = false;
    rig.send(Event::Visibility(true));
    rig.settle();
    assert!(rig.rect(FIELD).is_none());
    *show.borrow_mut() = true;
    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(state.borrow().text(), "draft");
    assert!(rig.rect(FIELD).is_some());
    let _ = path(&[]);
}

#[test]
fn an_idle_field_draws_nothing() {
    let mut f = Field::new();
    assert!(!f.rig.wants_frame());
    f.send(Event::Visibility(true));
    let before = f.rig.frames();
    f.advance(Duration::from_secs(3));
    assert_eq!(
        f.rig.frames(),
        before,
        "an unfocused field never asks for a frame"
    );
    let _ = (Id::new("x"), text_commit("x"));
}

#[test]
fn a_field_with_its_own_focus_border_draws_no_ring() {
    // the toolkit's ring surrounds a focused field ...
    let mut plain = Field::with(style(), 1.0, false);
    assert_eq!(plain.drawn.borrow().rings, 0, "not focused: no ring");
    plain.focus();
    assert_eq!(plain.drawn.borrow().rings, 1, "focused: the ring");
    // ... unless the field shows focus in its border
    let own = ev_ui::TextFieldStyle {
        border: Some((1.0, ev_draw::color::Paint::indexed(6))),
        focus_border: Some((1.0, ev_draw::color::Paint::indexed(4))),
        ..style()
    };
    let mut f = Field::with(own, 1.0, false);
    f.focus();
    assert!(f.seen.borrow().response.is_some_and(|r| r.focused));
    assert_eq!(f.drawn.borrow().rings, 0, "no ring around its own border");
    // focus does not move the text
    f.set("hi", 0, 0);
    let c = f.drawn.borrow().caret[0];
    assert!((c[0] + c[2] - (PAD + 1.0)).abs() < 1e-3, "{c:?}");
}
