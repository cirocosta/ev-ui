//! `Ui::cached`: a subtree declared again only when its key changes.

use crate::common;

use std::cell::Cell;
use std::rc::Rc;

use common::events::{pointer_down, pointer_move, pointer_up, resized};
use common::{Rig, assert_rect};
use ev_draw::color::Paint;
use ev_host::Event;
use ev_ui::{Id, Role, Sizing, Style, Ui};

const PANEL: Id = Id::new("panel");
const BTN: Id = Id::new("btn");

fn size(w: f32, h: f32) -> Style {
    Style::row().size(Sizing::Fixed(w), Sizing::Fixed(h))
}

#[derive(Default)]
struct Shared {
    key: Cell<u64>,
    calls: Cell<u32>,
    above: Cell<f32>,
    count: Cell<u32>,
}

fn rig(shared: &Rc<Shared>) -> Rig {
    let s = shared.clone();
    Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        ui.spacer(Sizing::Fixed(10.0), Sizing::Fixed(s.above.get()));
        let (calls, counter) = (&s.calls, &s.count);
        ui.cached(Id::new("c"), s.key.get(), |ui| {
            calls.set(calls.get() + 1);
            ui.container(PANEL, &size(100.0, 50.0).fill(Paint::indexed(2)), |ui| {
                ui.clickable(BTN, Role::Button, "b", &size(40.0, 20.0), |ui, _| {
                    let count = ui.state::<u32>(Id::new("n"));
                    *count += 1;
                    counter.set(*count);
                });
            });
        });
    })
}

fn again(rig: &mut Rig) -> u64 {
    rig.send(Event::Visibility(true));
    rig.settle()
}

#[test]
fn the_closure_runs_only_when_the_key_changes() {
    let shared = Rc::new(Shared::default());
    let mut rig = rig(&shared);
    assert_eq!(shared.calls.get(), 1);
    assert_eq!(rig.stats().nodes_cached, 0);
    again(&mut rig);
    again(&mut rig);
    assert_eq!(shared.calls.get(), 1, "copied, not declared");
    assert_eq!(rig.stats().nodes_cached, 2, "the panel and its button");
    assert_eq!(rig.stats().layers_rebuilt, 0, "paint hashes carry over");
    shared.key.set(1);
    again(&mut rig);
    assert_eq!(shared.calls.get(), 2);
    again(&mut rig);
    assert_eq!(shared.calls.get(), 2);
}

#[test]
fn a_copied_subtree_moves_with_its_parents_layout() {
    let shared = Rc::new(Shared::default());
    let mut rig = rig(&shared);
    assert_rect(&rig, PANEL, [0.0, 0.0, 100.0, 50.0]);
    shared.above.set(30.0);
    again(&mut rig);
    assert_eq!(shared.calls.get(), 1, "still copied");
    assert_rect(&rig, PANEL, [0.0, 30.0, 100.0, 50.0]);
    assert_rect(&rig, BTN, [0.0, 30.0, 40.0, 20.0]);
    // and a new window size lays it out again, whatever the key
    rig.send(resized(300.0, 200.0, 1.0));
    rig.settle();
    assert_eq!(
        shared.calls.get(),
        2,
        "the window is part of the constraint"
    );
}

#[test]
fn interaction_works_on_copied_nodes() {
    let shared = Rc::new(Shared::default());
    let mut rig = rig(&shared);
    again(&mut rig);
    again(&mut rig);
    assert_eq!(shared.calls.get(), 1);
    rig.send(pointer_move(10.0, 10.0));
    rig.settle();
    let hover = ev_ui::Theme::dark(&ev_draw::text::FixedShaper).hover;
    let overlays = |rig: &Rig| {
        rig.driver()
            .presenter()
            .0
            .resolved()
            .filter(|(i, _)| i.fill_paint() == hover)
            .count()
    };
    assert_eq!(overlays(&rig), 1, "hover resolves by id on the copy");
    rig.send(pointer_down(10.0, 10.0));
    rig.send(pointer_up(10.0, 10.0));
    rig.settle();
    assert_eq!(shared.calls.get(), 1, "the owner did not invalidate it");
    // the response of a skipped closure is not observed, but focus is
    let geo = rig.driver().geometry();
    assert!(geo.get(Id::within(PANEL, BTN)).is_some());
}

#[test]
fn interacted_within_names_the_touched_subtree() {
    let touched = Rc::new(Cell::new(false));
    let seen = touched.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        seen.set(ui.interacted_within(Id::new("c")));
        ui.cached(Id::new("c"), 0, |ui| {
            ui.clickable(BTN, Role::Button, "b", &size(40.0, 20.0), |_, _| {});
        });
        ui.spacer(Sizing::Fixed(10.0), Sizing::Fixed(10.0));
    });
    again(&mut rig);
    assert!(!touched.get());
    rig.send(pointer_move(10.0, 10.0));
    rig.settle();
    assert!(touched.get(), "hover is inside");
    rig.send(pointer_move(200.0, 200.0));
    rig.settle();
    rig.send(Event::Visibility(true));
    rig.settle();
    assert!(!touched.get());
}

#[test]
fn retained_state_under_a_copied_subtree_stays_alive() {
    let shared = Rc::new(Shared::default());
    let mut rig = rig(&shared);
    // the state is read only when the closure runs; copied frames must
    // keep it for longer than the grace period
    for _ in 0..10 {
        again(&mut rig);
    }
    shared.key.set(1);
    again(&mut rig);
    assert_eq!(shared.calls.get(), 2);
    // the counter went on from 1: its state was kept through the copies
    assert_eq!(shared.count.get(), 2);
}
