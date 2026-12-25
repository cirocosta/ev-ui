//! The toolkit's application-facing API beyond widgets' responses: the
//! ordered event queue and its consumption, deferred focus, modal floats,
//! presses outside, drag and drop, text input, timers, windows, cursors.

use crate::common;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use common::Rig;
use common::events::{key_down, pointer_down, pointer_move, pointer_up, scroll, text_commit};
use ev_draw::geom::Point;
use ev_host::{Cursor, Event, Key, TextInput, Time};
use ev_ui::{Anchor, DropState, Id, Role, Sizing, Style, Ui};

const A: Id = Id::new("a");
const B: Id = Id::new("b");
const C: Id = Id::new("c");
const MENU: Id = Id::new("menu");
const ITEM: Id = Id::new("item");
const MENU2: Id = Id::new("menu2");
const ITEM2: Id = Id::new("item2");

/// What a build saw of the drop targets: B's state, and whether any
/// target of an unknown id answered.
type DropLog = (Option<DropState>, bool);

fn size(w: f32, h: f32) -> Style {
    Style::row().size(Sizing::Fixed(w), Sizing::Fixed(h))
}

fn button(ui: &mut Ui, id: Id) -> ev_ui::Response {
    ui.clickable(id, Role::Button, "b", &size(100.0, 40.0), |_, _| {})
}

#[test]
fn events_arrive_in_order_and_a_consumed_key_reaches_nobody_else() {
    let seen: Rc<RefCell<Vec<String>>> = Rc::default();
    let sink = seen.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        let mut line = Vec::new();
        for e in ui.events() {
            if e.consumed() {
                // Tab was the toolkit's
                continue;
            }
            match &e.event {
                Event::Key(k) if k.key == Key::char('x') => {
                    // a widget that owns focus takes what it handles
                    e.consume();
                    line.push("x".to_string());
                }
                Event::Key(k) => line.push(format!("{:?}", k.key)),
                Event::Text(..) => line.push("text".to_string()),
                _ => {}
            }
        }
        if !line.is_empty() {
            sink.borrow_mut().push(line.join(","));
        }
        // keys the toolkit or a widget used are not in the input either
        let keys: Vec<_> = ui.input().keys.iter().map(|k| k.key).collect();
        if keys.contains(&Key::Tab) {
            sink.borrow_mut().push("tab in input".into());
        }
        button(ui, A);
    });
    rig.send(key_down(Key::char('a')));
    rig.send(text_commit("é"));
    rig.send(key_down(Key::char('x')));
    rig.send(key_down(Key::Tab));
    rig.send(key_down(Key::char('b')));
    rig.settle();
    assert_eq!(
        *seen.borrow(),
        ["Char { base: 'a', typed: 'a' },text,x,Char { base: 'b', typed: 'b' }"]
    );
    // the app got what was left, in order: a, the text, b
    let got: Vec<_> = rig.app().events.iter().map(|(_, e)| e.clone()).collect();
    assert_eq!(got.len(), 3, "{got:?}");
    assert!(matches!(got[0], Event::Key(_)));
    assert!(matches!(got[1], Event::Text(..)));
    assert!(matches!(got[2], Event::Key(_)));
}

#[test]
fn focus_requested_for_a_node_declared_later_works() {
    let when = Rc::new(Cell::new(0u32));
    let log: Rc<RefCell<Vec<(Id, bool)>>> = Rc::default();
    let (stage, sink) = (when.clone(), log.clone());
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        sink.borrow_mut().clear();
        if stage.get() == 1 {
            // asks before B exists in this frame
            ui.focus(B);
        }
        for id in [A, B] {
            let r = button(ui, id);
            sink.borrow_mut().push((id, r.focused));
        }
        if stage.get() == 2 {
            ui.focus(C);
        }
        if stage.get() >= 3 {
            let r = button(ui, C);
            sink.borrow_mut().push((C, r.focused));
        }
    });
    when.set(1);
    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(rig.driver().geometry().len(), 3);
    // the request is resolved at commit; the frame it asks for shows it
    assert!(log.borrow().iter().any(|&(id, f)| id == B && f));
    // C is requested now and declared in the next frame
    when.set(2);
    rig.send(Event::Visibility(true));
    rig.settle();
    when.set(3);
    rig.send(Event::Visibility(true));
    rig.settle();
    assert!(
        log.borrow().iter().any(|&(id, f)| id == C && f),
        "{:?}",
        log.borrow()
    );
}

