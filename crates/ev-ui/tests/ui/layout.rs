//! Layout, case by case, with exact rectangles. Text uses the fixed
//! shaper: at size 10 every character is 6 wide and a line is 12 high.

use std::cell::Cell;
use std::rc::Rc;

use crate::common;

use common::events::{scroll, scroll_lines};
use common::{Rig, assert_rect};
use ev_draw::color::Paint;
use ev_draw::geom::Point;
use ev_draw::text::{FontId, TextStyle};
use ev_host::Event;
use ev_ui::{Align, Anchor, Direction, Edges, Id, Side, Sizing, Style, Ui};

const A: Id = Id::new("a");
const B: Id = Id::new("b");
const C: Id = Id::new("c");
const D: Id = Id::new("d");
const BOX: Id = Id::new("box");
const OUTER: Id = Id::new("outer");
const MIDDLE: Id = Id::new("middle");
const INNER: Id = Id::new("inner");

fn text() -> TextStyle {
    TextStyle {
        font: FontId(0),
        size: 10.0,
        line_height: 12.0,
        paint: Paint::indexed(3),
        underline: false,
        strike: false,
        background: None,
    }
}

fn fixed(w: f32, h: f32) -> Style {
    Style::row().size(Sizing::Fixed(w), Sizing::Fixed(h))
}

fn leaf(ui: &mut Ui, id: Id, w: f32, h: f32) {
    ui.container(id, &fixed(w, h), |_| {});
}

fn rig(build: impl FnMut(&mut Ui) + 'static) -> Rig {
    Rig::new(400.0, 300.0, 1.0, build)
}

#[test]
fn fixed_children_in_a_row() {
    let rig = rig(|ui| {
        ui.container(BOX, &Style::row(), |ui| {
            leaf(ui, A, 50.0, 20.0);
            leaf(ui, B, 30.0, 40.0);
        });
    });
    assert_rect(&rig, BOX, [0.0, 0.0, 80.0, 40.0]);
    assert_rect(&rig, A, [0.0, 0.0, 50.0, 20.0]);
    assert_rect(&rig, B, [50.0, 0.0, 30.0, 40.0]);
}

#[test]
fn fixed_children_in_a_column() {
    let rig = rig(|ui| {
        ui.container(BOX, &Style::column(), |ui| {
            leaf(ui, A, 50.0, 20.0);
            leaf(ui, B, 30.0, 40.0);
        });
    });
    assert_rect(&rig, BOX, [0.0, 0.0, 50.0, 60.0]);
    assert_rect(&rig, A, [0.0, 0.0, 50.0, 20.0]);
    assert_rect(&rig, B, [0.0, 20.0, 30.0, 40.0]);
}

#[test]
fn top_level_nodes_stack_in_the_window_column() {
    let rig = rig(|ui| {
        leaf(ui, A, 10.0, 10.0);
        leaf(ui, B, 10.0, 10.0);
    });
    assert_rect(&rig, A, [0.0, 0.0, 10.0, 10.0]);
    assert_rect(&rig, B, [0.0, 10.0, 10.0, 10.0]);
}

#[test]
fn fit_sums_children_padding_and_gaps() {
    let rig = rig(|ui| {
        let style = Style::row().pad(5.0).gap(10.0);
        ui.container(BOX, &style, |ui| {
            leaf(ui, A, 20.0, 10.0);
            leaf(ui, B, 30.0, 25.0);
            leaf(ui, C, 40.0, 5.0);
        });
    });
    // 20 + 30 + 40 + 2 gaps of 10, plus 2 * 5 padding; tallest child 25 + 10
    assert_rect(&rig, BOX, [0.0, 0.0, 120.0, 35.0]);
    assert_rect(&rig, A, [5.0, 5.0, 20.0, 10.0]);
    assert_rect(&rig, B, [35.0, 5.0, 30.0, 25.0]);
    assert_rect(&rig, C, [75.0, 5.0, 40.0, 5.0]);
}

#[test]
fn fit_clamps_to_min_and_max() {
    let rig = rig(|ui| {
        ui.container(BOX, &Style::row().width(Sizing::fit(100.0, 200.0)), |ui| {
            leaf(ui, A, 30.0, 10.0);
        });
        ui.container(OUTER, &Style::row().width(Sizing::fit(0.0, 50.0)), |ui| {
            leaf(ui, B, 80.0, 10.0);
        });
    });
    assert_rect(&rig, BOX, [0.0, 0.0, 100.0, 10.0]);
    assert_rect(&rig, OUTER, [0.0, 10.0, 50.0, 10.0]);
    // a fixed child does not shrink; it overflows
    assert_rect(&rig, B, [0.0, 10.0, 80.0, 10.0]);
}

