//! The grid: exact cell geometry, wide characters, runs, cursor shapes,
//! selection, scrolling, key routing and retention, headless.

// tests build their fixtures with plain arithmetic
#![allow(
    clippy::cast_precision_loss,
    clippy::similar_names,
    clippy::assert_is_empty
)]

use crate::common;
use crate::grid_support;

use std::time::Duration;

use common::events::{
    key_char, key_coded, key_down, key_down_with, pointer_down, pointer_move, pointer_up,
    pointer_with, scroll, scroll_lines, text_commit,
};
use ev_draw::color::{Paint, Rgba};
use ev_draw::geom::Point;
use ev_host::{Event, Key, Modifiers, PointerKind};
use ev_ui::grid::{CursorShape, GridCursor, GridEvent, GridLines, LineBuf, LineOrigin, attr};
use grid_support::{BG, CELL, FG, Grid, LINE, Lines, Seg, TLine, cursor};

fn rgb(c: u32) -> Paint {
    Paint::Literal(Rgba::new(
        (c >> 16 & 0xff) as u8,
        (c >> 8 & 0xff) as u8,
        (c & 0xff) as u8,
        255,
    ))
}

#[test]
fn a_glyph_sits_on_its_cell_and_the_line_on_its_row() {
    let g = Grid::new(Lines::texts(&["hello", "ab"]));
    let d = g.drawn();
    // 5 + 2 glyphs: the font's 6 x 10 bitmap, 2 px below the line's top
    // (the line is 14 px and the text 10 px), cell by cell
    assert_eq!(d.glyphs.len(), 7);
    for (i, r) in d.glyphs[..5].iter().enumerate() {
        assert_eq!(*r, [CELL * i as f32, 2.0, 6.0, 10.0], "glyph {i}");
    }
    for (i, r) in d.glyphs[5..].iter().enumerate() {
        assert_eq!(*r, [CELL * i as f32, LINE + 2.0, 6.0, 10.0]);
    }
    let r = g.response();
    assert_eq!((r.cols, r.rows), (50, 14), "300 x 200 px of 6 x 14 cells");
}

#[test]
fn wide_characters_take_two_cells_and_keep_the_rest_on_the_grid() {
    let g = Grid::new(Lines::texts(&["a日b😀c日"]));
    let d = g.drawn();
    // a at 0, 日 at 1 (two cells wide), b at 3, 😀 at 4, c at 6, 日 at 7
    let xs: Vec<f32> = d.glyphs.iter().map(|r| r[0]).collect();
    assert_eq!(xs, [0.0, 6.0, 18.0, 24.0, 36.0, 42.0]);
    assert_eq!(d.glyphs[1][2], 12.0, "a wide glyph is two cells wide");
    assert_eq!(d.glyphs[5][2], d.glyphs[1][2]);
    assert_eq!(d.glyphs[0][2], 6.0);
    assert_eq!(
        g.view.borrow().stats().shaped,
        5,
        "the repeated glyph hits the cache"
    );
}

#[test]
fn runs_paint_their_backgrounds_and_default_background_paints_nothing() {
    let line = TLine::plain(1, "plain")
        .with_seg(10, "red", 0xff_ff_ff, 0xaa_00_00, 0)
        .with_seg(14, "inv", 0x11_22_33, 0x44_55_66, attr::INVERSE);
    let g = Grid::new(Lines {
        lines: vec![line],
        ..Lines::texts(&[])
    });
    let d = g.drawn();
    let quads: Vec<_> = d.backs.iter().filter(|(r, _)| r[2] > 0.0).collect();
    assert_eq!(quads.len(), 2, "the plain run has the pane's background");
    assert_eq!(quads[0].0, [10.0 * CELL, 0.0, 3.0 * CELL, LINE]);
    assert_eq!(quads[0].1, rgb(0xaa_00_00));
    // inverse swaps foreground and background
    assert_eq!(quads[1].0, [14.0 * CELL, 0.0, 3.0 * CELL, LINE]);
    assert_eq!(quads[1].1, rgb(0x11_22_33));
}

#[test]
fn underline_and_strikethrough_span_their_run() {
    let line = TLine::plain(1, "").with_seg(2, "under", FG, BG, attr::UNDERLINE | attr::STRIKE);
    let g = Grid::new(Lines {
        lines: vec![line],
        ..Lines::texts(&[])
    });
    let d = g.drawn();
    assert_eq!(d.strokes.len(), 2);
    let underline = d.strokes[0].0;
    assert_eq!([underline[0], underline[2]], [2.0 * CELL, 5.0 * CELL]);
    // the baseline is 10 px down; the underline starts a pixel below it
    assert_eq!([underline[1], underline[3]], [11.0, 1.0]);
    let strike = d.strokes[1].0;
    assert_eq!([strike[0], strike[2]], [2.0 * CELL, 5.0 * CELL]);
    assert!(strike[1] < 10.0, "the strikethrough is above the baseline");
}

#[test]
fn a_bold_run_and_a_plain_run_use_different_faces() {
    // the fixed shaper gives each weight its own font id: the glyph keys
    // differ, so the atlas holds both
    let line = TLine::plain(1, "ab").with_seg(2, "ab", FG, BG, attr::BOLD);
    let g = Grid::new(Lines {
        lines: vec![line],
        ..Lines::texts(&[])
    });
    assert_eq!(g.drawn().glyphs.len(), 4);
    // 'a' and 'b' in two faces shape four clusters
    assert_eq!(g.view.borrow().stats().shaped, 4);
}

