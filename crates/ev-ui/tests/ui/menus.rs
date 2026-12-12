//! Menus an application replaces while it runs.

use crate::common;

use common::Rig;
use ev_host::{Menu, MenuItem, Shortcut};

fn menu(command: u32, key: char) -> Vec<Menu> {
    vec![Menu {
        title: "File".into(),
        items: vec![MenuItem::Item {
            title: "Close".into(),
            command,
            shortcut: Some(Shortcut {
                key,
                modifiers: ev_host::Modifiers::META,
            }),
        }],
    }]
}

#[test]
fn menus_asked_for_in_a_build_reach_the_host_after_the_frame() {
    let mut asked = Some(menu(1, 'w'));
    let mut rig = Rig::new(200.0, 100.0, 1.0, move |ui| {
        if let Some(menus) = asked.take() {
            ui.set_menus(menus);
        }
    });
    rig.settle();
    assert_eq!(rig.script.host().menus, menu(1, 'w'));
}
