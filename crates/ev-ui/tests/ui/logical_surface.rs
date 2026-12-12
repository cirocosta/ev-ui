//! One Surface in a bounded logical caller: work, live extent, resolve, place.
//! No worker replacement/retirement or product Memory embedding is claimed.

use std::sync::Arc;
use std::time::Duration;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::geom::{Point, Rect, Scale};
use ev_draw::render::NullRenderer;
use ev_draw::text::FixedShaper;
use ev_host::{Event, Script, WindowId, WindowOptions};
use ev_ui::surface::{Anchor, Change, Pool, Surface};
use ev_ui::{
    App, Driver, FlowAnchor, FrameRequest, Id, LogicalFlow, LogicalLayoutCx, NullPresenter,
    PaintCx, Role, Sizing, Style, Theme, Ui,
};

use crate::common::events;
use crate::surface_support::{BIG, TestList, TestSurface, TextPrepare, everything, grow, rows};

const ROOT: Id = Id::new("logical-surface-root");
const BEFORE: Id = Id::new("before");
const GLOBAL: Id = Id::new("global");
const LIST: Id = Id::new("list");
const AFTER: Id = Id::new("after");

struct Proof {
    flow: LogicalFlow,
    surface: TestSurface,
    pool: Arc<Pool>,
    atlas: Atlas,
    bump_at_paint: bool,
    paint_slots: usize,
    paint_work: ((u64, usize), (u64, usize)),
    global: f64,
    width: f32,
    row: u64,
    within: f32,
    viewport_y: f32,
    placed: bool,
    work_passes: usize,
    resolved: usize,
    adopted: Option<(TestSurface, Vec<Change>)>,
    repaired: Option<Anchor>,
    frozen_extent: f64,
}

impl App for Proof {
    fn build(&mut self, ui: &mut Ui) {
        ui.logical_flow(
            ROOT,
            &mut self.flow,
            &Style::column().size(Sizing::Fixed(self.width), Sizing::GROW),
            |ui| {
                ui.flow_block(
                    BEFORE,
                    &Style::column().size(Sizing::GROW, Sizing::Fixed(32.0)),
                    |_| {},
                );
                ui.virtual_span(GLOBAL, self.global, Role::None);
                ui.virtual_span(LIST, self.surface.content_extent(), Role::List);
                ui.flow_block(
                    AFTER,
                    &Style::column().size(Sizing::GROW, Sizing::Fixed(96.0)),
                    |_| {},
                );
            },
        );
    }
    fn logical_layout(&mut self, cx: &mut LogicalLayoutCx) {
        self.placed = false;
        // PAGE identity is independent from Surface's provisional work anchor.
        if let Some((mut built, changes)) = self.adopted.take() {
            self.surface.set_external_offset(
                self.surface.row_content_top(self.row).unwrap() + f64::from(self.within),
            );
            self.surface.adopt(&mut built, &changes);
            self.repaired = Some(self.surface.anchor());
            let Anchor::Row { id, offset } = self.surface.anchor() else {
                panic!("real repaired row")
            };
            self.row = id;
            self.within = -offset;
        }
        cx.set_span_extent(LIST, self.surface.content_extent());
        let before = FlowAnchor {
            block: LIST,
            within: self.surface.row_content_top(self.row).unwrap() + f64::from(self.within),
            viewport_y: self.viewport_y,
        };
        let area = cx.work_area(&self.flow, LIST, Some(before)).unwrap();
        // This phase-order oracle uses the deterministic inline pool budget.
        // The separate two-Surface clock oracle bounds combined preparation.
        let work = self.surface.work_external(&area, BIG);
        self.work_passes += 1;
        // The live index is authoritative, never a token or SurfaceLayout float.
        self.frozen_extent = self.surface.content_extent();
        cx.set_span_extent(LIST, self.frozen_extent);
        let after = FlowAnchor {
            block: LIST,
            within: self.surface.row_content_top(self.row).unwrap() + f64::from(self.within),
            viewport_y: self.viewport_y,
        };
        cx.resolve(&mut self.flow, Some(after));
        self.resolved += 1;
        let result = self
            .surface
            .place_external(work, cx.span(LIST).unwrap(), area.scale());
        self.placed = result.is_ok();
        if result.is_err() || result.is_ok_and(|layout| layout.needs_frame) {
            cx.request_frame();
        }
    }
    fn paint(&mut self, cx: &mut PaintCx) {
        if self.bump_at_paint {
            self.bump_at_paint = false;
            crate::surface_support::bump_epoch(&self.atlas);
        }
        let slots = cx.frame().slots().len();
        let before = (self.surface.stats().prepares_inline, self.pool.queued());
        if self.placed {
            if self.surface.external_current() {
                self.surface.paint(cx.frame());
            } else {
                cx.request_frame();
            }
        }
        self.paint_slots = cx.frame().slots().len() - slots;
        self.paint_work = (
            before,
            (self.surface.stats().prepares_inline, self.pool.queued()),
        );
    }
}

