use ev_draw::atlas::Atlas;
use ev_host::Event;
use ev_ui::{Id, Sizing, Style, TextFieldState};

use super::{Rig, drawn, hold, text};
use crate::common::{events::scroll, field};

fn panel() -> Style {
    Style::column().size(Sizing::Fixed(200.0), Sizing::Fixed(12.0))
}

#[test]
fn a_hidden_child_of_a_visible_clip_cannot_starve_another_layer() {
    for (atlas, gap) in [
        (Atlas::default(), 12.0),
        (Atlas::with_page_limit(16, 1), 96.0),
    ] {
        let cold: String = (0x4e00..0x4e00 + 321).filter_map(char::from_u32).collect();
        let mut rig = Rig::with_atlas(200.0, 100.0, 1.0, atlas.clone(), move |ui| {
            ui.container(Id::new("clip"), &panel().clip(), |ui| {
                ui.spacer(Sizing::Fixed(1.0), Sizing::Fixed(gap));
                ui.label(Id::new("hidden"), &cold, &text(), false);
            });
            ui.container(Id::new("layer"), &Style::row().layer(), |ui| {
                ui.label(Id::new("visible"), "x", &text(), false);
            });
        });
        assert_eq!(rig.frames(), 1);
        assert_eq!(atlas.stats().misses, 1);
        assert_eq!(atlas.epoch(), 0);
        assert_eq!(drawn(&rig).len(), 1);
        rig.send(Event::Visibility(true));
        assert_eq!(rig.settle(), 1);
        assert_eq!(rig.stats().layers_rebuilt, 0);
    }
}

fn scroll_panel(atlas: Atlas) -> Rig {
    Rig::with_atlas(200.0, 100.0, 1.0, atlas, |ui| {
        ui.scroll(Id::new("clip"), &panel(), |ui| {
            ui.spacer(Sizing::Fixed(1.0), Sizing::Fixed(96.0));
            ui.label(Id::new("reveal"), "k", &text(), false);
        });
    })
}

#[test]
fn a_completion_behind_a_nonempty_clip_leaves_the_window_idle() {
    let atlas = Atlas::default();
    let release = hold(&atlas, 'k', 40);
    let mut rig = scroll_panel(atlas);
    let slot = release();
    assert!(!rig.script.wake_pending());
    rig.send(scroll(4.0, 4.0, 0.0, -96.0));
    assert_eq!(rig.settle(), 1);
    assert_eq!(drawn(&rig), [slot]);
}

#[test]
fn a_cold_child_arms_only_after_a_scroll_reveals_it() {
    let atlas = Atlas::default();
    let release = hold(&atlas, 'k', 40);
    let mut rig = scroll_panel(atlas);
    rig.send(Event::Visibility(true));
    assert_eq!(rig.settle(), 1);
    assert_eq!(rig.stats().layers_rebuilt, 0);
    rig.send(scroll(4.0, 4.0, 0.0, -96.0));
    assert_eq!(rig.settle(), 1);
    assert_eq!(drawn(&rig), []);
    let slot = release();
    assert!(rig.script.wake_pending());
    assert_eq!(rig.settle(), 1);
    assert_eq!(drawn(&rig), [slot]);
}

#[test]
fn overhanging_ink_outside_the_line_box_still_arms_and_paints() {
    let atlas = Atlas::default();
    let release = hold(&atlas, 'k', 40);
    let mut rig = Rig::with_atlas(200.0, 100.0, 1.0, atlas, |ui| {
        let mut tight = text();
        tight.line_height = 2.0;
        ui.container(Id::new("clip"), &panel().clip(), |ui| {
            ui.spacer(Sizing::Fixed(1.0), Sizing::Fixed(12.0));
            ui.label(Id::new("overhang"), "k", &tight, false);
        });
    });
    let slot = release();
    assert!(rig.script.wake_pending());
    assert_eq!(rig.settle(), 1);
    assert_eq!(drawn(&rig), [slot]);
}

