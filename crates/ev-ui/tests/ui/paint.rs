//! What a frame draws, read back from the null renderer: instances in
//! draw order with the slot each one is drawn with.

// slots hold small whole-number positions and clips, so exact compares are right
#![allow(clippy::float_cmp)]

use crate::common;

use common::Rig;
use common::events::{pointer_move, scroll};
use ev_draw::color::{Paint, Rgba};
use ev_draw::frame::Slot;
use ev_draw::geom::{Point, Rect};
use ev_draw::instance::Instance;
use ev_draw::text::{FontId, TextStyle};
use ev_ui::{Anchor, Id, Role, Sizing, Style, Ui};

const BOX: Id = Id::new("box");
const RED: Rgba = Rgba::new(255, 0, 0, 255);

/// A spilled style must remain exact through layout and the retained painter,
/// even when the packed style index itself stays unchanged across frames.
#[test]
fn overflowing_style_slots_keep_geometry_and_paint_exact() {
    use std::{cell::Cell, rc::Rc};
    let width = Rc::new(Cell::new(50.));
    let prefix_count = Rc::new(Cell::new(65_534));
    let (w, n) = (width.clone(), prefix_count.clone());
    let mut rig = Rig::new(400., 300., 1., move |ui| {
        for i in 0..n.get() {
            let style = Style::row()
                .size(Sizing::Fixed(0.), Sizing::Fixed(0.))
                .radius([0., 1., 2., 3., 4.][usize::try_from(i % 5).unwrap()]);
            ui.container(Id::new("prefix").with(i), &style, |_| {});
        }
        let style = Style::row()
            .size(Sizing::Fixed(w.get()), Sizing::Fixed(20.))
            .fill(RED);
        ui.container(BOX, &style, |_| {});
    });
    for (expected_width, count, spills) in [(50., 65_534, 1), (70., 65_534, 1), (70., 0, 0)] {
        width.set(expected_width);
        prefix_count.set(count);
        rig.send(ev_host::Event::Visibility(true));
        rig.settle();
        common::assert_rect(&rig, BOX, [0., 0., expected_width, 20.]);
        let instances = drawn(&rig);
        assert_eq!(instances.len(), 1);
        assert_eq!(
            window_rect(&instances[0].0, &instances[0].1),
            [0., 0., expected_width, 20.]
        );
        assert_eq!(instances[0].0.fill_paint(), Paint::Literal(RED));
        assert_eq!(rig.stats().spilled_styles, spills);
    }
}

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

fn drawn(rig: &Rig) -> Vec<(Instance, Slot)> {
    rig.driver().presenter().0.resolved().collect()
}

/// An instance's rectangle in window coordinates.
fn window_rect(instance: &Instance, slot: &Slot) -> [f32; 4] {
    let r = instance.rect();
    [r.x + slot.offset[0], r.y + slot.offset[1], r.w, r.h]
}

fn is_quad(instance: &Instance) -> bool {
    instance.glyph_slot().is_none()
}

#[test]
fn a_filled_box_is_one_quad_at_its_window_position() {
    let rig = Rig::new(400.0, 300.0, 1.0, |ui: &mut Ui| {
        ui.container(Id::new("outer"), &Style::row().pad(10.0), |ui| {
            let style = Style::row()
                .size(Sizing::Fixed(50.0), Sizing::Fixed(20.0))
                .fill(RED)
                .radius(4.0)
                .border(1.0, Paint::indexed(6));
            ui.container(BOX, &style, |_| {});
        });
    });
    let all = drawn(&rig);
    assert_eq!(all.len(), 1);
    let (instance, slot) = &all[0];
    assert_eq!(window_rect(instance, slot), [10.0, 10.0, 50.0, 20.0]);
    assert_eq!(instance.fill_paint(), Paint::Literal(RED));
    assert!((instance.corner_radius() - 4.0).abs() < 1e-3);
    assert!((instance.border_width() - 1.0).abs() < 1e-3);
    assert_eq!(instance.border_paint(), Paint::indexed(6));
    assert!((slot.opacity - 1.0).abs() < f32::EPSILON);
}

#[test]
fn a_large_rounded_button_keeps_one_hit_box_and_one_background() {
    let rig = Rig::new(400.0, 300.0, 1.5, |ui| {
        let style = Style::row()
            .size(Sizing::Fixed(320.0), Sizing::Fixed(110.0))
            .fill(RED)
            .radius(6.0);
        ui.clickable(BOX, Role::Button, "card", &style, |_, _| {});
    });
    let all = drawn(&rig);
    assert_eq!(all.len(), 1);
    assert_eq!(window_rect(&all[0].0, &all[0].1), [0.0, 0.0, 320.0, 110.0]);
    assert_eq!(all[0].0.corner_radius(), 6.0);
    assert_eq!(rig.rect(BOX), Some(Rect::new(0.0, 0.0, 320.0, 110.0)));
    let geometry = rig.driver().geometry();
    for y in [5.0, 50.0, 105.0] {
        assert_eq!(geometry.hit(Point::new(20.0, y)).unwrap().id(), BOX);
    }
}

