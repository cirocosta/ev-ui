//! `Ui::cached`: a subtree declared again only when its key changes.

use crate::common;

use std::cell::Cell;
use std::rc::Rc;

use common::events::{pointer_down, pointer_move, pointer_up, resized};
use common::{Rig, assert_rect};
use ev_draw::color::Paint;
use ev_draw::geom::Point;
use ev_host::Event;
use ev_ui::{Anchor, Id, Role, Sizing, Style, Ui};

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
fn aligned_copies_remap_styles_when_earlier_styles_change() {
    let width = Rc::new(Cell::new(60.0));
    let prefix = width.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        ui.container(Id::new("first"), &size(60.0, 5.0), |_| {});
        ui.container(Id::new("second"), &size(prefix.get(), 5.0), |_| {});
        ui.cached(Id::new("rows"), 0, |ui| {
            ui.container(PANEL, &size(80.0, 20.0), |_| {});
            ui.container(BTN, &size(90.0, 25.0), |_| {});
        });
    });

    // warm both id tables. only the number of distinct styles before the
    // range changes, so a bulk copy still needs to translate style indices.
    for w in [60.0, 75.0, 60.0, 75.0] {
        width.set(w);
        again(&mut rig);
        assert_eq!(rig.stats().nodes_cached, 2);
        assert_rect(&rig, PANEL, [0.0, 10.0, 80.0, 20.0]);
        assert_rect(&rig, BTN, [0.0, 30.0, 90.0, 25.0]);
    }
}

#[test]
fn a_spacer_can_take_the_place_of_one_in_a_copied_subtree() {
    let above = Rc::new(Cell::new(0_u8));
    let count = above.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        let spacer = |ui: &mut Ui| ui.spacer(Sizing::Fixed(10.0), Sizing::Fixed(5.0));
        for _ in 0..count.get() {
            spacer(ui);
        }
        ui.cached(Id::new("outer"), 0, |ui| {
            spacer(ui);
            ui.cached(Id::new("inner"), 0, spacer);
            spacer(ui);
        });
        spacer(ui);
        ui.container(PANEL, &size(100.0, 50.0), |_| {});
    });
    // every count puts spacers where the copied ones were declared
    for n in [0, 1, 2, 3, 4, 2, 0] {
        above.set(n);
        again(&mut rig);
        assert_eq!(rig.stats().nodes_cached, 3);
        assert_eq!(rig.stats().duplicate_ids, 0);
        assert_rect(&rig, PANEL, [0.0, 5.0 * (f32::from(n) + 4.0), 100.0, 50.0]);
    }
}

#[test]
fn a_spacer_in_a_hidden_variant_can_take_the_place_of_one_in_a_copied_subtree() {
    // ranges of one id and key are variants when only one is visible or
    // only one is in a float
    for float in [false, true] {
        let both = Rc::new(Cell::new(false));
        let show = both.clone();
        let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
            let range = |ui: &mut Ui| {
                ui.absolute_scope(Id::new("shared"), |ui| {
                    ui.cached(Id::new("range"), 0, |ui| {
                        ui.spacer(Sizing::Fixed(10.0), Sizing::Fixed(5.0));
                    });
                });
            };
            if float && !show.get() {
                // the float takes a place of its own. fill it before, or the
                // spacers would differ by that alone.
                ui.spacer(Sizing::Fixed(10.0), Sizing::Fixed(5.0));
            }
            if show.get() && float {
                let at = Anchor::Point(Point::new(0.0, 0.0));
                ui.floating(Id::new("float"), at, &size(20.0, 20.0), range);
            } else if show.get() {
                ui.with_presentation_visible(false, range);
            }
            range(ui);
        });
        both.set(true);
        again(&mut rig);
        assert_eq!(rig.stats().duplicate_ids, 0, "in a float: {float}");
    }
}

#[test]
fn a_spacer_in_a_new_revision_can_take_the_place_of_one_in_a_copied_subtree() {
    let both = Rc::new(Cell::new(false));
    let show = both.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        let spacer = |ui: &mut Ui| ui.spacer(Sizing::Fixed(10.0), Sizing::Fixed(5.0));
        if show.get() {
            ui.cached(Id::new("range"), 1, spacer);
        }
        ui.cached(Id::new("range"), 0, spacer);
    });
    both.set(true);
    again(&mut rig);
    assert_eq!(rig.stats().duplicate_ids, 0);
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