#[test]
fn the_cursor_has_three_shapes_and_blinks_after_a_quiet_moment() {
    let mut lines = Lines::texts(&["abc", "def", "ghi"]);
    lines.cursor = cursor(1, 2, CursorShape::Block);
    let mut g = Grid::new(lines);
    g.focus();
    let block = [2.0 * CELL, LINE, CELL, LINE];
    assert_eq!(g.drawn().mid.len(), 1, "a block under the glyphs");
    assert_eq!(g.drawn().mid[0].0, block);

    g.lines.borrow_mut().cursor = cursor(1, 2, CursorShape::Bar);
    g.refresh();
    let bar = g.drawn().over[0].0;
    assert_eq!([bar[0], bar[1], bar[3]], [2.0 * CELL, LINE, LINE]);
    assert_eq!(bar[2], 2.0, "a bar is two device pixels at scale 1");

    g.lines.borrow_mut().cursor = cursor(1, 2, CursorShape::Underline);
    g.refresh();
    let line = g.drawn().over[0].0;
    assert_eq!(line, [2.0 * CELL, 2.0 * LINE - 2.0, CELL, 2.0]);

    // steady for a blink period, then off and on again
    g.lines.borrow_mut().cursor = cursor(1, 2, CursorShape::Block);
    g.refresh();
    assert_eq!(g.drawn().mid.len(), 1);
    g.rig.script.advance(Duration::from_millis(600));
    g.settle();
    assert!(g.drawn().mid.is_empty(), "off after the steady period");
    g.rig.script.advance(Duration::from_millis(530));
    g.settle();
    assert_eq!(g.drawn().mid.len(), 1, "on again");
    // typing makes it steady again, at once
    g.rig.script.advance(Duration::from_millis(530));
    g.settle();
    assert!(g.drawn().mid.is_empty());
    g.send(key_down(Key::Enter));
    assert_eq!(g.drawn().mid.len(), 1, "a key shows the cursor");
}

#[test]
fn an_unfocused_grid_draws_a_hollow_cursor_that_does_not_blink() {
    let mut lines = Lines::texts(&["abc"]);
    lines.cursor = cursor(0, 1, CursorShape::Block);
    let mut g = Grid::new(lines);
    g.refresh();
    let d = g.drawn();
    assert!(d.mid.is_empty());
    assert_eq!(d.over_borders, [[CELL, 0.0, CELL, LINE]]);
    assert!(
        !g.rig.wants_frame(),
        "a hollow cursor asks for no blink frames"
    );
}

#[test]
fn a_drag_selects_by_cell_and_command_c_copies_it() {
    let mut g = Grid::new(Lines::texts(&["first line", "second line", "third line"]));
    g.focus();
    g.drag((3, 0), (4, 2));
    let d = g.drawn();
    // row 0 from col 3 to the end of the grid, row 1 whole, row 2 to col 4
    assert_eq!(
        d.mid.iter().map(|(r, _)| *r).collect::<Vec<_>>(),
        [
            [3.0 * CELL, 0.0, 47.0 * CELL, LINE],
            [0.0, LINE, 50.0 * CELL, LINE],
            [0.0, 2.0 * LINE, 5.0 * CELL, LINE],
        ]
    );
    g.send(key_char('c', Modifiers::META));
    assert_eq!(
        g.rig.script.host().clipboard.as_deref(),
        // padding past a row's last content is not copied
        Some("st line\nsecond line\nthird")
    );
    assert!(
        g.rig
            .app()
            .events
            .iter()
            .all(|(_, e)| !matches!(e, Event::Key(_))),
        "a copy that took the key is not the application's"
    );
    // Cmd-Shift-C copies as well
    g.rig.script.host_mut().clipboard = None;
    g.send(key_char('c', Modifiers::META | Modifiers::SHIFT));
    assert!(g.rig.script.host().clipboard.is_some());
}

#[test]
fn a_click_selects_nothing_and_clears_what_was_selected() {
    let mut g = Grid::new(Lines::texts(&["some text here"]));
    g.focus();
    g.drag((1, 0), (4, 0));
    assert!(g.response().has_selection);
    g.send(pointer_with(
        PointerKind::Down,
        40.0,
        5.0,
        1,
        Modifiers::NONE,
    ));
    g.send(pointer_with(PointerKind::Up, 40.0, 5.0, 1, Modifiers::NONE));
    assert!(!g.response().has_selection);
    assert!(g.drawn().mid.is_empty());
}