#[test]
fn field_overscan_cannot_hide_visible_neighbors_or_request_a_wake() {
    for style in [field::single_style(), field::style()] {
        let atlas = Atlas::default();
        let release = hold(&atlas, 'k', 40);
        let mut state = TextFieldState::new();
        // 32 columns and at most four lines in view. the held glyph
        // falls inside the retained span but outside the viewport.
        let at = if style.single_line { 64 } else { 32 * 6 };
        state.set_text(&format!("{}k{}", "a".repeat(at), "a".repeat(4096)));
        state.select(0, 0);
        let mut rig = Rig::with_atlas(200.0, 100.0, 1.0, atlas, move |ui| {
            ui.text_field(field::FIELD, &mut state, "", &style);
        });
        let initial = drawn(&rig);
        let slot = release();
        assert_ne!(initial.len(), 0, "visible field was blank at {at}");
        assert!(!initial.contains(&slot));
        assert!(!rig.script.wake_pending());
        let (dx, dy) = if style.single_line {
            (-360.0, 0.0)
        } else {
            (0.0, -70.0)
        };
        rig.send(scroll(20.0, 10.0, dx, dy));
        assert_eq!(rig.settle(), 1);
        assert!(drawn(&rig).contains(&slot));
    }
}

#[test]
fn a_partly_clipped_label_paints_before_its_hidden_key_completes() {
    let atlas = Atlas::default();
    let release = hold(&atlas, 'k', 40);
    let row = Style::row().size(Sizing::Fixed(192.0), Sizing::Fixed(12.0));
    let line = format!("{}k", "a".repeat(64));
    let mut rig = Rig::with_atlas(200.0, 100.0, 1.0, atlas, move |ui| {
        ui.scroll(Id::new("row"), &row, |ui| {
            ui.label(Id::new("label"), &line, &text(), false);
        });
    });
    let initial = drawn(&rig);
    let slot = release();
    assert!(initial.len() >= 32, "a hidden key blanked the visible text");
    assert!(!initial.contains(&slot));
    assert!(!rig.script.wake_pending());
    rig.send(scroll(4.0, 4.0, -300.0, 0.0));
    assert_eq!(rig.settle(), 1);
    assert!(drawn(&rig).contains(&slot));
}

#[test]
fn a_partly_clipped_label_rasterizes_only_visible_cold_ink() {
    let atlas = Atlas::default();
    let line: String = (0x4e00..0x4e00 + 321).filter_map(char::from_u32).collect();
    let rig = Rig::with_atlas(120.0, 100.0, 1.0, atlas.clone(), move |ui| {
        ui.label(Id::new("label"), &line, &text(), false);
    });
    assert_eq!(rig.frames(), 1);
    assert_eq!(atlas.stats().misses, 10);
    assert_eq!(drawn(&rig).len(), 10);
}

#[test]
fn a_fractional_scroll_reveals_cold_ink_when_the_slot_moves_a_pixel() {
    for scale in [1.0, 1.5, 2.0] {
        let row = Style::row().size(Sizing::Fixed(192.0), Sizing::Fixed(12.0));
        let line = format!("{}k", "a".repeat(32));
        let mut rig = Rig::new(200.0, 100.0, scale, move |ui| {
            ui.scroll(Id::new("row"), &row, |ui| {
                ui.label(Id::new("label"), &line, &text(), false);
            });
        });
        assert_eq!(drawn(&rig).len(), 32);
        rig.send(scroll(4.0, 4.0, -0.4 / scale, 0.0));
        assert_eq!(rig.settle(), 1);
        assert_eq!(drawn(&rig).len(), 32, "before snapping at {scale}x");
        rig.send(scroll(4.0, 4.0, -0.6 / scale, 0.0));
        assert_eq!(rig.settle(), 1);
        assert_eq!(drawn(&rig).len(), 33, "after snapping at {scale}x");
    }
}

#[test]
fn cold_fields_and_labels_share_one_allowance_without_warming_overscan() {
    let atlas = Atlas::default();
    let mut rig = Rig::with_atlas(1160.0, 100.0, 1.0, atlas.clone(), |_| {});
    // 96 wide glyphs in the label, 96 visible in the field. the rest
    // of the unwrapped line has distinct cold glyphs outside the clip.
    let label: String = (0x4e00..0x4e00 + 96).filter_map(char::from_u32).collect();
    let line: String = (0x5000..0x6000).filter_map(char::from_u32).collect();
    let mut state = TextFieldState::new();
    state.set_text(&line);
    state.select(0, 0);
    rig.app().build = Box::new(move |ui| {
        ui.label(Id::new("label"), &label, &text(), false);
        ui.text_field(field::FIELD, &mut state, "", &field::single_style());
    });
    rig.send(Event::Visibility(true));
    assert!(rig.frame());
    assert_eq!(atlas.stats().misses, 128);
    assert_eq!(rig.settle(), 1);
    assert_eq!(atlas.stats().misses, 192);
    assert_eq!(drawn(&rig).len(), 192);
}