#[test]
fn a_label_draws_one_glyph_per_visible_character() {
    let rig = Rig::new(400.0, 300.0, 1.0, |ui: &mut Ui| {
        ui.label(Id::new("t"), "ab c", &text(), false);
    });
    let all = drawn(&rig);
    // the space has an empty bitmap and emits nothing
    assert_eq!(all.len(), 3);
    assert!(all.iter().all(|(i, _)| i.glyph_slot().is_some()));
    // glyphs start at the label's origin, in order
    let xs: Vec<f32> = all.iter().map(|(i, s)| window_rect(i, s)[0]).collect();
    assert!(xs.windows(2).all(|w| w[0] < w[1]), "{xs:?}");
    assert!(xs[0] >= 0.0 && xs[0] < 6.0);
}

#[test]
fn backgrounds_draw_before_text_and_the_hover_overlay_sits_between() {
    let mut rig = Rig::new(400.0, 300.0, 1.0, |ui: &mut Ui| {
        let style = Style::row()
            .size(Sizing::Fixed(100.0), Sizing::Fixed(30.0))
            .fill(RED);
        ui.clickable(BOX, Role::Button, "b", &style, |ui, _| {
            ui.label(Id::new("l"), "ok", &text(), false);
        });
    });
    rig.send(pointer_move(5.0, 5.0));
    rig.settle();
    let all = drawn(&rig);
    // back: the fill; mid: the overlay (a quad); fore: two glyphs
    assert_eq!(all.len(), 4, "{all:?}");
    assert!(is_quad(&all[0].0) && is_quad(&all[1].0));
    assert_eq!(all[0].0.fill_paint(), Paint::Literal(RED));
    assert_eq!(
        all[1].0.fill_paint(),
        ev_ui::Theme::dark(&ev_draw::text::FixedShaper).hover
    );
    assert!(all[2].0.glyph_slot().is_some() && all[3].0.glyph_slot().is_some());
}

#[test]
fn a_float_paints_over_the_text_below_it() {
    let rig = Rig::new(400.0, 300.0, 1.0, |ui: &mut Ui| {
        ui.label(Id::new("below"), "x", &text(), false);
        ui.floating(
            Id::new("menu"),
            Anchor::Point(ev_draw::geom::Point::new(0.0, 0.0)),
            &Style::row()
                .size(Sizing::Fixed(40.0), Sizing::Fixed(20.0))
                .fill(RED),
            |_| {},
        );
    });
    let all = drawn(&rig);
    assert_eq!(all.len(), 2);
    // the text first, then the float's fill, though fills are backgrounds
    assert!(all[0].0.glyph_slot().is_some());
    assert!(is_quad(&all[1].0));
}

#[test]
fn a_scroll_container_draws_with_its_offset_in_the_slot() {
    let mut rig = Rig::new(400.0, 300.0, 1.0, |ui: &mut Ui| {
        ui.scroll(
            Id::new("list"),
            &Style::column().size(Sizing::Fixed(100.0), Sizing::Fixed(60.0)),
            |ui| {
                for i in 0..10u64 {
                    let style = Style::row()
                        .size(Sizing::Fixed(100.0), Sizing::Fixed(20.0))
                        .fill(RED);
                    ui.container(Id::new("row").with(i), &style, |_| {});
                }
            },
        );
    });
    let before = drawn(&rig);
    assert_eq!(before.len(), 10);
    assert!(before.iter().all(|(_, s)| s.offset == [0.0, 0.0]));
    assert!(
        before
            .iter()
            .all(|(_, s)| s.clip == [0.0, 0.0, 100.0, 60.0])
    );

    rig.send(scroll(10.0, 10.0, 0.0, -30.0));
    rig.settle();
    let after = drawn(&rig);
    // the instances are the same; the slot moved them and still clips
    assert!(after.iter().all(|(_, s)| s.offset == [0.0, -30.0]));
    assert!(after.iter().all(|(_, s)| s.clip == [0.0, 0.0, 100.0, 60.0]));
    assert_eq!(
        window_rect(&after[2].0, &after[2].1),
        [0.0, 10.0, 100.0, 20.0]
    );
    assert_eq!(before[2].0, after[2].0);
}

#[test]
fn an_empty_window_draws_nothing() {
    let rig = Rig::new(400.0, 300.0, 1.0, |_: &mut Ui| {});
    assert_eq!(drawn(&rig).len(), 0);
}