#[test]
fn a_fractional_scroll_selects_the_row_cut_by_the_bottom_edge() {
    let mut g = Grid::new(Lines::numbered(40));
    g.focus();
    // one and a half rows up: the grid holds 14 rows and shows part of 15
    g.send(scroll(10.0, 10.0, 0.0, 1.5 * LINE));
    let stats = g.view.borrow().stats();
    assert_eq!((stats.top, stats.visible), (24, 15));
    let select = |g: &mut Grid, y: f32| {
        g.send(pointer_down(1.0, y));
        g.send(pointer_move(6.5 * CELL, y));
        g.send(pointer_up(6.5 * CELL, y));
        g.view.borrow_mut().selection_text(&*g.lines.borrow())
    };
    // rows start at -7, 7, ... 175, 189 and the window ends at 200
    assert_eq!(select(&mut g, 1.0).as_deref(), Some("line 24"));
    assert_eq!(select(&mut g, 188.0).as_deref(), Some("line 37"));
    assert_eq!(select(&mut g, 190.0).as_deref(), Some("line 38"));
    assert_eq!(g.drawn().mid[0].0[1], 189.0, "tinted under the pointer");
    // half a row more: 14 whole rows end at 196, and the strip below them
    // belongs to the last one
    g.send(scroll(10.0, 10.0, 0.0, 0.5 * LINE));
    let stats = g.view.borrow().stats();
    assert_eq!((stats.top, stats.visible), (24, 14));
    assert_eq!(select(&mut g, 198.0).as_deref(), Some("line 37"));
}

#[test]
fn copied_text_joins_wrapped_rows_and_keeps_wide_characters_whole() {
    let lines = Lines {
        lines: vec![
            // a row that wraps into the next: joined with no newline, whole
            TLine {
                cells: 8,
                copy: 8,
                ..TLine::plain(1, "abcdefgh").wrapping()
            },
            TLine::plain(2, "ij"),
            TLine::plain(3, "日本語x"),
            TLine::plain(4, "tail"),
        ],
        ..Lines::texts(&[])
    };
    let mut g = Grid::new(lines);
    g.focus();
    g.drag((2, 0), (1, 1));
    assert_eq!(
        g.view
            .borrow_mut()
            .selection_text(&*g.lines.borrow())
            .as_deref(),
        Some("cdefghij")
    );
    // from the second half of 日 to the first half of 語: both whole
    g.drag((1, 2), (4, 2));
    assert_eq!(
        g.view
            .borrow_mut()
            .selection_text(&*g.lines.borrow())
            .as_deref(),
        Some("日本語")
    );
    // the selection is backwards: the text is the same
    g.drag((1, 1), (2, 0));
    assert_eq!(
        g.view
            .borrow_mut()
            .selection_text(&*g.lines.borrow())
            .as_deref(),
        Some("cdefghij")
    );
}

#[test]
fn a_line_longer_than_the_cell_range_draws_and_copies_its_start() {
    // past the 65,535 cells a line can count, in both run forms
    for rest in ["x", "\u{e9}"] {
        let text = format!("start{}", rest.repeat(70_000));
        let lines = Lines {
            lines: vec![TLine {
                cells: u16::MAX,
                copy: u16::MAX,
                segs: vec![Seg {
                    col: 0,
                    text,
                    fg: FG,
                    bg: BG,
                    attrs: 0,
                }],
                ..TLine::plain(1, "")
            }],
            ..Lines::texts(&[])
        };
        let mut g = Grid::new(lines);
        g.focus();
        g.drag((0, 0), (4, 0));
        assert_eq!(
            g.view
                .borrow_mut()
                .selection_text(&*g.lines.borrow())
                .as_deref(),
            Some("start"),
            "{rest}"
        );
    }
}

#[test]
fn the_selection_follows_its_lines_while_output_scrolls_and_dies_with_them() {
    let mut g = Grid::new(Lines::numbered(40));
    g.focus();
    // at the bottom: lines 26..40 are in view; select lines 30 and 31
    g.drag((0, 4), (3, 5));
    let before = g.view.borrow_mut().selection_text(&*g.lines.borrow());
    assert_eq!(before.as_deref(), Some("line 30\nline"));
    // three more lines arrive: everything moves up, the selection with it
    for i in 40..43 {
        g.lines.borrow_mut().push(&format!("line {i}"));
    }
    g.refresh();
    assert_eq!(
        g.view.borrow_mut().selection_text(&*g.lines.borrow()),
        before,
        "the selection is anchored to lines, not rows"
    );
    let rows: Vec<f32> = g.drawn().mid.iter().map(|(r, _)| r[1]).collect();
    assert_eq!(
        rows,
        [LINE, 2.0 * LINE],
        "and it moved up three rows on screen"
    );
    // the first line it was anchored to drops off the front: it is void
    g.lines.borrow_mut().lines.drain(..31);
    g.refresh();
    assert!(!g.response().has_selection);
    assert!(g.drawn().mid.is_empty());
    // a new epoch voids a selection too
    let mut g = Grid::new(Lines::numbered(10));
    g.focus();
    g.drag((0, 0), (3, 2));
    assert!(g.response().has_selection);
    g.lines.borrow_mut().epoch += 1;
    g.refresh();
    assert!(!g.response().has_selection);
}

