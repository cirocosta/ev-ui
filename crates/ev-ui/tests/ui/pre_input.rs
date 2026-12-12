//! Raw interception precedes toolkit side effects; scoped suppression
//! owns the old latched responses without swallowing lifecycle delivery.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::common::{self, pre_input::Rig};
use common::events::{
    key_char, key_down, middle_down, middle_up, pointer_down, pointer_left, pointer_move,
    pointer_up, right_down, right_up, scroll, text_commit,
};
use ev_draw::geom::Point;
use ev_host::{Event, Key, Modifiers, PointerKind};
use ev_ui::{Id, Response, Role, Sizing, Style, TextFieldState, Ui};

const BUTTON: Id = Id::new("button");
const LIST: Id = Id::new("list");
const FIELD: Id = Id::new("field");
const AFTER: Id = Id::new("after");

fn button(ui: &mut Ui, id: Id) -> Response {
    ui.clickable(
        id,
        Role::Button,
        "button",
        &Style::row().size(Sizing::Fixed(100.0), Sizing::Fixed(40.0)),
        |_, _| {},
    )
}

#[test]
fn browser_stop_can_handoff_before_the_next_key() {
    use common::events::key_down_with;

    const PAGE: Id = Id::new("native-page");
    let enabled = Rc::new(Cell::new(true));
    let page_input = Rc::clone(&enabled);
    let log = Rc::new(RefCell::new(Vec::new()));
    let observed = Rc::clone(&log);
    let mut rig = Rig::new(
        move |ui| {
            button(ui, BUTTON);
            ui.native_browser_viewport(
                PAGE,
                &Style::column().size(Sizing::Fixed(100.0), Sizing::Fixed(100.0)),
                page_input.get(),
            );
            button(ui, AFTER);
        },
        Box::new(move |cx, target, _| {
            let next = cx.tab_destination();
            observed.borrow_mut().push((target, next));
            if next == Some(PAGE) {
                cx.focus_presented(PAGE);
                cx.handled();
            }
        }),
    );
    let geometry = rig.script.handler().geometry();
    assert!(!geometry.get(PAGE).unwrap().interactive());
    assert_eq!(geometry.focus_step(PAGE, true), Some(AFTER));
    assert_eq!(geometry.focus_step(PAGE, false), Some(BUTTON));

    // no frame between these keys: the following key must see the handoff
    // in both directions, just like an ordinary toolkit Tab.
    rig.send(key_down(Key::Tab));
    rig.send(key_down(Key::Tab));
    rig.send(key_down(Key::Tab));
    rig.send(key_down_with(Key::Tab, Modifiers::SHIFT));
    rig.send(key_down_with(Key::Tab, Modifiers::SHIFT));
    assert_eq!(
        *log.borrow(),
        [
            (None, Some(BUTTON)),
            (Some(BUTTON), Some(PAGE)),
            (Some(PAGE), Some(AFTER)),
            (Some(AFTER), Some(PAGE)),
            (Some(PAGE), Some(BUTTON)),
        ]
    );

    enabled.set(false);
    rig.send(Event::Visibility(true));
    rig.settle();
    assert!(
        !rig.script
            .handler()
            .geometry()
            .get(PAGE)
            .unwrap()
            .focusable()
    );
    rig.send(key_down(Key::Tab));
    assert_eq!(log.borrow().last(), Some(&(Some(BUTTON), Some(AFTER))));
}

#[test]
fn an_opening_down_uses_its_raw_target_and_blocks_later_wheel_before_build() {
    let opened = Rc::new(Cell::new(false));
    let capture = Rc::clone(&opened);
    let seen = Rc::new(Cell::new(None));
    let target_seen = Rc::clone(&seen);
    let offset = Rc::new(Cell::new(0.0));
    let offset_seen = Rc::clone(&offset);
    let mut rig = Rig::new(
        move |ui| {
            button(ui, BUTTON);
            ui.scroll(
                LIST,
                &Style::column().size(Sizing::Fixed(100.0), Sizing::Fixed(100.0)),
                |ui| {
                    for _ in 0..10 {
                        ui.spacer(Sizing::GROW, Sizing::Fixed(30.0));
                    }
                },
            );
            offset_seen.set(ui.scroll_offset_of(LIST));
        },
        Box::new(move |cx, target, event| {
            if matches!(event, Event::Pointer(p) if p.kind == PointerKind::Down) {
                target_seen.set(target);
                capture.set(true);
                cx.request_frame();
            }
            if capture.get() {
                cx.handled();
            }
        }),
    );
    // no move precedes Down; a cache still says the pointer is nowhere
    rig.send(pointer_down(20.0, 20.0));
    rig.send(scroll(20.0, 80.0, 0.0, -60.0));
    assert!(opened.get(), "ownership is synchronous before any frame");
    assert_eq!(seen.get(), Some(BUTTON));
    rig.settle();
    assert_eq!(
        offset.get(),
        0.0,
        "the driver must not scroll under capture"
    );
    assert!(
        rig.app().events.is_empty(),
        "handled input is not redelivered"
    );
}