#[test]
fn grow_shares_the_rest_by_weight() {
    let rig = rig(|ui| {
        let style = fixed(320.0, 20.0).gap(10.0);
        ui.container(BOX, &style, |ui| {
            leaf(ui, A, 50.0, 20.0);
            ui.container(
                B,
                &Style::row().size(Sizing::grow(1.0), Sizing::Fixed(20.0)),
                |_| {},
            );
            ui.container(
                C,
                &Style::row().size(Sizing::grow(3.0), Sizing::Fixed(20.0)),
                |_| {},
            );
        });
    });
    // 320 - 50 - 2 * 10 = 250, split 1:3: B spans 60..122.5 and C
    // 132.5..320; both edges round to device pixels, the gap stays 10
    assert_rect(&rig, B, [60.0, 0.0, 63.0, 20.0]);
    assert_rect(&rig, C, [133.0, 0.0, 187.0, 20.0]);
}

#[test]
fn grow_clamps_redistribute_the_space() {
    let grow =
        |min: f32, max: f32| Style::row().size(Sizing::grow_between(min, max), Sizing::Fixed(10.0));
    let rig = rig(move |ui| {
        ui.container(BOX, &fixed(300.0, 10.0), |ui| {
            ui.container(A, &grow(0.0, 50.0), |_| {});
            ui.container(B, &grow(0.0, f32::INFINITY), |_| {});
            ui.container(C, &grow(120.0, f32::INFINITY), |_| {});
        });
    });
    // shares of 100 each: A is capped at 50 and freezes; the other two
    // share the 250 left, 125 each, which satisfies C's minimum of 120
    assert_rect(&rig, A, [0.0, 0.0, 50.0, 10.0]);
    assert_rect(&rig, B, [50.0, 0.0, 125.0, 10.0]);
    assert_rect(&rig, C, [175.0, 0.0, 125.0, 10.0]);
}

#[test]
fn a_cap_and_a_floor_do_not_freeze_in_the_same_round() {
    let row =
        |min: f32, max: f32| Style::row().size(Sizing::grow_between(min, max), Sizing::Fixed(10.0));
    let rig = rig(move |ui| {
        ui.container(BOX, &fixed(100.0, 10.0), |ui| {
            ui.container(A, &row(0.0, 10.0), |_| {});
            ui.container(B, &row(60.0, f32::INFINITY), |_| {});
        });
    });
    // 50 each: A is over its cap by 40, B under its floor by 10. The caps
    // freeze first, which hands A's unused 40 to B: 10 and 90, no gap
    assert_rect(&rig, A, [0.0, 0.0, 10.0, 10.0]);
    assert_rect(&rig, B, [10.0, 0.0, 90.0, 10.0]);
}

#[test]
fn a_cap_frees_space_for_the_others_in_several_rounds() {
    let grow = |max: f32| Style::row().size(Sizing::grow_between(0.0, max), Sizing::Fixed(10.0));
    let rig = rig(move |ui| {
        ui.container(BOX, &fixed(100.0, 10.0), |ui| {
            ui.container(A, &grow(10.0), |_| {});
            ui.container(B, &grow(20.0), |_| {});
            ui.container(C, &grow(f32::INFINITY), |_| {});
        });
    });
    // 33.3 each: A and B hit their caps at once; C takes the 70 left
    assert_rect(&rig, A, [0.0, 0.0, 10.0, 10.0]);
    assert_rect(&rig, B, [10.0, 0.0, 20.0, 10.0]);
    assert_rect(&rig, C, [30.0, 0.0, 70.0, 10.0]);
}

#[test]
fn grow_with_no_space_takes_its_minimum() {
    let rig = rig(|ui| {
        ui.container(BOX, &fixed(100.0, 10.0), |ui| {
            leaf(ui, A, 100.0, 10.0);
            ui.container(
                B,
                &Style::row().size(Sizing::grow_between(15.0, 99.0), Sizing::Fixed(10.0)),
                |_| {},
            );
        });
    });
    assert_rect(&rig, B, [100.0, 0.0, 15.0, 10.0]);
}

#[test]
fn grow_fills_the_cross_axis() {
    let rig = rig(|ui| {
        ui.container(BOX, &fixed(100.0, 80.0), |ui| {
            ui.container(
                A,
                &Style::row().size(Sizing::Fixed(10.0), Sizing::GROW),
                |_| {},
            );
        });
    });
    assert_rect(&rig, A, [0.0, 0.0, 10.0, 80.0]);
}