#[test]
fn retained_terminal_rows_do_not_scan_scrollback_when_the_front_moves() {
    let mut counts = Vec::new();
    for history in [250, 5000] {
        let mut lines = Lines::numbered(history + 60);
        lines.origin = Some(LineOrigin {
            generation: 1,
            dropped: 0,
        });
        let mut g = Grid::sized(300.0, 60.0 * LINE, 1.0, lines);
        g.focus();
        g.send(scroll_lines(10.0, 10.0, 199.0));
        g.drag((1, 5), (2, 10));
        let copied = g.view.borrow_mut().selection_text(&*g.lines.borrow());
        assert!(copied.is_some());
        let top = g.view.borrow().stats().top;
        let anchor = g.lines.borrow().lines[top].id;
        let read_ids = |g: &Grid| g.lines.borrow().ids.replace(0);
        read_ids(&g);
        g.refresh();
        let warm = read_ids(&g);

        let mut dropped = 0;
        for drop in [1, 7] {
            {
                let mut lines = g.lines.borrow_mut();
                lines.lines.drain(..drop);
                lines.origin.as_mut().unwrap().dropped += drop as u64;
                for _ in 0..drop {
                    lines.push("new output");
                }
            }
            dropped += drop;
            g.refresh();
            let shifted = read_ids(&g);
            let stats = g.view.borrow().stats();
            assert_eq!(stats.visible, 60);
            assert_eq!(stats.top, top - dropped);
            assert_eq!(g.lines.borrow().lines[stats.top].id, anchor);
            assert_eq!(stats.built_last_frame, 0);
            assert_eq!(
                g.view.borrow_mut().selection_text(&*g.lines.borrow()),
                copied
            );
            read_ids(&g);
            g.refresh();
            assert_eq!(read_ids(&g), warm);
            eprintln!("history={history} drop={drop} warm={warm} shifted={shifted}");
            counts.push((warm, shifted));
        }
    }
    assert!(
        counts.iter().all(|(warm, shifted)| *shifted <= warm + 3),
        "at most one extra candidate check for each anchor and endpoint: {counts:?}"
    );
}

#[test]
fn retained_terminal_selection_keeps_surviving_rows_through_a_same_epoch_reset() {
    let mut lines = Lines::numbered(40);
    lines.origin = Some(LineOrigin {
        generation: 1,
        dropped: 0,
    });
    let mut g = Grid::new(lines);
    g.focus();
    g.send(scroll_lines(10.0, 10.0, 3.0));
    // the first endpoint is in history; the second is the first live row
    g.drag((1, 2), (2, 3));
    g.send(key_char('c', Modifiers::META));
    let copy = g.rig.script.host().clipboard.clone();
    assert_eq!(copy.as_deref(), Some("ine 25\nlin"));

    {
        let mut lines = g.lines.borrow_mut();
        lines.lines.remove(0);
        lines.push("new live row");
        lines.origin.as_mut().unwrap().dropped = 1;
        assert_eq!(lines.lines[25].id, 27, "the live endpoint entered history");
    }
    g.refresh();
    assert_eq!(g.view.borrow().stats().top, 22);
    assert_eq!(g.view.borrow_mut().selection_text(&*g.lines.borrow()), copy);

    {
        let mut lines = g.lines.borrow_mut();
        // a new baseline retains both endpoints at new indices and keeps
        // the wire epoch. subsequent drops advance the new origin again.
        lines.lines.remove(0);
        lines.push("after reset");
        lines.origin = Some(LineOrigin {
            generation: 2,
            dropped: 4,
        });
    }
    g.refresh();
    assert_eq!(g.view.borrow().stats().top, 21);
    assert_eq!(g.view.borrow_mut().selection_text(&*g.lines.borrow()), copy);
    assert!(g.response().has_selection);

    {
        let mut lines = g.lines.borrow_mut();
        lines.lines.drain(..24);
        lines.origin.as_mut().unwrap().dropped += 24;
        assert_eq!(lines.lines[0].id, 27, "only the live endpoint survived");
    }
    g.refresh();
    assert!(!g.response().has_selection);
    assert_eq!(g.view.borrow().stats().top, 0);
    g.rig.script.host_mut().clipboard = Some("keep the clipboard".into());
    g.send(key_char('c', Modifiers::META));
    assert_eq!(
        g.rig.script.host().clipboard.as_deref(),
        Some("keep the clipboard")
    );
}

#[test]
fn a_shifted_index_for_a_reordered_live_row_is_checked_by_id() {
    let mut lines = Lines::numbered(40);
    lines.origin = Some(LineOrigin {
        generation: 1,
        dropped: 0,
    });
    let mut g = Grid::new(lines);
    g.focus();
    g.drag((0, 0), (6, 0));
    {
        let mut lines = g.lines.borrow_mut();
        lines.lines.remove(0);
        lines.push("new live row");
        lines.origin.as_mut().unwrap().dropped = 1;
        // the old and translated hints both resolve to different IDs
        lines.lines.swap(25, 27);
    }
    g.refresh();
    assert!(g.response().at_bottom);
    assert_eq!(
        g.view
            .borrow_mut()
            .selection_text(&*g.lines.borrow())
            .as_deref(),
        Some("line 26")
    );
    assert_eq!(g.drawn().mid[0].0[1], LINE);
    // a real epoch change voids the selection even if the IDs repeat
    g.lines.borrow_mut().epoch += 1;
    g.refresh();
    assert!(!g.response().has_selection);
}

