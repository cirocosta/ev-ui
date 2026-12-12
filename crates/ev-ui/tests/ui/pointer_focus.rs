//! Pointer focus transfers happen before queued text targets are stamped.

use crate::common;
use common::events::{key_down, pointer_down, pointer_up, text_commit};
use common::field::style;
use common::{Rig, resolve};
use ev_draw::geom::Point;
use ev_host::{Event, Key};
use ev_ui::{Anchor, Id, Role, Sizing, Style, TextFieldState};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const CHOICE: Id = Id::new("choice");
const OWNER: Id = Id::new("owner");
const OTHER: Id = Id::new("other");

fn button() -> Style {
    Style::row().size(Sizing::Fixed(100.0), Sizing::Fixed(30.0))
}

#[test]
fn a_cached_choice_keeps_click_ownership_and_routes_same_batch_text_to_its_field() {
    let owner = Rc::new(RefCell::new(TextFieldState::new()));
    let other = Rc::new(RefCell::new(TextFieldState::new()));
    other.borrow_mut().set_text("previous draft");
    let clicks = Rc::new(Cell::new(0));
    let declarations = Rc::new(Cell::new(0));
    let (a, b, clicked, declared) = (
        owner.clone(),
        other.clone(),
        clicks.clone(),
        declarations.clone(),
    );
    let mut initial = true;
    let mut key = 0;
    let mut rig = Rig::new(300.0, 200.0, 1.0, move |ui| {
        let target = ui.scoped(OWNER);
        if ui.interacted_within(Id::new("cached")) {
            key += 1;
        }
        ui.cached(Id::new("cached"), key, |ui| {
            declared.set(declared.get() + 1);
            if ui
                .clickable(CHOICE, Role::Button, "Choice", &button(), |_, _| {})
                .clicked()
            {
                clicked.set(clicked.get() + 1);
            }
            ui.pointer_focus(CHOICE, target);
        });
        // the proxy may name a field declared after the choice.
        ui.text_field(OWNER, &mut a.borrow_mut(), "Owner", &style());
        ui.text_field(OTHER, &mut b.borrow_mut(), "Other", &style());
        if initial {
            ui.focus(OTHER);
            initial = false;
        }
    });
    let before = declarations.get();
    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(
        declarations.get(),
        before,
        "binding came from copied cold metadata"
    );
    let rect = rig.rect(CHOICE).expect("choice");
    rig.send(pointer_down(rect.x + 5.0, rect.y + 5.0));
    rig.send(pointer_up(rect.x + 5.0, rect.y + 5.0));
    rig.send(text_commit("native draft"));
    rig.settle();
    assert_eq!(owner.borrow().text(), "native draft");
    assert_eq!(other.borrow().text(), "previous draft");
    assert_eq!(
        clicks.get(),
        1,
        "focus transfer does not transfer the click"
    );
    for key in [Key::Tab, Key::Tab, Key::Enter] {
        rig.send(key_down(key));
        rig.settle();
    }
    assert_eq!(
        clicks.get(),
        2,
        "keyboard activation still belongs to the choice"
    );
}

#[test]
fn missing_and_nonfocusable_targets_leave_focus_on_the_choice() {
    for missing in [true, false] {
        let focus = Rc::new(Cell::new(None));
        let captured = focus.clone();
        let mut rig = Rig::new(300.0, 200.0, 1.0, move |ui| {
            ui.clickable(CHOICE, Role::Button, "Choice", &button(), |_, _| {});
            ui.pointer_focus(
                CHOICE,
                ui.scoped(if missing { Id::new("missing") } else { OWNER }),
            );
            let body = ui.theme().body;
            ui.label(OWNER, "Not focusable", &body, false);
            captured.set(ui.focused());
        });
        rig.send(pointer_down(5.0, 5.0));
        rig.send(pointer_up(5.0, 5.0));
        rig.settle();
        assert_eq!(focus.get(), resolve(rig.driver().geometry(), CHOICE));
    }
}

#[test]
fn a_proxy_cannot_move_pointer_focus_outside_the_active_modal() {
    let focus = Rc::new(Cell::new(None));
    let captured = focus.clone();
    let mut rig = Rig::new(300.0, 240.0, 1.0, move |ui| {
        ui.clickable(OWNER, Role::Button, "Outside", &button(), |_, _| {});
        let outside = ui.scoped(OWNER);
        ui.modal(
            Id::new("modal"),
            Anchor::Point(Point::new(0.0, 100.0)),
            &button(),
            |ui| {
                ui.clickable(CHOICE, Role::Button, "Choice", &button(), |_, _| {});
                ui.pointer_focus(CHOICE, outside);
            },
        );
        captured.set(ui.focused());
    });
    let rect = rig.rect(CHOICE).expect("modal choice");
    rig.send(pointer_down(rect.x + 5.0, rect.y + 5.0));
    rig.send(pointer_up(rect.x + 5.0, rect.y + 5.0));
    rig.settle();
    assert_eq!(focus.get(), resolve(rig.driver().geometry(), CHOICE));
}