#[test]
fn percent_is_of_the_content_box() {
    let rig = rig(|ui| {
        let style = fixed(200.0, 100.0).pad(10.0);
        ui.container(BOX, &style, |ui| {
            ui.container(
                A,
                &Style::row().size(Sizing::Percent(50.0), Sizing::Percent(25.0)),
                |_| {},
            );
        });
    });
    assert_rect(&rig, A, [10.0, 10.0, 90.0, 20.0]);
}

#[test]
fn nesting_three_deep() {
    let rig = rig(|ui| {
        let outer = Style::column().pad(10.0).gap(5.0);
        let middle = Style::row().pad(4.0).gap(2.0);
        ui.container(OUTER, &outer, |ui| {
            leaf(ui, A, 10.0, 10.0);
            ui.container(MIDDLE, &middle, |ui| {
                leaf(ui, B, 20.0, 20.0);
                ui.container(INNER, &Style::column().pad(1.0), |ui| {
                    leaf(ui, C, 6.0, 6.0);
                    leaf(ui, D, 8.0, 4.0);
                });
            });
        });
    });
    // inner: 8 + 2 wide, 6 + 4 + 2 tall; middle: 4 + 20 + 2 + 10 + 4 wide, 4 + 20 + 4 tall
    assert_rect(&rig, INNER, [36.0, 29.0, 10.0, 12.0]);
    assert_rect(&rig, MIDDLE, [10.0, 25.0, 40.0, 28.0]);
    assert_rect(&rig, OUTER, [0.0, 0.0, 60.0, 63.0]);
    assert_rect(&rig, C, [37.0, 30.0, 6.0, 6.0]);
    assert_rect(&rig, D, [37.0, 36.0, 8.0, 4.0]);
}

#[test]
fn gaps_and_padding_with_asymmetric_edges() {
    let rig = rig(|ui| {
        let style = Style::column()
            .padding(Edges {
                left: 1.0,
                top: 2.0,
                right: 3.0,
                bottom: 4.0,
            })
            .gap(7.0);
        ui.container(BOX, &style, |ui| {
            leaf(ui, A, 10.0, 10.0);
            leaf(ui, B, 10.0, 10.0);
        });
    });
    assert_rect(&rig, BOX, [0.0, 0.0, 14.0, 33.0]);
    assert_rect(&rig, A, [1.0, 2.0, 10.0, 10.0]);
    assert_rect(&rig, B, [1.0, 19.0, 10.0, 10.0]);
}

#[test]
fn all_nine_alignments() {
    let aligns = [Align::Start, Align::Center, Align::End];
    for (mi, main) in aligns.into_iter().enumerate() {
        for (ci, cross) in aligns.into_iter().enumerate() {
            let rig = rig(move |ui| {
                let style = fixed(100.0, 60.0).align(main, cross);
                ui.container(BOX, &style, |ui| leaf(ui, A, 20.0, 10.0));
            });
            // a row: main is x, cross is y
            let x = [0.0, 40.0, 80.0][mi];
            let y = [0.0, 25.0, 50.0][ci];
            assert_rect(&rig, A, [x, y, 20.0, 10.0]);
        }
    }
}

#[test]
fn alignment_in_a_column_swaps_the_axes() {
    let rig = rig(|ui| {
        let style = Style {
            direction: Direction::Column,
            ..fixed(100.0, 60.0)
        }
        .align(Align::End, Align::Center);
        ui.container(BOX, &style, |ui| leaf(ui, A, 20.0, 10.0));
    });
    assert_rect(&rig, A, [40.0, 50.0, 20.0, 10.0]);
}

#[test]
fn alignment_spreads_several_children() {
    let rig = rig(|ui| {
        let style = fixed(100.0, 10.0)
            .gap(10.0)
            .align(Align::Center, Align::Start);
        ui.container(BOX, &style, |ui| {
            leaf(ui, A, 20.0, 10.0);
            leaf(ui, B, 30.0, 10.0);
        });
    });
    // 20 + 10 + 30 = 60 in 100: starts at 20
    assert_rect(&rig, A, [20.0, 0.0, 20.0, 10.0]);
    assert_rect(&rig, B, [50.0, 0.0, 30.0, 10.0]);
}

#[test]
fn text_has_its_natural_size() {
    let rig = rig(|ui| {
        ui.label(A, "hello", &text(), false);
    });
    assert_rect(&rig, A, [0.0, 0.0, 30.0, 12.0]);
}

