//! Layout guides: off, the frame draws what it always drew; on, the same
//! frame has the guides' instances on top, each level its own.

use crate::common;

use std::cell::Cell;
use std::rc::Rc;

use common::Rig;
use common::events::resized;
use ev_draw::color::Rgba;
use ev_draw::frame::Slot;
use ev_draw::instance::Instance;
use ev_draw::text::{FontId, TextStyle};
use ev_ui::{Edges, Guides, Id, Sizing, Style, Ui};

fn rig() -> (Rig, Rc<Cell<Option<Guides>>>) {
    let guides = Rc::new(Cell::new(None));
    let seen = guides.clone();
    let rig = Rig::new(200.0, 100.0, 1.0, move |ui: &mut Ui| {
        ui.set_guides(seen.get());
        let outer = Style::column()
            .size(Sizing::Fixed(120.0), Sizing::Fixed(60.0))
            .padding(Edges {
                left: 8.0,
                top: 4.0,
                right: 8.0,
                bottom: 4.0,
            })
            .gap(6.0)
            .fill(Rgba::new(255, 255, 255, 255));
        ui.container(Id::new("outer"), &outer, |ui| {
            let text = TextStyle {
                font: FontId(0),
                size: 10.0,
                line_height: 12.0,
                paint: ev_draw::color::Paint::indexed(3),
                underline: false,
                strike: false,
                background: None,
            };
            ui.label(Id::new("t"), "hello", &text, false);
            ui.container(
                Id::new("inner"),
                &Style::row().size(Sizing::Fixed(10.0), Sizing::Fixed(10.0)),
                |_| {},
            );
        });
    });
    (rig, guides)
}

fn drawn(rig: &Rig) -> Vec<(Instance, Slot)> {
    rig.driver().presenter().0.resolved().collect()
}

fn set(
    rig: &mut Rig,
    guides: &Cell<Option<Guides>>,
    value: Option<Guides>,
) -> Vec<(Instance, Slot)> {
    guides.set(value);
    rig.send(resized(200.0, 100.0, 1.0));
    rig.settle();
    drawn(rig)
}

#[test]
fn off_draws_what_it_drew_and_on_adds_instances() {
    let (mut rig, guides) = rig();
    let before = drawn(&rig);
    let off = set(&mut rig, &guides, None);
    assert_eq!(before, off, "an idle frame draws the same without guides");

    let all = set(&mut rig, &guides, Some(Guides::ALL));
    assert!(all.len() > off.len() + 20, "{} vs {}", all.len(), off.len());
    // the first instances are the frame's own, unchanged
    assert_eq!(all[..off.len()], off[..]);

    let again = set(&mut rig, &guides, None);
    assert_eq!(again, off, "turning them off restores the frame");

    // each level paints its own, and only its own
    let mut count = |level| set(&mut rig, &guides, Some(level)).len() - off.len();
    let (boxes, padding, gaps, baselines, grid) = (
        count(Guides::BOXES),
        count(Guides::PADDING),
        count(Guides::GAPS),
        count(Guides::BASELINES),
        count(Guides::GRID),
    );
    // outer and inner: four edges each (the root too: three boxes)
    assert!(boxes >= 8, "boxes {boxes}");
    // four padding strips on the outer box
    assert_eq!(padding, 4);
    // one gap between the text and the inner box
    assert_eq!(gaps, 1);
    assert_eq!(baselines, 1);
    // two strips, ticks, and digits
    assert!(grid > 40, "grid {grid}");
    assert_eq!(
        all.len() - off.len(),
        boxes + padding + gaps + baselines + grid
    );
}