struct Window {
    script: Script<Driver<Proof, NullPresenter>>,
    id: WindowId,
    prepare: Arc<TextPrepare>,
    pool: Arc<Pool>,
    list: TestList,
}
impl Window {
    fn new(global: f64, scale: f32) -> Self {
        let heap = Arc::new(HeapBlocks::new());
        let arena = Arena::new(heap.clone(), 1 << 14);
        let atlas = Atlas::with_page_limit(512, 1);
        let renderer = NullRenderer::new(arena.clone(), heap, atlas.clone());
        let shaper = Arc::new(FixedShaper);
        let pool = Arc::new(Pool::inline(shaper.clone(), atlas.clone(), arena.clone()));
        let prepare = Arc::new(TextPrepare::new());
        let list = rows(100);
        let mut surface = Surface::new(prepare.clone(), &pool);
        surface.set_rows(list.clone(), &everything(&list));
        let proof = Proof {
            flow: LogicalFlow::new(&[BEFORE, GLOBAL, LIST, AFTER]),
            surface,
            pool: Arc::clone(&pool),
            atlas: atlas.clone(),
            bump_at_paint: false,
            paint_slots: 0,
            paint_work: ((0, 0), (0, 0)),
            global,
            width: 299.5,
            row: 20,
            within: 0.5,
            viewport_y: 40.0,
            placed: false,
            work_passes: 0,
            resolved: 0,
            adopted: None,
            repaired: None,
            frozen_extent: 0.0,
        };
        let driver = Driver::new(
            proof,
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
        Self {
            script,
            id,
            prepare,
            pool,
            list,
        }
    }
    fn frame(&mut self) {
        self.script.send(self.id, Event::Visibility(true));
        assert!(self.script.frame(self.id));
    }
}

#[test]
fn live_index_height_and_half_point_prefix_changes_resolve_once_before_placement() {
    for scale in [1.0, 2.0] {
        let mut w = Window::new(16_777_216.5, scale);
        let a = w.script.handler().app();
        assert!(a.placed);
        assert_eq!(a.work_passes, 1);
        assert_eq!(a.resolved, 1);
        assert_eq!(
            a.surface.presented_rect(a.row).unwrap().y + a.within,
            a.viewport_y
        );
        assert_eq!(
            a.flow.block_top(AFTER),
            Some(32.0 + a.global + a.frozen_extent)
        );
        let old_offset = a.flow.offset();
        w.script.handler_mut().app_mut().global += 0.5;
        w.frame();
        let a = w.script.handler().app();
        assert_eq!(a.flow.offset(), old_offset + 0.5);
        assert_eq!(
            a.surface.presented_rect(a.row).unwrap().y + a.within,
            a.viewport_y
        );
        assert_eq!((a.work_passes, a.resolved), (2, 2));
        assert!(
            w.prepare
                .log
                .lock()
                .unwrap()
                .iter()
                .all(|r| r.2 == a.surface.shown_viewport().w.to_bits())
        );
    }
}

#[test]
fn no_wheel_adoption_reinstalls_old_canonical_row_before_index_repair() {
    let mut w = Window::new(10_000_032.0, 2.0);
    let (next, changes) = crate::surface_support::remove(&w.list, 19..20);
    let mut built = Surface::new(Arc::clone(&w.prepare), &w.pool);
    built.fill(next, [], 299.5);
    let app = w.script.handler_mut().app_mut();
    app.surface.set_external_offset(0.0); // deliberately different provisional row
    assert_ne!(
        app.surface.anchor(),
        Anchor::Row {
            id: 20,
            offset: -0.5
        }
    );
    app.adopted = Some((built, changes));
    w.frame();
    let app = w.script.handler().app();
    assert_eq!(
        app.repaired,
        Some(Anchor::Row {
            id: 21,
            offset: -0.5
        })
    );
    assert_eq!(app.row, 21);
    assert_eq!(
        app.surface.presented_rect(21).unwrap().y + app.within,
        app.viewport_y
    );
}

#[test]
fn measured_height_changes_do_not_use_old_prefixes_for_the_page_target() {
    let mut w = Window::new(16_777_216.5, 2.0);
    let before = w.script.handler().app().surface.content_extent();
    let (next, changes) = grow(&w.list, 0, 300);
    let surface = &mut w.script.handler_mut().app_mut().surface;
    surface.set_rows(next, &changes);
    surface.set_external_offset(0.0);
    // Queue the changed row above PAGE's target, then explicitly complete
    // the inline pool. Its new height is not absorbed until logical work.
    surface.layout(
        Rect::new(0.0, 0.0, 299.5, 240.0),
        Scale(2.0),
        Duration::ZERO,
    );
    w.pool.run_pending(usize::MAX);
    assert_eq!(w.script.handler().app().surface.content_extent(), before);
    assert!(
        w.prepare
            .log
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.0 == 1 && r.1 == 1)
    );
    w.frame();
    let app = w.script.handler().app();
    assert!(app.frozen_extent > before);
    assert_eq!(
        app.flow.block_top(AFTER),
        Some(32.0 + app.global + app.surface.content_extent())
    );
    assert_eq!(
        app.surface.presented_rect(20).unwrap().y + app.within,
        app.viewport_y
    );
}