#[test]
fn wrapping_text_changes_the_parents_fit_height() {
    let build = |width: f32| {
        move |ui: &mut Ui| {
            ui.container(BOX, &Style::column().width(Sizing::Fixed(width)), |ui| {
                ui.label(A, "aaaa bbbb cccc", &text(), true);
            });
        }
    };
    // natural: 14 characters = 84 wide
    let wide = rig(build(200.0));
    assert_rect(&wide, A, [0.0, 0.0, 84.0, 12.0]);
    assert_rect(&wide, BOX, [0.0, 0.0, 200.0, 12.0]);
    // 60 wide: "aaaa bbbb" (54) and "cccc"
    let narrow = rig(build(60.0));
    assert_rect(&narrow, A, [0.0, 0.0, 60.0, 24.0]);
    assert_rect(&narrow, BOX, [0.0, 0.0, 60.0, 24.0]);
    // 20 wide: one word per line, a word never breaks while it fits
    let tight = rig(build(25.0));
    assert_rect(&tight, A, [0.0, 0.0, 25.0, 36.0]);
    assert_rect(&tight, BOX, [0.0, 0.0, 25.0, 36.0]);
}

#[test]
fn wrapping_text_shrinks_to_its_longest_word_in_a_row() {
    let rig = rig(|ui| {
        ui.container(BOX, &fixed(50.0, 100.0), |ui| {
            ui.label(A, "aaaa bbbb cccc", &text(), true);
            leaf(ui, B, 20.0, 10.0);
        });
    });
    // 84 + 20 = 104 in 50: the text gives up 54 but its minimum is 24
    // (4 * 6), so it takes 30: three words, one per line
    assert_rect(&rig, A, [0.0, 0.0, 30.0, 36.0]);
    assert_rect(&rig, B, [30.0, 0.0, 20.0, 10.0]);
}

#[test]
fn a_word_too_long_for_its_column_breaks() {
    let rig = rig(|ui| {
        ui.container(BOX, &Style::column().width(Sizing::Fixed(30.0)), |ui| {
            ui.label(A, "aaaaaaaaaaaa bb", &text(), true);
        });
    });
    // 5 characters of 6 a line: "aaaaa", "aaaaa", "aa bb"
    assert_rect(&rig, A, [0.0, 0.0, 30.0, 36.0]);
    assert_rect(&rig, BOX, [0.0, 0.0, 30.0, 36.0]);
}

#[test]
fn a_long_word_breaks_at_a_columns_greatest_width_but_not_at_none() {
    let build = |width: Sizing| {
        move |ui: &mut Ui| {
            ui.container(BOX, &Style::column().width(width), |ui| {
                ui.label(A, "aaaaaaaaaaaa bb", &text(), true);
            });
        }
    };
    let most = rig(build(Sizing::Fit {
        min: 0.0,
        max: 30.0,
    }));
    assert_rect(&most, A, [0.0, 0.0, 30.0, 36.0]);
    // a collapsed column does not become a line for each glyph
    let none = rig(build(Sizing::Fixed(0.0)));
    assert_rect(&none, A, [0.0, 0.0, 72.0, 24.0]);
}

#[test]
fn a_columns_fractional_padding_can_consume_all_of_its_width() {
    let build = |width: f32, left: f32, right: f32| {
        move |ui: &mut Ui| {
            ui.container(
                BOX,
                &Style::column().width(Sizing::Fixed(width)).padding(Edges {
                    left,
                    right,
                    top: 0.0,
                    bottom: 0.0,
                }),
                |ui| {
                    ui.label(
                        A,
                        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                        &text(),
                        true,
                    );
                },
            );
        }
    };
    // In logical points, 5.1 + 5.2 consumes 10.3. An f32 subtraction
    // leaves a positive rounding residue even though no content fits.
    let closed = rig(build(10.3, 5.1, 5.2));
    assert_rect(&closed, BOX, [0.0, 0.0, 10.0, 12.0]);
    let retina = Rig::new(400.0, 300.0, 2.0, build(10.3, 5.1, 5.2));
    assert_rect(&retina, BOX, [0.0, 0.0, 10.5, 12.0]);
    // A large column's cancellation residue exceeds even layout's EPS.
    let large = Rig::new(2400.0, 300.0, 1.0, build(2048.1, 921.6, 1126.5));
    assert_rect(&large, BOX, [0.0, 0.0, 2048.0, 12.0]);
    // Keep existing breaking behavior for real room, even one point.
    let one = rig(build(11.3, 5.1, 5.2));
    assert_rect(&one, BOX, [0.0, 0.0, 11.0, 576.0]);
    let open = rig(build(41.3, 5.1, 5.2));
    assert_rect(&open, BOX, [0.0, 0.0, 41.0, 120.0]);
}

#[test]
fn a_label_that_does_not_wrap_overflows() {
    let rig = rig(|ui| {
        ui.container(BOX, &fixed(20.0, 20.0), |ui| {
            ui.label(A, "aaaa bbbb", &text(), false);
        });
    });
    assert_rect(&rig, A, [0.0, 0.0, 54.0, 12.0]);
}

