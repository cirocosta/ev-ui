#![allow(dead_code)]

//! Static logical-page proof: fixed spans, bounded real chrome, explicit frames.
//! No asynchronous work, wall-clock waits or implicit settling is involved.

use std::sync::Arc;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::geom::Rect;
use ev_draw::render::NullRenderer;
use ev_draw::text::FixedShaper;
use ev_host::{Event, Script, WindowId, WindowOptions};
use ev_ui::{
    Anchor, App, Driver, EventCx, FlowAnchor, Id, LogicalFlow, LogicalLayoutCx, NullPresenter,
    PaintCx, Role, Sizing, SpanViewport, Style, TextFieldState, Theme, Ui,
};

use crate::common::{events, field};

pub(crate) const PAGE: Id = Id::new("page");
pub(crate) const BEFORE: Id = Id::new("before");
pub(crate) const FIRST: Id = Id::new("first");
pub(crate) const MIDDLE: Id = Id::new("middle");
pub(crate) const SECOND: Id = Id::new("second");
pub(crate) const AFTER: Id = Id::new("after");
pub(crate) const FIELD: Id = Id::new("field");
pub(crate) const CACHE: Id = Id::new("cache");
pub(crate) const POPUP: Id = Id::new("popup");
pub(crate) const DETAILS: Id = Id::new("details");
pub(crate) const OTHER: Id = Id::new("other");
pub(crate) const ANCESTOR: Id = Id::new("ancestor");
pub(crate) const FLOAT: Id = Id::new("floating-page");

// independent scenario switches, not a product state machine
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct Page {
    pub(crate) flow: LogicalFlow,
    pub(crate) first: f64,
    pub(crate) anchor: Option<FlowAnchor>,
    pub(crate) input: TextFieldState,
    pub(crate) other: TextFieldState,
    pub(crate) spans: [Option<SpanViewport>; 2],
    pub(crate) layouts: usize,
    pub(crate) cache: bool,
    pub(crate) cache_key: u64,
    pub(crate) intercept_commit: bool,
    pub(crate) cache_presentation: bool,
    pub(crate) claim_presentation: bool,
    pub(crate) presentation_retry: Option<ev_host::Time>,
    pub(crate) popup: bool,
    pub(crate) field_visible: bool,
    pub(crate) drawn_caret: Option<Rect>,
    pub(crate) delivered_scrolls: usize,
    pub(crate) navigations: usize,
    pub(crate) focused: Option<Id>,
    pub(crate) outside_height: f32,
    pub(crate) immediate_height: f32,
    pub(crate) logical: bool,
    pub(crate) ancestor_clip: Option<(f32, f32)>,
    pub(crate) flow_size: Option<(f32, f32)>,
    pub(crate) wants_tabs: bool,
    pub(crate) suppress_field: bool,
    pub(crate) lower_field_top: Option<f32>,
    pub(crate) focus_field: bool,
    pub(crate) local_field_top: Option<(Id, f32)>,
    pub(crate) work_widths: [Option<f32>; 2],
    pub(crate) work_areas: [Option<ev_ui::surface::SurfaceWorkArea>; 2],
    pub(crate) ancestor_pad: f32,
    pub(crate) floating: bool,
    pub(crate) float_rect: Rect,
    pub(crate) first_from_work: Option<f64>,
}

impl Page {
    pub(crate) fn new(first: f64) -> Self {
        Self {
            flow: LogicalFlow::new(&[BEFORE, FIRST, MIDDLE, SECOND, AFTER]),
            first,
            anchor: Some(FlowAnchor {
                block: MIDDLE,
                within: 0.0,
                viewport_y: 40.0,
            }),
            input: TextFieldState::default(),
            other: TextFieldState::default(),
            spans: [None, None],
            layouts: 0,
            cache: false,
            cache_key: 0,
            intercept_commit: false,
            cache_presentation: true,
            claim_presentation: true,
            presentation_retry: None,
            popup: false,
            field_visible: true,
            drawn_caret: None,
            delivered_scrolls: 0,
            navigations: 0,
            focused: None,
            outside_height: 0.0,
            immediate_height: 96.0,
            logical: true,
            ancestor_clip: None,
            flow_size: None,
            wants_tabs: false,
            suppress_field: false,
            lower_field_top: None,
            focus_field: false,
            local_field_top: None,
            work_widths: [None, None],
            work_areas: [None, None],
            ancestor_pad: 0.0,
            floating: false,
            float_rect: Rect::new(0.0, 0.0, 320.0, 240.0),
            first_from_work: None,
        }
    }
}