#[test]
fn an_atlas_change_after_place_requests_recovery_without_paint_work() {
    let mut w = Window::new(16_777_216.5, 2.0);
    w.pool.run_pending(usize::MAX);
    w.frame();
    let app = w.script.handler().app();
    assert!(app.placed && app.paint_slots > 0);
    assert!(app.surface.hit(Point::new(10.0, 40.0)).is_some());
    assert!(!w.script.window(w.id).unwrap().frame_requested());
    w.script.handler_mut().app_mut().bump_at_paint = true;
    w.frame();
    let app = w.script.handler().app();
    assert!(
        app.placed,
        "placement succeeded before the controlled atlas bump"
    );
    assert_eq!(app.paint_slots, 0);
    assert!(app.surface.hit(Point::new(10.0, 40.0)).is_none());
    assert_eq!(
        app.paint_work.0, app.paint_work.1,
        "paint does no prepare or scheduling"
    );
    assert!(
        w.script.window(w.id).unwrap().frame_requested(),
        "stale paint needs a recovery frame"
    );
    // Consume only that request: no Visibility event or synthetic wake.
    assert!(w.script.frame(w.id));
    let app = w.script.handler().app();
    assert!(app.placed && app.paint_slots > 0);
    assert!(app.surface.hit(Point::new(10.0, 40.0)).is_some());
    assert_eq!(app.paint_work.0, app.paint_work.1);
    assert!(!w.script.window(w.id).unwrap().frame_requested());
}
