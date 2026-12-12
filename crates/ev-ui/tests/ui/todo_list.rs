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
