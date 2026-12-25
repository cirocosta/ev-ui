//! Logical pages in floats that go by other pages.

use std::sync::Arc;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::geom::{Point, Rect};
use ev_draw::render::NullRenderer;
use ev_draw::text::FixedShaper;
use ev_host::{Event, Script, WindowId, WindowOptions};
use ev_ui::{
    Anchor, App, Driver, Id, LogicalFlow, LogicalLayoutCx, NullPresenter, Role, Sizing, Style,
    Theme, Ui,
};

use crate::common::events;
use crate::logical_flow_support::{FIRST, SECOND};

/// A page in a float that is declared before the page it is anchored in,
/// and `more` floats of their own with a page each.
struct Layered {
    early: LogicalFlow,
    later: LogicalFlow,
    more: Vec<LogicalFlow>,
    height: f32,
    shown: bool,
}

const LAYER: Id = Id::new("early-layer");
const EARLY: Id = Id::new("early-page");
const LATER: Id = Id::new("later-page");
const ANCHOR: Id = Id::new("later-anchor");

impl App for Layered {
    fn build(&mut self, ui: &mut Ui) {
        let small = Style::column().size(Sizing::Fixed(80.0), Sizing::Fixed(80.0));
        let page = Style::column().grow();
        for (i, flow) in self.more.iter_mut().enumerate() {
            let at = Anchor::Point(Point::new(0.0, 0.0));
            ui.floating(LAYER.with(i as u64), at, &small, |ui| {
                ui.logical_flow(EARLY, flow, &page, |ui| {
                    ui.virtual_span(FIRST, 200.0, Role::List);
                });
            });
        }
        let anchor = Anchor::below(Id::within(LATER, ANCHOR));
        ui.floating(LAYER, anchor, &small, |ui| {
            ui.logical_flow(EARLY, &mut self.early, &page, |ui| {
                ui.virtual_span(FIRST, 200.0, Role::List);
            });
        });
        ui.logical_flow(LATER, &mut self.later, &page, |ui| {
            if self.shown {
                let size = Style::column().size(Sizing::GROW, Sizing::Fixed(self.height));
                ui.flow_block(ANCHOR, &size, |_| {});
            }
            ui.virtual_span(SECOND, 200.0, Role::List);
        });
    }

    fn logical_layout(&mut self, cx: &mut LogicalLayoutCx) {
        if cx.id() == Id::within(LAYER, EARLY) {
            cx.resolve(&mut self.early, None);
        } else if cx.id() == LATER {
            cx.resolve(&mut self.later, None);
        } else {
            let i =
                (0..self.more.len()).find(|&i| cx.id() == Id::within(LAYER.with(i as u64), EARLY));
            cx.resolve(&mut self.more[i.expect("a page")], None);
        }
    }
}

type LayeredScript = Script<Driver<Layered, NullPresenter>>;

fn layered(more: usize) -> (LayeredScript, WindowId) {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 14);
    let atlas = Atlas::default();
    let renderer = NullRenderer::new(arena.clone(), heap, atlas.clone());
    let shaper = Arc::new(FixedShaper);
    let app = Layered {
        early: LogicalFlow::new(&[FIRST]),
        later: LogicalFlow::new(&[ANCHOR, SECOND]),
        more: (0..more).map(|_| LogicalFlow::new(&[FIRST])).collect(),
        height: 30.0,
        shown: true,
    };
    let options = WindowOptions {
        size: (320.0, 240.0),
        ..WindowOptions::default()
    };
    let theme = Theme::dark(&*shaper);
    let presenter = NullPresenter(renderer);
    let driver = Driver::new(app, presenter, shaper, atlas, arena, options, theme);
    let mut script = Script::new(driver);
    let window = script.windows()[0];
    script.send(window, events::resized(320.0, 240.0, 2.0));
    (script, window)
}

#[test]
fn a_page_whose_layer_follows_a_later_page_never_leaves_its_contents_behind() {
    let (mut script, window) = layered(0);
    let page = Id::within(LAYER, EARLY);
    let settle = |script: &mut LayeredScript, top: Option<f32>| {
        let mut frames = 0;
        while script.frame(window) {
            frames += 1;
            assert!(frames < 10, "the window never goes idle");
            let geometry = script.handler().geometry();
            let shown = |id| {
                let node = geometry.get(id).expect("a node");
                node.rect().intersect(node.clip())
            };
            assert_eq!(
                shown(page),
                shown(Id::within(page, FIRST)),
                "frame {frames}"
            );
        }
        let geometry = script.handler().geometry();
        let node = geometry.get(page).expect("the page");
        let want = top.map_or(Rect::default(), |y| Rect::new(0.0, y, 80.0, 80.0));
        assert_eq!(node.rect().intersect(node.clip()), want);
        frames
    };
    // no frame has the anchor yet, so the page shows in the second
    assert_eq!(settle(&mut script, Some(30.0)), 2);
    script.handler_mut().app_mut().height = 50.0;
    script.send(window, Event::Visibility(true));
    assert_eq!(settle(&mut script, Some(50.0)), 2);
    script.send(window, Event::Visibility(true));
    assert_eq!(settle(&mut script, Some(50.0)), 1, "nothing moved");
    script.handler_mut().app_mut().shown = false;
    script.send(window, Event::Visibility(true));
    assert_eq!(settle(&mut script, None), 1, "the anchor is gone at once");
}

#[cfg(feature = "probe")]
#[test]
fn a_float_with_a_page_is_placed_once_however_many_there_are() {
    let (mut script, window) = layered(40);
    while script.frame(window) {}
    script.send(window, Event::Visibility(true));
    assert!(script.frame(window));
    for i in 0..40 {
        let layer = LAYER.with(i);
        assert_eq!(
            script.handler().position_children_calls(layer),
            Some(1),
            "layer {i}"
        );
    }
}