#[test]
fn the_view_stays_at_the_bottom_until_the_reader_scrolls_up() {
    let mut g = Grid::new(Lines::numbered(100));
    let top = |g: &Grid| g.view.borrow().stats().top;
    assert!(g.response().at_bottom);
    assert_eq!(top(&g), 86, "the last 14 lines of 100");
    // new output keeps the newest in view
    for i in 100..130 {
        g.lines.borrow_mut().push(&format!("line {i}"));
    }
    g.refresh();
    assert!(g.response().at_bottom);
    assert_eq!(top(&g), 116);
    // the wheel (content moves down) goes back into the scrollback
    g.send(scroll_lines(10.0, 10.0, 10.0));
    assert!(!g.response().at_bottom);
    assert_eq!(top(&g), 106);
    // output arrives while the reader is back there: nothing moves
    for i in 130..140 {
        g.lines.borrow_mut().push(&format!("line {i}"));
    }
    g.refresh();
    assert_eq!(top(&g), 106);
    // and when lines drop off the front, the viewport keeps its lines
    let first = g.lines.borrow().lines[106].id;
    g.lines.borrow_mut().lines.drain(..20);
    g.refresh();
    assert_eq!(top(&g), 86);
    assert_eq!(g.lines.borrow().lines[86].id, first);
    // a key returns to the live screen and is sent
    g.focus();
    g.send(key_down(Key::Enter));
    assert!(g.response().at_bottom);
    assert_eq!(top(&g), 120 - 14);
    assert!(matches!(g.events().last(), Some(GridEvent::Key { name, .. }) if name == "enter"));
    // scrolling down to the bottom follows the output again
    g.send(scroll_lines(10.0, 10.0, 5.0));
    assert!(!g.response().at_bottom);
    g.send(scroll_lines(10.0, 10.0, -2.0));
    assert!(!g.response().at_bottom);
    g.send(scroll_lines(10.0, 10.0, -50.0));
    assert!(g.response().at_bottom);
    assert_eq!(top(&g), 106);
}

#[test]
fn scrolling_is_by_fractional_lines_and_moves_slots_not_chunks() {
    let mut g = Grid::new(Lines::numbered(60));
    let built = g.built();
    // seven pixels is half a line
    g.send(scroll(10.0, 10.0, 0.0, 7.0));
    let d = g.drawn();
    let first = d.glyphs.iter().map(|r| r[1]).fold(f32::MAX, f32::min);
    // the line above the old top is drawn half a line up: its top is at
    // -7, its glyphs 2 px below it
    assert_eq!(first, -7.0 + 2.0);
    let one = g.built() - built;
    assert_eq!(one, 1, "only the line that came into view was built");
    // back down by the same amount: nothing is built
    g.send(scroll(10.0, 10.0, 0.0, -7.0));
    assert_eq!(g.built() - built, one, "scrolling back builds nothing");
    assert_eq!(
        g.drawn()
            .glyphs
            .iter()
            .map(|r| r[1])
            .fold(f32::MAX, f32::min),
        2.0
    );
}

#[test]
fn small_scrolls_add_up_in_a_long_scrollback() {
    struct Long;
    impl GridLines for Long {
        fn len(&self) -> usize {
            1_000_014
        }
        fn id(&self, i: usize) -> u64 {
            i as u64
        }
        fn revision(&self, _: usize) -> u64 {
            0
        }
        fn fill(&self, _: usize, _: &mut LineBuf) {}
        fn cursor(&self) -> Option<GridCursor> {
            None
        }
    }
    let g = Grid::new(Lines::numbered(1));
    let mut view = g.view.borrow_mut();
    // a hundred half-pixel steps of a trackpad, at two line heights
    for (line_h, top) in [(14.0, 999_996), (18.0, 999_997)] {
        view.scroll_to_bottom();
        for _ in 0..100 {
            view.scroll_by(&Long, 0.5 / line_h);
        }
        assert!(!view.at_bottom(), "line height {line_h}");
        let first = view.cell_at(&Long, Point::new(0.0, 0.0));
        assert_eq!(first, Some((top, 0)), "line height {line_h}");
        // the same way back, and a hair for the rounding of the steps
        for _ in 0..100 {
            view.scroll_by(&Long, -0.5 / line_h);
        }
        view.scroll_by(&Long, -1e-3);
        assert!(view.at_bottom(), "line height {line_h}");
    }
    // the oldest line stays put however far the wheel turns
    for _ in 0..2 {
        view.scroll_by(&Long, 2e6);
        assert_eq!(view.cell_at(&Long, Point::new(0.0, 0.0)), Some((0, 0)));
    }
    // a step so small that the rest of its line rounds up to a whole one
    view.scroll_by(&Long, -8.0);
    view.scroll_by(&Long, 1e-9);
    assert_eq!(view.cell_at(&Long, Point::new(0.0, 0.0)), Some((7, 0)));
    assert_eq!(view.cell_at(&Long, Point::new(0.0, 0.5)), Some((8, 0)));
}

#[test]
fn every_key_goes_to_the_application_unless_it_uses_command() {
    let mut g = Grid::new(Lines::numbered(3));
    // not focused: nothing is taken
    g.send(key_down(Key::Enter));
    assert!(g.events().is_empty());
    g.focus();
    g.send(key_down(Key::Enter));
    g.send(key_down(Key::Tab));
    g.send(key_down_with(Key::char('c'), Modifiers::CTRL));
    g.send(key_down_with(Key::char('w'), Modifiers::CTRL));
    g.send(key_down_with(Key::char('f'), Modifiers::ALT));
    g.send(key_down_with(Key::Left, Modifiers::ALT | Modifiers::SHIFT));
    g.send(key_down(Key::F(5)));
    g.send(text_commit("é"));
    let key = |name: &str, modifiers: u8| GridEvent::Key {
        name: name.into(),
        text: String::new(),
        modifiers,
    };
    assert_eq!(
        g.events(),
        [
            key("enter", 0),
            key("tab", 0),
            key("c", 4),
            key("w", 4),
            key("f", 2),
            key("left", 3),
            key("f5", 0),
            GridEvent::Text("é".into()),
        ]
    );
    // Tab went to the shell, not to the focus traversal
    assert!(g.response().focused);
    // a Command key is not consumed: the application sees it
    let seen = g.rig.app().events.len();
    g.send(key_char('t', Modifiers::META));
    g.send(key_char('k', Modifiers::META | Modifiers::SHIFT));
    assert!(g.events().is_empty());
    let app_keys = g.rig.app().events.len() - seen;
    assert_eq!(app_keys, 2, "both reached the application");
    // a bare modifier is nobody's input
    g.send(key_down(Key::Shift));
    assert!(g.events().is_empty());
}

