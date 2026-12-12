//! Natural widths survive fitting and use the previous frame's scoped layout.

use std::cell::Cell;
use std::rc::Rc;

use crate::common::Rig;
use ev_host::Event;
use ev_ui::{Id, Sizing, Style, Ui};

#[test]
fn a_truncated_node_keeps_its_natural_width_within_its_explicit_limit() {
    const PARENT: Id = Id::new("parent");
    const CHILD: Id = Id::new("child");
    const TEXT: &str = "a deliberately long label that must be truncated";
    let width = Rc::new(Cell::new(60.0));
    let seen = Rc::new(Cell::new((None, None)));
    let (sized, log) = (width.clone(), seen.clone());
    let mut rig = Rig::new(400.0, 100.0, 1.0, move |ui: &mut Ui| {
        let parent = Style::row().size(Sizing::Fixed(sized.get()), Sizing::Fixed(24.0));
        let child = Style::row().size(Sizing::fit(0.0, 140.0), Sizing::FIT);
        ui.container(PARENT, &parent, |ui| {
            log.set((ui.intrinsic_width(CHILD), ui.rect(CHILD).map(|r| r.w)));
            ui.container(CHILD, &child, |ui| {
                let style = ui.theme().body;
                ui.label_truncated(Id::new("text"), TEXT, &style);
            });
        });
        assert!(
            ui.intrinsic_width(CHILD).is_none(),
            "the parent scope matters"
        );
    });
    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(seen.get(), (Some(140.0), Some(60.0)));
    let glyphs = rig
        .driver()
        .presenter()
        .0
        .resolved()
        .filter(|(i, _)| i.glyph_slot().is_some())
        .count();
    assert!(
        glyphs > 0 && glyphs < TEXT.chars().count(),
        "painted text is truncated"
    );
    width.set(240.0);
    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(
        seen.get(),
        (Some(140.0), Some(60.0)),
        "reads the frame on screen"
    );
    assert_eq!(rig.rect(Id::within(PARENT, CHILD)).expect("child").w, 140.0);
    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(seen.get(), (Some(140.0), Some(140.0)));
}