#[test]
fn multi_line_text_counts_its_lines() {
    let rig = rig(|ui| {
        ui.label(A, "ab\ncdef\n", &text(), false);
    });
    assert_rect(&rig, A, [0.0, 0.0, 24.0, 36.0]);
}

#[test]
fn a_scroll_container_offsets_and_clamps() {
    let mut rig = rig(|ui| {
        ui.scroll(
            BOX,
            &Style::column().size(Sizing::Fixed(100.0), Sizing::Fixed(50.0)),
            |ui| {
                for i in 0..5u64 {
                    leaf(ui, A.with(i), 100.0, 20.0);
                }
            },
        );
    });
    // laid out unbounded: five children of 20 in a 50 high viewport
    let ys = |rig: &Rig| {
        (0..5u64)
            .map(|i| rig.rect(A.with(i)).map(|r| r.y))
            .collect::<Vec<_>>()
    };
    assert_eq!(ys(&rig), [0.0, 20.0, 40.0, 60.0, 80.0].map(Some));
    assert_rect(&rig, BOX, [0.0, 0.0, 100.0, 50.0]);

    // the wheel moves content up: positive delta is down, so negative scrolls
    rig.send(scroll(10.0, 10.0, 0.0, -30.0));
    rig.settle();
    assert_eq!(ys(&rig), [-30.0, -10.0, 10.0, 30.0, 50.0].map(Some));

    // clamped to the content: 100 - 50 = 50
    rig.send(scroll(10.0, 10.0, 0.0, -500.0));
    rig.settle();
    assert_eq!(ys(&rig), [-50.0, -30.0, -10.0, 10.0, 30.0].map(Some));

    // and back past the start
    rig.send(scroll(10.0, 10.0, 0.0, 500.0));
    rig.settle();
    assert_eq!(ys(&rig), [0.0, 20.0, 40.0, 60.0, 80.0].map(Some));

    // lines scale by the theme's line height
    rig.send(scroll_lines(10.0, 10.0, -1.0));
    rig.settle();
    assert_eq!(ys(&rig)[0], Some(-40.0));
}

#[test]
fn a_sideways_wheel_moves_a_row_but_not_a_column() {
    for (row, wheel, expected) in [
        (false, (-30.0, 0.0), 0.0),
        (false, (-30.0, -4.0), -4.0),
        (true, (-30.0, 0.0), -30.0),
        // a plain vertical wheel also drives a row
        (true, (0.0, -30.0), -30.0),
    ] {
        let mut rig = rig(move |ui| {
            let style = if row { Style::row() } else { Style::column() };
            ui.scroll(
                BOX,
                &style.size(Sizing::Fixed(50.0), Sizing::Fixed(50.0)),
                |ui| leaf(ui, A, 200.0, 200.0),
            );
        });
        rig.send(scroll(10.0, 10.0, wheel.0, wheel.1));
        rig.settle();
        let r = rig.rect(A).unwrap();
        let moved = if row { r.x } else { r.y };
        assert_eq!(moved, expected, "row {row}, wheel {wheel:?}");
        // the container takes the wheel even when it has nothing to do
        let left = &rig.app().events;
        assert!(!left.iter().any(|(_, e)| matches!(e, Event::Scroll(_))));
    }
}

fn scroll_batch(scale: f32, row: bool, start: f32, delta: f32, grouped: bool) -> (f32, f32) {
    let offset = Rc::new(Cell::new(0.0));
    let seen = offset.clone();
    let mut initial = Some(start);
    let mut rig = Rig::new(100.0, 100.0, scale, move |ui| {
        if let Some(value) = initial.take() {
            ui.set_scroll_offset(BOX, value);
        }
        seen.set(ui.scroll_offset_of(BOX));
        ui.cached(C, 0, |ui| {
            let style = if row { Style::row() } else { Style::column() };
            ui.scroll(BOX, &style.grow(), |ui| leaf(ui, A, 200.0, start + 200.0));
        });
    });
    let (dx, dy) = if row { (delta, 0.0) } else { (0.0, delta) };
    for _ in 0..10 {
        rig.send(scroll(10.0, 10.0, dx, dy));
        if !grouped {
            assert!(rig.frame());
        }
    }
    rig.settle();
    // read the committed offset again without new wheel input.
    rig.send(Event::Visibility(true));
    assert!(rig.frame());
    assert_eq!(rig.stats().nodes_cached, 2);
    let r = rig.rect(A).unwrap();
    (offset.get(), if row { -r.x } else { -r.y })
}

