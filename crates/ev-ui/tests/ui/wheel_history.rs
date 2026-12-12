//! wheel samples between two builds, seen by the raw hook, widgets and app.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::common::events::{
    at, key_char, key_down, pointer_move, right_down, scroll, text_commit,
};
use crate::common::pre_input::{Hook, Rig};
use ev_host::{Event, Key, Modifiers, Scroll, ScrollPhase, ScrollUnit, Time};
use ev_ui::{Id, Role, Sizing, Style, Ui, UiEvent};

const LIST: Id = Id::new("list");
const SURFACE: Id = Id::new("surface");
const LIMIT: usize = 4096;

fn list(ui: &mut Ui) {
    let size = |h| Style::column().size(Sizing::Fixed(100.0), Sizing::Fixed(h));
    ui.scroll(LIST, &size(100.0), |ui| {
        for row in 0..12 {
            ui.clickable(
                LIST.with(row),
                Role::ListItem,
                "row",
                &size(50.0),
                |_, _| {},
            );
        }
    });
    ui.reserve(
        SURFACE,
        Role::List,
        Sizing::Fixed(100.0),
        Sizing::Fixed(100.0),
    );
}

fn history(hook: Hook) -> (Rig, Rc<RefCell<Vec<UiEvent>>>) {
    let events = Rc::new(RefCell::new(Vec::new()));
    let record = events.clone();
    let mut rig = Rig::new(
        move |ui| {
            list(ui);
            *record.borrow_mut() = ui.events().cloned().collect();
        },
        hook,
    );
    rig.send(pointer_move(50.0, 25.0));
    rig.settle();
    (rig, events)
}

#[test]
fn an_idle_burst_keeps_one_consumed_sample_and_observes_every_input() {
    let raw = Rc::new(Cell::new(0));
    let count = raw.clone();
    let (mut rig, events) = history(Box::new(move |_, _, event| {
        if matches!(event, Event::Scroll(_)) {
            count.set(count.get() + 1);
        }
    }));
    for n in 1..=8192 {
        rig.send(at(scroll(50.0, 25.0, 0.0, 2.0), n));
    }
    assert_eq!(raw.get(), 8192);
    assert!(!rig.frame());
    rig.send(key_down(Key::Escape));
    assert!(rig.frame());
    let events = events.borrow();
    assert_eq!(events.len(), 2);
    assert!(events[0].consumed());
    assert_eq!(events[0].event.time(), Some(Time::from_nanos(8192)));
    assert!(matches!(events[1].event, Event::Key(_)));
    assert!(matches!(rig.app().events.as_slice(), [Event::Key(_)]));
}

#[test]
fn a_held_frame_keeps_key_text_and_pointer_before_a_stationary_burst() {
    let (mut rig, events) = history(Box::new(|_, _, _| {}));
    rig.send(key_down(Key::Escape));
    rig.send(text_commit("abc"));
    rig.send(right_down(50.0, 25.0));
    for _ in 0..LIMIT {
        rig.send(scroll(50.0, 25.0, 0.0, 2.0));
    }
    assert!(rig.frame());
    let events = events.borrow();
    assert!(matches!(events[0].event, Event::Key(_)));
    assert_eq!(events.len(), 4);
    assert!(matches!(
        rig.app().events.as_slice(),
        [Event::Key(_), Event::Text(..), Event::Pointer(_)]
    ));
}

fn wheel(phase: ScrollPhase) -> Scroll {
    Scroll::new((0.0, 3.0), ScrollUnit::Pixels)
        .with_position((50.0, 25.0))
        .with_phase(phase)
}

#[test]
fn only_continuations_coalesce_within_a_phase() {
    use ScrollPhase::{
        Began, Cancelled, Changed, Ended, MayBegin, Momentum, MomentumBegan, MomentumEnded,
    };

    let (mut rig, events) = history(Box::new(|_, _, _| {}));
    let runs = [
        (MayBegin, 1),
        (Began, 1),
        (Changed, LIMIT),
        (Ended, 1),
        (MomentumBegan, 1),
        (Momentum, LIMIT),
        (MomentumEnded, 1),
        (Began, 1),
        (Changed, 1),
        (Momentum, 1),
        (Changed, 1),
        (Cancelled, 1),
        (Cancelled, 1),
    ];
    for (phase, count) in runs {
        for _ in 0..count {
            rig.send(Event::Scroll(wheel(phase)));
        }
    }
    assert!(!rig.frame());
    rig.send(key_down(Key::Escape));
    assert!(rig.frame());
    let events = events.borrow();
    assert_eq!(events.len(), runs.len() + 1);
    for (event, (phase, _)) in events.iter().zip(runs) {
        assert!(event.consumed());
        assert!(matches!(event.event, Event::Scroll(s) if s.phase == phase));
    }
}

