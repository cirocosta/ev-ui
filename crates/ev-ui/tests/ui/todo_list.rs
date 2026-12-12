include!("../../examples/todo_list.rs");

#[test]
fn enter_adds_a_task_and_the_row_toggles_completion() {
    use crate::common::{
        Rig,
        events::{key_down, pointer_down, pointer_up, text_commit},
    };
    use ev_ui::{App, Role, host::Key};

    let mut todo = app::Todo::default();
    let mut rig = Rig::new(420.0, 300.0, 1.0, move |ui| todo.build(ui));
    let input = rig
        .driver()
        .geometry()
        .iter()
        .find(|n| n.role() == Role::TextField)
        .unwrap()
        .rect();
    rig.send(pointer_down(input.x + 8.0, input.y + 8.0));
    rig.send(pointer_up(input.x + 8.0, input.y + 8.0));
    rig.settle();
    rig.send(key_down(Key::Enter));
    rig.settle();
    assert!(
        !rig.driver()
            .geometry()
            .iter()
            .any(|n| n.role() == Role::Button)
    );
    rig.send(text_commit("  Try EV UI  "));
    rig.send(key_down(Key::Enter));
    rig.settle();

    let window = rig.script.window(rig.window).unwrap();
    assert_eq!(window.text_input().unwrap().text, "");
    let row = rig
        .driver()
        .geometry()
        .iter()
        .find(|n| n.role() == Role::Button && n.label() == "Try EV UI")
        .unwrap()
        .rect();
    for completed in [true, false] {
        rig.send(pointer_down(row.x + 8.0, row.y + 8.0));
        rig.send(pointer_up(row.x + 8.0, row.y + 8.0));
        rig.settle();
        let has_check = rig.driver().geometry().iter().any(|n| n.label() == "✓");
        assert_eq!(has_check, completed);
    }
}

#[test]
fn each_enter_submits_only_the_text_before_it_even_in_one_frame() {
    use crate::common::{
        Rig,
        events::{key_down, pointer_down, pointer_up, text_commit},
    };
    use ev_ui::{
        App, Role,
        host::{Event, Key, KeyEvent, KeyState, Modifiers},
    };
    let mut todo = app::Todo::default();
    let mut rig = Rig::new(420.0, 300.0, 1.0, move |ui| todo.build(ui));
    let r = rig
        .driver()
        .geometry()
        .iter()
        .find(|n| n.role() == Role::TextField)
        .unwrap()
        .rect();
    rig.send(pointer_down(r.x + 8.0, r.y + 8.0));
    rig.send(pointer_up(r.x + 8.0, r.y + 8.0));
    rig.settle();

    // Empty Enter and modified Enter must not affect the following draft.
    for event in [
        key_down(Key::Enter),
        text_commit("Pack"),
        Event::Key(KeyEvent::new(KeyState::Down, Key::Enter).with_modifiers(Modifiers::SHIFT)),
        key_down(Key::Enter),
        text_commit("Walk"),
        key_down(Key::Enter),
        text_commit("Next"),
        Event::Key(KeyEvent::new(KeyState::Down, Key::char('é'))),
        text_commit("é"),
    ] {
        rig.send(event);
    }
    assert!(rig.frame());
    let geometry = rig.driver().geometry();
    let labels: Vec<_> = geometry
        .iter()
        .filter(|n| n.role() == Role::Button)
        .map(|n| n.label())
        .collect();
    assert_eq!(labels, ["Pack", "Walk"]);
    assert_eq!(
        rig.script
            .window(rig.window)
            .unwrap()
            .text_input()
            .unwrap()
            .text,
        "Nexté"
    );
}
