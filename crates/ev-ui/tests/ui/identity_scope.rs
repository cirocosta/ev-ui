//! Resource identity survives moves without retaining former layout parents.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use ev_host::Event;
use ev_ui::{Id, Sizing, Style, TextFieldState, Ui};

use crate::common::{Rig, field::single_style};

const WORKBENCH: Id = Id::new("workbench");
const PANE: Id = Id::new("pane");
const RESOURCE: Id = Id::new("resource");
const INNER: Id = Id::new("inner");
const FIELD: Id = Id::new("field");
const LIST: Id = Id::new("list");
const ROW: Id = Id::new("row");
const AFTER: Id = Id::new("after");

struct Resources {
    moved: Cell<bool>,
    shown: Cell<bool>,
    retain: Cell<bool>,
    seed: [Cell<bool>; 2],
    fields: [RefCell<Weak<RefCell<TextFieldState>>>; 2],
}

impl Resources {
    fn new() -> Self {
        Self {
            moved: Cell::new(false),
            shown: Cell::new(true),
            retain: Cell::new(true),
            seed: [Cell::new(true), Cell::new(true)],
            fields: std::array::from_fn(|_| RefCell::new(Weak::new())),
        }
    }

    fn selection(&self, resource: usize) -> (String, (usize, usize)) {
        let field = self.fields[resource]
            .borrow()
            .upgrade()
            .expect("retained field");
        let field = field.borrow();
        (field.text().to_owned(), field.selection())
    }

    fn declare(&self, ui: &mut Ui, resource: usize) {
        ui.absolute_scope(RESOURCE.with(resource as u64), |ui| {
            ui.scope(INNER, |ui| {
                let field = ui.state::<Rc<RefCell<TextFieldState>>>(FIELD).clone();
                self.fields[resource].replace(Rc::downgrade(&field));
                if self.seed[resource].replace(false) {
                    field.borrow_mut().set_text("hello world");
                    field.borrow_mut().select(1 + resource, 4 + resource);
                    ui.set_scroll_offset(LIST, if resource == 0 { 40.0 } else { 60.0 });
                }
                ui.text_field(FIELD, &mut field.borrow_mut(), "", &single_style());
                ui.scroll(
                    LIST,
                    &Style::column().size(Sizing::GROW, Sizing::Fixed(100.0)),
                    |ui| {
                        for row in 0..10 {
                            ui.container(
                                ROW.with(row),
                                &Style::row().size(Sizing::GROW, Sizing::Fixed(30.0)),
                                |_| {},
                            );
                        }
                    },
                );
            });
        });
    }
}

fn id(resource: u64, local: Id) -> Id {
    Id::within(Id::within(RESOURCE.with(resource), INNER), local)
}

fn frame(rig: &mut Rig) {
    rig.send(Event::Visibility(true));
    rig.settle();
}

fn check_parent_and_scroll(rig: &Rig, resource: u64, pane: u64, offset: f32) {
    let geometry = rig.driver().geometry();
    let field = geometry.get(id(resource, FIELD)).expect("field node");
    let parent = geometry.node(field.parent().unwrap()).unwrap();
    assert_eq!(parent.id(), Id::within(WORKBENCH, PANE.with(pane)));
    let list = id(resource, LIST);
    let first = rig.rect(Id::within(list, ROW.with(0))).unwrap();
    assert_eq!(first.y, rig.rect(list).unwrap().y - offset);
    assert!(
        geometry.get(Id::within(parent.id(), AFTER)).is_some(),
        "enclosing namespace restored"
    );
}