#[test]
fn state_read_outside_the_nodes_of_a_copied_range_stays_alive() {
    const OPEN: Id = Id::new("open");
    let key = Rc::new(Cell::new(0));
    let seen = Rc::new(Cell::new([0; 3]));
    let (revision, out) = (key.clone(), seen.clone());
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        ui.cached(Id::new("range"), revision.get(), |ui| {
            // beside the node, under its id, and in a plain scope
            let mut counts = [0; 3];
            let mut count = |ui: &mut Ui, at: usize, id| {
                let n = ui.state::<u32>(id);
                *n += 1;
                counts[at] = *n;
            };
            count(ui, 0, OPEN);
            count(ui, 1, PANEL);
            ui.scope(Id::new("row"), |ui| count(ui, 2, OPEN));
            ui.container(PANEL, &size(30.0, 20.0), |_| {});
            out.set(counts);
        });
    });
    assert_eq!(seen.get(), [1; 3]);
    for _ in 0..10 {
        again(&mut rig);
        assert_eq!(rig.stats().nodes_cached, 1);
    }
    key.set(1);
    again(&mut rig);
    assert_eq!(seen.get(), [2; 3], "the copies kept the state");
}

#[test]
fn a_copied_range_keeps_only_the_values_its_closure_read() {
    const VALUE: Id = Id::new("value");
    // the third frame builds the range again and reads the others
    let phase = Rc::new(Cell::new(0));
    let seen = Rc::new(Cell::new([0; 3]));
    let (now, out) = (phase.clone(), seen.clone());
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        let phase = now.get();
        let mut counts = [0; 3];
        if phase != 1 {
            // another type with the id, and what lives in a scope of the id
            let mut count = |ui: &mut Ui, at: usize| {
                let n = ui.state::<u64>(VALUE);
                *n += 1;
                counts[at] = *n;
            };
            count(ui, 0);
            ui.scope(VALUE, |ui| count(ui, 1));
        }
        let key = u64::from(phase == 2);
        ui.cached(Id::new("range"), key, |ui| {
            let n = ui.state::<u32>(VALUE);
            *n += 1;
            counts[2] = u64::from(*n);
            ui.container(PANEL, &size(30.0, 20.0), |_| {});
        });
        out.set(counts);
    });
    phase.set(1);
    for _ in 0..7 {
        again(&mut rig);
        assert_eq!(rig.stats().nodes_cached, 1);
    }
    phase.set(2);
    again(&mut rig);
    assert_eq!(seen.get(), [1, 1, 2]);
}

#[test]
fn each_of_two_ranges_keeps_the_value_both_read() {
    const VALUE: Id = Id::new("value");
    let phase = Rc::new(Cell::new(0));
    let seen = Rc::new(Cell::new(0));
    let (now, out) = (phase.clone(), seen.clone());
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        let read = |ui: &mut Ui| {
            let n = ui.state::<u32>(VALUE);
            *n += 1;
            out.set(*n);
            ui.spacer(Sizing::Fixed(10.0), Sizing::Fixed(5.0));
        };
        if now.get() == 0 {
            ui.cached(Id::new("first"), 0, read);
        }
        ui.cached(Id::new("second"), u64::from(now.get() == 2), read);
    });
    phase.set(1);
    for _ in 0..7 {
        again(&mut rig);
    }
    assert_eq!(seen.get(), 2, "the second range is a copy");
    phase.set(2);
    again(&mut rig);
    assert_eq!(seen.get(), 3);
}