impl App for Page {
    fn pre_input(&mut self, cx: &mut EventCx, _: Option<Id>, event: &Event) {
        if self.intercept_commit && matches!(event, Event::Text(ev_host::TextEvent::Commit(_), _)) {
            self.intercept_commit = false;
            cx.handled();
        }
    }

    fn build(&mut self, ui: &mut Ui) {
        self.focused = ui.focused();
        if !self.logical {
            ui.text_field(
                FIELD,
                &mut self.input,
                "ordinary field",
                &field::single_style(),
            );
            return;
        }
        if ui.events().any(|e| !e.consumed()) {
            self.cache_key += 1;
        }
        if self.outside_height > 0.0 {
            ui.container(
                Id::new("outside"),
                &Style::column().size(Sizing::GROW, Sizing::Fixed(self.outside_height)),
                |_| {},
            );
        }
        if self.floating {
            let r = self.float_rect;
            ui.floating(
                FLOAT,
                Anchor::Point(ev_draw::geom::Point::new(r.x, r.y)),
                &Style::column().size(Sizing::Fixed(r.w), Sizing::Fixed(r.h)),
                |ui| self.build_flow(ui),
            );
        } else if let Some((width, height)) = self.ancestor_clip {
            ui.container(
                ANCESTOR,
                &Style::column()
                    .size(Sizing::Fixed(width), Sizing::Fixed(height))
                    .pad(self.ancestor_pad)
                    .clip(),
                |ui| self.build_flow(ui),
            );
        } else {
            self.build_flow(ui);
        }
    }

    fn logical_layout(&mut self, cx: &mut LogicalLayoutCx) {
        self.layouts += 1;
        assert!(
            cx.span(FIRST).is_none(),
            "provisional geometry must not escape"
        );
        self.local_field_top = cx.local_top(Id::within(Id::within(PAGE, MIDDLE), FIELD));
        if let Some(extent) = self.first_from_work {
            cx.set_span_extent(FIRST, extent);
        }
        self.work_areas = [
            cx.work_area(&self.flow, FIRST, self.anchor),
            cx.work_area(&self.flow, SECOND, self.anchor),
        ];
        self.work_widths = self
            .work_areas
            .each_ref()
            .map(|a| a.as_ref().map(ev_ui::surface::SurfaceWorkArea::full_width));
        let navigation = self.flow.take_navigation();
        self.navigations += usize::from(navigation.is_some());
        cx.resolve(&mut self.flow, self.anchor.take().or(navigation));
        self.spans = [cx.span(FIRST), cx.span(SECOND)];
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        let frame = cx.frame();
        self.drawn_caret = frame
            .over_instances()
            .iter()
            .find(|(i, _)| i.fill_paint() == field::single_style().caret)
            .map(|(i, s)| {
                let offset = frame.slots()[s.0 as usize].offset;
                Rect::new(
                    i.rect[0] + offset[0],
                    i.rect[1] + offset[1],
                    i.rect[2],
                    i.rect[3],
                )
            });
    }

    fn event(&mut self, _cx: &mut EventCx, _target: Option<Id>, event: &Event) {
        if matches!(event, Event::Scroll(_)) {
            self.delivered_scrolls += 1;
        }
    }
}

pub(crate) type PageDriver = Driver<Page, NullPresenter>;

pub(crate) struct Window {
    pub(crate) script: Script<PageDriver>,
    pub(crate) id: WindowId,
}

impl Window {
    pub(crate) fn new(first: f64, scale: f32) -> Self {
        let heap = Arc::new(HeapBlocks::new());
        let arena = Arena::new(heap.clone(), 1 << 14);
        let atlas = Atlas::default();
        let renderer = NullRenderer::new(arena.clone(), heap, atlas.clone());
        let shaper = Arc::new(FixedShaper);
        let driver = Driver::new(
            Page::new(first),
            NullPresenter(renderer),
            shaper.clone(),
            atlas,
            arena,
            WindowOptions {
                size: (320.0, 240.0),
                ..WindowOptions::default()
            },
            Theme::dark(&*shaper),
        );
        let mut script = Script::new(driver);
        let id = script.windows()[0];
        script.send(id, events::resized(320.0, 240.0, scale));
        assert!(script.frame(id));
        Self { script, id }
    }

    pub(crate) fn frame(&mut self) {
        self.script.send(self.id, Event::Visibility(true));
        assert!(self.script.frame(self.id));
    }

