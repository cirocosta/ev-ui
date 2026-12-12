include!("../../examples/minimal_popover.rs");

#[test]
fn a_click_opens_the_popover_and_escape_closes_it() {
    use crate::common::{
        Rig,
        events::{key_down, pointer_down, pointer_up},
    };
    use ev_ui::host::Key;
    let mut demo = Demo(false);
    let mut rig = Rig::new(320.0, 220.0, 1.0, move |ui| demo.build(ui));
    let g = rig.driver().geometry();
    assert!(g.iter().any(|n| n.label() == "Hello, EV UI"));
    assert!(
        g.iter().any(|n| (n.rect().w - 32.0).abs() < f32::EPSILON
            && (n.rect().h - 32.0).abs() < f32::EPSILON)
    );
    let r = g
        .iter()
        .find(|n| n.label() == "Open popover")
        .unwrap()
        .rect();
    assert!(!g.iter().any(|n| n.label() == "Hello from the popover"));
    rig.send(pointer_down(r.x + r.w * 0.5, r.y + r.h * 0.5));
    rig.send(pointer_up(r.x + r.w * 0.5, r.y + r.h * 0.5));
    rig.settle();
    assert!(
        rig.driver()
            .geometry()
            .iter()
            .any(|n| n.label() == "Hello from the popover" && n.in_float())
    );
    rig.send(key_down(Key::Escape));
    rig.settle();
    assert!(
        !rig.driver()
            .geometry()
            .iter()
            .any(|n| n.label() == "Hello from the popover")
    );
}