#[test]
fn fractional_scroll_is_independent_of_frame_boundaries() {
    for scale in [1.0, 1.5, 2.0] {
        for delta in [-0.2, -0.3, 0.2, 0.3] {
            let start = if delta < 0.0 { 0.0 } else { 12.0 };
            for row in [false, true] {
                let grouped = scroll_batch(scale, row, start, delta, true);
                let separate = scroll_batch(scale, row, start, delta, false);
                assert_eq!(separate, grouped, "scale {scale}, delta {delta}, row {row}");
                let expected = start - delta * 10.0;
                assert_eq!(grouped.0, expected);
                assert!((grouped.1 * scale - (expected * scale).round()).abs() < 1e-5);
            }
        }
    }
}

#[test]
fn fractional_scroll_accumulates_at_large_offsets() {
    let result = scroll_batch(2.0, false, 8_388_608.0, -0.2, false);
    assert_eq!(result, (8_388_610.0, 8_388_610.0));
}

#[test]
fn fractional_scroll_clamps_before_snapping() {
    let request = Rc::new(Cell::new(None));
    let offset = Rc::new(Cell::new(0.0));
    let (set, seen) = (request.clone(), offset.clone());
    let mut rig = Rig::new(100.0, 100.0, 2.0, move |ui| {
        if let Some(value) = set.take() {
            ui.set_scroll_offset(BOX, value);
        }
        seen.set(ui.scroll_offset_of(BOX));
        let style = Style::column().size(Sizing::GROW, Sizing::Fixed(50.25));
        ui.scroll(BOX, &style, |ui| leaf(ui, A, 100.0, 100.0));
    });
    let mut check = |event, logical: f32, applied| {
        rig.send(event);
        rig.settle();
        rig.send(Event::Visibility(true));
        assert!(rig.frame());
        assert!((offset.get() - logical).abs() < 1e-5, "{}", offset.get());
        assert_eq!(-rig.rect(A).unwrap().y, applied);
    };
    let wheel = |dy| scroll(10.0, 10.0, 0.0, dy);
    // the viewport rounds up to 50.5, but the logical limit is 49.75.
    check(wheel(-100.0), 49.75, 50.0);
    check(wheel(0.1), 49.65, 49.5);
    check(wheel(100.0), 0.0, 0.0);
    request.set(Some(0.2));
    check(Event::Visibility(true), 0.2, 0.0);
    check(wheel(-0.1), 0.3, 0.5);
    request.set(Some(f32::INFINITY));
    check(Event::Visibility(true), 49.75, 50.0);
    request.set(Some(49.8));
    check(Event::Visibility(true), 49.75, 50.0);
    check(wheel(0.1), 49.65, 49.5);
}

#[test]
fn a_scroll_container_with_less_content_does_not_scroll() {
    let mut rig = rig(|ui| {
        ui.scroll(
            BOX,
            &Style::column().size(Sizing::Fixed(100.0), Sizing::Fixed(50.0)),
            |ui| {
                leaf(ui, A, 100.0, 20.0);
            },
        );
    });
    rig.send(scroll(10.0, 10.0, 0.0, -30.0));
    rig.settle();
    assert_rect(&rig, A, [0.0, 0.0, 100.0, 20.0]);
}

#[test]
fn a_float_anchored_to_a_node() {
    let rig = rig(|ui| {
        ui.container(BOX, &Style::column().pad(10.0), |ui| {
            leaf(ui, A, 60.0, 20.0);
            ui.floating(B, Anchor::below(A), &fixed(40.0, 30.0), |_| {});
        });
    });
    assert_rect(&rig, A, [10.0, 10.0, 60.0, 20.0]);
    assert_rect(&rig, B, [10.0, 30.0, 40.0, 30.0]);
    // a float takes no room in its parent
    assert_rect(&rig, BOX, [0.0, 0.0, 80.0, 40.0]);
}

#[test]
fn a_resize_handle_trims_a_fractional_browser_viewport() {
    use ev_draw::geom::Rect;

    let rig = rig(|ui| {
        ui.floating(
            A,
            Anchor::Point(Point::new(12.0, 90.0)),
            &fixed(4.0, 40.0),
            |_| {},
        );
    });
    let geometry = rig.driver().geometry();
    let area = Rect::new(12.0, 100.0, 80.0, 20.1);
    assert_eq!(
        geometry.native_browser_clip(area),
        Some(Rect::new(16.0, 100.0, 76.0, 20.1))
    );
}