#[test]
fn a_modal_float_blocks_input_below_confines_tab_and_takes_escape() {
    let open = Rc::new(Cell::new(true));
    let dismissed = Rc::new(Cell::new(0u32));
    let clicks: Rc<RefCell<Vec<Id>>> = Rc::default();
    let (o, d, c) = (open.clone(), dismissed.clone(), clicks.clone());
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        if button(ui, A).clicked() {
            c.borrow_mut().push(A);
        }
        if o.get() {
            ui.modal(
                MENU,
                Anchor::Point(Point::new(200.0, 100.0)),
                &Style::column(),
                |ui| {
                    if button(ui, ITEM).clicked() {
                        c.borrow_mut().push(ITEM);
                    }
                },
            );
            if ui.dismissed(MENU) {
                d.set(d.get() + 1);
                o.set(false);
                ui.request_frame();
            }
        }
    });
    // a click on A, below the modal, does nothing
    rig.send(pointer_move(50.0, 20.0));
    rig.send(pointer_down(50.0, 20.0));
    rig.send(pointer_up(50.0, 20.0));
    rig.settle();
    assert!(clicks.borrow().is_empty(), "blocked: {:?}", clicks.borrow());
    // Tab stays on the modal's only focusable node
    rig.send(key_down(Key::Tab));
    rig.settle();
    rig.send(key_down(Key::Tab));
    rig.settle();
    let item = Id::within(MENU, ITEM);
    assert_eq!(
        rig.driver().geometry().get(item).map(|n| n.focusable()),
        Some(true)
    );
    rig.send(key_down(Key::Enter));
    rig.settle();
    assert_eq!(*clicks.borrow(), [ITEM], "Enter clicked the modal's item");
    // Escape is the owner's, and the app never sees it
    rig.send(key_down(Key::Escape));
    rig.settle();
    assert_eq!(dismissed.get(), 1);
    assert!(rig.app().events.is_empty());
    // closed: A answers again
    rig.send(pointer_down(50.0, 20.0));
    rig.send(pointer_up(50.0, 20.0));
    rig.settle();
    assert_eq!(clicks.borrow().last(), Some(&A));
}

/// A button behind up to two stacked modals, each with one button.
struct Stack {
    rig: Rig,
    levels: Rc<Cell<u8>>,
    clicks: Rc<RefCell<Vec<Id>>>,
}

fn stack() -> Stack {
    let levels = Rc::new(Cell::new(0u8));
    let clicks: Rc<RefCell<Vec<Id>>> = Rc::default();
    let (l, c) = (levels.clone(), clicks.clone());
    let rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        if button(ui, A).clicked() {
            c.borrow_mut().push(A);
        }
        for (level, menu, item, x) in [(1, MENU, ITEM, 150.0), (2, MENU2, ITEM2, 300.0)] {
            if l.get() >= level {
                ui.modal(
                    menu,
                    Anchor::Point(Point::new(x, 100.0)),
                    &Style::column(),
                    |ui| {
                        if button(ui, item).clicked() {
                            c.borrow_mut().push(item);
                        }
                    },
                );
            }
        }
    });
    Stack {
        rig,
        levels,
        clicks,
    }
}

impl Stack {
    fn set(&mut self, levels: u8) {
        self.levels.set(levels);
        self.rig.send(Event::Visibility(true));
        self.rig.settle();
    }

    fn key(&mut self, key: Key) {
        self.rig.send(key_down(key));
        self.rig.settle();
    }