    pub(crate) fn rect(&self, id: Id) -> Rect {
        let page = if self.script.handler().app().floating {
            Id::within(FLOAT, PAGE)
        } else {
            PAGE
        };
        self.script
            .handler()
            .geometry()
            .rect(Id::within(page, id))
            .expect("block")
    }

    pub(crate) fn send(&mut self, event: Event) {
        self.script.send(self.id, event);
        assert!(self.script.frame(self.id));
    }

    pub(crate) fn focus(&mut self) {
        self.send(events::pointer_down(16.0, 50.0));
        self.send(events::pointer_up(16.0, 50.0));
        assert!(self.script.window(self.id).unwrap().text_input().is_some());
    }
}

fn details(ui: &mut Ui) {
    ui.scroll(
        DETAILS,
        &Style::column().size(Sizing::Fixed(80.0), Sizing::Fixed(40.0)),
        |ui| {
            ui.container(
                Id::new("long"),
                &Style::column().size(Sizing::GROW, Sizing::Fixed(400.0)),
                |ui| {
                    ui.scroll(
                        Id::new("horizontal"),
                        &Style::row().size(Sizing::GROW, Sizing::Fixed(20.0)),
                        |ui| {
                            ui.container(
                                Id::new("wide"),
                                &Style::row().size(Sizing::Fixed(400.0), Sizing::Fixed(20.0)),
                                |_| {},
                            );
                        },
                    );
                },
            );
        },
    );
}

impl Page {
    fn build_flow(&mut self, ui: &mut Ui) {
        ui.logical_flow(
            PAGE,
            &mut self.flow,
            &Style::column().size(
                self.flow_size.map_or(Sizing::GROW, |s| Sizing::Fixed(s.0)),
                self.flow_size.map_or(Sizing::GROW, |s| Sizing::Fixed(s.1)),
            ),
            |ui| {
                ui.flow_block(
                    BEFORE,
                    &Style::column().size(Sizing::GROW, Sizing::Fixed(32.0)),
                    |_| {},
                );
                ui.virtual_span(FIRST, self.first, Role::None);
                ui.flow_block(
                    MIDDLE,
                    &Style::column().size(Sizing::GROW, Sizing::Fixed(self.immediate_height)),
                    |ui| {
                        let claim_presentation = self.claim_presentation;
                        let cache_presentation = self.cache_presentation;
                        let mut show = |ui: &mut Ui| {
                            ui.with_presentation_visible(claim_presentation, |ui| {
                                if self.field_visible {
                                    if let Some(top) = self.lower_field_top {
                                        ui.container(
                                            Id::new("field-spacer"),
                                            &Style::column().size(Sizing::GROW, Sizing::Fixed(top)),
                                            |_| {},
                                        );
                                    }
                                    ui.text_field(
                                        FIELD,
                                        &mut self.input,
                                        "actual field",
                                        &ev_ui::TextFieldStyle {
                                            wants_tabs: self.wants_tabs,
                                            ..field::single_style()
                                        },
                                    );
                                    if self.focus_field {
                                        ui.focus(FIELD);
                                        self.focus_field = false;
                                    }
                                }
                            });
                        };
                        let declare = |ui: &mut Ui| {
                            ui.with_presentation_visible(cache_presentation, |ui| {
                                if let Some(at) =
                                    self.presentation_retry.filter(|at| *at > ui.now())
                                {
                                    ui.request_frame_at(at);
                                }
                                if self.cache {
                                    ui.cached(CACHE, self.cache_key, show);
                                } else {
                                    show(ui);
                                }
                            });
                        };
                        if self.suppress_field {
                            ui.without_input(declare);
                        } else {
                            declare(ui);
                        }
                        if self.popup {
                            ui.floating(
                                POPUP,
                                Anchor::below(FIELD),
                                &Style::column().size(Sizing::Fixed(80.0), Sizing::Fixed(20.0)),
                                |ui| {
                                    ui.button(Id::new("action"), "popup");
                                },
                            );
                        }
                        details(ui);
                        ui.text_field(
                            OTHER,
                            &mut self.other,
                            "other field",
                            &field::single_style(),
                        );
                    },
                );
                ui.virtual_span(SECOND, 16_777_216.5, Role::None);
                ui.flow_block(
                    AFTER,
                    &Style::column().size(Sizing::GROW, Sizing::Fixed(64.0)),
                    |_| {},
                );
            },
        );
    }
}