#[test]
fn a_moved_copy_keeps_state_under_its_last_root() {
    let mode = Rc::new(Cell::new((true, 0)));
    let now = mode.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        ui.set_state_grace(1);
        let (prefix, revision) = now.get();
        if prefix {
            ui.container(Id::new("prefix"), &size(10.0, 10.0), |_| {});
        }
        ui.cached(Id::new("range"), revision, |ui| {
            ui.container(Id::new("first"), &size(40.0, 20.0), |ui| {
                ui.spacer(Sizing::Fixed(5.0), Sizing::Fixed(5.0));
            });
            ui.container(PANEL, &size(40.0, 20.0), |ui| {
                let count = ui.state::<u64>(BTN);
                assert_eq!(*count, revision);
                *count += 1;
            });
        });
    });

    // the source's last root is exactly at the new exclusive end.
    mode.set((false, 0));
    again(&mut rig);
    assert_eq!(rig.stats().nodes_cached, 3);
    mode.set((false, 1));
    again(&mut rig);
    assert_eq!(rig.stats().nodes_cached, 0);
}

#[test]
fn an_inner_copy_keeps_its_claims_for_later_outer_copies() {
    const TAB: Id = Id::new("hidden");
    const VALUE: Id = Id::new("value");
    let mode = Rc::new(Cell::new((0, 0, true)));
    let now = mode.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        let (outer, inner, refresh) = now.get();
        if refresh {
            *ui.state::<u32>(VALUE) = 7;
            ui.scope(TAB, |ui| *ui.state::<u32>(VALUE) = 8);
        }
        ui.cached(Id::new("outer"), outer, |ui| {
            ui.cached(Id::new("inner"), inner, |ui| {
                assert_eq!(*ui.state::<u32>(VALUE), 7, "explicit value");
                ui.retain_scope(TAB);
                if !refresh {
                    ui.scope(TAB, |ui| {
                        assert_eq!(*ui.state::<u32>(VALUE), 8, "hidden value");
                    });
                }
                ui.container(PANEL, &size(30.0, 20.0), |_| {});
            });
        });
    });

    // rebuild the outer range while every entry is already current.
    mode.set((1, 0, true));
    again(&mut rig);
    assert_eq!(rig.stats().nodes_cached, 1);
    // only the outer copy now keeps the claims past the grace period.
    mode.set((1, 0, false));
    for _ in 0..5 {
        again(&mut rig);
        assert_eq!(rig.stats().nodes_cached, 1);
    }
    mode.set((2, 1, false));
    again(&mut rig);
    assert_eq!(rig.stats().nodes_cached, 0);
}

#[test]
fn a_copied_range_goes_on_retaining_its_hidden_scopes() {
    const TAB: Id = Id::new("tab");
    const RESOURCE: Id = Id::new("resource");
    let tick = Rc::new(Cell::new(0));
    let seen = Rc::new(Cell::new((0, 0)));
    let (now, out) = (tick.clone(), seen.clone());
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        let hidden = now.get() == 1;
        ui.cached(Id::new("range"), now.get(), |ui| {
            ui.container(PANEL, &size(30.0, 20.0), |_| {});
            if hidden {
                ui.retain_scope(TAB);
                ui.retain_absolute_scope(RESOURCE);
                return;
            }
            let count = |ui: &mut Ui| {
                let n = ui.state::<u32>(BTN);
                *n += 1;
                *n
            };
            let (mut tab, mut resource) = (0, 0);
            ui.scope(TAB, |ui| tab = count(ui));
            ui.absolute_scope(RESOURCE, |ui| resource = count(ui));
            out.set((tab, resource));
        });
    });
    assert_eq!(seen.get(), (1, 1));
    tick.set(1);
    for _ in 0..10 {
        again(&mut rig);
    }
    assert_eq!(rig.stats().nodes_cached, 1);
    tick.set(2);
    again(&mut rig);
    assert_eq!(seen.get(), (2, 2), "the copies kept the hidden state");
}

#[test]
#[cfg_attr(debug_assertions, should_panic(expected = "duplicate id"))]
fn a_moved_duplicate_cannot_take_a_later_copied_id() {
    let moved = Rc::new(Cell::new(false));
    let changed = moved.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        let first = if changed.get() { BTN } else { PANEL };
        ui.container(first, &size(40.0, 10.0), |_| {});
        ui.cached(Id::new("pair"), 0, |ui| {
            ui.container(BTN, &size(40.0, 20.0), |_| {});
            ui.container(BTN.with(1), &size(40.0, 30.0), |_| {});
        });
    });
    again(&mut rig);
    moved.set(true);
    again(&mut rig);

    // release builds repair the copied duplicate after inserting the pair.
    assert_eq!(rig.stats().nodes_cached, 2);
    assert_eq!(rig.stats().duplicate_ids, 1);
    for (id, height) in [(BTN, 10.0), (BTN.with(2), 20.0), (BTN.with(1), 30.0)] {
        assert!((rig.rect(id).unwrap().h - height).abs() < f32::EPSILON);
    }
}