    fn clicks(&self) -> Vec<Id> {
        self.clicks.borrow().clone()
    }
}

#[test]
fn a_modal_that_opens_over_a_focused_button_takes_activation_from_it() {
    let mut s = stack();
    // focus A with a press; Enter and Space click it
    s.rig.send(pointer_down(50.0, 20.0));
    s.rig.send(pointer_up(50.0, 20.0));
    s.rig.settle();
    s.clicks.borrow_mut().clear();
    s.key(Key::Enter);
    assert_eq!(s.clicks(), [A], "focused before the modal");
    s.clicks.borrow_mut().clear();
    s.rig.app().events.clear();
    // a modal opens and leaves A in place
    s.set(1);
    s.key(Key::Enter);
    s.key(Key::Space);
    assert!(
        s.clicks().is_empty(),
        "clicked behind the modal: {:?}",
        s.clicks()
    );
    assert!(
        s.rig
            .app()
            .events
            .iter()
            .all(|(target, _)| *target != Some(A)),
        "keys reached the button behind the modal"
    );
    // Tab enters the modal and Enter clicks its button
    s.key(Key::Tab);
    s.key(Key::Enter);
    assert_eq!(s.clicks(), [ITEM]);
    // closing the modal gives A its focus back
    s.clicks.borrow_mut().clear();
    s.set(0);
    s.key(Key::Enter);
    assert_eq!(s.clicks(), [A], "focus returned to the button");
}

#[test]
fn with_stacked_modals_only_the_topmost_takes_keys_and_focus_comes_back_in_order() {
    let mut s = stack();
    s.rig.send(pointer_down(50.0, 20.0));
    s.rig.send(pointer_up(50.0, 20.0));
    s.rig.settle();
    s.set(1);
    s.key(Key::Tab);
    s.clicks.borrow_mut().clear();
    // a second modal opens over the first: the first one's button is
    // behind it now
    s.set(2);
    s.key(Key::Enter);
    s.key(Key::Space);
    assert!(
        s.clicks().is_empty(),
        "behind the topmost: {:?}",
        s.clicks()
    );
    s.key(Key::Tab);
    s.key(Key::Enter);
    assert_eq!(s.clicks(), [ITEM2]);
    // the top one closes: the first modal's button has focus again
    s.clicks.borrow_mut().clear();
    s.set(1);
    s.key(Key::Enter);
    assert_eq!(s.clicks(), [ITEM]);
    // and then A, with both gone
    s.clicks.borrow_mut().clear();
    s.set(0);
    s.key(Key::Enter);
    assert_eq!(s.clicks(), [A]);
}

#[test]
fn a_press_outside_a_menu_and_its_anchor_is_reported() {
    let outside = Rc::new(Cell::new(false));
    let seen = outside.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        let a = button(ui, A);
        button(ui, B);
        ui.floating(MENU, Anchor::below(a.id), &size(100.0, 30.0), |ui| {
            button(ui, ITEM);
        });
        seen.set(ui.pressed_outside(A));
    });
    let press = |rig: &mut Rig, x: f32, y: f32| {
        rig.send(pointer_down(x, y));
        rig.settle();
        rig.send(pointer_up(x, y));
    };
    // on the anchor itself, and inside the menu: not outside
    rig.send(pointer_move(50.0, 20.0));
    rig.send(pointer_down(50.0, 20.0));
    rig.settle();
    assert!(!outside.get(), "the anchor");
    rig.send(pointer_up(50.0, 20.0));
    rig.settle();
    rig.send(pointer_down(50.0, 55.0));
    rig.settle();
    assert!(!outside.get(), "the menu");
    rig.send(pointer_up(50.0, 55.0));
    rig.settle();
    // on another button, and on empty space, a press is outside
    rig.send(pointer_down(150.0, 20.0));
    rig.settle();
    assert!(outside.get(), "a sibling");
    rig.send(pointer_up(150.0, 20.0));
    rig.settle();
    press(&mut rig, 300.0, 250.0);
    assert!(outside.get(), "empty space");
    // and the report lasts one frame
    rig.send(Event::Visibility(true));
    rig.settle();
    assert!(!outside.get());
}

