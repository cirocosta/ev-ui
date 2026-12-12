//! A list or menu item that has the keyboard shows a fill, never a ring,
//! when the theme rings keyboard focus only; a pointer press clears it.

use crate::common;

use common::Rig;
use common::events::{key_down, key_up, pointer_down, pointer_move, pointer_up};
use ev_draw::frame::Slot;
use ev_draw::instance::Instance;
use ev_host::Key;
use ev_ui::{FocusRing, Id, Role, Sizing, Style, Ui};

fn drawn(rig: &Rig) -> Vec<(Instance, Slot)> {
    rig.driver().presenter().0.resolved().collect()
}

fn rig(role: Role) -> Rig {
    let mut rig = Rig::new(300.0, 200.0, 1.0, move |ui: &mut Ui| {
        let row = Style::row()
            .size(Sizing::Fixed(100.0), Sizing::Fixed(30.0))
            .radius(6.0);
        ui.clickable(Id::new("row"), role, "row", &row, |_, _| {});
    });
    let mut theme = rig.driver().theme().clone();
    theme.focus_ring = FocusRing::Keyboard;
    rig.driver_mut().set_theme(theme);
    rig.settle();
    rig
}

fn rings(rig: &Rig) -> usize {
    drawn(rig)
        .iter()
        .filter(|(i, _)| i.glyph_slot().is_none() && i.border_width() > 0.0)
        .count()
}

fn row_fills(rig: &Rig) -> usize {
    let paint = rig.driver().theme().row_focus;
    drawn(rig)
        .iter()
        .filter(|(i, _)| i.glyph_slot().is_none() && i.fill_paint() == paint)
        .count()
}

#[test]
fn a_menu_item_with_the_keyboard_is_filled_and_not_ringed() {
    for role in [Role::MenuItem, Role::ListItem] {
        let mut rig = rig(role);
        assert_eq!((row_fills(&rig), rings(&rig)), (0, 0), "{role:?} at rest");
        rig.send(key_down(Key::Tab));
        rig.send(key_up(Key::Tab));
        rig.settle();
        assert_eq!(row_fills(&rig), 1, "{role:?} has a fill");
        assert_eq!(rings(&rig), 0, "{role:?} has no ring");
        // a press of the pointer lets the keyboard go
        rig.send(pointer_move(250.0, 150.0));
        rig.send(pointer_down(250.0, 150.0));
        rig.send(pointer_up(250.0, 150.0));
        rig.settle();
        assert_eq!(row_fills(&rig), 0, "{role:?} after a click");
    }
}

#[test]
fn a_button_still_has_its_ring_and_no_row_fill() {
    let mut rig = rig(Role::Button);
    rig.send(key_down(Key::Tab));
    rig.send(key_up(Key::Tab));
    rig.settle();
    assert_eq!((row_fills(&rig), rings(&rig)), (0, 1));
}
