use super::*;
use ev_ui::draw::{
    arena::{Arena, HeapBlocks},
    atlas::Atlas,
    render::NullRenderer,
    text::FixedShaper,
};
use ev_ui::host::{Button, Event, Modifiers, Pointer, PointerKind, Script};
use ev_ui::{Driver, NullPresenter};
use std::{sync::Arc, time::Duration};

type Demo = Script<Driver<List, NullPresenter>>;

fn demo() -> Demo {
    let blocks = Arc::new(HeapBlocks::new());
    let arena = Arena::new(blocks.clone(), 1 << 16);
    let atlas = Atlas::default();
    let presenter = NullPresenter(NullRenderer::new(arena.clone(), blocks, atlas.clone()));
    Script::new(Driver::new(
        List::default(),
        presenter,
        Arc::new(FixedShaper),
        atlas,
        arena,
        options(),
        theme(&FixedShaper),
    ))
}

fn step(s: &mut Demo, millis: u64) {
    let window = s.windows()[0];
    s.advance(Duration::from_millis(millis));
    s.frame_now(window);
}

fn click(s: &mut Demo, id: Id) {
    let window = s.windows()[0];
    let center = checkbox_center(s.handler().geometry().rect(id).unwrap());
    for kind in [PointerKind::Down, PointerKind::Up] {
        s.send(
            window,
            Event::Pointer(Pointer {
                kind,
                position: (center.x, center.y),
                button: Some(Button::Left),
                clicks: 1,
                modifiers: Modifiers::NONE,
                time: Time::default(),
            }),
        );
    }
    step(s, 0);
}

#[test]
fn sparks_let_clicks_through_and_stop_requesting_frames() {
    let mut script = demo();
    let window = script.windows()[0];
    step(&mut script, 0);
    step(&mut script, 2000);
    assert_eq!(script.handler().app().rows.completed(), 0);
    assert!(script.handler().geometry().rect(OVERLAY).is_none());
    assert!(!script.window(window).unwrap().frame_requested());

    click(&mut script, button(0));
    step(&mut script, 100);
    assert!(script.handler().geometry().rect(OVERLAY).is_some());
    assert_eq!(script.handler().app().rows.completed(), 1);
    click(&mut script, button(0));
    assert_eq!(script.handler().app().rows.completed(), 0);
    step(&mut script, 2000);
    assert!(script.handler().geometry().rect(OVERLAY).is_none());
    assert!(!script.window(window).unwrap().frame_requested());
}

#[test]
fn settled_tab_order_follows_the_rows() {
    let mut list = Rows::default();
    list.advance(Time::default());
    assert_eq!(list.paint_order(), [0, 1, 2, 3]);
    list.toggle(1);
    list.advance(Time::from_nanos(2_000_000_000));
    assert_eq!(list.paint_order(), [0, 2, 3, 1]);
}

#[test]
fn switching_rows_does_not_drop_the_previous_card() {
    let mut list = Rows::default();
    list.advance(Time::default());
    list.toggle(0);
    list.advance(Time::from_nanos(80_000_000));
    let lift = list.lift(0);
    assert!(lift > 0.);
    list.toggle(1);
    assert!((list.lift(0) - lift).abs() < f32::EPSILON);
}

#[test]
fn equal_elapsed_time_at_60_and_120_hz() {
    let mut slow = Spring::default();
    let mut fast = Spring::default();
    for _ in 0..30 {
        slow.step(1., 1. / 60.);
        fast.step(1., 1. / 120.);
        fast.step(1., 1. / 120.);
        assert!((slow.x - fast.x).abs() < 0.00001);
        assert!((slow.v - fast.v).abs() < 0.0001);
    }
}

#[test]
fn reversing_in_flight_preserves_velocity_then_stops() {
    let mut list = Rows::default();
    assert!(!list.advance(Time::default()));
    list.toggle(0);
    let now = Time::from_nanos(80_000_000);
    assert!(list.advance(now));
    let before = list.tasks[0].position;
    assert!(before.v > 0. && before.x > 0.);
    list.toggle(0);
    assert!(list.advance(now));
    let after = list.tasks[0].position;
    assert!((after.x - before.x).abs() < 0.00001);
    assert!((after.v - before.v).abs() < 0.0001);
    assert!(!list.advance(Time::from_nanos(2_000_000_000)));
    for (task, slot) in list.tasks.iter().zip([0., 1., 2., 3.]) {
        assert!((task.position.x - slot).abs() < f32::EPSILON);
    }
}