#[test]
fn a_drag_within_one_frame_still_drops() {
    let log: Rc<RefCell<Vec<Option<DropState>>>> = Rc::default();
    let sink = log.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        // the target asks before the source names its payload.
        sink.borrow_mut().push(ui.drop_target(B));
        if button(ui, A).drag.is_some() {
            ui.set_drag_payload(42);
        }
        button(ui, B);
    });
    log.borrow_mut().clear();
    rig.send(pointer_down(50.0, 20.0));
    rig.send(pointer_move(50.0, 60.0));
    rig.send(pointer_up(50.0, 60.0));
    rig.settle();
    rig.send(Event::Visibility(true));
    rig.settle();
    let drops: Vec<_> = log.borrow().iter().flatten().copied().collect();
    let drop = DropState {
        hovered: false,
        released: true,
        payload: 42,
    };
    assert_eq!(drops, [drop]);
}

#[test]
fn a_window_that_loses_focus_keeps_a_finished_drop_only() {
    for (released, expected) in [(true, &[42][..]), (false, &[])] {
        let drops: Rc<RefCell<Vec<u64>>> = Rc::default();
        let sink = drops.clone();
        let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
            if button(ui, A).drag.is_some() {
                ui.set_drag_payload(42);
            }
            button(ui, B);
            if let Some(drop) = ui.drop_target(B).filter(|drop| drop.released) {
                sink.borrow_mut().push(drop.payload);
            }
        });
        rig.send(pointer_down(50.0, 20.0));
        rig.send(pointer_move(50.0, 60.0));
        if released {
            rig.send(pointer_up(50.0, 60.0));
        }
        rig.send(Event::Focus(false));
        if !released {
            rig.send(pointer_up(50.0, 60.0));
        }
        rig.settle();
        rig.send(Event::Visibility(true));
        rig.settle();
        assert_eq!(*drops.borrow(), expected, "released first: {released}");
    }
}

#[test]
fn every_target_learns_of_a_drag_that_starts_over_nothing() {
    let seen: Rc<Cell<[Option<DropState>; 2]>> = Rc::default();
    let sink = seen.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        let before = ui.drop_target(B);
        if button(ui, A).drag.is_some() {
            ui.set_drag_payload(42);
        }
        button(ui, B);
        sink.set([before, ui.drop_target(B)]);
    });
    rig.send(pointer_down(50.0, 20.0));
    rig.settle();
    rig.send(pointer_move(300.0, 200.0));
    // the frame that names the payload, and one for the target before it
    assert!(rig.frame());
    assert!(rig.frame());
    assert!(!rig.wants_frame());
    let drag = Some(DropState {
        hovered: false,
        released: false,
        payload: 42,
    });
    assert_eq!(seen.get(), [drag; 2]);
}

#[test]
fn a_target_reached_by_the_first_motion_is_hovered() {
    let seen: Rc<Cell<Option<DropState>>> = Rc::default();
    let sink = seen.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        sink.set(ui.drop_target(B));
        if button(ui, A).drag.is_some() {
            ui.set_drag_payload(42);
        }
        button(ui, B);
    });
    rig.send(pointer_down(50.0, 20.0));
    rig.settle();
    rig.send(pointer_move(50.0, 60.0));
    rig.settle();
    assert!(seen.get().is_some_and(|drop| drop.hovered));
}