#[test]
#[cfg_attr(debug_assertions, should_panic(expected = "duplicate id"))]
fn a_repaired_copy_retains_state_under_its_original_root() {
    let mode = Rc::new(Cell::new((false, 0)));
    let now = mode.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        ui.set_state_grace(1);
        let (collide, revision) = now.get();
        if collide {
            ui.container(PANEL, &size(40.0, 10.0), |_| {});
        }
        ui.cached(Id::new("range"), revision, |ui| {
            ui.container(PANEL, &size(40.0, 20.0), |ui| {
                let count = ui.state::<u64>(BTN);
                assert_eq!(*count, revision);
                *count += 1;
            });
        });
    });
    mode.set((true, 0));
    again(&mut rig);
    assert_eq!(rig.stats().nodes_cached, 1);
    assert_eq!(rig.stats().duplicate_ids, 1);

    mode.set((false, 1));
    again(&mut rig);
    assert_eq!(rig.stats().nodes_cached, 0);
}

#[test]
fn duplicate_range_ids_keep_the_first_matching_record_and_first_interaction_target() {
    const SCOPE: Id = Id::new("scope");
    const CACHE: Id = Id::new("cache");
    let touched = Rc::new(Cell::new(false));
    let seen = touched.clone();
    let mut first = true;
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        let declare = |ui: &mut Ui, key, name: &str| {
            ui.cached(CACHE, key, |ui| {
                assert!(first, "unexpected rebuild of {name}");
                ui.clickable(
                    Id::new(name),
                    Role::Button,
                    name,
                    &size(40.0, 20.0),
                    |_, _| {},
                );
            });
        };
        ui.scope(SCOPE, |ui| {
            seen.set(ui.interacted_within(CACHE));
            declare(ui, 0, "first");
            declare(ui, 1, "second");
            if first {
                declare(ui, 1, "later duplicate");
            }
            ui.with_presentation_visible(false, |ui| declare(ui, 1, "hidden"));
        });
        ui.floating(
            SCOPE,
            ev_ui::Anchor::Point(ev_draw::geom::Point::new(200.0, 0.0)),
            &size(40.0, 20.0),
            |ui| declare(ui, 1, "floating"),
        );
        first = false;
    });
    rig.send(pointer_move(10.0, 30.0));
    rig.settle();
    assert!(!touched.get(), "only the second range is hovered");
    assert_eq!(rig.stats().nodes_cached, 4);
    for name in ["first", "second", "hidden", "floating"] {
        assert!(
            rig.rect(Id::within(SCOPE, Id::new(name))).is_some(),
            "{name}"
        );
    }
    assert!(
        rig.rect(Id::within(SCOPE, Id::new("later duplicate")))
            .is_none()
    );
    rig.send(pointer_move(10.0, 10.0));
    rig.settle();
    assert!(touched.get());
}

#[test]
fn copying_an_outer_range_does_not_redeclare_its_inner_record() {
    let key = Rc::new(Cell::new(0));
    let revision = key.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        ui.cached(Id::new("outer"), revision.get(), |ui| {
            ui.cached(Id::new("inner"), 0, |ui| {
                ui.container(PANEL, &size(30.0, 20.0), |_| {});
            });
            ui.container(BTN, &size(30.0, 20.0), |_| {});
        });
    });
    key.set(1);
    again(&mut rig);
    assert_eq!(rig.stats().nodes_cached, 1, "the inner range still matches");
    again(&mut rig);
    assert_eq!(rig.stats().nodes_cached, 2, "the outer range matches");
    key.set(2);
    again(&mut rig);
    assert_eq!(
        rig.stats().nodes_cached,
        0,
        "only the outer record remained"
    );
}