#[test]
fn float_sides_and_alignment() {
    let anchor = |side, align| Anchor::Node {
        id: Id::within(BOX, A),
        side,
        align,
        offset: Point::new(1.0, 2.0),
    };
    let rig = rig(move |ui| {
        ui.container(BOX, &Style::row().pad(100.0), |ui| leaf(ui, A, 40.0, 20.0));
        ui.floating(
            B,
            anchor(Side::Above, Align::Center),
            &fixed(10.0, 10.0),
            |_| {},
        );
        ui.floating(
            C,
            anchor(Side::Right, Align::End),
            &fixed(10.0, 10.0),
            |_| {},
        );
        ui.floating(
            D,
            anchor(Side::Left, Align::Start),
            &fixed(10.0, 10.0),
            |_| {},
        );
    });
    // A is at (100, 100) 40 x 20
    assert_rect(
        &rig,
        B,
        [100.0 + 15.0 + 1.0, 100.0 - 10.0 + 2.0, 10.0, 10.0],
    );
    assert_rect(&rig, C, [140.0 + 1.0, 100.0 + 10.0 + 2.0, 10.0, 10.0]);
    assert_rect(&rig, D, [100.0 - 10.0 + 1.0, 100.0 + 2.0, 10.0, 10.0]);
}

#[test]
fn a_float_anchored_to_the_window() {
    let rig = rig(|ui| {
        ui.floating(
            A,
            Anchor::window(Align::End, Align::End, Point::new(-10.0, -10.0)),
            &fixed(50.0, 30.0),
            |_| {},
        );
        ui.floating(
            B,
            Anchor::window(Align::Center, Align::Center, Point::new(0.0, 0.0)),
            &fixed(100.0, 100.0),
            |_| {},
        );
        ui.floating(
            C,
            Anchor::Point(Point::new(7.0, 9.0)),
            &fixed(5.0, 5.0),
            |_| {},
        );
    });
    assert_rect(&rig, A, [340.0, 260.0, 50.0, 30.0]);
    assert_rect(&rig, B, [150.0, 100.0, 100.0, 100.0]);
    assert_rect(&rig, C, [7.0, 9.0, 5.0, 5.0]);
}

#[test]
fn a_float_stays_inside_the_window() {
    let rig = rig(|ui| {
        ui.floating(
            A,
            Anchor::Point(Point::new(390.0, 295.0)),
            &fixed(50.0, 30.0),
            |_| {},
        );
        ui.floating(
            B,
            Anchor::Point(Point::new(-20.0, -5.0)),
            &fixed(50.0, 30.0),
            |_| {},
        );
    });
    assert_rect(&rig, A, [350.0, 270.0, 50.0, 30.0]);
    assert_rect(&rig, B, [0.0, 0.0, 50.0, 30.0]);
}

#[test]
fn a_float_sizes_against_the_window() {
    let rig = rig(|ui| {
        ui.floating(
            A,
            Anchor::Point(Point::new(0.0, 0.0)),
            &Style::row().size(Sizing::Percent(50.0), Sizing::GROW),
            |_| {},
        );
    });
    assert_rect(&rig, A, [0.0, 0.0, 200.0, 300.0]);
}

#[test]
fn zero_sizes_and_empty_containers() {
    let rig = rig(|ui| {
        ui.container(BOX, &Style::row(), |_| {});
        ui.container(A, &fixed(0.0, 0.0).pad(5.0), |ui| leaf(ui, B, 0.0, 0.0));
        ui.container(
            C,
            &Style::row().size(Sizing::GROW, Sizing::Percent(50.0)),
            |_| {},
        );
        ui.label(D, "", &text(), true);
        ui.spacer(Sizing::Fixed(0.0), Sizing::Fixed(0.0));
    });
    assert_rect(&rig, BOX, [0.0, 0.0, 0.0, 0.0]);
    // padding larger than the box: the child sits at the padding, no negative size
    let a = rig.rect(A).expect("a");
    assert_eq!((a.w, a.h), (0.0, 0.0));
    assert_rect(&rig, B, [5.0, 5.0, 0.0, 0.0]);
    assert_rect(&rig, C, [0.0, 0.0, 400.0, 150.0]);
    // an empty text is one empty line high
    let d = rig.rect(D).expect("d");
    assert_eq!((d.w, d.h), (0.0, 12.0));
}

#[test]
fn a_zero_size_window_lays_out_without_nan() {
    let rig = Rig::new(0.0, 0.0, 1.0, |ui| {
        ui.container(
            BOX,
            &Style::row()
                .size(Sizing::GROW, Sizing::Percent(50.0))
                .pad(4.0)
                .gap(3.0),
            |ui| {
                ui.label(A, "text", &text(), true);
                ui.container(B, &Style::row().grow(), |_| {});
            },
        );
    });
    for node in rig.driver().geometry().iter() {
        let r = node.rect();
        assert!([r.x, r.y, r.w, r.h].iter().all(|v| v.is_finite()), "{r:?}");
        assert!(r.w >= 0.0 && r.h >= 0.0, "{r:?}");
    }
}