#[test]
fn command_v_hands_over_the_clipboard_and_a_copy_without_selection_is_not_taken() {
    let mut g = Grid::new(Lines::numbered(3));
    g.focus();
    g.rig.script.host_mut().clipboard = Some("pasted text\nwith a newline".into());
    g.send(key_char('v', Modifiers::META));
    assert_eq!(
        g.events(),
        [GridEvent::Paste("pasted text\nwith a newline".into())]
    );
    let seen = g.rig.app().events.len();
    g.send(key_char('c', Modifiers::META));
    assert!(
        g.rig.app().events.len() > seen,
        "with nothing selected Cmd-C is the application's"
    );
}

#[test]
fn copy_and_paste_follow_the_physical_keys_of_another_layout() {
    use ev_host::code;

    let mut chords = vec![Modifiers::META];
    if cfg!(all(target_os = "linux", feature = "linux-preview")) {
        chords.push(Modifiers::CTRL | Modifiers::SHIFT);
    }
    for modifiers in chords {
        let mut g = Grid::new(Lines::texts(&["first", "second"]));
        g.focus();
        g.drag((0, 0), (4, 0));
        // Cyrillic letters at the places of the Latin C and V
        g.send(key_coded('с', code::C, modifiers));
        assert_eq!(
            g.rig.script.host().clipboard.as_deref(),
            Some("first"),
            "{modifiers:?}"
        );
        g.send(key_coded('м', code::V, modifiers));
        assert_eq!(
            g.events(),
            [GridEvent::Paste("first".into())],
            "{modifiers:?}"
        );
    }
}

#[test]
fn copy_goes_by_the_letter_before_the_place_of_the_key() {
    use ev_host::code;

    let mut g = Grid::new(Lines::texts(&["first"]));
    g.focus();
    g.drag((0, 0), (4, 0));
    let press = |g: &mut Grid, letter, code| {
        g.rig.script.host_mut().clipboard = None;
        g.rig.app().events.clear();
        g.send(key_coded(letter, code, Modifiers::META));
        assert_eq!(g.events(), []);
        let copied = g.rig.script.host().clipboard.clone();
        (copied, g.rig.app().events.len())
    };
    // a Dvorak layout has its C at the I, and a J at the C
    assert_eq!(press(&mut g, 'c', code::I), (Some("first".into()), 0));
    assert_eq!(press(&mut g, 'j', code::C), (None, 1));
    // with nothing selected the application gets the copy
    g.send(pointer_down(1.0, 1.0));
    g.send(pointer_up(1.0, 1.0));
    assert_eq!(press(&mut g, 'с', code::C), (None, 1));
}

#[test]
fn a_newer_host_copy_does_not_change_an_earlier_grid_paste() {
    let mut g = Grid::new(Lines::texts(&["first", "second"]));
    g.focus();
    g.drag((0, 0), (4, 0));
    let build = &mut g.rig.app().build;
    let mut grid = std::mem::replace(build, Box::new(|_| {}));
    *build = Box::new(move |ui| {
        let later = ui.events().find_map(|event| match &event.event {
            Event::Key(key) if key.key.base_char() == Some('b') => Some(event.order),
            _ => None,
        });
        if let Some(order) = later {
            ui.clipboard_set_at("later widget", order);
        }
        grid(ui);
    });

    for key in ['c', 'v', 'b'] {
        g.rig.send(key_char(key, Modifiers::META));
    }
    g.rig.settle();
    assert_eq!(g.events(), [GridEvent::Paste("first".into())]);
    assert_eq!(
        g.rig.script.host().clipboard.as_deref(),
        Some("later widget")
    );
}

#[test]
fn repeated_line_ids_draw_each_revision_at_its_own_row() {
    let mut lines = Lines::texts(&["a", "bc", "a", "def"]);
    // rows 0 and 2 share a cached chunk. the last row replaces it.
    lines.lines[2].id = 1;
    lines.lines[3].id = 1;
    lines.lines[3].rev = 2;
    let mut g = Grid::new(lines);
    for _ in 0..4 {
        g.lines.borrow().ids.set(0);
        g.refresh();
        let drawn = g.drawn();
        let rows: Vec<_> = drawn.glyphs.iter().map(|r| (r[1] / LINE).floor()).collect();
        assert_eq!(rows, [0.0, 1.0, 1.0, 2.0, 3.0, 3.0, 3.0]);
        assert_eq!(g.view.borrow().stats().built_last_frame, 2);
        assert_eq!(g.lines.borrow().ids.get(), 4);
        assert_eq!(
            g.rig.script.handler().last_presentation(),
            Some(ev_ui::Presentation::Submitted)
        );
    }
}