#[test]
fn a_drag_with_a_payload_resolves_drop_targets_and_survives_its_source() {
    let log: Rc<RefCell<Vec<DropLog>>> = Rc::default();
    let source_alive = Rc::new(Cell::new(true));
    let (sink, alive) = (log.clone(), source_alive.clone());
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        if alive.get() {
            let r = button(ui, A);
            if r.drag.is_some() {
                ui.set_drag_payload(42);
            }
        }
        ui.container(Id::new("gap"), &size(100.0, 10.0), |_| {});
        button(ui, B);
        sink.borrow_mut().push((
            ui.drop_target(B),
            ui.drop_target(Id::new("nothing")).is_some(),
        ));
    });
    // press on A (0..100 x 0..40), drag down onto B (below the 10 px gap)
    rig.send(pointer_down(50.0, 20.0));
    rig.send(pointer_move(60.0, 30.0));
    rig.settle();
    rig.send(pointer_move(60.0, 40.0));
    rig.settle();
    rig.send(pointer_move(60.0, 70.0));
    rig.settle();
    let last = log.borrow().last().copied().expect("a frame");
    assert_eq!(
        last.0,
        Some(DropState {
            hovered: true,
            released: false,
            payload: 42
        })
    );
    // the source goes away mid drag and B moves up under the pointer; the
    // drop still resolves
    source_alive.set(false);
    rig.send(pointer_move(60.0, 30.0));
    rig.settle();
    rig.send(pointer_up(60.0, 30.0));
    rig.settle();
    let last = log.borrow().last().copied().expect("a frame");
    assert_eq!(
        last.0,
        Some(DropState {
            hovered: false,
            released: true,
            payload: 42
        })
    );
    // used up
    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(log.borrow().last().expect("a frame").0, None);
}

#[test]
fn a_press_before_the_next_frame_keeps_the_drop_before_it() {
    let drops: Rc<RefCell<Vec<u64>>> = Rc::default();
    let sink = drops.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        if button(ui, A).drag.is_some() {
            ui.set_drag_payload(42);
        }
        button(ui, B);
        if let Some(drop) = ui.drop_target(B).filter(|drop| drop.released) {
            sink.borrow_mut().push(drop.payload);
        }
    });
    // drag from A (0..40) onto B (40..80)
    rig.send(pointer_down(50.0, 20.0));
    rig.send(pointer_move(50.0, 60.0));
    rig.settle();
    // the release and a new press both arrive before a frame
    rig.send(pointer_up(50.0, 60.0));
    rig.send(pointer_down(50.0, 60.0));
    rig.settle();
    rig.send(pointer_up(50.0, 60.0));
    rig.settle();
    assert_eq!(*drops.borrow(), [42], "one drop, seen once");
}

#[test]
fn a_drag_that_starts_before_the_next_frame_follows_the_drop_before_it() {
    let payload = Rc::new(std::cell::Cell::new(42));
    let drops: Rc<RefCell<Vec<u64>>> = Rc::default();
    let (carried, sink) = (payload.clone(), drops.clone());
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        if button(ui, A).drag.is_some() {
            ui.set_drag_payload(carried.get());
        }
        button(ui, B);
        if let Some(drop) = ui.drop_target(B).filter(|drop| drop.released) {
            sink.borrow_mut().push(drop.payload);
        }
    });
    rig.send(pointer_down(50.0, 20.0));
    rig.send(pointer_move(50.0, 60.0));
    rig.settle();
    // the release, and a second drag from A onto B, before a frame
    rig.send(pointer_up(50.0, 60.0));
    payload.set(43);
    rig.send(pointer_down(50.0, 20.0));
    rig.send(pointer_move(50.0, 60.0));
    rig.settle();
    assert_eq!(*drops.borrow(), [42]);
    rig.send(pointer_up(50.0, 60.0));
    rig.settle();
    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(*drops.borrow(), [42, 43], "in order, once each");
}