#[test]
fn handled_paste_keys_and_text_never_reach_clipboard_or_field() {
    let state = Rc::new(RefCell::new(TextFieldState::default()));
    let shown = Rc::clone(&state);
    let targets = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&targets);
    let mut rig = Rig::new(
        move |ui| {
            ui.text_field(
                FIELD,
                &mut shown.borrow_mut(),
                "",
                &common::field::single_style(),
            );
            ui.accept_pasted_image(FIELD);
            ui.focus(FIELD);
        },
        Box::new(move |cx, target, _| {
            log.borrow_mut().push(target);
            cx.handled();
        }),
    );
    rig.script.host_mut().clipboard_image = Some(vec![1, 2, 3]);
    rig.send(key_char('v', Modifiers::META));
    rig.send(key_down(Key::Tab));
    rig.send(text_commit("unseen"));
    assert_eq!(rig.script.host().clipboard_image_reads, 0);
    assert!(
        !rig.wants_frame(),
        "handled input requests no default frame"
    );
    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(state.borrow().text(), "");
    assert_eq!(*targets.borrow(), [Some(FIELD); 3]);
    assert!(rig.app().events.is_empty());
}

#[test]
fn focus_loss_notifies_early_but_still_cancels_press_and_delivers_once() {
    let early = Rc::new(Cell::new(0));
    let notified = Rc::clone(&early);
    let response = Rc::new(Cell::new(None));
    let seen = Rc::clone(&response);
    let mut rig = Rig::new(
        move |ui| seen.set(Some(button(ui, BUTTON))),
        Box::new(move |cx, _, event| {
            if matches!(event, Event::Focus(false)) {
                notified.set(notified.get() + 1);
                cx.handled();
            }
        }),
    );
    rig.send(pointer_down(20.0, 20.0));
    rig.settle();
    assert!(response.get().expect("response").pressed());
    rig.send(Event::Focus(false));
    assert_eq!(early.get(), 1, "focus loss is seen before a build");
    assert!(
        rig.app().events.is_empty(),
        "ordinary event is still queued"
    );
    rig.send(pointer_up(20.0, 20.0));
    rig.settle();
    let response = response.get().expect("response");
    assert!(!response.pressed() && !response.clicked());
    assert_eq!(
        rig.app()
            .events
            .iter()
            .filter(|e| matches!(e, Event::Focus(false)))
            .count(),
        1
    );
}

#[test]
fn handled_input_updates_passive_position_and_modifiers_without_waking() {
    let passive = Rc::new(Cell::new((None, Modifiers::NONE)));
    let seen = Rc::clone(&passive);
    let mut rig = Rig::new(
        move |ui| {
            seen.set((ui.input().pointer, ui.input().modifiers));
        },
        Box::new(|cx, _, _| cx.handled()),
    );
    let Event::Pointer(p) = pointer_move(160.0, 90.0) else {
        unreachable!()
    };
    rig.send(Event::Pointer(p.with_modifiers(Modifiers::SHIFT)));
    assert!(!rig.wants_frame());
    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(
        passive.get(),
        (Some(Point::new(160.0, 90.0)), Modifiers::SHIFT)
    );
    rig.send(key_char('x', Modifiers::CTRL));
    assert!(!rig.wants_frame());
    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(passive.get().1, Modifiers::CTRL);
    rig.send(pointer_left());
    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(passive.get().0, None);
}

#[test]
fn a_pass_through_hook_preserves_an_idle_press_on_nothing() {
    let calls = Rc::new(Cell::new(0));
    let seen = Rc::clone(&calls);
    let mut rig = Rig::new(|_| {}, Box::new(move |_, _, _| seen.set(seen.get() + 1)));
    rig.send(pointer_down(20.0, 20.0));
    rig.send(pointer_up(20.0, 20.0));
    assert_eq!(calls.get(), 2);
    assert!(!rig.wants_frame());
}

