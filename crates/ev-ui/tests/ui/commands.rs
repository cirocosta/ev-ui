//! What `App::start` and `App::command` can reach: the host, the window,
//! frames and focus.

use crate::common;

use std::cell::Cell;
use std::rc::Rc;

use common::{Rig, driver};
use ev_host::{Command, Menu, MenuItem};
use ev_ui::Id;

const BUTTON: Id = Id::new("button");

fn menus() -> Vec<Menu> {
    vec![Menu {
        title: "Tabs".into(),
        items: vec![MenuItem::Item {
            title: "Close".into(),
            command: 7,
            shortcut: None,
        }],
    }]
}

#[test]
fn start_runs_once_before_the_first_frame_and_sets_menus() {
    let mut d = driver(Box::new(|_| {}), 200.0, 100.0);
    d.app_mut().on_start = Some(Box::new(|cx| cx.host().set_menus(&menus())));
    let mut rig = Rig::from_driver(200.0, 100.0, 1.0, d);
    assert_eq!(rig.script.host().menus, menus());
    assert_eq!(rig.app().starts, [0], "once, with no build before it");
    assert!(rig.app().builds > 0);
    // a later callback does not start it again
    rig.script.command(Command::Menu(1));
    rig.settle();
    assert_eq!(rig.app().starts.len(), 1);
}

#[test]
fn a_menu_command_reaches_the_app_with_its_id() {
    let mut rig = Rig::new(200.0, 100.0, 1.0, |_| {});
    rig.script.command(Command::Menu(7));
    assert_eq!(rig.app().commands, [Command::Menu(7)]);
    assert!(rig.wants_frame());
}

#[test]
fn a_quit_request_can_flush_and_quit_through_the_context() {
    let mut rig = Rig::new(200.0, 100.0, 1.0, |_| {});
    rig.app().on_command = Some(Box::new(|cx, command| {
        if *command == Command::QuitRequested {
            cx.host().set_clipboard_text("flushed");
            cx.host().quit();
        }
    }));
    rig.script.command(Command::QuitRequested);
    assert!(rig.script.host().quit_called);
    assert_eq!(rig.script.host().clipboard.as_deref(), Some("flushed"));
}

#[test]
fn a_command_reaches_the_window_frames_and_focus() {
    let focused = Rc::new(Cell::new(None));
    let seen = Rc::clone(&focused);
    let mut rig = Rig::new(200.0, 100.0, 1.0, move |ui| {
        ui.button(BUTTON, "go");
        seen.set(ui.focused());
    });
    rig.settle();
    assert_eq!(focused.get(), None);
    let window = rig.window;
    rig.app().on_command = Some(Box::new(move |cx, _| {
        assert_eq!(cx.window(), window);
        cx.native_window()
            .expect("window")
            .set_title("from command");
        cx.focus(BUTTON);
        cx.request_frame();
    }));
    rig.script.command(Command::Menu(1));
    assert!(rig.wants_frame());
    rig.settle();
    let title = rig.script.window(window).map(|w| w.title().to_owned());
    assert_eq!(title.as_deref(), Some("from command"));
    assert_eq!(focused.get(), Some(BUTTON));
}