#[test]
fn hostile_styles_are_sanitized() {
    let rig = rig(|ui| {
        let style = Style::row()
            .size(Sizing::Fixed(f32::NAN), Sizing::fit(f32::NAN, f32::NAN))
            .pad(f32::INFINITY)
            .gap(-5.0);
        ui.container(BOX, &style, |ui| {
            ui.container(
                A,
                &Style::row().size(
                    Sizing::Grow {
                        weight: f32::NAN,
                        min: -3.0,
                        max: -9.0,
                    },
                    Sizing::Percent(f32::INFINITY),
                ),
                |_| {},
            );
        });
    });
    for node in rig.driver().geometry().iter() {
        let r = node.rect();
        assert!([r.x, r.y, r.w, r.h].iter().all(|v| v.is_finite()), "{r:?}");
        assert!(r.w >= 0.0 && r.h >= 0.0, "{r:?}");
    }
}

#[test]
fn positions_round_to_device_pixels() {
    let build = |ui: &mut Ui| {
        let style = fixed(100.0, 51.0).align(Align::Center, Align::Center);
        ui.container(BOX, &style, |ui| leaf(ui, A, 33.0, 10.0));
    };
    // free space 67 / 2 = 33.5 and 41 / 2 = 20.5
    let at1 = Rig::new(400.0, 300.0, 1.0, build);
    assert_rect(&at1, A, [34.0, 21.0, 33.0, 10.0]);
    // at scale 2 half pixels are device pixels
    let at2 = Rig::new(400.0, 300.0, 2.0, build);
    assert_rect(&at2, A, [33.5, 20.5, 33.0, 10.0]);
    // at 1.5 both edges round: 50.25 -> 50 and 99.75 -> 100 device pixels
    let at15 = Rig::new(400.0, 300.0, 1.5, build);
    assert_rect(&at15, A, [50.0 / 1.5, 31.0 / 1.5, 50.0 / 1.5, 10.0]);
}

#[test]
fn siblings_tile_exactly_and_stay_inside_their_parent() {
    // three Grow children in 100 px: 33.33 each. Rounding both edges gives
    // 33, 34 and 33 wide at 0, 33 and 67, not 33.33 wide at 0, 33, 67
    let rig = rig(|ui| {
        ui.container(BOX, &fixed(100.0, 10.0), |ui| {
            for id in [A, B, C] {
                let style = Style::row().size(Sizing::GROW, Sizing::Fixed(10.0));
                ui.container(id, &style, |_| {});
            }
        });
    });
    assert_rect(&rig, A, [0.0, 0.0, 33.0, 10.0]);
    assert_rect(&rig, B, [33.0, 0.0, 34.0, 10.0]);
    assert_rect(&rig, C, [67.0, 0.0, 33.0, 10.0]);
}

#[test]
fn a_grow_child_counts_its_content_in_a_fit_parent() {
    // the usual menu: a float that fits its items, items that grow
    let item = |ui: &mut Ui, id: Id, label: &str| {
        let style = Style::row().size(Sizing::GROW, Sizing::FIT);
        ui.container(id, &style, |ui| {
            ui.label(Id::new("l"), label, &text(), false);
        });
    };
    let rig = rig(move |ui| {
        ui.floating(
            BOX,
            Anchor::Point(Point::new(0.0, 0.0)),
            &Style::column().pad(4.0),
            |ui| {
                item(ui, A, "hello");
                item(ui, B, "hi");
            },
        );
    });
    // the text is 6 per character: the widest item is 30, plus padding
    assert_rect(&rig, BOX, [0.0, 0.0, 38.0, 32.0]);
    assert_rect(&rig, A, [4.0, 4.0, 30.0, 12.0]);
    assert_rect(&rig, B, [4.0, 16.0, 30.0, 12.0]);

    // a Grow child with a limit still counts its clamped content
    let rig = rig2(|ui| {
        let style = Style::row().size(Sizing::grow_between(0.0, 20.0), Sizing::FIT);
        ui.container(BOX, &Style::row(), |ui| {
            ui.container(A, &style, |ui| {
                ui.label(Id::new("l"), "hello", &text(), false);
            });
        });
    });
    assert_rect(&rig, BOX, [0.0, 0.0, 20.0, 12.0]);
}

fn rig2(build: impl FnMut(&mut Ui) + 'static) -> Rig {
    rig(build)
}