#[test]
fn a_steady_frame_builds_nothing_and_a_changed_line_builds_one_chunk() {
    let mut g = Grid::new(Lines::numbered(30));
    let fills = g.lines.borrow().fills.get();
    let built = g.built();
    assert_eq!(built, 14, "the lines in view");
    g.lines.borrow().ids.set(0);
    for _ in 0..5 {
        g.refresh();
    }
    assert_eq!(g.built(), built);
    assert_eq!(g.lines.borrow().ids.get(), 14 * 5);
    assert_eq!(
        g.lines.borrow().fills.get(),
        fills,
        "no line was read again"
    );
    // the line at row 3 changes
    let top = 30 - 14;
    g.lines.borrow_mut().set(top + 3, "changed!");
    g.refresh();
    assert_eq!(g.built(), built + 1);
    assert_eq!(g.lines.borrow().fills.get(), fills + 1);
    // a line out of view changing builds nothing
    g.lines.borrow_mut().set(0, "far away");
    g.refresh();
    assert_eq!(g.built(), built + 1);
    // a new palette builds the lines in view again, once
    g.view.borrow_mut().set_colors(ev_ui::grid::GridColors {
        foreground: 0x00ff_ffff,
        ..grid_support::default_colors()
    });
    g.refresh();
    assert_eq!(g.built(), built + 1 + 14);
    g.refresh();
    assert_eq!(g.built(), built + 1 + 14);
    // so does the source's style revision
    g.lines.borrow_mut().style_rev += 1;
    g.refresh();
    assert_eq!(g.built(), built + 1 + 28);
}

#[test]
fn plain_ascii_is_shaped_once_per_character_whatever_the_lines_say() {
    let mut g = Grid::new(Lines::texts(&["hello world", "hello world"]));
    let after_first = g.shaper.shapes.load(std::sync::atomic::Ordering::Relaxed);
    // "M" for the cell width, then one shape per distinct character:
    // h e l o w r d (and the space is not shaped)
    assert_eq!(after_first, 1 + 7);
    // fifty different lines of the same characters shape nothing more
    {
        let mut l = g.lines.borrow_mut();
        for i in 0..14 {
            l.set(i.min(1), &"world hello ".repeat(3 + i));
        }
    }
    g.refresh();
    assert_eq!(
        g.shaper.shapes.load(std::sync::atomic::Ordering::Relaxed),
        after_first
    );
}

#[test]
fn the_grid_reports_its_size_in_cells_and_follows_a_resize() {
    let mut g = Grid::new(Lines::numbered(5));
    assert_eq!((g.response().cols, g.response().rows), (50, 14));
    g.rig.script.resize(g.rig.window, (150.0, 100.0), 1.0);
    g.settle();
    g.refresh();
    let r = g.response();
    assert_eq!((r.cols, r.rows), (25, 7));
    assert_eq!(g.view.borrow().size_cells(), (25, 7));
}

#[test]
fn the_input_method_is_told_where_the_cursor_is_and_nothing_while_option_is_down() {
    let mut lines = Lines::texts(&["abc", "def"]);
    lines.cursor = cursor(1, 3, CursorShape::Block);
    let mut g = Grid::new(lines);
    g.focus();
    g.refresh();
    let id = g
        .rig
        .script
        .window(g.rig.window)
        .unwrap()
        .text_input()
        .cloned();
    let rect = id.expect("a focused grid describes itself").rect;
    assert_eq!(
        (rect.x, rect.y, rect.width, rect.height),
        (3.0 * CELL, LINE, CELL, LINE)
    );
    // option is meta: its keys must arrive as keys, not as composed text
    g.send(key_down_with(Key::Alt, Modifiers::ALT));
    assert!(
        g.rig
            .script
            .window(g.rig.window)
            .unwrap()
            .text_input()
            .is_none()
    );
    g.send(Event::Key(ev_host::KeyEvent::new(
        ev_host::KeyState::Up,
        Key::Alt,
    )));
    assert!(
        g.rig
            .script
            .window(g.rig.window)
            .unwrap()
            .text_input()
            .is_some()
    );
}

#[test]
fn inherited_clip_grid_slots_keep_full_columns_and_selection() {
    use std::{cell::Cell, rc::Rc};
    let width = Rc::new(Cell::new(80.0));
    let mut grid = Grid::clipped(
        Lines {
            cursor: cursor(0, 1, CursorShape::Block),
            ..Lines::texts(&["abcdefghijklmnopqrst", "second"])
        },
        width.clone(),
    );
    grid.drag((1, 0), (10, 0));
    let selected = grid.view.borrow_mut().selection_text(&*grid.lines.borrow());
    assert_ne!(selected, None);
    let clips = |grid: &Grid| {
        grid.rig.driver().presenter().0.resolved()
        .filter(|(i, _)| i.glyph_slot().is_some() || matches!(i.fill_paint(), Paint::Literal(color) if color.a == 110 || color.a == 140))
        .map(|(_, slot)| slot.clip).collect::<Vec<_>>()
    };
    assert_ne!(clips(&grid), [] as [[f32; 4]; 0]);
    for clip in clips(&grid) {
        assert_eq!((clip[0], clip[2]), (0.0, 80.0));
    }
    assert_eq!(grid.response().cols, 50);
    width.set(0.0);
    grid.refresh();
    assert_eq!(clips(&grid), [] as [[f32; 4]; 0]);
    assert_eq!(grid.response().cols, 50);
    assert_eq!(
        grid.view.borrow_mut().selection_text(&*grid.lines.borrow()),
        selected
    );
    width.set(80.0);
    grid.refresh();
    assert_ne!(clips(&grid), [] as [[f32; 4]; 0]);
    for clip in clips(&grid) {
        assert_eq!(clip[2], 80.0);
    }
}