#[test]
fn scope_hides_latched_clicks_drag_focus_and_owns_events() {
    for kind in 0..4 {
        let suppressed = Rc::new(Cell::new(false));
        let suppress = Rc::clone(&suppressed);
        let seen = Rc::new(Cell::new(None));
        let record = Rc::clone(&seen);
        let mut rig = common::Rig::new(400.0, 300.0, 1.0, move |ui| {
            if suppress.get() {
                ui.without_input(|ui| {
                    record.set(Some(button(ui, BUTTON)));
                    assert!(ui.events().next().is_none());
                    assert_eq!(ui.input().keys.as_slice(), &[]);
                    assert_eq!((ui.pressed(), ui.focused()), (None, None));
                });
            } else {
                record.set(Some(button(ui, BUTTON)));
            }
            button(ui, AFTER);
        });
        match kind {
            0 => {
                rig.send(pointer_down(20.0, 20.0));
                rig.send(pointer_up(20.0, 20.0));
            }
            1 => {
                rig.send(right_down(20.0, 20.0));
                rig.send(right_up(20.0, 20.0));
            }
            2 => {
                rig.send(middle_down(20.0, 20.0));
                rig.send(middle_up(20.0, 20.0));
            }
            _ => {
                rig.send(pointer_down(20.0, 20.0));
                rig.send(pointer_move(60.0, 20.0));
            }
        }
        suppressed.set(true);
        rig.settle();
        let r = seen.get().expect("response");
        assert_eq!(r.id, BUTTON);
        assert!(r.rect.is_some());
        assert!(
            !r.clicked()
                && !r.secondary_clicked()
                && !r.middle_clicked()
                && !r.pressed()
                && !r.focused()
                && r.drag().is_none()
        );
        assert!(
            rig.app().events.is_empty(),
            "owned input is not redelivered"
        );
    }
}

#[test]
fn scope_blocks_text_field_pointer_edits_but_passes_lifecycle_and_focus_requests() {
    let state = Rc::new(RefCell::new(TextFieldState::new()));
    state.borrow_mut().set_text("hello");
    let field = Rc::clone(&state);
    let suppressed = Rc::new(Cell::new(false));
    let suppress = Rc::clone(&suppressed);
    let focus_seen = Rc::new(Cell::new(None));
    let focused = Rc::clone(&focus_seen);
    let mut rig = common::Rig::new(400.0, 300.0, 1.0, move |ui| {
        if suppress.get() {
            ui.without_input(|ui| {
                ui.text_field(
                    FIELD,
                    &mut field.borrow_mut(),
                    "",
                    &common::field::single_style(),
                );
                ui.focus(AFTER);
            });
        } else {
            ui.text_field(
                FIELD,
                &mut field.borrow_mut(),
                "",
                &common::field::single_style(),
            );
            ui.focus(FIELD);
        }
        button(ui, AFTER);
        focused.set(ui.focused());
    });
    let before = state.borrow().selection();
    rig.send(pointer_down(5.0, 10.0));
    rig.send(pointer_move(25.0, 10.0));
    rig.send(text_commit("bad"));
    rig.send(Event::Focus(false));
    suppressed.set(true);
    rig.settle();
    assert_eq!(state.borrow().text(), "hello");
    assert_eq!(state.borrow().selection(), before);
    assert_eq!(
        rig.app()
            .events
            .iter()
            .filter(|(_, e)| matches!(e, Event::Focus(false)))
            .count(),
        1
    );
    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(
        focus_seen.get(),
        Some(AFTER),
        "programmatic focus survives suppression"
    );
}

#[test]
fn lifecycle_and_close_still_run_with_an_input_owner() {
    let calls = Rc::new(Cell::new(0));
    let seen = Rc::clone(&calls);
    let mut rig = Rig::new(
        |_| {},
        Box::new(move |cx, _, _| {
            seen.set(seen.get() + 1);
            cx.handled();
        }),
    );
    rig.send(Event::Appearance(ev_host::Appearance::Dark));
    rig.send(Event::Focus(false));
    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(calls.get(), 1, "only focus loss notifies the input owner");
    assert_eq!(
        rig.app()
            .events
            .iter()
            .filter(|event| matches!(event, Event::Appearance(_)))
            .count(),
        1
    );
    assert_eq!(
        rig.app()
            .events
            .iter()
            .filter(|event| matches!(event, Event::Focus(false)))
            .count(),
        1
    );
    rig.send(Event::CloseRequested);
    assert!(rig.script.host().quit_called);
    assert!(rig.script.window(rig.window).is_none());
    assert!(matches!(
        rig.app().events.last(),
        Some(Event::CloseRequested)
    ));
    assert_eq!(calls.get(), 1);
}
