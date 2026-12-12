use ev_draw::atlas::Atlas;
use ev_host::Event;
use ev_ui::{Id, Sizing, Style};

use super::{Rig, drawn, hold, text};
use crate::common::events::scroll;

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
