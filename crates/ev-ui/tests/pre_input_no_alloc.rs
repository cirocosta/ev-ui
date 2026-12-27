//! Isolated because this target installs a thread-local counting allocator.
//! Warm interception and the temporary underlay scope reuse their buffers.

#[path = "ui/common/mod.rs"]
mod common;

use common::events::{key_down, pointer_down, pointer_move, pointer_up, scroll};
use common::pre_input::Rig;
use ev_gauge::alloc::{Counting, thread_counts};
use ev_host::{Event, Key};
use ev_ui::{Id, Role, Sizing, Style};

#[global_allocator]
static ALLOC: Counting = Counting;

const BUTTON: Id = Id::new("button");

#[cfg(all(target_os = "linux", feature = "linux-preview"))]
#[test]
fn idle_x11_reader_leaves_unrelated_wakes_idle() {
    use ev_host::Host;

    let mut rig = Rig::new(|_| {}, Box::new(|_, _, _| {}));
    let wake = rig.script.host().waker();
    rig.script
        .handler_mut()
        .enable_x11_paste(wake.clone())
        .unwrap();
    rig.settle();
    assert!(!rig.script.wake_pending());
    let before = thread_counts().0;
    for _ in 0..64 {
        wake.wake();
        assert!(rig.script.wake_pending());
        assert!(!rig.script.wake_pending());
        assert!(!rig.wants_frame());
    }
    assert_eq!(thread_counts().0 - before, 0);
}

#[test]
fn warm_handled_input_allocates_nothing_and_stays_idle() {
    for preserving in [false, true] {
        let mut rig = Rig::new(
            |_| {},
            Box::new(move |cx, _, event| {
                if preserving && matches!(event, Event::Scroll(_)) {
                    cx.handled_preserving_press();
                } else {
                    cx.handled();
                }
            }),
        );
        for round in 0..12 {
            let mark = common::events::compose("k", (1, 1), Some((0, 1)));
            let commit = common::events::text_commit("か");
            let before = thread_counts().0;
            rig.send(pointer_move(10.0, 10.0));
            rig.send(pointer_down(10.0, 10.0));
            rig.send(scroll(10.0, 10.0, 0.0, -20.0));
            rig.send(Event::Magnify(ev_host::Magnify::new(0.2, (10.0, 10.0))));
            rig.send(key_down(Key::Tab));
            rig.send(mark);
            rig.send(commit);
            rig.send(pointer_up(10.0, 10.0));
            let count = thread_counts().0 - before;
            assert!(!rig.wants_frame());
            assert_eq!(count, 0, "handled batch {round}");
        }
    }
}

#[test]
fn warm_scoped_frames_with_latched_input_allocate_nothing() {
    let mut rig = Rig::new(
        |ui| {
            ui.without_input(|ui| {
                ui.without_input(|ui| {
                    let response = ui.clickable(
                        BUTTON,
                        Role::Button,
                        "button",
                        &Style::row().size(Sizing::Fixed(100.0), Sizing::Fixed(40.0)),
                        |_, _| {},
                    );
                    assert!(!response.clicked() && !response.pressed());
                });
            });
        },
        Box::new(|_, _, _| {}),
    );
    for round in 0..12 {
        let before = thread_counts().0;
        rig.send(pointer_down(10.0, 10.0));
        rig.send(pointer_up(10.0, 10.0));
        rig.send(key_down(Key::char('x')));
        rig.send(Event::Magnify(ev_host::Magnify::new(0.2, (10.0, 10.0))));
        rig.send(Event::Visibility(true));
        rig.settle();
        let count = thread_counts().0 - before;
        if round >= 3 {
            assert_eq!(count, 0, "scoped batch {round}");
        }
        assert!(rig.app().events.is_empty());
    }
}

#[test]
fn a_suppressed_focused_field_retains_its_host_publication_without_allocating() {
    let mut state = ev_ui::TextFieldState::new();
    state.set_secret(true);
    let field = Id::new("field");
    let mut rig = Rig::new(
        move |ui| {
            ui.without_input(|ui| {
                ui.text_field(field, &mut state, "", &common::field::single_style());
            });
            ui.focus(field);
        },
        Box::new(|_, _, _| {}),
    );
    for round in 0..12 {
        let before = thread_counts().0;
        rig.send(Event::Visibility(true));
        rig.settle();
        let count = thread_counts().0 - before;
        if round >= 3 {
            assert_eq!(count, 0, "focused scoped frame {round}");
        }
        let window = rig.script.window(rig.window).expect("window");
        assert!(window.text_input().is_some());
        assert_eq!(window.composition_ends(), 0);
        assert!(rig.script.host().secure_input().active());
        assert!(!rig.wants_frame());
    }
}

#[test]
fn warm_queued_pointer_ownership_allocates_nothing() {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    let mut initial = ev_ui::TextFieldState::new();
    initial.set_text("abcdefghijklmnopqrstuvwxyz");
    let state = Rc::new(RefCell::new(initial));
    let field = Rc::clone(&state);
    let owner = Rc::new(Cell::new(false));
    let capture = Rc::clone(&owner);
    let mut rig = Rig::new(
        move |ui| {
            ui.scope(Id::new("panel"), |ui| {
                ui.text_field(
                    Id::new("field"),
                    &mut field.borrow_mut(),
                    "",
                    &common::field::single_style(),
                );
            });
        },
        Box::new(move |cx, _, _| {
            if capture.get() {
                cx.handled();
            }
        }),
    );
    for round in 0..12 {
        let before = thread_counts().0;
        rig.send(pointer_down(10.0, 10.0));
        rig.send(pointer_move(34.0, 10.0));
        owner.set(true);
        rig.send(pointer_up(34.0, 10.0));
        owner.set(false);
        rig.send(pointer_move(500.0, 10.0));
        rig.send(pointer_down(34.0, 10.0));
        rig.send(pointer_move(52.0, 10.0));
        rig.send(pointer_up(70.0, 10.0));
        let count = thread_counts().0 - before;
        if round >= 3 {
            assert_eq!(count, 0, "queued ownership batch {round}");
        }
        // selection/IME publication has its own existing allocation budget.
        rig.settle();
        assert_eq!(state.borrow().selection(), (5, 11));
        assert!(!rig.wants_frame());
    }
}