#[test]
fn resources_move_hide_restore_and_release_under_real_layout_parents() {
    let resources = Rc::new(Resources::new());
    let state = resources.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        ui.container(WORKBENCH, &Style::row().grow(), |ui| {
            for pane in 0..2 {
                // retaining a pane must not retain a resource that left it.
                ui.retain_scope(PANE.with(pane));
                ui.container(
                    PANE.with(pane),
                    &Style::column()
                        .size(Sizing::Fixed(200.0), Sizing::GROW)
                        .clip(),
                    |ui| {
                        if state.shown.get() && pane == u64::from(state.moved.get()) {
                            state.declare(ui, 0);
                        }
                        if pane == 1 {
                            state.declare(ui, 1);
                        }
                        ui.container(AFTER, &Style::row(), |_| {});
                    },
                );
            }
        });
        ui.scope(Id::new("hidden-resources"), |ui| {
            if state.retain.get() {
                ui.retain_absolute_scope(RESOURCE.with(0));
            }
        });
    });
    let original = resources.fields[0].borrow().as_ptr();
    check_parent_and_scroll(&rig, 0, 0, 40.0);
    check_parent_and_scroll(&rig, 1, 1, 60.0);
    resources.moved.set(true);
    frame(&mut rig);
    check_parent_and_scroll(&rig, 0, 1, 40.0);
    assert_eq!(resources.fields[0].borrow().as_ptr(), original);
    assert_eq!(rig.stats().duplicate_ids, 0);
    assert_eq!(resources.selection(0), ("hello world".into(), (1, 4)));
    assert_eq!(resources.selection(1), ("hello world".into(), (2, 5)));

    resources.shown.set(false);
    for _ in 0..8 {
        frame(&mut rig);
    }
    assert!(rig.rect(id(0, FIELD)).is_none());
    assert_eq!(resources.selection(0), ("hello world".into(), (1, 4)));
    resources.moved.set(false);
    resources.shown.set(true);
    frame(&mut rig);
    check_parent_and_scroll(&rig, 0, 0, 40.0);
    assert_eq!(resources.fields[0].borrow().as_ptr(), original);
    assert_eq!(resources.selection(0), ("hello world".into(), (1, 4)));

    resources.shown.set(false);
    resources.retain.set(false);
    for _ in 0..4 {
        frame(&mut rig);
    }
    assert!(
        resources.fields[0].borrow().upgrade().is_none(),
        "closed resource released despite retained panes"
    );
    assert_eq!(resources.selection(1), ("hello world".into(), (2, 5)));
    resources.shown.set(true);
    frame(&mut rig);
    check_parent_and_scroll(&rig, 0, 0, 0.0);
    assert_eq!(resources.selection(0), (String::new(), (0, 0)));
}

#[test]
fn cached_resources_retain_custom_state_until_their_pane_is_removed() {
    for cache_outer in [false, true] {
        let key = Rc::new(Cell::new(0));
        let shown = Rc::new(Cell::new(true));
        let calls = Rc::new(Cell::new(0));
        let field = Rc::new(RefCell::new(Weak::<Cell<u64>>::new()));
        let (revision, visible, built, observed) =
            (key.clone(), shown.clone(), calls.clone(), field.clone());
        let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
            if !visible.get() {
                return;
            }
            let resource = |ui: &mut Ui| {
                let value = ui.state::<Rc<Cell<u64>>>(FIELD).clone();
                if built.get() == 0 {
                    value.set(41);
                }
                built.set(built.get() + 1);
                observed.replace(Rc::downgrade(&value));
                ui.container(Id::new("content"), &Style::row().grow(), |_| {});
            };
            if cache_outer {
                ui.cached(Id::new("cached-pane"), revision.get(), |ui| {
                    ui.container(PANE, &Style::column().grow(), |ui| {
                        ui.absolute_scope(RESOURCE, resource);
                    });
                });
            } else {
                ui.container(PANE, &Style::column().grow(), |ui| {
                    ui.absolute_scope(RESOURCE, |ui| {
                        ui.cached(Id::new("cached-content"), revision.get(), resource);
                    });
                });
            }
        });
        let original = field.borrow().clone();
        for _ in 0..8 {
            frame(&mut rig);
        }
        assert_eq!(calls.get(), 1, "cache should skip the resource closure");
        assert_eq!(
            original
                .upgrade()
                .expect("cached resource state retained")
                .get(),
            41
        );
        key.set(1);
        frame(&mut rig);
        assert_eq!(calls.get(), 2);
        assert!(
            Weak::ptr_eq(&original, &field.borrow()),
            "cache invalidation must reuse retained state"
        );
        assert_eq!(field.borrow().upgrade().unwrap().get(), 41);
        shown.set(false);
        for _ in 0..4 {
            frame(&mut rig);
        }
        assert!(
            original.upgrade().is_none(),
            "removed pane releases resource state"
        );
    }
}