#[test]
fn text_input_follows_the_focused_node() {
    let mut rig = Rig::new(400.0, 300.0, 1.0, |ui: &mut Ui| {
        let r = ui.clickable(
            Id::new("field"),
            Role::TextField,
            "",
            &size(100.0, 20.0),
            |_, _| {},
        );
        if r.focused {
            ui.set_text_input(
                Id::new("field"),
                TextInput {
                    rect: ev_host::Rect {
                        x: 1.0,
                        y: 2.0,
                        width: 3.0,
                        height: 4.0,
                    },
                    text: "abc".into(),
                    selection: (1, 1),
                },
            );
        }
    });
    let current = |rig: &Rig| {
        rig.script
            .window(rig.window)
            .and_then(|w| w.text_input().cloned())
    };
    assert_eq!(current(&rig), None);
    rig.send(pointer_down(10.0, 10.0));
    rig.send(pointer_up(10.0, 10.0));
    rig.settle();
    assert_eq!(current(&rig).map(|t| t.text), Some("abc".to_string()));
    // a click elsewhere takes focus away: nobody publishes
    rig.send(pointer_down(300.0, 250.0));
    rig.send(pointer_up(300.0, 250.0));
    rig.settle();
    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(current(&rig), None);
}

#[test]
fn timers_wake_one_frame_at_the_earliest_time_asked() {
    let at: Rc<RefCell<Vec<Duration>>> = Rc::default();
    let nows: Rc<RefCell<Vec<Time>>> = Rc::default();
    let (ask, seen) = (at.clone(), nows.clone());
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        seen.borrow_mut().push(ui.now());
        for after in ask.borrow_mut().drain(..) {
            ui.request_frame_at(ui.now() + after);
        }
    });
    at.borrow_mut().push(Duration::from_millis(500));
    at.borrow_mut().push(Duration::from_millis(200));
    rig.send(Event::Visibility(true));
    rig.settle();
    let frames = rig.frames();
    // nothing spins while we wait
    rig.script.advance(Duration::from_millis(199));
    assert_eq!(rig.settle(), 0);
    // the earliest fires, drawing one frame
    rig.script.advance(Duration::from_millis(2));
    assert_eq!(rig.settle(), 1);
    assert_eq!(rig.frames(), frames + 1);
    let n = nows.borrow().len();
    // only the earliest request is kept: the later one asks again if it
    // still matters
    rig.script.advance(Duration::from_millis(400));
    assert_eq!(rig.settle(), 0);
    assert_eq!(nows.borrow().len(), n);
    assert_eq!(rig.script.host().timers().len(), 0);
}

#[test]
fn a_time_in_the_past_asks_for_a_frame_now() {
    let ask = Rc::new(Cell::new(false));
    let flag = ask.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        if flag.replace(false) {
            ui.request_frame_at(Time::from_nanos(0));
        }
    });
    ask.set(true);
    rig.send(Event::Visibility(true));
    assert_eq!(rig.settle(), 2);
}

#[test]
fn the_window_is_named_in_the_build() {
    let ids: Rc<RefCell<Vec<ev_host::WindowId>>> = Rc::default();
    let sink = ids.clone();
    let rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        sink.borrow_mut().push(ui.window());
    });
    assert_eq!(ids.borrow().last(), Some(&rig.window));
}

#[test]
fn a_nodes_cursor_is_set_on_pointer_moves_without_a_frame() {
    let mut rig = Rig::new(400.0, 300.0, 1.0, |ui: &mut Ui| {
        let text = size(100.0, 20.0).cursor(Cursor::IBeam);
        ui.clickable(Id::new("field"), Role::TextField, "", &text, |ui, _| {
            // a child inherits it
            ui.spacer(Sizing::Fixed(10.0), Sizing::Fixed(10.0));
        });
        ui.reserve(
            Id::new("plain"),
            Role::None,
            Sizing::Fixed(100.0),
            Sizing::Fixed(20.0),
        );
    });
    let cursor = |rig: &Rig| {
        rig.script
            .window(rig.window)
            .map(ev_host::ScriptWindow::cursor)
    };
    assert_eq!(cursor(&rig), Some(Cursor::Arrow));
    let frames = rig.frames();
    rig.send(pointer_move(50.0, 10.0));
    assert_eq!(cursor(&rig), Some(Cursor::IBeam), "set before any frame");
    assert_eq!(rig.frames(), frames);
    rig.settle();
    rig.send(pointer_move(50.0, 30.0));
    assert_eq!(cursor(&rig), Some(Cursor::Arrow));
    rig.settle();
    // a clickable node without one shows the pointing hand
    let mut hand = Rig::new(400.0, 300.0, 1.0, |ui: &mut Ui| {
        button(ui, A);
    });
    hand.send(pointer_move(50.0, 20.0));
    assert_eq!(
        hand.script
            .window(hand.window)
            .map(ev_host::ScriptWindow::cursor),
        Some(Cursor::PointingHand)
    );
}