#[test]
fn the_geometry_table_is_complete() {
    let rig = Rig::new(400.0, 300.0, 1.0, |ui: &mut Ui| {
        ui.container(Id::new("bar"), &Style::row().layer(), |ui| {
            ui.button(Id::new("go"), "Go");
        });
    });
    let geo = rig.driver().geometry();
    let go = geo
        .get(Id::within(Id::new("bar"), Id::new("go")))
        .expect("button");
    assert_eq!(go.role(), Role::Button);
    assert_eq!(go.label(), "Go");
    assert!(go.focusable() && go.interactive());
    let parent = geo.node(go.parent().expect("parent")).expect("parent node");
    assert_eq!(parent.id(), Id::new("bar"));
    assert_ne!(go.layer(), 0, "the bar is a layer of its own");
    assert_eq!(parent.layer(), go.layer());
    let label = geo
        .iter()
        .find(|n| n.role() == Role::Label)
        .expect("the button's label");
    assert_eq!(label.label(), "Go");
    assert!(go.rect().w > 0.0 && label.rect().x >= go.rect().x);
    assert_eq!(geo.node(0).expect("root").parent(), None);
}

#[test]
fn a_clip_with_no_area_draws_nothing_instead_of_everything() {
    // a panel collapsed to width 0: its clipped children must not show
    let rig = Rig::new(400.0, 300.0, 1.0, |ui: &mut Ui| {
        let panel = Style::row()
            .size(Sizing::Fixed(0.0), Sizing::Fixed(60.0))
            .clip();
        ui.container(Id::new("panel"), &panel, |ui| {
            let style = Style::row()
                .size(Sizing::Fixed(50.0), Sizing::Fixed(20.0))
                .fill(RED);
            ui.container(BOX, &style, |_| {});
            ui.label(Id::new("t"), "hidden", &text(), false);
        });
        ui.container(Id::new("after"), &Style::row().fill(RED), |ui| {
            ui.spacer(Sizing::Fixed(10.0), Sizing::Fixed(10.0));
        });
    });
    assert_eq!(drawn(&rig).len(), 1, "only the unclipped box draws");
}

#[test]
fn a_clipped_unit_outside_its_ancestors_clip_is_skipped() {
    let rig = Rig::new(400.0, 300.0, 1.0, |ui: &mut Ui| {
        let viewport = Style::column()
            .size(Sizing::Fixed(100.0), Sizing::Fixed(40.0))
            .clip();
        ui.container(Id::new("viewport"), &viewport, |ui| {
            ui.spacer(Sizing::Fixed(100.0), Sizing::Fixed(100.0));
            let inner = Style::row()
                .size(Sizing::Fixed(100.0), Sizing::Fixed(20.0))
                .clip();
            ui.container(Id::new("inner"), &inner, |ui| {
                ui.container(
                    BOX,
                    &Style::row()
                        .size(Sizing::Fixed(50.0), Sizing::Fixed(10.0))
                        .fill(RED),
                    |_| {},
                );
            });
        });
    });
    assert_eq!(drawn(&rig).len(), 0);
}

#[test]
fn the_same_key_in_two_containers_is_two_nodes_with_two_texts() {
    let rig = Rig::new(400.0, 300.0, 1.0, |ui: &mut Ui| {
        for (name, content) in [("first", "ab"), ("second", "cdef")] {
            ui.container(Id::new(name), &Style::row(), |ui| {
                ui.label(Id::new("t"), content, &text(), false);
            });
        }
    });
    // one glyph per letter of each string, not the second string twice
    assert_eq!(drawn(&rig).len(), 6);
    assert_eq!(rig.stats().duplicate_ids, 0);
}

#[test]
fn a_true_duplicate_is_reported_in_debug_and_repaired_in_release() {
    let build = |ui: &mut Ui| {
        ui.label(Id::new("t"), "ab", &text(), false);
        ui.label(Id::new("t"), "cdef", &text(), false);
    };
    let made = std::panic::catch_unwind(|| Rig::new(400.0, 300.0, 1.0, build));
    if cfg!(debug_assertions) {
        let payload = made.err().expect("debug builds panic on a duplicate id");
        let message = payload
            .downcast_ref::<String>()
            .cloned()
            .unwrap_or_default();
        assert!(
            message.contains("\"ab\"") && message.contains("\"cdef\""),
            "both labels are named: {message}"
        );
    } else {
        let rig = made.expect("release builds repair it");
        assert_eq!(rig.stats().duplicate_ids, 1);
        assert_eq!(drawn(&rig).len(), 6, "each label has its own text");
    }
}

#[test]
fn a_duplicate_float_names_what_it_holds_and_where_it_is() {
    if !cfg!(debug_assertions) {
        return;
    }
    let build = |ui: &mut Ui| {
        ui.group(
            Id::new("pane"),
            ev_ui::Role::Group,
            "Feed",
            &Style::column(),
            |ui| {
                for words in ["Fit", "Source"] {
                    ui.container(Id::new("float"), &Style::row(), |ui| {
                        ui.label(Id::new("l"), words, &text(), false);
                    });
                }
            },
        );
    };
    let made = std::panic::catch_unwind(|| Rig::new(400.0, 300.0, 1.0, build));
    let payload = made.err().expect("debug builds panic on a duplicate id");
    let message = payload
        .downcast_ref::<String>()
        .cloned()
        .unwrap_or_default();
    assert!(message.contains("holding \"Fit\""), "{message}");
    assert!(message.contains("in \"Feed\""), "{message}");
}
