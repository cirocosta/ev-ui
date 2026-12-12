//! A frame says why it was drawn (`FrameStats::cause`): the first thing
//! that asked for it, and for a call of the application the line that
//! asked, so a window that keeps drawing names who keeps asking.

use crate::common;

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use common::Rig;
use common::events::pointer_move;
use ev_host::{Event, Host};
use ev_ui::{Id, Role, Sizing, Style, Ui};

/// A window whose build asks for one more frame while `again` is set,
/// and for a frame 50 ms on while `later` is set; `asked` is the line of
/// the call that asked.
fn asking(again: &Rc<Cell<bool>>, later: &Rc<Cell<bool>>, asked: &Rc<Cell<u32>>) -> Rig {
    let (again, later, asked) = (Rc::clone(again), Rc::clone(later), Rc::clone(asked));
    Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        let style = Style::row().size(Sizing::Fixed(100.0), Sizing::Fixed(40.0));
        ui.clickable(Id::new("b"), Role::Button, "b", &style, |_, _| {});
        if again.take() {
            asked.set(line!() + 1);
            ui.request_frame();
        }
        if later.take() {
            let at = ui.frame_time().now + Duration::from_millis(50);
            asked.set(line!() + 1);
            ui.request_frame_at(at);
        }
    })
}

fn named(rig: &Rig) -> String {
    rig.stats().cause.to_string()
}

#[test]
fn a_frame_names_the_build_line_that_asked_for_it() {
    let (again, later, asked) = (Rc::default(), Rc::default(), Rc::default());
    let mut rig = asking(&again, &later, &asked);
    again.set(true);
    rig.send(Event::Visibility(true));
    assert_eq!(rig.settle(), 2);
    assert_eq!(named(&rig), format!("build frame_cause.rs:{}", asked.get()));
}

#[test]
fn a_timer_frame_names_the_line_that_asked_for_the_time() {
    let (again, later, asked) = (Rc::default(), Rc::default(), Rc::default());
    let mut rig = asking(&again, &later, &asked);
    later.set(true);
    rig.send(Event::Visibility(true));
    rig.settle();
    rig.script.advance(Duration::from_millis(60));
    assert_eq!(rig.settle(), 1);
    assert_eq!(named(&rig), format!("timer frame_cause.rs:{}", asked.get()));
}

#[test]
fn a_paint_input_and_wake_frame_say_so() {
    let (again, later, asked) = (Rc::default(), Rc::default(), Rc::default());
    let mut rig = asking(&again, &later, &asked);
    let paint = Rc::new(Cell::new(false));
    let painted = Rc::clone(&paint);
    let line = Rc::new(Cell::new(0));
    let at = Rc::clone(&line);
    rig.app().paint = Some(Box::new(move |cx| {
        if painted.take() {
            at.set(line!() + 1);
            cx.request_frame();
        }
    }));
    paint.set(true);
    rig.send(Event::Visibility(true));
    assert_eq!(rig.settle(), 2);
    assert_eq!(named(&rig), format!("paint frame_cause.rs:{}", line.get()));

    rig.send(pointer_move(50.0, 20.0));
    assert_eq!(rig.settle(), 1);
    assert_eq!(named(&rig), "input");

    rig.app().wake_result = true;
    rig.script.host().waker().wake();
    assert!(rig.script.wake_pending());
    assert_eq!(rig.settle(), 1);
    assert_eq!(named(&rig), "wake");
}

#[test]
fn windows_have_distinct_frame_timers_even_with_measurement_enabled() {
    let mut first = common::driver(Box::new(|_| {}), 400.0, 300.0);
    let mut second = common::driver(Box::new(|_| {}), 400.0, 300.0);
    first.adopt_window(ev_host::WindowId(0));
    second.adopt_window(ev_host::WindowId(1));
    assert_ne!(first.frame_timer(), second.frame_timer());
    for token in [first.frame_timer(), second.frame_timer()] {
        assert!(token < ev_ui::FRAME_TIMER - 1);
    }
}

#[test]
fn a_parked_driver_can_arm_a_later_deadline_when_reused() {
    let later = Rc::default();
    let mut rig = asking(&Rc::default(), &later, &Rc::default());
    later.set(true);
    rig.send(Event::Visibility(true));
    rig.settle();
    assert!(rig.script.next_timer_delay().is_some());
    let (driver, host) = rig.script.split_mut();
    driver.cancel_frame_timer(host);
    driver.cancel_frame_timer(host);
    assert!(rig.script.next_timer_delay().is_none());
    rig.script.advance(Duration::from_millis(60));
    assert_eq!(rig.settle(), 0);
    later.set(true);
    rig.send(Event::Visibility(true));
    rig.settle();
    rig.script.advance(Duration::from_millis(60));
    assert_eq!(rig.settle(), 1);
    assert!(named(&rig).starts_with("timer "));
}