#[test]
fn a_float_whose_anchor_is_gone_is_not_drawn_or_hit() {
    let present = Rc::new(Cell::new(true));
    let flag = present.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        if flag.get() {
            button(ui, A);
        }
        ui.floating(
            MENU,
            Anchor::below(Id::new("a")),
            &size(50.0, 50.0).fill(ev_draw::color::Paint::indexed(2)),
            |ui| {
                button(ui, ITEM);
            },
        );
    });
    let quads = |rig: &Rig| rig.driver().presenter().0.resolved().count();
    assert!(quads(&rig) > 0);
    present.set(false);
    rig.send(Event::Visibility(true));
    rig.settle();
    // not at the old place, not at (0, 0): nothing of the float is drawn, and it takes no input
    assert_eq!(quads(&rig), 0);
    rig.send(pointer_move(10.0, 10.0));
    rig.settle();
    assert!(
        rig.driver()
            .geometry()
            .hit(Point::new(10.0, 10.0))
            .is_none()
    );
}

#[test]
fn the_wheel_event_is_in_the_queue_consumed_by_a_scroll_container() {
    let consumed: Rc<RefCell<Vec<bool>>> = Rc::default();
    let sink = consumed.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        for e in ui.events() {
            if matches!(e.event, Event::Scroll(_)) {
                sink.borrow_mut().push(e.consumed());
            }
        }
        ui.scroll(
            Id::new("list"),
            &Style::column().size(Sizing::Fixed(100.0), Sizing::Fixed(50.0)),
            |ui| ui.spacer(Sizing::Fixed(10.0), Sizing::Fixed(500.0)),
        );
    });
    rig.send(scroll(10.0, 10.0, 0.0, -20.0));
    rig.settle();
    assert_eq!(*consumed.borrow(), [true]);
}

#[test]
fn an_app_without_a_command_override_accepts_quit() {
    use ev_host::Command;
    use ev_ui::App;

    struct Minimal;
    impl App for Minimal {
        fn build(&mut self, _: &mut Ui) {}
    }

    let mut rig = Rig::new(400.0, 300.0, 1.0, |_| {});
    rig.app().on_command = Some(Box::new(|cx, cmd| Minimal.command(cx, cmd.clone())));
    rig.script.command(Command::Reopen);
    assert!(!rig.script.host().quit_called);
    rig.script.command(Command::QuitRequested);
    assert!(rig.script.host().quit_called);
}

#[test]
fn scoped_paint_uses_current_layout_and_skips_fully_clipped_content() {
    use ev_draw::geom::Rect;

    let width = Rc::new(Cell::new(75.0));
    let next = Rc::clone(&width);
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui| {
        ui.container(A, &size(next.get(), 30.0).clip(), |ui| {
            for id in [B, C] {
                let child = ui.reserve(id, Role::None, Sizing::Fixed(100.0), Sizing::Fixed(20.0));
                assert_eq!(child.id(), Id::within(A, id));
            }
        });
    });
    width.set(50.0);
    rig.app().paint = Some(Box::new(|cx| {
        let id = Id::within(A, B);
        assert_eq!(cx.rect(id), Some(Rect::new(0.0, 0.0, 100.0, 20.0)));
        assert_eq!(cx.visible_rect(id), Some(Rect::new(0.0, 0.0, 50.0, 20.0)));
        assert_eq!(cx.visible_rect(Id::within(A, C)), None);
        assert_eq!(cx.visible_rect(B), None);
    }));
    rig.send(Event::Visibility(true));
    assert_eq!(rig.settle(), 1);
}