#[test]
fn tiny_and_visible_offset_updates_survive_the_next_clamp() {
    let offset = Rc::new(Cell::new(0.0));
    let measured = offset.clone();
    let mut rig = Rig::new(
        move |ui| {
            list(ui);
            measured.set(ui.scroll_offset_of(LIST));
            if ui.events().next().is_some() {
                assert_eq!(ui.events().filter(|e| e.consumed()).count(), 5);
            }
        },
        Box::new(|_, _, _| {}),
    );
    // first movement retargets, then each delta is below the redraw threshold.
    for _ in 0..5 {
        rig.send(scroll(50.0, 25.0, 0.0, -0.0005));
    }
    assert!(rig.frame());
    assert!((offset.get() - 0.0025).abs() < 1e-6);
    for delta in [-4.0, -3.0, 1.0, 100.0, 100.0, 100.0] {
        rig.send(scroll(50.0, 25.0, 0.0, delta));
    }
    assert!(rig.frame());
    assert_eq!(offset.get(), 0.0);
}

#[test]
fn interception_hit_changes_and_reserved_wheels_separate_runs() {
    let (mut rig, events) = history(Box::new(|cx, _, event| {
        if matches!(event, Event::Scroll(s) if s.delta.1 < 0.0) {
            cx.handled();
        }
    }));
    for delta in [2.0, -5.0, 3.0] {
        rig.send(scroll(50.0, 25.0, 0.0, delta));
    }
    assert!(!rig.frame());
    rig.send(scroll(50.0, 75.0, 0.0, 3.0));
    assert!(rig.wants_frame());
    for _ in 0..2 {
        rig.send(scroll(50.0, 150.0, 0.0, 3.0));
    }
    assert!(rig.frame());
    let events = events.borrow();
    assert_eq!(events.len(), 5);
    assert_ne!(events[1].target, events[2].target);
    assert!(events[..3].iter().all(UiEvent::consumed));
    assert!(
        events[3..]
            .iter()
            .all(|e| !e.consumed() && e.target == Some(SURFACE))
    );
    assert!(matches!(
        rig.app().events.as_slice(),
        [Event::Scroll(_), Event::Scroll(_)]
    ));
}

#[test]
fn nested_scrollers_have_distinct_runs_even_without_a_pointer_target() {
    let mut rig = Rig::new(
        |ui| {
            let size = |h| Style::column().size(Sizing::Fixed(100.0), Sizing::Fixed(h));
            ui.scroll(LIST, &size(100.0), |ui| {
                ui.scroll(Id::new("inner"), &size(50.0), |_| {});
            });
            if ui.events().next().is_some() {
                assert_eq!(
                    ui.events()
                        .filter(|e| e.consumed() && e.target.is_none())
                        .count(),
                    2
                );
            }
        },
        Box::new(|_, _, _| {}),
    );
    for y in [25.0, 25.0, 75.0, 75.0] {
        rig.send(scroll(50.0, y, 0.0, 3.0));
    }
    rig.send(key_down(Key::Escape));
    assert!(rig.frame());
}

#[test]
fn distinct_stationary_runs_yield_before_the_oldest_key_or_gesture_boundary() {
    let (mut rig, events) = history(Box::new(|_, _, _| {}));
    rig.send(key_down(Key::Escape));
    rig.send(Event::Scroll(wheel(ScrollPhase::Began)));
    for mods in [Modifiers::NONE, Modifiers::SHIFT]
        .into_iter()
        .cycle()
        .take(2 * LIMIT)
    {
        rig.send(Event::Scroll(
            wheel(ScrollPhase::Changed).with_modifiers(mods),
        ));
    }
    rig.send(Event::Scroll(wheel(ScrollPhase::Ended)));
    rig.send(text_commit("kept"));
    assert!(rig.frame());
    let events = events.borrow();
    assert_eq!(events.len(), 4);
    assert!(matches!(events[0].event, Event::Key(_)));
    assert!(matches!(events[1].event, Event::Scroll(s) if s.phase == ScrollPhase::Began));
    assert!(matches!(events[2].event, Event::Scroll(s) if s.phase == ScrollPhase::Ended));
    assert!(matches!(events[3].event, Event::Text(..)));
    assert_eq!(events[2].order, LIMIT);
}

#[test]
fn wrapped_pastes_keep_their_own_samples_and_discard_evicted_ones() {
    let mut rig = Rig::new(
        |ui| {
            ui.scroll(
                LIST,
                &Style::column().size(Sizing::Fixed(100.0), Sizing::Fixed(100.0)),
                |_| {},
            );
            if ui.events().next().is_some() {
                assert_eq!(ui.events().count(), LIMIT);
                assert_eq!(ui.clipboard_sample_at(2), None);
                for (i, event) in ui.events().enumerate() {
                    assert_eq!(event.order, i + 3);
                    assert_eq!(
                        ui.clipboard_sample_at(event.order),
                        Some(event.order.to_string().as_str())
                    );
                }
            }
        },
        Box::new(|_, _, _| {}),
    );
    for i in 0..LIMIT + 3 {
        rig.script.host_mut().clipboard = Some(i.to_string());
        rig.send(key_char('v', Modifiers::META));
    }
    rig.send(scroll(50.0, 25.0, 0.0, 3.0));
    assert!(rig.frame());
}