#[test]
fn canceled_grid_capture_keeps_earlier_moves_and_valid_outside_releases() {
    use common::events::{pointer_down, pointer_up};
    let mut grid = Grid::new(Lines::texts(&["abcdefghijklmnopqrst"]));
    let at = Grid::at(0, 0);
    grid.send(pointer_down(at.0, at.1));
    let move_to = |col| {
        let p = Grid::at(col, 0);
        pointer_with(PointerKind::Moved, p.0, p.1, 1, Modifiers::NONE)
    };
    grid.rig.send(move_to(4));
    grid.rig.send(Event::Focus(false));
    grid.rig.send(Event::Focus(true));
    grid.rig.send(move_to(10));
    grid.settle();
    assert_eq!(
        grid.view
            .borrow_mut()
            .selection_text(&*grid.lines.borrow())
            .as_deref(),
        Some("abcde"),
        "only moves before cancellation belong to the old drag"
    );
    grid.send(move_to(12));
    assert_eq!(
        grid.view
            .borrow_mut()
            .selection_text(&*grid.lines.borrow())
            .as_deref(),
        Some("abcde")
    );
    grid.send(pointer_down(at.0, at.1));
    grid.send(pointer_with(
        PointerKind::Moved,
        500.0,
        at.1,
        1,
        Modifiers::NONE,
    ));
    grid.send(pointer_up(500.0, at.1));
    assert_eq!(
        grid.view
            .borrow_mut()
            .selection_text(&*grid.lines.borrow())
            .as_deref(),
        Some("abcdefghijklmnopqrst"),
        "an owned release outside the viewport still completes selection"
    );
}

fn nonprimary_release(secondary: bool, release_elsewhere: bool) {
    use common::events::{middle_down, middle_up, pointer_down, pointer_up, right_down, right_up};
    let mut widget = Grid::new(Lines::texts(&["abcdefghijklmnopqrst"]));
    widget.focus();
    let at = |n| Grid::at(n, 0);
    let (x, y) = at(0);
    widget.send(pointer_down(x, y));
    let (x, y) = at(4);
    widget.send(pointer_move(x, y));
    assert_eq!(
        widget
            .view
            .borrow_mut()
            .selection_text(&*widget.lines.borrow())
            .as_deref(),
        Some("abcde")
    );
    let (down, up): (fn(f32, f32) -> Event, fn(f32, f32) -> Event) = if secondary {
        (right_down, right_up)
    } else {
        (middle_down, middle_up)
    };
    widget.send(down(x, y));
    let (x, y) = if release_elsewhere { at(8) } else { at(4) };
    widget.send(up(x, y));
    assert_eq!(
        widget
            .view
            .borrow_mut()
            .selection_text(&*widget.lines.borrow())
            .as_deref(),
        Some("abcde")
    );
    let (x, y) = at(10);
    widget.send(pointer_move(x, y));
    assert_eq!(
        widget
            .view
            .borrow_mut()
            .selection_text(&*widget.lines.borrow())
            .as_deref(),
        Some("abcdefghijk")
    );
    widget.send(pointer_up(x, y));
    let (x, y) = at(14);
    widget.send(pointer_move(x, y));
    assert_eq!(
        widget
            .view
            .borrow_mut()
            .selection_text(&*widget.lines.borrow())
            .as_deref(),
        Some("abcdefghijk")
    );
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
    let mut widget = Grid::new(Lines::texts(&["abcdefghijklmnopqrst"]));
    widget.focus();
    let at = |n| Grid::at(n, 0);
    let (x, y) = at(0);
    widget.send(pointer_down(x, y));
    let (x, y) = at(4);
    widget.send(pointer_move(x, y));
    assert_eq!(
        widget
            .view
            .borrow_mut()
            .selection_text(&*widget.lines.borrow())
            .as_deref(),
        Some("abcde")
    );
    widget.send(pointer_up(x, y));
    let (x, y) = at(10);
    widget.send(pointer_move(x, y));
    assert_eq!(
        widget
            .view
            .borrow_mut()
            .selection_text(&*widget.lines.borrow())
            .as_deref(),
        Some("abcde")
    );
    let (x, y) = at(0);
    widget.send(pointer_down(x, y));
    let (x, y) = at(4);
    widget.send(pointer_move(x, y));
    assert_eq!(
        widget
            .view
            .borrow_mut()
            .selection_text(&*widget.lines.borrow())
            .as_deref(),
        Some("abcde")
    );
    widget.send(Event::Focus(false));
    widget.send(Event::Focus(true));
    let (x, y) = at(10);
    widget.send(pointer_move(x, y));
    assert_eq!(
        widget
            .view
            .borrow_mut()
            .selection_text(&*widget.lines.borrow())
            .as_deref(),
        Some("abcde")
    );
    widget.send(pointer_up(x, y));
    assert_eq!(
        widget
            .view
            .borrow_mut()
            .selection_text(&*widget.lines.borrow())
            .as_deref(),
        Some("abcde")
    );
}
