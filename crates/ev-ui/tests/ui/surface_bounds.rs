//! The pixel extent of a view does not bound the number of rows it crosses.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ev_draw::geom::{Point, Rect, Scale, Size};
use ev_ui::surface::{Anchor, Change, Prepare, PrepareCx, Prepared, RowList, Surface};

use crate::surface_support::{R, Rig, TestList, grow, row};

const VIEW: Rect = Rect::new(0.0, 0.0, 800.0, 96.0);
const BUDGET: Duration = Duration::from_micros(500);
const TINY: f32 = 1.0 / 4096.0;

#[derive(Clone)]
struct Counted(TestList, Arc<AtomicUsize>);

impl RowList for Counted {
    type Row = R;

    fn len(&self) -> usize {
        self.0.len()
    }

    fn get(&self, index: usize) -> Option<R> {
        self.1.fetch_add(1, Ordering::Relaxed);
        self.0.get(index)
    }
}

struct Painter {
    middle: f32,
    inline: bool,
}

impl Prepare for Painter {
    type Row = R;

    fn estimate(&self, row: &R, _: f32) -> f32 {
        match row.depth {
            0 => 32.0,
            1 => self.middle,
            _ => 0.0,
        }
    }

    fn allow_inline(&self, _: &R) -> bool {
        self.inline
    }

    fn prepare(&self, row: &R, cx: &mut PrepareCx<'_>) -> Prepared {
        let height = if row.rev > 0 || (row.id == 1000 && cx.width < 800.0) {
            8.0
        } else {
            self.estimate(row, cx.width)
        };
        cx.builder
            .hit(Rect::new(0.0, 0.0, cx.width / 2.0, height), row.id);
        let chunk = cx.builder.finish(Size::new(cx.width, height), cx.arena);
        Prepared { height, chunk }
    }
}

type List = Surface<Counted, Painter>;

fn fixture(count: usize, middle: f32, books: bool) -> (ev_ui::surface::Pool, List, Counted) {
    let pool = Rig::new().inline_pool();
    let mut surface = Surface::new(
        Arc::new(Painter {
            middle,
            inline: false,
        }),
        &pool,
    );
    let len = count + 2 * usize::from(books);
    let rows = (0..len)
        .map(|i| row(i as u64 + 1, u8::from(!books || (i > 0 && i + 1 < len))))
        .collect();
    let list = Counted(TestList(Arc::new(rows)), Arc::default());
    surface.set_rows(
        list.clone(),
        &[Change {
            old: 0..0,
            new: 0..len,
        }],
    );
    (pool, surface, list)
}

fn assert_hit(surface: &List, y: f32, id: u64) {
    let hit = surface.hit(Point::new(4.0, y)).unwrap();
    assert_eq!((hit.id, hit.hit), (id, Some(id)));
    assert!(surface.hit_is_current(&hit));
}

fn check_retention(reach: f32, height: u16, margin: u16) {
    let view = Rect {
        h: f32::from(height),
        ..VIEW
    };
    for top in [0_u16, 384] {
        let (pool, mut surface, _) = fixture(768, 1.0, false);
        surface.set_reach(reach, reach, reach);
        if top == 0 {
            surface.scroll_to_top();
        } else {
            // first visit the tail to reverse the direction of travel.
            surface.layout(view, Scale(1.0), BUDGET);
            surface.scroll_to(Anchor::Row {
                id: u64::from(top) + 1,
                offset: 0.0,
            });
        }
        drain(&pool, &mut surface, view);
        let prepared = height + margin + top.min(margin);
        assert_eq!(surface.stats().prepares_pool, u64::from(prepared));
        assert_eq!(surface.stats().chunks_retained, u64::from(prepared));
        assert_hit(&surface, 0.5, u64::from(top) + 1);
        assert_hit(&surface, view.h - 0.5, u64::from(top + height));
    }
}

#[test]
fn zero_retention_settles_after_visible_work() {
    check_retention(0.0, 192, 0);
}

#[test]
fn tight_retention_limits_the_directional_bonus() {
    check_retention(1.0, 170, 170);
}

#[test]
fn shrinking_retention_cancels_overscan_but_keeps_visible_measurements() {
    let mut heights = vec![32.0];
    heights.resize(769, 0.0);
    heights.resize(1500, 1.0);
    let pool = Rig::new().inline_pool();
    let rows = crate::surface_support::rows(heights.len());
    let mut surface = Surface::new(Arc::new(Heights(heights)), &pool);
    surface.set_rows(rows.clone(), &crate::surface_support::everything(&rows));
    surface.scroll_to_top();
    surface.layout(VIEW, Scale(1.0), BUDGET);
    assert_eq!(pool.queued(), 512);
    surface.set_reach(3.0, 3.0, 0.0);
    drain(&pool, &mut surface, VIEW);
    assert_eq!(surface.stats().prepares_pool, 1 + 768 + 64);
    assert_eq!(surface.stats().chunks_retained, 65);
    assert_eq!(surface.hit(Point::new(4.0, 95.5)).unwrap().id, 833);
}

#[test]
fn overscan_respects_retention_when_a_row_walk_loses_tiny_terms() {
    // the walk rounds each tiny addition away just below 32, while
    // summing entire index chunks crosses the retention boundary.
    let mut heights = vec![32.0_f32.next_down(), 2.0_f32.powi(-19).next_down()];
    heights.resize(768, 2.0_f32.powi(-49));
    let pool = Rig::new().inline_pool();
    let rows = crate::surface_support::rows(heights.len());
    let mut surface = Surface::new(Arc::new(Heights(heights)), &pool);
    surface.set_rows(rows.clone(), &crate::surface_support::everything(&rows));
    surface.set_reach(1.0, 1.0, 1.0);
    surface.scroll_to_top();
    let view = Rect { h: 16.0, ..VIEW };
    surface.layout(view, Scale(1.0), BUDGET);
    assert!(pool.run_pending(usize::MAX) < 256);
    assert!(!surface.layout(view, Scale(1.0), BUDGET).needs_frame);
    assert_eq!(pool.queued(), 0);
}

#[test]
fn a_zero_height_run_costs_a_bounded_pass_and_neither_bookend_waits_for_it() {
    for n in [0, 5000, 50_000] {
        let (pool, mut surface, list) = fixture(n, 0.0, true);
        for pass in 0..=30 {
            list.1.store(0, Ordering::Relaxed);
            surface.reset_index_steps();
            let layout = surface.layout(VIEW, Scale(1.0), BUDGET);
            let reads = list.1.load(Ordering::Relaxed);
            let steps = surface.index_steps();
            if pass == 0 {
                eprintln!(
                    "n={n} visible={} queued={} reads={reads} steps={steps}",
                    layout.visible_rows,
                    pool.queued()
                );
            }
            assert_eq!(layout.visible_rows, 2);
            assert_eq!(layout.rows_in_view, 0..n + 2);
            assert!(
                reads <= 512 && steps < 2_000,
                "n={n} reads={reads} steps={steps}"
            );
            assert!(pool.queued() <= 512, "n={n} queued={}", pool.queued());
        }
        assert_eq!(pool.run_pending(2), 2);
        surface.layout(VIEW, Scale(1.0), BUDGET);
        assert_hit(&surface, 16.0, 1);
        assert_hit(&surface, 48.0, n as u64 + 2);
    }
}

#[test]
fn ready_rows_still_wait_for_a_zero_estimate_between_them() {
    let (pool, mut surface, list) = fixture(1, 0.0, true);
    let (grown, changes) = grow(&list.0, 1, 0);
    surface.set_rows(Counted(grown, list.1), &changes);
    surface.scroll_to_top();
    let scale = Scale(1.0);
    surface.layout(VIEW, scale, BUDGET);
    assert_eq!(pool.run_pending(2), 2);

    // both positive rows are ready. force another pass while the
    // estimate between them is still waiting for its first measurement.
    for _ in 0..2 {
        surface.set_reach(1.0, 1.0, 1.0);
        let layout = surface.layout(VIEW, scale, BUDGET);
        assert_eq!((layout.visible_rows, layout.placeholders), (2, 0));
        assert!(layout.awaiting_worker);
        assert_eq!(pool.queued(), 1);
    }
    assert_eq!(pool.run_pending(1), 1);
    let layout = surface.layout(VIEW, scale, BUDGET);
    assert_eq!((layout.visible_rows, layout.placeholders), (3, 0));
    assert_hit(&surface, 36.0, 2);
}

#[test]
fn tiny_positive_heights_do_not_hide_the_far_bookend_or_move_its_hits() {
    let (pool, mut surface, list) = fixture(50_000, TINY, true);
    list.1.store(0, Ordering::Relaxed);
    surface.reset_index_steps();
    let layout = surface.layout(VIEW, Scale(1.0), BUDGET);
    let reads = list.1.load(Ordering::Relaxed);
    let steps = surface.index_steps();
    eprintln!(
        "tiny visible={} queued={} reads={reads} steps={steps}",
        layout.visible_rows,
        pool.queued()
    );
    assert!(layout.visible_rows <= 512 && reads <= 1024 && steps < 20_000);
    assert!(pool.queued() <= 512);
    assert_eq!(layout.rows_in_view, 0..50_002);
    pool.run_pending(layout.visible_rows as usize);
    for _ in 0..2 {
        surface.layout(VIEW, Scale(1.0), BUDGET);
    }
    assert_hit(&surface, 16.0, 1);
    let top = 32.0 + 50_000.0 * TINY;
    assert_hit(&surface, top, 50_002);
    assert_ne!(
        surface.hit(Point::new(4.0, top - TINY)).map(|h| h.id),
        Some(50_002)
    );
}

#[test]
fn a_folded_run_never_uses_a_worker_slot() {
    let (pool, mut surface, _) = fixture(50_000, TINY, true);
    surface.set_folded(1, true);
    surface.reset_index_steps();
    let layout = surface.layout(VIEW, Scale(1.0), BUDGET);
    assert_eq!((layout.visible_rows, pool.queued()), (2, 2));
    assert!(surface.index_steps() < 2_000);
    pool.run_pending(2);
    surface.layout(VIEW, Scale(1.0), BUDGET);
    assert_hit(&surface, 48.0, 50_002);
}

#[test]
fn a_mixed_burst_retains_a_receipt_for_results_beyond_the_pass_limit() {
    let (pool, mut surface, list) = fixture(500, 0.0625, true);
    surface.layout(VIEW, Scale(1.0), BUDGET);
    let ran = pool.run_pending(usize::MAX) as u64;
    assert!(ran > 256, "need a burst, got {ran}");
    let (next, changes) = grow(&list.0, 1, 1);
    surface.set_rows(Counted(next, list.1), &changes);
    let layout = surface.layout(VIEW, Scale(1.0), BUDGET);
    let stats = surface.stats();
    let adopted = stats.prepares_pool + stats.stale_results;
    assert!(adopted <= 256, "adopted {adopted} of {ran} ready results");
    assert!(layout.needs_frame);
    for _ in 0..5 {
        pool.run_pending(usize::MAX);
        surface.layout(VIEW, Scale(1.0), BUDGET);
    }
    // the result of the old revision was in before the new one replaced it
    assert_eq!(surface.stats().stale_results, 0);
    assert_eq!(surface.stats().prepares_pool, ran + 1);
}

#[test]
fn warming_a_burst_keeps_progress_after_one_pool_wake() {
    let wakes = Arc::new(AtomicUsize::new(0));
    let recorded = wakes.clone();
    let pool = Rig::new().thread_pool(
        0,
        Arc::new(move || {
            recorded.fetch_add(1, Ordering::Relaxed);
        }),
    );
    let mut surface = Surface::new(Arc::new(Heights(vec![1.0; 768])), &pool);
    let rows = crate::surface_support::rows(768);
    surface.set_rows(rows.clone(), &crate::surface_support::everything(&rows));
    let size = Size::new(VIEW.w, 768.0);
    surface.warm(size, Scale(1.0));
    assert!(!surface.needs_warm_pass(), "only workers can advance");
    assert_eq!(pool.run_pending(usize::MAX), 512);
    assert_eq!(wakes.load(Ordering::Relaxed), 1);
    surface.warm(size, Scale(1.0));
    assert_eq!(pool.run_pending(usize::MAX), 256);
    assert_eq!(wakes.load(Ordering::Relaxed), 1);
    for adopted in [256, 512] {
        assert_eq!(surface.stats().prepares_pool, adopted);
        assert!(surface.needs_warm_pass(), "buffered work remains");
        surface.warm(size, Scale(1.0));
    }
    assert_eq!(surface.stats().prepares_pool, 768);
    assert!(!surface.needs_warm_pass());
    assert_eq!(pool.queued(), 0);
}

#[test]
fn a_full_view_or_skipped_estimates_wait_for_each_worker_batch() {
    use std::cell::RefCell;
    use std::rc::Rc;

    for (height, batch) in [(1.0, 512), (0.0, 128)] {
        let (pool, surface, _) = fixture(2 * batch, height, false);
        let surface = Rc::new(RefCell::new(surface));
        let painted = surface.clone();
        let rect = Rect { h: 1024.0, ..VIEW };
        let mut rig = crate::common::Rig::new(rect.w, rect.h, 1.0, |_| {});
        rig.app().paint = Some(Box::new(move |cx| {
            let mut surface = painted.borrow_mut();
            let layout = surface.layout_in(cx, rect, BUDGET);
            let adopted = surface.stats().prepares_pool;
            assert_eq!(layout.needs_frame, adopted < (2 * batch) as u64);
            assert_eq!(
                layout.awaiting_worker,
                adopted == 0 || adopted == batch as u64
            );
        }));
        rig.send(ev_host::Event::Visibility(true));
        assert!(rig.frame());
        for pass in 1..=2 {
            assert!(!rig.wants_frame(), "waiting on batch {pass} of {batch}");
            assert_eq!(pool.run_pending(usize::MAX), batch);
            assert!(rig.script.wake_pending());
            assert_eq!(rig.settle(), batch.div_ceil(256) as u64);
            assert_eq!(
                surface.borrow().stats().prepares_pool,
                (pass * batch) as u64
            );
        }
        assert_eq!(pool.queued(), 0);
        let layout = surface.borrow_mut().layout(rect, Scale(1.0), BUDGET);
        assert!(!layout.needs_frame && !layout.awaiting_worker);
    }
}

mod logical_measurement {
    use super::*;
    use ev_draw::text::FixedShaper;
    use ev_host::{Event, Script, Window, WindowOptions};
    use ev_ui::{
        App, Driver, Id, LogicalFlow, LogicalLayoutCx, NullPresenter, PaintCx, Role, Style,
        SurfaceView, Theme, Ui,
    };

    const FEED: Id = Id::new("feed");
    const PREFIX: Id = Id::new("prefix");
    const FOOTER: Id = Id::new("footer");

    struct Page {
        flow: LogicalFlow,
        view: SurfaceView<TestList, Painter>,
        prefix: f64,
        footer: f64,
        resolved_prefix: Option<f64>,
        mask: Option<Rect>,
    }

    impl App for Page {
        fn build(&mut self, ui: &mut Ui) {
            ui.logical_flow(
                Id::new("page"),
                &mut self.flow,
                &Style::column().grow(),
                |ui| {
                    ui.virtual_span(PREFIX, self.prefix, Role::None);
                    self.view.declare_in_flow(ui);
                    ui.virtual_span(FOOTER, self.footer, Role::None);
                },
            );
        }
        fn logical_layout(&mut self, cx: &mut LogicalLayoutCx<'_>) {
            let area = cx.work_area(&self.flow, FEED, None).unwrap();
            let work = self.view.surface_mut().work_external(&area, BUDGET);
            if let Some(prefix) = self.resolved_prefix {
                cx.set_span_extent(PREFIX, prefix);
            }
            cx.set_span_extent(FEED, self.view.surface().content_extent());
            cx.resolve(&mut self.flow, None);
            assert!(self.view.place_in_flow(cx, work));
        }
        fn paint(&mut self, cx: &mut PaintCx<'_>) {
            let clip = self
                .mask
                .unwrap_or_else(|| self.view.surface().shown_viewport());
            self.view.paint_in_flow(cx, clip);
        }
    }

    fn page(middle: f32) -> (ev_ui::surface::Pool, Script<Driver<Page, NullPresenter>>) {
        let rows = TestList(Arc::new((1..=257).map(|id| row(id, 1)).collect()));
        let (rows, _) = grow(&rows, 256, 1);
        page_with_rows(middle, rows)
    }

    fn page_with_rows(
        middle: f32,
        rows: TestList,
    ) -> (ev_ui::surface::Pool, Script<Driver<Page, NullPresenter>>) {
        let rig = Rig::new();
        let pool = rig.inline_pool();
        let mut surface = Surface::new(
            Arc::new(Painter {
                middle,
                inline: false,
            }),
            &pool,
        );
        let changes = crate::surface_support::everything(&rows);
        surface.set_rows(rows, &changes);
        let app = Page {
            flow: LogicalFlow::new(&[PREFIX, FEED, FOOTER]),
            view: SurfaceView::new(FEED, surface),
            prefix: f64::from(VIEW.h),
            footer: 0.0,
            resolved_prefix: None,
            mask: None,
        };
        let script = Script::new(Driver::new(
            app,
            NullPresenter(rig.renderer),
            Arc::new(FixedShaper),
            rig.atlas,
            rig.arena,
            WindowOptions {
                size: (VIEW.w, VIEW.h),
                ..WindowOptions::default()
            },
            Theme::dark(&FixedShaper),
        ));
        (pool, script)
    }

    #[test]
    fn a_clipped_subpixel_tail_only_measures_the_intersection() {
        for zeros in [0, 1, 257] {
            let mut rows: Vec<_> = (1..=50_000).map(|id| row(id, 0)).collect();
            rows.extend((1..=zeros).map(|i| row(50_000 + i, 1)));
            let mut rows = TestList(Arc::new(rows));
            if zeros > 0 {
                rows = grow(&rows, rows.len() - 1, 1).0;
            }
            let (pool, mut script) = page_with_rows(0.0, rows);
            let id = script.windows()[0];
            let sliver = 0.125 / f64::from(script.window(id).unwrap().scale());
            // a start snapped onto the page's exclusive bottom stays parked.
            script.handler_mut().app_mut().prefix = f64::from(VIEW.h) - sliver;
            assert!(script.frame(id));
            assert_eq!(pool.queued(), 0);
            assert!(!script.frame(id));

            let app = script.handler_mut().app_mut();
            app.prefix = 0.0;
            app.footer = f64::from(VIEW.h);
            app.flow.set_offset(1_600_000.0 - sliver);
            script.send(id, Event::Visibility(true));
            assert!(script.frame(id));
            let mut remaining = 1 + usize::try_from(zeros).unwrap();
            while remaining > 0 {
                let view = &script.handler().app().view;
                let layout = view.layout().unwrap();
                assert_eq!(layout.visible_rows, 0);
                assert!(view.surface().hit(Point::new(4.0, 0.0)).is_none());
                assert!(!script.frame(id));
                let batch = remaining.min(128);
                assert_eq!(pool.run_pending(usize::MAX), batch);
                remaining -= batch;
                assert!(script.wake_pending());
                assert!(script.frame(id));
            }
            let view = &script.handler().app().view;
            let surface = view.surface();
            assert_eq!(surface.stats().prepares_pool, 1 + zeros);
            assert_eq!(
                surface.stats().chunks_retained,
                if zeros == 0 { 1 } else { 2 }
            );
            assert_eq!(
                surface.hit(Point::new(4.0, 4.0)).and_then(|hit| hit.hit),
                (zeros > 0).then_some(50_000 + zeros)
            );
            assert!(!view.layout().unwrap().needs_frame);
            assert_eq!(pool.queued(), 0);
            assert!(!script.frame(id));
        }
    }

    #[test]
    fn a_clipped_subpixel_tail_releases_distant_chunks() {
        let (pool, mut script) = page_with_rows(0.0, crate::surface_support::rows(50_000));
        let id = script.windows()[0];
        let scale = script.window(id).unwrap().scale();
        let app = script.handler_mut().app_mut();
        app.prefix = 0.0;
        app.footer = f64::from(VIEW.h);
        assert!(script.frame(id));
        assert!(pool.run_pending(usize::MAX) > 1);
        assert!(script.wake_pending());
        assert!(script.frame(id));
        let app = script.handler_mut().app_mut();
        assert!(app.view.surface().stats().chunks_retained > 1);
        app.flow.set_offset(1_600_000.0 - 0.125 / f64::from(scale));
        script.send(id, Event::Visibility(true));
        assert!(script.frame(id));
        assert_eq!(pool.run_pending(usize::MAX), 1);
        assert!(script.wake_pending());
        assert!(script.frame(id));
        // allow the bounded retention sweep to wrap back to the head.
        for _ in 0..55 {
            script.send(id, Event::Visibility(true));
            assert!(script.frame(id));
            assert_eq!(pool.queued(), 0);
        }
        let surface = script.handler().app().view.surface();
        assert_eq!(surface.stats().chunks_retained, 1);
        assert_eq!(surface.shown_rows().count(), 0);
        assert!(!script.frame(id));
    }

    #[test]
    fn a_clipped_subpixel_work_hint_stops_at_a_row_that_grew() {
        let rows = TestList(Arc::new((1..=5000).map(|id| row(id, 1)).collect()));
        let (pool, mut script) = page_with_rows(0.0, grow(&rows, 0, 1).0);
        let id = script.windows()[0];
        script.handler_mut().app_mut().prefix = 94.0;
        assert!(script.frame(id));
        assert_eq!(pool.run_pending(usize::MAX), 128);
        assert!(script.wake_pending());
        assert!(script.frame(id));
        let view = &script.handler().app().view;
        assert_eq!(
            view.surface().hit(Point::new(4.0, 95.0)).unwrap().hit,
            Some(1)
        );
        assert_eq!(pool.queued(), 0);
        assert!(!view.layout().unwrap().needs_frame);
        assert!(!script.frame(id));
    }

    #[test]
    fn a_snapped_end_keeps_estimates_after_the_last_pixel() {
        let mut rows = vec![row(1, 0)];
        rows.extend((2..=128).map(|id| row(id, 1)));
        rows.extend((129..=385).map(|id| row(id, 2)));
        let (rows, _) = grow(&TestList(Arc::new(rows)), 384, 1);
        let (pool, mut script) = page_with_rows(1.0e-8, rows);
        let id = script.windows()[0];
        // a real clip through the first row must not admit the tail.
        script.handler_mut().app_mut().prefix = 95.0;
        assert!(script.frame(id));
        assert_eq!(pool.queued(), 1);
        // the full feed is slightly taller than its snapped 32 px clip.
        script.handler_mut().app_mut().prefix = 0.0;
        script.send(id, Event::Visibility(true));
        assert!(script.frame(id));
        for batch in [128, 128, 128, 1] {
            assert_eq!(pool.run_pending(usize::MAX), batch);
            assert!(script.wake_pending());
            assert!(script.frame(id));
        }
        let view = &script.handler().app().view;
        assert_eq!(
            view.surface().hit(Point::new(4.0, 36.0)).unwrap().hit,
            Some(385)
        );
        assert!(!view.layout().unwrap().needs_frame);
        assert!(!script.frame(id));
    }

    #[test]
    fn a_snapped_start_keeps_estimates_before_the_first_pixel() {
        let rows = TestList(Arc::new(
            (1..=261).map(|id| row(id, u8::from(id <= 257))).collect(),
        ));
        let (rows, _) = grow(&rows, 0, 1);
        let (pool, mut script) = page_with_rows(0.0, rows);
        let id = script.windows()[0];
        let scale = script.window(id).unwrap().scale();
        let app = script.handler_mut().app_mut();
        app.prefix = 0.0;
        app.flow.set_offset(8.0);
        assert!(script.frame(id));
        assert_eq!(pool.queued(), 4, "the leading estimates are clipped");
        // snapping the origin up leaves a positive content offset.
        let app = script.handler_mut().app_mut();
        app.prefix = 0.75 / f64::from(scale);
        app.flow.set_offset(0.0);
        script.send(id, Event::Visibility(true));
        assert!(script.frame(id));
        for batch in [132, 128, 1] {
            assert_eq!(pool.run_pending(usize::MAX), batch);
            assert!(script.wake_pending());
            assert!(script.frame(id));
        }
        let view = &script.handler().app().view;
        assert_eq!(
            view.surface().hit(Point::new(4.0, 4.0)).unwrap().hit,
            Some(1)
        );
        assert!(!view.layout().unwrap().needs_frame);
        assert!(!script.frame(id));
    }

    #[test]
    fn partial_exposure_can_reach_a_zero_beyond_the_last_overscan_row() {
        for warm in [false, true] {
            let rows = TestList(Arc::new(vec![row(1, 0), row(2, 0), row(3, 1)]));
            let (rows, _) = grow(&rows, 2, 1);
            let (pool, mut script) = page_with_rows(0.0, rows);
            let id = script.windows()[0];
            let scale = Scale(script.window(id).unwrap().scale());
            let app = script.handler_mut().app_mut();
            app.prefix = 64.0;
            app.resolved_prefix = Some(12.0);
            if warm {
                let surface = app.view.surface_mut();
                surface.scroll_to_top();
                let view = Rect { h: 32.0, ..VIEW };
                surface.layout(view, scale, BUDGET);
                assert_eq!(pool.run_pending(usize::MAX), 2);
                assert!(!surface.layout(view, scale, BUDGET).needs_frame);
            }
            assert!(script.frame(id));
            if !warm {
                assert_eq!(pool.run_pending(usize::MAX), 2);
                assert!(script.wake_pending());
            }
            assert!(script.frame(id));
            assert!(!script.frame(id), "the worker owns the next step");
            assert_eq!(pool.run_pending(usize::MAX), 1);
            assert!(script.wake_pending());
            assert!(script.frame(id));
            let view = &script.handler().app().view;
            assert_eq!(
                view.surface().hit(Point::new(4.0, 78.0)).unwrap().hit,
                Some(3)
            );
            assert!(!view.layout().unwrap().needs_frame);
            assert!(!script.frame(id));
        }
    }

    #[test]
    fn repeated_partial_exposure_admits_positive_rows_past_overscan() {
        let rows = TestList(Arc::new((1..=84).map(|id| row(id, 1)).collect()));
        let (pool, mut script) = page_with_rows(1.0, rows);
        let id = script.windows()[0];
        let app = script.handler_mut().app_mut();
        app.prefix = 95.0;
        app.resolved_prefix = Some(12.0);
        assert!(script.frame(id));
        assert!(pool.queued() < 84);
        assert!(script.frame(id));
        assert_eq!(pool.queued(), 84);
        assert!(!script.frame(id));
        assert_eq!(pool.run_pending(usize::MAX), 84);
        assert!(script.wake_pending());
        assert!(script.frame(id));
        assert!(!script.frame(id));
        let view = &script.handler().app().view;
        assert_eq!(
            view.surface().hit(Point::new(4.0, 95.5)).unwrap().hit,
            Some(84)
        );
        let app = script.handler_mut().app_mut();
        app.prefix = f64::from(VIEW.h);
        app.resolved_prefix = None;
        script.send(id, Event::Visibility(true));
        assert!(script.frame(id));
        assert!(
            script
                .handler()
                .app()
                .view
                .surface()
                .shown_rows()
                .next()
                .is_none()
        );
        assert_eq!(pool.queued(), 0);
        assert!(!script.frame(id));
    }

    #[test]
    fn a_span_with_no_painted_pixel_can_grow_from_a_worker_wake() {
        for middle in [0.0, TINY] {
            let (pool, mut script) = page(middle);
            let id = script.windows()[0];
            assert!(script.frame(id));
            assert_eq!(pool.queued(), 0, "the span starts below the page clip");
            assert!(!script.frame(id));
            script.handler_mut().app_mut().prefix = 12.0;
            script.send(id, Event::Visibility(true));
            assert!(script.frame(id));
            for batch in [128, 128, 1] {
                let view = &script.handler().app().view;
                let layout = view.layout().unwrap();
                assert!(layout.needs_frame && layout.awaiting_worker);
                assert_eq!(layout.visible_rows, 0);
                assert_eq!(view.surface().shown_rows().count(), 0);
                assert!(view.surface().hit(Point::new(2.0, 14.0)).is_none());
                assert!(!script.frame(id));
                assert_eq!(pool.run_pending(usize::MAX), batch);
                assert!(script.wake_pending());
                assert!(script.frame(id));
            }
            let view = &script.handler().app().view;
            assert_eq!(
                view.surface().hit(Point::new(2.0, 14.0)).unwrap().hit,
                Some(257)
            );
            assert!(!view.layout().unwrap().needs_frame);
            assert!(!script.frame(id));
        }
    }

    #[test]
    fn a_sibling_can_expose_a_zero_span_between_work_and_placement() {
        let (pool, mut script) = page(0.0);
        let id = script.windows()[0];
        // the sibling declares the same provisional estimate every frame.
        script.handler_mut().app_mut().resolved_prefix = Some(12.0);
        assert!(script.frame(id));
        assert_eq!(pool.queued(), 0, "placement only");
        let layout = script.handler().app().view.layout().unwrap();
        assert!(layout.needs_frame && !layout.awaiting_worker);
        assert!(script.frame(id));
        for batch in [128, 128, 1] {
            assert!(!script.frame(id));
            assert_eq!(pool.run_pending(usize::MAX), batch);
            assert!(script.wake_pending());
            assert!(script.frame(id));
        }
        let view = &script.handler().app().view;
        assert_eq!(
            view.surface().hit(Point::new(2.0, 14.0)).unwrap().hit,
            Some(257)
        );
        assert!(!view.layout().unwrap().needs_frame);
        assert!(!script.frame(id));
    }

    #[test]
    fn masking_the_origin_parks_measurements_until_it_is_exposed_again() {
        let (pool, mut script) = page(TINY);
        let id = script.windows()[0];
        script.handler_mut().app_mut().prefix = 12.0;
        assert!(script.frame(id));
        let masked = Rect { y: 16.0, ..VIEW };
        script.handler_mut().app_mut().mask = Some(masked);
        script.send(id, Event::Visibility(true));
        assert!(script.frame(id));
        assert_eq!(pool.run_pending(usize::MAX), 128);
        assert!(!script.wake_pending());
        assert!(!script.frame(id));
        script.handler_mut().app_mut().mask = Some(VIEW);
        script.send(id, Event::Visibility(true));
        assert!(script.frame(id));
        assert_eq!(pool.run_pending(usize::MAX), 128);
        assert!(script.wake_pending());
        script.handler_mut().app_mut().prefix = f64::from(VIEW.h);
        assert!(script.frame(id));
        assert_eq!(pool.queued(), 0);
        let view = &script.handler().app().view;
        assert!(view.surface().shown_viewport().is_empty());
        assert_eq!(view.surface().shown_rows().count(), 0);
        assert!(!view.layout().unwrap().needs_frame);
        assert!(!script.frame(id));
    }
}

#[test]
fn a_failed_estimate_leaves_the_next_measurement_batch_free() {
    struct FailsLast;

    impl Prepare for FailsLast {
        type Row = R;
        fn estimate(&self, _: &R, _: f32) -> f32 {
            0.0
        }
        fn prepare(&self, row: &R, cx: &mut PrepareCx<'_>) -> Prepared {
            assert!(row.id != 128 || row.rev != 0, "deliberate failed estimate");
            Painter {
                middle: 0.0,
                inline: false,
            }
            .prepare(row, cx)
        }
    }

    let (pool, _, list) = fixture(256, 0.0, false);
    let mut surface = Surface::new(Arc::new(FailsLast), &pool);
    surface.set_rows(list.0.clone(), &crate::surface_support::everything(&list.0));
    for _ in 0..2 {
        let layout = surface.layout(VIEW, Scale(1.0), BUDGET);
        assert!(layout.needs_frame && layout.awaiting_worker);
        assert_eq!(pool.run_pending(usize::MAX), 128);
    }
    assert!(!surface.layout(VIEW, Scale(1.0), BUDGET).needs_frame);
    assert_eq!(surface.stats().failed_prepares, 1);
    let (next, changes) = grow(&list.0, 127, 1);
    surface.set_rows(next, &changes);
    assert!(surface.layout(VIEW, Scale(1.0), BUDGET).awaiting_worker);
    assert_eq!(pool.run_pending(usize::MAX), 1);
    assert_eq!(surface.layout(VIEW, Scale(1.0), BUDGET).visible_rows, 1);
}

#[test]
fn failed_zero_estimates_retry_only_after_leaving_the_window() {
    struct FailedChildren;
    impl Prepare for FailedChildren {
        type Row = R;
        fn estimate(&self, row: &R, _: f32) -> f32 {
            if row.depth == 0 { 32.0 } else { 0.0 }
        }
        fn allow_inline(&self, _: &R) -> bool {
            false
        }
        fn prepare(&self, row: &R, cx: &mut PrepareCx<'_>) -> Prepared {
            assert_eq!(row.depth, 0, "failed child");
            let height = 32.0;
            let chunk = cx.builder.finish(Size::new(cx.width, height), cx.arena);
            Prepared { height, chunk }
        }
    }

    for count in [1, 257] {
        let (pool, _, list) = fixture(count, 0.0, true);
        let mut surface = Surface::new(Arc::new(FailedChildren), &pool);
        surface.set_rows(list.0.clone(), &crate::surface_support::everything(&list.0));
        surface.scroll_to_top();
        for cycle in 1..=4 {
            for _ in 0..8 {
                let layout = surface.layout(VIEW, Scale(1.0), BUDGET);
                if !layout.needs_frame {
                    break;
                }
                assert!(pool.run_pending(usize::MAX) <= 130);
            }
            for h in [80.0, 96.0] {
                let layout = surface.layout(Rect { h, ..VIEW }, Scale(1.0), BUDGET);
                assert!(!layout.needs_frame);
            }
            assert_eq!(pool.queued(), 0);
            assert_eq!(surface.stats().failed_prepares, (count * cycle) as u64);
            if cycle == 1 {
                surface.set_folded(1, true);
                assert!(!surface.layout(VIEW, Scale(1.0), BUDGET).needs_frame);
                surface.set_folded(1, false);
            } else if cycle == 2 {
                let small = Rect { h: 16.0, ..VIEW };
                assert!(!surface.layout(small, Scale(1.0), BUDGET).needs_frame);
            } else if cycle == 3 {
                // return before the first resized prepare even runs.
                let wide = Rect {
                    w: VIEW.w + 1.0,
                    ..VIEW
                };
                assert!(surface.layout(wide, Scale(1.0), BUDGET).needs_frame);
            }
        }
    }

    let (pool, _, list) = fixture(1, 0.0, true);
    let mut surface = Surface::new(Arc::new(FailedChildren), &pool);
    surface.set_rows(list.0.clone(), &crate::surface_support::everything(&list.0));
    surface.layout(VIEW, Scale(1.0), BUDGET);
    assert_eq!(pool.run_pending(usize::MAX), 3);
    // a late failure absorbed while the row is folded has already expired.
    surface.set_folded(1, true);
    assert!(!surface.layout(VIEW, Scale(1.0), BUDGET).needs_frame);
    surface.set_folded(1, false);
    assert!(surface.layout(VIEW, Scale(1.0), BUDGET).needs_frame);
    assert_eq!(pool.run_pending(usize::MAX), 1);
    assert!(!surface.layout(VIEW, Scale(1.0), BUDGET).needs_frame);
    assert_eq!(surface.stats().failed_prepares, 2);
}

#[test]
fn restoring_a_failed_batch_does_not_hide_a_later_zero_estimate() {
    use crate::surface_support::{TestRow, everything, insert, rows};
    struct Resize;

    impl Prepare for Resize {
        type Row = R;
        fn estimate(&self, row: &R, _: f32) -> f32 {
            if row.id <= 128 { 0.5 } else { 0.0 }
        }
        fn prepare(&self, row: &R, cx: &mut PrepareCx<'_>) -> Prepared {
            assert!(row.id > 128 || cx.width <= VIEW.w, "resize failed");
            let height = if row.id <= 128 { 0.5 } else { 8.0 };
            let chunk = cx.builder.finish(Size::new(cx.width, height), cx.arena);
            Prepared { height, chunk }
        }
    }

    for restore_revision in [false, true] {
        let pool = Rig::new().inline_pool();
        let mut surface = Surface::new(Arc::new(Resize), &pool);
        let original = rows(128);
        surface.set_rows(original.clone(), &everything(&original));
        let scale = Scale(1.0);
        let wide = Rect { w: 801.0, ..VIEW };
        for rect in [VIEW, wide] {
            assert!(surface.layout(rect, scale, Duration::ZERO).awaiting_worker);
            assert_eq!(pool.run_pending(usize::MAX), 128);
            assert!(!surface.layout(rect, scale, Duration::ZERO).needs_frame);
        }
        assert_eq!(surface.stats().failed_prepares, 128);
        let rect = if restore_revision {
            let changed = TestList(Arc::new(
                original
                    .0
                    .iter()
                    .map(|row| R(Arc::new(TestRow { rev: 1, ..**row })))
                    .collect(),
            ));
            let edits = [Change {
                old: 0..128,
                new: 0..128,
            }];
            surface.set_rows(changed, &edits);
            surface.set_rows(original.clone(), &edits);
            wide
        } else {
            VIEW
        };
        let (next, changes) = insert(&original, 128, vec![row(129, 0)]);
        surface.set_rows(next, &changes);
        for _ in 0..3 {
            let layout = surface.layout(rect, scale, Duration::ZERO);
            if !layout.needs_frame {
                break;
            }
            assert!(pool.run_pending(usize::MAX) <= 1);
        }
        let layout = surface.layout(rect, scale, Duration::ZERO);
        assert_eq!(layout.visible_rows, 129);
        assert!(!layout.needs_frame);
        assert_eq!(surface.stats().failed_prepares, 128);
    }
}

struct Mixed {
    fail: bool,
}

impl Prepare for Mixed {
    type Row = R;

    fn estimate(&self, _: &R, _: f32) -> f32 {
        1.0
    }

    fn allow_inline(&self, row: &R) -> bool {
        if self.fail {
            row.id >= 512
        } else {
            row.id == 1
        }
    }

    fn prepare(&self, row: &R, cx: &mut PrepareCx<'_>) -> Prepared {
        assert!(!self.fail || row.id != 512, "last inline attempt failed");
        Painter {
            middle: 1.0,
            inline: true,
        }
        .prepare(row, cx)
    }
}

#[test]
fn a_failed_last_attempt_leaves_room_on_the_next_pass() {
    let (pool, _, list) = fixture(513, 1.0, false);
    let mut surface = Surface::new(Arc::new(Mixed { fail: true }), &pool);
    surface.set_rows(list.0.clone(), &crate::surface_support::everything(&list.0));
    let view = Rect { h: 513.0, ..VIEW };
    let first = surface.layout(view, Scale(1.0), BUDGET);
    assert!(first.needs_frame && !first.awaiting_worker);
    assert_eq!(surface.stats().failed_prepares, 1);
    let next = surface.layout(view, Scale(1.0), BUDGET);
    assert!(next.awaiting_worker);
    assert_eq!(surface.stats().prepares_inline, 1);
    assert_eq!(pool.run_pending(usize::MAX), 511);
    assert!(surface.layout(view, Scale(1.0), BUDGET).needs_frame);
    let settled = surface.layout(view, Scale(1.0), BUDGET);
    assert!(!settled.needs_frame);
    assert_eq!(settled.placeholders, 1);
}

#[test]
fn a_full_resize_batch_cannot_forget_a_failed_inline_row() {
    struct Tail;
    impl Prepare for Tail {
        type Row = R;

        fn estimate(&self, _: &R, _: f32) -> f32 {
            1.0
        }

        fn allow_inline(&self, row: &R) -> bool {
            row.id > 512
        }

        fn prepare(&self, row: &R, cx: &mut PrepareCx<'_>) -> Prepared {
            assert!(row.id <= 512, "deliberate inline failure");
            let chunk = cx.builder.finish(Size::new(cx.width, 1.0), cx.arena);
            Prepared { height: 1.0, chunk }
        }
    }

    for tail in [1_u16, 129] {
        let (pool, _, list) = fixture(512 + usize::from(tail), 1.0, false);
        let mut surface = Surface::new(Arc::new(Tail), &pool);
        surface.set_rows(list.0.clone(), &crate::surface_support::everything(&list.0));
        surface.set_clock(Arc::new(|| Duration::ZERO));
        surface.set_reach(0.0, 0.0, 0.0);
        surface.scroll_to_top();
        let original = Rect { h: 512.0, ..VIEW };
        drain(&pool, &mut surface, original);
        let resized = Rect {
            w: 801.0,
            h: 512.0 + f32::from(tail),
            ..VIEW
        };
        surface.layout(resized, Scale(1.0), BUDGET);
        assert_eq!(pool.queued(), 512);
        assert_eq!(surface.stats().failed_prepares, u64::from(tail));
        surface.layout(resized, Scale(1.0), BUDGET);
        assert_eq!(surface.stats().failed_prepares, u64::from(tail));
        drain(&pool, &mut surface, resized);
        let layout = surface.layout(resized, Scale(1.0), BUDGET);
        assert!(!layout.needs_frame);
        assert_eq!(layout.placeholders, u32::from(tail));
        assert_eq!(surface.stats().failed_prepares, u64::from(tail));
        drain(
            &pool,
            &mut surface,
            Rect {
                h: 512.0,
                ..resized
            },
        );
        drain(&pool, &mut surface, resized);
        assert_eq!(surface.stats().failed_prepares, 2 * u64::from(tail));
    }
}

#[test]
fn a_failed_inline_row_can_leave_the_sample_before_scheduling() {
    struct Shift;
    impl Prepare for Shift {
        type Row = R;
        fn estimate(&self, _: &R, _: f32) -> f32 {
            0.125
        }
        fn allow_inline(&self, row: &R) -> bool {
            matches!(row.id, 5 | 509)
        }
        fn prepare(&self, row: &R, cx: &mut PrepareCx<'_>) -> Prepared {
            assert_ne!(row.id, 509, "deliberate failed sample");
            let height = if row.id == 5 { 0.25 } else { 0.125 };
            let chunk = cx.builder.finish(Size::new(cx.width, height), cx.arena);
            Prepared { height, chunk }
        }
    }
    let (pool, _, list) = fixture(768, 0.125, false);
    let mut surface = Surface::new(Arc::new(Shift), &pool);
    surface.set_rows(list.0.clone(), &crate::surface_support::everything(&list.0));
    surface.set_clock(Arc::new(|| Duration::ZERO));
    surface.scroll_to_top();
    surface.layout(VIEW, Scale(1.0), BUDGET);
    assert_eq!(surface.stats().failed_prepares, 1);
    assert!(!surface.shown_rows().any(|row| row.id == 509));
    drain(&pool, &mut surface, VIEW);
    assert_eq!(surface.stats().failed_prepares, 1);
}

#[test]
fn a_full_batch_of_worker_only_blanks_parks_before_a_stale_chunk() {
    let (pool, _, list) = fixture(513, 1.0, false);
    let mut surface = Surface::new(Arc::new(Mixed { fail: false }), &pool);
    surface.set_rows(list.0.clone(), &crate::surface_support::everything(&list.0));
    surface.scroll_to_top();
    surface.layout(Rect { h: 1.0, ..VIEW }, Scale(1.0), BUDGET);
    let view = Rect {
        h: 513.0,
        w: 801.0,
        ..VIEW
    };
    let held = surface.layout(view, Scale(1.0), BUDGET);
    assert_eq!(held.placeholders, 512);
    assert!(held.awaiting_worker);
    assert_eq!(pool.run_pending(usize::MAX), 512);
    assert!(surface.layout(view, Scale(1.0), BUDGET).needs_frame);
    assert!(surface.layout(view, Scale(1.0), BUDGET).awaiting_worker);
    assert_eq!(pool.run_pending(usize::MAX), 1);
    assert!(!surface.layout(view, Scale(1.0), BUDGET).needs_frame);
}

fn drain<L: RowList, P: Prepare<Row = L::Row>>(
    pool: &ev_ui::surface::Pool,
    surface: &mut Surface<L, P>,
    viewport: Rect,
) {
    for _ in 0..512 {
        let layout = surface.layout(viewport, Scale(1.0), BUDGET);
        assert!(pool.queued() <= 512);
        if !layout.needs_frame {
            assert_eq!(pool.queued(), 0);
            return;
        }
        pool.run_pending(usize::MAX);
    }
    panic!("measurements did not settle");
}

#[test]
fn a_bulk_removal_hands_off_its_chunks_before_the_next_layout() {
    let (pool, mut surface, list) = fixture(5000, TINY, true);
    drain(&pool, &mut surface, VIEW);
    assert!(surface.stats().chunks_retained > 4096);
    let (empty, changes) = crate::surface_support::remove(&list.0, 0..list.len());
    surface.set_rows(Counted(empty, list.1), &changes);
    assert_eq!(surface.spent_waiting(), 0);
    // even after the pool releases the removed chunks, the last frame
    // still owns its presentation until layout replaces it.
    pool.run_pending(0);
    assert_eq!(surface.hit(Point::new(4.0, 1.0)).unwrap().id, 1);
    assert_eq!(surface.layout(VIEW, Scale(1.0), BUDGET).visible_rows, 0);
}

#[test]
fn an_all_zero_estimate_can_grow_after_measurement_revision_or_resize() {
    let (pool, mut surface, list) = fixture(5000, 0.0, false);
    drain(&pool, &mut surface, VIEW);
    assert_eq!(surface.stats().prepares_pool, 5000);
    assert_eq!(surface.stats().chunks_retained, 0);
    assert_eq!(surface.shown_rows().count(), 0);
    assert!(surface.hit(Point::new(4.0, 1.0)).is_none());
    // a changed revision at the end must be found without scanning the run.
    let (next, changes) = grow(&list.0, 4999, 1);
    surface.set_rows(Counted(next, list.1), &changes);
    surface.reset_index_steps();
    drain(&pool, &mut surface, VIEW);
    assert!(surface.index_steps() < 2000);
    assert_eq!(surface.stats().prepares_pool, 5001);
    assert_hit(&surface, 4.0, 5000);
    drain(&pool, &mut surface, Rect { w: 799.0, ..VIEW });
    assert_hit(&surface, 4.0, 1000);
    assert_hit(&surface, 12.0, 5000);
}

#[test]
fn a_subpixel_hit_resolves_exactly_and_cannot_cross_a_frozen_gap() {
    let (pool, mut surface, _) = fixture(5000, TINY, true);
    drain(&pool, &mut surface, VIEW);
    let y = 32.0 + 222.5 * TINY;
    assert_eq!(surface.hit(Point::new(4.0, y)).unwrap().id, 224);
    surface.set_folded(1, true);
    assert!(surface.hit(Point::new(4.0, y)).is_none());
    assert_hit(&surface, 48.0, 5002);
    surface.layout(VIEW, Scale(1.0), BUDGET);
    assert_hit(&surface, y, 5002);
}

#[test]
fn a_restored_revision_does_not_keep_an_unsampled_row_pending() {
    let (pool, mut surface, list) = fixture(5000, TINY, true);
    drain(&pool, &mut surface, VIEW);
    let (changed, edits) = grow(&list.0, 223, 1);
    surface.set_rows(Counted(changed, list.1.clone()), &edits);
    surface.set_rows(list, &edits);
    let layout = surface.layout(VIEW, Scale(1.0), BUDGET);
    assert_eq!(
        surface
            .hit(Point::new(4.0, 32.0 + 222.5 * TINY))
            .unwrap()
            .id,
        224
    );
    assert_eq!(pool.queued(), 0);
    assert!(!layout.needs_frame);
}

#[test]
fn a_restored_zero_or_overscan_revision_can_settle() {
    for (height, at) in [(0.0, 4999), (1.0, 129)] {
        let (pool, mut surface, list) = fixture(5000, height, false);
        surface.scroll_to_top();
        drain(&pool, &mut surface, VIEW);
        let (changed, edits) = grow(&list.0, at, 1);
        surface.set_rows(Counted(changed, list.1.clone()), &edits);
        surface.set_rows(list, &edits);
        drain(&pool, &mut surface, VIEW);
        assert!(!surface.layout(VIEW, Scale(1.0), BUDGET).needs_frame);
    }
}

#[test]
fn retiring_distant_chunks_on_a_quiet_frame_preserves_subpixel_hits() {
    let (pool, mut surface, _) = fixture(50_000, 0.125, false);
    surface.set_reach(0.0, 0.0, 1000.0);
    surface.scroll_to_top();
    drain(&pool, &mut surface, VIEW);
    surface.scroll_to(Anchor::Tail);
    drain(&pool, &mut surface, VIEW);
    let tail = 50_000 - 768 + 2;
    assert_eq!(surface.hit(Point::new(4.0, 0.1875)).unwrap().id, tail);
    let rect = surface.presented_rect(tail).unwrap();
    // finish the broad sweep before starting a narrow one at the top.
    for _ in 0..55 {
        assert!(!surface.layout(VIEW, Scale(1.0), BUDGET).needs_frame);
    }
    let retained = surface.stats().chunks_retained;
    surface.set_reach(0.0, 0.0, 3.0);
    for _ in 0..55 {
        assert!(!surface.layout(VIEW, Scale(1.0), BUDGET).needs_frame);
    }
    assert!(surface.stats().chunks_retained < retained);
    assert_eq!(surface.presented_rect(tail), Some(rect));
    assert_eq!(surface.hit(Point::new(4.0, 0.1875)).unwrap().id, tail);
}

#[test]
fn a_parked_pool_keeps_unsampled_hover_geometry() {
    let (pool, mut surface, list) = fixture(768, 0.125, false);
    assert!(surface.layout(VIEW, Scale(1.0), BUDGET).awaiting_worker);
    let queued = pool.queued();
    assert!(queued > 0);
    check_unsampled_geometry(&surface, 9, 1.0);
    assert_eq!(pool.queued(), queued);
    let (next, changes) = grow(&list.0, 8, 1);
    surface.set_rows(Counted(next, list.1), &changes);
    assert!(surface.hit(Point::new(4.0, 1.0)).is_none());
    assert_eq!(surface.presented_rect(9), None);
}

fn check_unsampled_geometry<L: RowList, P: Prepare<Row = L::Row>>(
    surface: &Surface<L, P>,
    id: u64,
    y: f32,
) {
    assert!(!surface.shown_rows().any(|row| row.id == id));
    let hit = surface.hit(Point::new(4.0, y)).unwrap();
    assert_eq!((hit.id, hit.present, hit.hit), (id, true, None));
    assert_eq!(hit.local, Point::new(4.0, 0.0));
    assert!(!surface.hit_is_current(&hit));
    assert_eq!(
        surface.presented_rect(id),
        Some(Rect::new(0.0, y, VIEW.w, 0.125))
    );
}

#[test]
fn an_empty_snapshot_diff_preserves_only_current_sampled_geometry() {
    let (pool, mut surface, list) = fixture(768, 0.125, false);
    drain(&pool, &mut surface, VIEW);
    surface.set_rows(list.clone(), &[]);
    check_unsampled_geometry(&surface, 9, 1.0);
    let (next, edits) = grow(&list.0, 8, 1);
    let changed = Counted(next, list.1);
    surface.set_rows(changed.clone(), &edits);
    surface.set_rows(changed, &[]);
    assert!(surface.hit(Point::new(4.0, 1.0)).is_none());
    assert_eq!(surface.presented_rect(9), None);
}

#[test]
fn a_same_height_worker_preserves_hover_during_staged_reflow() {
    check_held_reflow(1, false);
}

#[test]
fn a_height_change_revokes_hover_even_after_a_same_height_worker() {
    // the painter grows row 1000 at widths below 800.
    check_held_reflow(1000, true);
}

fn check_held_reflow(first: u64, grows: bool) {
    let (pool, mut surface, list) = fixture(usize::try_from(first).unwrap() + 767, 0.125, false);
    surface.scroll_to(Anchor::Row {
        id: first,
        offset: 0.0,
    });
    drain(&pool, &mut surface, VIEW);
    let mut view = ev_ui::SurfaceView::new(ev_ui::Id::new("rows"), surface);
    let mut rig = crate::common::Rig::new(VIEW.w, VIEW.h, 1.0, |_| {});
    rig.app().paint = Some(Box::new(move |cx| {
        view.stage_reflow(cx, VIEW);
        assert!(view.reflow_ready());
        view.surface_mut().set_rows(list.clone(), &[]);
        assert!(!view.reflow_ready());
        check_unsampled_geometry(view.surface(), first + 8, 1.0);
        let narrow = Rect { w: 799.0, ..VIEW };
        view.stage_reflow(cx, narrow);
        for _ in 0..2 {
            assert_eq!(pool.run_pending(1), 1);
            view.stage_reflow(cx, narrow);
            assert!(!view.reflow_ready());
            assert_eq!(view.surface().shown_viewport(), VIEW);
            if grows {
                assert_eq!(view.surface().row_top(first + 1), Some(8.0));
                assert!(view.surface().hit(Point::new(4.0, 1.0)).is_none());
                assert_eq!(view.surface().presented_rect(first + 8), None);
            } else {
                check_unsampled_geometry(view.surface(), first + 8, 1.0);
            }
        }
    }));
    rig.send(ev_host::Event::Visibility(true));
    assert!(rig.frame());
}

fn with_held_view<L: RowList, P: Prepare<Row = L::Row>>(
    surface: Surface<L, P>,
    scale: f32,
    mut paint: impl FnMut(&mut ev_ui::SurfaceView<L, P>, &mut ev_ui::PaintCx<'_>) + 'static,
) -> crate::common::Rig {
    use ev_ui::{Id, Style, SurfaceView};
    use std::cell::RefCell;
    use std::rc::Rc;

    let view = Rc::new(RefCell::new(SurfaceView::new(Id::new("rows"), surface)));
    let declared = view.clone();
    let mut rig = crate::common::Rig::new(VIEW.w, VIEW.h, scale, move |ui| {
        ui.container(Id::new("root"), &Style::column().grow(), |ui| {
            declared.borrow_mut().declare(ui);
        });
    });
    rig.app().paint = Some(Box::new(move |cx| paint(&mut view.borrow_mut(), cx)));
    rig.send(ev_host::Event::Visibility(true));
    assert!(rig.frame());
    rig
}

fn check_held_grid(y: f32, scale: u16, width: f32) {
    let (pool, mut surface, _) = fixture(768, 0.125, false);
    drain(&pool, &mut surface, Rect { y, ..VIEW });
    with_held_view(surface, f32::from(scale), move |view, cx| {
        view.stage_reflow(cx, Rect { w: width, ..VIEW });
        assert!(!view.reflow_ready());
        let mut clips = Vec::new();
        view.paint_with_layout_width(cx, None, true, |_, id, chunk, frame, slot| {
            assert_eq!(chunk.size().w, VIEW.w);
            let [_, top, _, height] = frame.slots()[slot.0 as usize].clip;
            clips.push((id, top, top + height));
        });
        assert_eq!(view.surface().shown_viewport(), VIEW);
        assert!(!view.reflow_ready());
        for n in 0..96 * scale {
            let center = (f32::from(n) + 0.5) / f32::from(scale);
            let expected = 1 + u64::from((8 * n + 4) / scale);
            let covered = clips
                .iter()
                .find(|(_, top, end)| *top <= center && center < *end);
            assert_eq!(covered.map(|r| r.0), Some(expected), "center={center}");
            assert_hit(view.surface(), center, expected);
        }
    });
}

#[test]
fn a_held_view_covers_the_new_device_scale() {
    check_held_grid(0.0, 2, 800.0);
}

#[test]
fn a_held_view_covers_a_fractional_move_at_the_published_width() {
    check_held_grid(-0.25, 1, 799.0);
}

#[test]
fn a_moved_held_view_projects_hit_and_drawn_tops_identically() {
    for count in [12, 768] {
        let mut heights = vec![0.14, 0.860_000_1];
        heights.resize(count, 0.125);
        let surface = measured_heights(heights, Rect { y: 32.0, ..VIEW }, Scale(1.0));
        with_held_view(surface, 1.0, |view, cx| {
            view.paint_with_layout_width(cx, None, true, |_, _, _, _, _| {});
            let point = Point::new(4.0, 1.0);
            let hit = view.surface().hit(point).unwrap();
            assert_eq!(hit.id, 2);
            assert!(
                view.surface()
                    .presented_rect(hit.id)
                    .unwrap()
                    .contains(point)
            );
        });
    }
}

#[test]
fn a_held_view_does_not_publish_ready_chunks_before_commit() {
    let (pool, mut surface, _) = fixture(768, 0.125, false);
    drain(&pool, &mut surface, VIEW);
    with_held_view(surface, 2.0, move |view, cx| {
        let stage = Rect { w: 799.0, ..VIEW };
        view.stage_reflow(cx, stage);
        pool.run_pending(usize::MAX);
        view.stage_reflow(cx, stage);
        assert!(view.reflow_ready());
        view.paint_with_layout_width(cx, None, true, |_, _, chunk, _, _| {
            assert_eq!(chunk.size().w, VIEW.w);
        });
        assert!(!view.surface().shown_rows().any(|row| row.id == 3));
        check_unsampled_geometry(view.surface(), 3, 0.25);
        assert!(view.reflow_ready());
        view.commit_reflow();
        assert_eq!(view.surface().shown_viewport(), stage);
        assert_hit(view.surface(), 0.25, 3);
    });
}

#[test]
fn a_revisited_grid_never_uses_a_staged_chunk_to_fill_an_old_sample() {
    let (pool, mut surface, _) = fixture(768, 0.125, false);
    drain(&pool, &mut surface, VIEW);
    assert_hit(&surface, 0.5, 5);
    let mut first = true;
    let mut rig = with_held_view(surface, 2.0, move |view, cx| {
        if first {
            assert_eq!(cx.scale(), Scale(2.0));
            let stage = Rect { w: 799.0, ..VIEW };
            view.stage_reflow(cx, stage);
            pool.run_pending(usize::MAX);
            view.stage_reflow(cx, stage);
            assert!(view.reflow_ready());
        }
        let before = cx.frame().mid_instances().len();
        view.paint_with_layout_width(cx, None, true, |_, _, chunk, _, _| {
            assert_eq!(chunk.size().w, VIEW.w);
        });
        assert_eq!(view.surface().shown_viewport(), VIEW);
        if !first {
            assert_eq!(cx.scale(), Scale(1.0));
            let frame = cx.frame();
            assert!(frame.mid_instances()[before..].iter().any(|(_, slot)| {
                let [_, y, _, h] = frame.slots()[slot.0 as usize].clip;
                y <= 0.5 && y + h > 0.5
            }));
            check_unsampled_geometry(view.surface(), 5, 0.5);
        }
        first = false;
    });
    rig.send(crate::common::events::resized(VIEW.w, VIEW.h, 1.0));
    assert!(rig.frame());
}

#[test]
fn a_held_view_fills_gaps_without_sampling_a_changed_snapshot() {
    let (pool, mut surface, list) = fixture(768, 0.125, false);
    drain(&pool, &mut surface, VIEW);
    let (next, changes) = crate::surface_support::remove(&list.0, 0..767);
    surface.set_rows(Counted(next, list.1), &changes);
    with_held_view(surface, 2.0, |view, cx| {
        view.stage_reflow(cx, VIEW);
        let before = cx.frame().mid_instances().len();
        view.paint_with_layout_width(cx, None, true, |_, id, _, _, _| {
            assert!(id == 1 || id == 768 || id % 8 == 5);
        });
        let frame = cx.frame();
        let gaps = &frame.mid_instances()[before..];
        assert!(gaps.iter().any(|(_, slot)| {
            let [_, top, _, height] = frame.slots()[slot.0 as usize].clip;
            top <= 0.25 && top + height > 0.25
        }));
        assert!(view.surface().hit(Point::new(4.0, 0.25)).is_none());
        let old = view.surface().hit(Point::new(4.0, 0.5)).unwrap();
        assert_eq!((old.id, old.present, old.hit), (5, false, Some(5)));
    });
}

struct Labels {
    inline: bool,
    failed: u64,
}

impl Prepare for Labels {
    type Row = R;
    fn estimate(&self, _: &R, _: f32) -> f32 {
        0.125
    }
    fn allow_inline(&self, _: &R) -> bool {
        self.inline
    }
    fn prepare(&self, row: &R, cx: &mut PrepareCx<'_>) -> Prepared {
        assert_ne!(row.id, self.failed, "deliberate failed label");
        cx.builder.use_atlas(cx.atlas);
        let chunk = cx.builder.finish(Size::new(cx.width, 0.125), cx.arena);
        Prepared {
            height: 0.125,
            chunk,
        }
    }
}

#[test]
fn expanding_the_view_keeps_a_failed_row_beyond_the_first_measurement_batch() {
    use crate::surface_support::{everything, rows};
    for (inline, failed, reach) in [(false, 250, 0.0), (true, 250, 0.0), (false, 314, 1.0)] {
        let pool = Rig::new().inline_pool();
        let mut surface = Surface::new(Arc::new(Labels { inline, failed }), &pool);
        let list = rows(768);
        surface.set_rows(list.clone(), &everything(&list));
        surface.set_reach(0.0, reach, reach);
        let anchor = Anchor::Row {
            id: 249,
            offset: 0.0,
        };
        let small = Rect { h: 8.0, ..VIEW };
        surface.scroll_to(anchor);
        drain(&pool, &mut surface, small);
        assert_eq!(surface.stats().failed_prepares, 1);
        drain(&pool, &mut surface, VIEW);
        assert_eq!(surface.stats().failed_prepares, 1);
        assert_eq!(surface.stats().chunks_retained, 767);
        // leaving the window for real still permits one new attempt.
        surface.scroll_to_top();
        drain(&pool, &mut surface, small);
        surface.scroll_to(anchor);
        drain(&pool, &mut surface, small);
        assert_eq!(surface.stats().failed_prepares, 2);
    }
}

#[test]
fn a_full_visible_batch_keeps_a_skipped_failure_in_overscan() {
    use crate::surface_support::{everything, rows};
    struct FailOne(Heights, u64);
    impl Prepare for FailOne {
        type Row = R;
        fn estimate(&self, row: &R, width: f32) -> f32 {
            self.0.estimate(row, width)
        }
        fn allow_inline(&self, _: &R) -> bool {
            false
        }
        fn prepare(&self, row: &R, cx: &mut PrepareCx<'_>) -> Prepared {
            assert_ne!(row.id, self.1, "deliberate failed estimate");
            self.0.prepare(row, cx)
        }
    }

    // move a skipped row into overscan above or below 512 cold rows.
    for (dense, failed, first, next, above, below) in [
        (0..768, 767, 1, 769, 1.0, 0.0),
        (512..1280, 514, 513, 1, 0.0, 1.0),
    ] {
        let pool = Rig::new().inline_pool();
        let mut heights = vec![1.0; 1280];
        heights[dense].fill(0.125);
        let mut surface = Surface::new(Arc::new(FailOne(Heights(heights), failed)), &pool);
        let list = rows(1280);
        surface.set_rows(list.clone(), &everything(&list));
        surface.set_reach(0.0, 0.0, 0.0);
        let anchor = |id| Anchor::Row { id, offset: 0.0 };
        surface.scroll_to(anchor(first));
        drain(&pool, &mut surface, VIEW);
        assert!(!surface.shown_rows().any(|row| row.id == failed));
        assert_eq!(surface.stats().failed_prepares, 1);

        let full = Rect { h: 512.0, ..VIEW };
        surface.set_reach(above, below, 1.0);
        surface.scroll_to(anchor(next));
        let layout = surface.layout(full, Scale(1.0), BUDGET);
        assert_eq!(layout.placeholders, 512);
        assert_eq!(pool.run_pending(usize::MAX), 512);
        drain(&pool, &mut surface, full);
        assert_eq!(surface.stats().failed_prepares, 1);

        surface.set_reach(0.0, 0.0, 0.0);
        drain(&pool, &mut surface, full);
        surface.scroll_to(anchor(first));
        drain(&pool, &mut surface, VIEW);
        assert_eq!(surface.stats().failed_prepares, 2);
    }
}

#[test]
fn deferred_measurement_expansion_keeps_a_failed_overscan_row() {
    use crate::surface_support::{everything, rows};
    struct Failures;
    impl Prepare for Failures {
        type Row = R;
        fn estimate(&self, _: &R, _: f32) -> f32 {
            0.125
        }
        fn allow_inline(&self, _: &R) -> bool {
            false
        }
        fn prepare(&self, row: &R, cx: &mut PrepareCx<'_>) -> Prepared {
            assert!(row.id > 129 && row.id != 314, "deliberate failure");
            let chunk = cx.builder.finish(Size::new(cx.width, 0.125), cx.arena);
            Prepared {
                height: 0.125,
                chunk,
            }
        }
    }
    let pool = Rig::new().inline_pool();
    let mut surface = Surface::new(Arc::new(Failures), &pool);
    let list = rows(768);
    surface.set_rows(list.clone(), &everything(&list));
    surface.set_reach(0.0, 0.0, 0.0);
    surface.scroll_to_top();
    drain(&pool, &mut surface, Rect { h: 16.125, ..VIEW });
    assert_eq!(surface.stats().failed_prepares, 129);
    surface.set_reach(0.0, 1.0, 1.0);
    surface.scroll_to(Anchor::Row {
        id: 249,
        offset: 0.0,
    });
    drain(&pool, &mut surface, Rect { h: 8.0, ..VIEW });
    assert_eq!(surface.stats().failed_prepares, 130);
    drain(&pool, &mut surface, VIEW);
    assert_eq!(surface.stats().failed_prepares, 259);
}

#[test]
fn a_full_batch_of_deferred_failures_catches_up_before_new_attempts() {
    use crate::surface_support::{everything, rows};
    struct Panics(AtomicUsize);
    impl Prepare for Panics {
        type Row = R;
        fn estimate(&self, _: &R, _: f32) -> f32 {
            0.125
        }
        fn allow_inline(&self, _: &R) -> bool {
            true
        }
        fn prepare(&self, row: &R, _: &mut PrepareCx<'_>) -> Prepared {
            if row.id > 1536 {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
            panic!("deliberate failure");
        }
    }
    let pool = Rig::new().inline_pool();
    let painter = Arc::new(Panics(AtomicUsize::new(0)));
    let mut surface = Surface::new(painter.clone(), &pool);
    let list = rows(1664);
    surface.set_rows(list.clone(), &everything(&list));
    surface.set_clock(Arc::new(|| Duration::ZERO));
    surface.set_reach(0.0, 0.0, 0.0);
    surface.scroll_to_top();
    let small = Rect { h: 64.0, ..VIEW };
    drain(&pool, &mut surface, small);
    assert_eq!(surface.stats().failed_prepares, 512);
    surface.set_reach(0.0, 1.0, 1.0);
    surface.scroll_to(Anchor::Row {
        id: 513,
        offset: 0.0,
    });
    surface.layout(small, Scale(1.0), BUDGET);
    assert_eq!(pool.run_pending(usize::MAX), 512);
    drain(&pool, &mut surface, small);
    assert_eq!(surface.stats().failed_prepares, 1536);
    surface.scroll_to_top();
    let full = Rect { h: 208.0, ..VIEW };
    for budget in [Duration::ZERO, BUDGET, BUDGET] {
        let layout = surface.layout(full, Scale(1.0), budget);
        assert!(layout.needs_frame);
        assert!(pool.run_pending(usize::MAX) <= 128);
        assert_eq!(painter.0.load(Ordering::Relaxed), 0);
    }
    drain(&pool, &mut surface, full);
    assert_eq!(surface.stats().failed_prepares, 2176);
    assert_eq!(painter.0.load(Ordering::Relaxed), 128);
}

#[test]
fn stale_and_failed_chunks_keep_unsampled_geometry() {
    use crate::surface_support::{TextPrepare, bump_epoch, everything, rows};
    for inline in [false, true] {
        let atlas = ev_draw::atlas::Atlas::with_page_limit(512, 1);
        let pool = Rig::with_atlas(TextPrepare::new(), atlas.clone()).inline_pool();
        let mut surface = Surface::new(Arc::new(Labels { inline, failed: 10 }), &pool);
        let list = rows(768);
        surface.set_rows(list.clone(), &everything(&list));
        surface.scroll_to_top();
        drain(&pool, &mut surface, VIEW);
        assert_eq!(surface.stats().failed_prepares, 1);
        check_unsampled_geometry(&surface, 9, 1.0);
        // the second center now lands on failed row 10. even switching
        // back to the ordinary walk keeps it in the same window.
        let budget = if inline { BUDGET } else { Duration::ZERO };
        for h in [96.0, 96.0, 8.0] {
            for y in [0.375, 0.0] {
                let layout = surface.layout(Rect { y, h, ..VIEW }, Scale(1.0), budget);
                assert!(!layout.needs_frame);
                assert_eq!(pool.run_pending(usize::MAX), 0);
                assert_eq!(surface.stats().failed_prepares, 1);
            }
        }
        drain(&pool, &mut surface, VIEW);
        assert_eq!(surface.stats().failed_prepares, 1);
        bump_epoch(&atlas);
        check_unsampled_geometry(&surface, 9, 1.0);
        check_unsampled_geometry(&surface, 10, 1.125);
    }
}

#[test]
fn an_unsampled_neighbor_cannot_activate_an_invisible_action() {
    let (pool, mut surface, _) = fixture(5000, TINY, true);
    drain(&pool, &mut surface, VIEW);
    assert_hit(&surface, 32.5, 2050);
    let neighbor = surface.hit(Point::new(4.0, 32.5 - TINY / 2.0)).unwrap();
    assert_eq!(neighbor.id, 2049);
    assert!(!surface.shown_rows().any(|r| r.id == neighbor.id));
    assert_eq!(neighbor.hit, None);
    assert!(!surface.hit_is_current(&neighbor));
}

#[test]
fn a_sampled_view_reports_geometry_but_clicks_only_displayed_rows() {
    use std::cell::RefCell;
    use std::rc::Rc;

    use crate::common::events::{pointer_down, pointer_move, pointer_up};
    use ev_ui::{Id, Style, SurfaceView};

    for (count, height, omitted, shown) in [(768, 0.125, 9, 13), (50_000, TINY, 4097, 6145)] {
        let (pool, surface, _) = fixture(count, height, false);
        let view = Rc::new(RefCell::new(SurfaceView::new(Id::new("rows"), surface)));
        let seen = Rc::new(RefCell::new(Vec::new()));
        let (declared, responses) = (view.clone(), seen.clone());
        let mut rig = crate::common::Rig::new(VIEW.w, VIEW.h, 1.0, move |ui| {
            ui.container(Id::new("root"), &Style::column().grow(), |ui| {
                responses
                    .borrow_mut()
                    .push(declared.borrow_mut().declare(ui));
            });
        });
        let painted = view.clone();
        rig.app().paint = Some(Box::new(move |cx| painted.borrow_mut().paint(cx)));
        rig.send(ev_host::Event::Visibility(true));
        assert!(rig.frame());
        assert_eq!(view.borrow().surface().shown_viewport(), VIEW);
        for _ in 0..512 {
            if pool.run_pending(usize::MAX) == 0 {
                break;
            }
            assert!(rig.script.wake_pending());
            rig.settle();
        }
        assert_eq!(view.borrow().surface().stats().prepares_pool, count as u64);
        assert!(
            !view
                .borrow()
                .surface()
                .shown_rows()
                .any(|r| r.id == omitted)
        );
        for (x, y, id, region) in [
            (4.0, 1.0, omitted, None),
            (4.0, 1.5, shown, Some(shown)),
            (600.0, 1.5, shown, None),
        ] {
            seen.borrow_mut().clear();
            rig.send(pointer_move(x, y));
            rig.send(pointer_down(x, y));
            rig.settle();
            assert!(seen.borrow().iter().any(|r| r.response.pressed()));
            rig.send(pointer_up(x, y));
            rig.settle();
            let seen = seen.borrow();
            let released = seen.iter().find(|r| r.response.clicked()).unwrap();
            let hover = released.hover.as_ref().unwrap();
            assert_eq!((hover.id, hover.hit, hover.present), (id, region, true));
            assert_eq!(
                released.click.as_ref().map(|c| &c.hit),
                (id == shown).then_some(hover)
            );
        }
        // a drag belongs to the node even if the press was in a gap.
        seen.borrow_mut().clear();
        rig.send(pointer_down(4.0, 1.0));
        rig.send(pointer_move(32.0, 1.5));
        rig.settle();
        rig.send(pointer_up(32.0, 1.5));
        rig.settle();
        assert!(seen.borrow().iter().any(|r| r.response.drag().is_some()));
        assert!(seen.borrow().iter().all(|r| r.click.is_none()));
    }
}

#[test]
fn a_rounded_overlap_keeps_its_hit_when_appending_crosses_the_sampling_threshold() {
    let (pool, mut surface, list) = fixture(512, 0.1, false);
    drain(&pool, &mut surface, VIEW);
    let point = Point::new(4.0, 8.5);
    let covering: Vec<_> = surface
        .shown_rows()
        .filter(|row| row.rect.contains(point))
        .map(|row| row.id)
        .collect();
    assert_eq!(covering, [85, 86]);
    assert_hit(&surface, point.y, 86);

    let (next, changes) = crate::surface_support::insert(&list.0, list.len(), vec![row(513, 1)]);
    surface.set_rows(Counted(next, list.1), &changes);
    assert_hit(&surface, point.y, 86);
    drain(&pool, &mut surface, VIEW);
    assert!(surface.shown_rows().count() < 512);
    assert_hit(&surface, point.y, 86);
}

#[test]
fn sampled_actions_use_the_displayed_half_open_bounds() {
    let (pool, mut surface, _) = fixture(600, 0.1, false);
    drain(&pool, &mut surface, VIEW);
    for i in 0..60_u16 {
        let center = f32::from(i) + 0.5;
        assert_hit(&surface, center, 10 * u64::from(i) + 6);
    }
    // one logical center is 0.4 at this scale. its f32 projection is
    // slightly larger and coincides with the second row's top.
    let (pool, mut surface, _) = fixture(600, 0.4, false);
    surface.scroll_to_top();
    let view = Rect { h: 240.0, ..VIEW };
    surface.layout(view, Scale(1.25), BUDGET);
    pool.run_pending(usize::MAX);
    surface.layout(view, Scale(1.25), BUDGET);
    assert_hit(&surface, 0.4, 2);
}

#[test]
fn a_pixel_center_can_skip_a_run_of_rounded_empty_rectangles() {
    let (pool, mut surface, list) = fixture(5000, 1.0e-10, true);
    let (next, changes) = crate::surface_support::insert(&list.0, list.len(), vec![row(5003, 0)]);
    surface.set_rows(Counted(next, list.1), &changes);
    // the only device center falls exactly after the first bookend.
    let view = Rect {
        y: 32.0,
        h: 128.0,
        ..VIEW
    };
    let scale = Scale(1.0 / 128.0);
    surface.reset_index_steps();
    surface.layout(view, scale, BUDGET);
    assert!(surface.index_steps() < 2000);
    pool.run_pending(usize::MAX);
    surface.layout(view, scale, BUDGET);
    assert_hit(&surface, 64.0, 5002);
}

#[test]
fn collapsed_rows_after_a_pixel_cannot_displace_its_covering_row() {
    let view = Rect {
        y: 32.0,
        h: 128.0,
        ..VIEW
    };
    let scale = Scale(1.0 / 128.0);
    for (count, tiny) in [(5000, 1.0e-9), (50_000, 1.0e-10)] {
        let mut heights = vec![32.0_f32.next_down(), 0.000_004];
        heights.resize(count + 2, tiny);
        heights.push(32.0);
        let pool = Rig::new().inline_pool();
        let rows = crate::surface_support::rows(heights.len());
        let mut surface = Surface::new(Arc::new(Heights(heights)), &pool);
        surface.set_rows(rows.clone(), &crate::surface_support::everything(&rows));
        surface.reset_index_steps();
        surface.layout(view, scale, Duration::ZERO);
        let steps = surface.index_steps();
        eprintln!("collapsed rows={count}, steps={steps}");
        assert!(steps < 2000, "count={count}, steps={steps}");
        pool.run_pending(usize::MAX);
        surface.layout(view, scale, Duration::ZERO);
        let hit = surface.hit(Point::new(4.0, 64.0)).unwrap();
        assert_eq!((hit.id, hit.hit), (2, Some(2)));
    }
}

#[test]
fn dense_actions_follow_device_pixel_centers_at_a_fractional_origin() {
    let (pool, mut surface, _) = fixture(1024, 1.0 / 16.0, false);
    let view = Rect::new(0.0, 24.03125, 800.0, 64.0);
    for _ in 0..16 {
        if !surface.layout(view, Scale(4.0), BUDGET).needs_frame {
            break;
        }
        pool.run_pending(usize::MAX);
    }
    assert!(!surface.layout(view, Scale(4.0), BUDGET).needs_frame);
    // at 4x the first device center lies halfway through row 2.
    // rows 1 and 1024 are also shown as the edges of the view.
    assert_eq!(surface.shown_rows().count(), 258);
    assert_hit(&surface, view.y, 1);
    assert_hit(&surface, (view.y + view.h).next_down(), 1024);
    for pixel in 0..256_u16 {
        let center = 24.125 + f32::from(pixel) / 4.0;
        let id = 2 + u64::from(pixel) * 4;
        assert_hit(&surface, center, id);
        let edge = center + 1.0 / 32.0;
        assert_hit(&surface, edge.next_down(), id);
        let neighbor = surface.hit(Point::new(4.0, edge)).unwrap();
        assert_eq!((neighbor.id, neighbor.hit), (id + 1, None));
        assert!(!surface.hit_is_current(&neighbor));
    }
}

#[test]
fn every_pixel_in_a_tall_view_keeps_its_row() {
    let (pool, mut surface, _) = fixture(4320, 1.0, false);
    drain(&pool, &mut surface, Rect { h: 4320.0, ..VIEW });
    assert_eq!(surface.shown_rows().count(), 4320);
    for (i, row) in surface.shown_rows().enumerate() {
        assert_eq!(row.index, i);
        assert!(row.chunk.is_some());
    }
}

#[test]
fn invalid_and_extreme_scales_still_sample_bounded_positive_rows() {
    for scale in [-1.0, 0.0, f32::NAN, f32::INFINITY, 1.0e20, f32::MAX] {
        let (pool, mut surface, _) = fixture(513, 1.0, false);
        let view = Rect { h: 600.0, ..VIEW };
        let layout = surface.layout(view, Scale(scale), Duration::ZERO);
        assert_eq!(layout.visible_rows, 513, "scale={scale}");
        assert_eq!(pool.queued(), 512);
    }
}

struct Heights(Vec<f32>);

impl Prepare for Heights {
    type Row = R;

    fn estimate(&self, row: &R, _: f32) -> f32 {
        self.0[usize::try_from(row.id).unwrap() - 1]
    }

    fn allow_inline(&self, _: &R) -> bool {
        false
    }

    fn prepare(&self, row: &R, cx: &mut PrepareCx<'_>) -> Prepared {
        let height = if row.rev > 0 {
            32.0
        } else {
            self.estimate(row, cx.width)
        };
        cx.builder
            .hit(Rect::new(0.0, 0.0, cx.width, height), row.id);
        let chunk = cx.builder.finish(Size::new(cx.width, height), cx.arena);
        Prepared { height, chunk }
    }
}

#[test]
fn repeating_a_fold_state_cannot_move_a_ready_reflow() {
    let rect = Rect { h: 80.0, ..VIEW };
    let pool = Rig::new().inline_pool();
    let mut heights = vec![20.1; 10];
    heights[0] = 10.0;
    let rows = crate::surface_support::rows(heights.len());
    let mut surface = Surface::new(Arc::new(Heights(heights)), &pool);
    surface.set_rows(rows.clone(), &crate::surface_support::everything(&rows));
    surface.set_reach(0.0, 0.0, 0.0);
    surface.scroll_to(Anchor::Row { id: 2, offset: 0.0 });
    let mut view = ev_ui::SurfaceView::new(ev_ui::Id::new("rows"), surface);
    let mut rig = crate::common::Rig::new(rect.w, rect.h, 1.0, |_| {});
    rig.app().paint = Some(Box::new(move |cx| {
        view.stage_reflow(cx, rect);
        assert_eq!(pool.run_pending(usize::MAX), 4);
        view.stage_reflow(cx, rect);
        assert!(view.reflow_ready());
        // pinning row 5 would round its offset and expose unprepared row 1.
        view.surface_mut().toggle_folded(5, false);
        assert!(view.reflow_ready());
        view.commit_reflow();
        for row in view.surface().shown_rows() {
            assert!(row.chunk.is_some(), "row {} was never prepared", row.id);
        }
        assert_eq!(view.layout().unwrap().rows_in_view, 1..5);
    }));
    rig.send(ev_host::Event::Visibility(true));
    assert!(rig.frame());
}

fn check_trailing_estimate(heights: Vec<f32>) {
    let pool = Rig::new().inline_pool();
    let count = heights.len();
    let (rows, _) = grow(&crate::surface_support::rows(count), count - 1, 1);
    let mut surface = Surface::new(Arc::new(Heights(heights)), &pool);
    surface.set_rows(rows.clone(), &crate::surface_support::everything(&rows));
    surface.scroll_to_top();

    drain(&pool, &mut surface, VIEW);
    let hit = surface.hit(Point::new(4.0, 48.0));
    assert_eq!(hit.as_ref().and_then(|hit| hit.hit), Some(count as u64));
    assert!(surface.hit_is_current(&hit.unwrap()));
    assert_eq!(surface.stats().prepares_pool, count as u64);
}

#[test]
fn a_trailing_estimate_survives_a_positive_row_lost_in_the_total() {
    check_trailing_estimate(vec![32.0, 2.0_f32.powi(-50), 0.0]);
}

#[test]
fn trailing_estimates_survive_different_chunk_and_row_sums() {
    let mut heights = vec![32.0];
    heights.resize(128, 1.0e-8);
    heights.resize(192, 0.0);
    check_trailing_estimate(heights);
}

fn height_fixture(heights: Vec<f32>) -> (ev_ui::surface::Pool, Surface<TestList, Heights>) {
    let pool = Rig::new().inline_pool();
    let rows = crate::surface_support::rows(heights.len());
    let mut surface = Surface::new(Arc::new(Heights(heights)), &pool);
    let changes = crate::surface_support::everything(&rows);
    surface.set_rows(rows, &changes);
    (pool, surface)
}

fn measured_heights(heights: Vec<f32>, view: Rect, scale: Scale) -> Surface<TestList, Heights> {
    let (pool, mut surface) = height_fixture(heights);
    surface.scroll_to_top();
    for _ in 0..16 {
        if !surface.layout(view, scale, BUDGET).needs_frame {
            assert_eq!(pool.queued(), 0);
            return surface;
        }
        pool.run_pending(usize::MAX);
    }
    panic!("the sampled rows did not settle");
}

#[test]
fn ordinary_and_sampled_views_sum_index_chunks_in_the_same_order() {
    let d = 2.0_f32.powi(-26);
    let e = 2.0_f32.powi(-45);
    let mut heights = vec![0.0; 1024];
    heights[..256].fill(1.0);
    heights[256..258].copy_from_slice(&[0.25, e]);
    heights[384..387].copy_from_slice(&[3.0 * d, e, 0.25 - d]);
    heights[448..].fill(0.125);
    let pool = Rig::new().inline_pool();
    let rows = crate::surface_support::rows(heights.len());
    let mut surface = Surface::new(Arc::new(Heights(heights)), &pool);
    surface.set_rows(rows.clone(), &crate::surface_support::everything(&rows));
    surface.scroll_to(Anchor::Row {
        id: 257,
        offset: 0.0,
    });
    let point = Point::new(4.0, 0.5);
    for h in [68.0, 4.0, 4.0, 68.0] {
        surface.layout(Rect { h, ..VIEW }, Scale(1.0), Duration::ZERO);
        assert!(surface.row_rect(387).unwrap().contains(point));
        assert_eq!(
            surface.hit(point).map(|hit| hit.id),
            Some(387),
            "height={h}"
        );
        for shown in surface.shown_rows() {
            assert_eq!(Some(shown.rect), surface.row_rect(shown.id));
        }
    }
}

#[test]
fn a_center_after_a_large_scroll_keeps_monotone_chunk_boundaries() {
    let u = 2.0_f32.powi(-25);
    let mut heights = vec![0.0; 1024];
    heights[..256].fill(524_288.0);
    heights[256] = 0.0625 - u / 2.0;
    heights[320] = 0.0625 - u / 2.0;
    heights[321] = u / 3.0;
    heights[384] = u / 3.0;
    heights[385] = u;
    heights[448..].fill(0.125);
    let pool = Rig::new().inline_pool();
    let rows = crate::surface_support::rows(heights.len());
    let mut surface = Surface::new(Arc::new(Heights(heights)), &pool);
    surface.set_rows(rows.clone(), &crate::surface_support::everything(&rows));
    surface.scroll_to(Anchor::Row {
        id: 257,
        offset: 0.0,
    });
    let point = Point::new(4.0, 0.125);
    for h in [4.0, 68.0, 4.0] {
        surface.layout(Rect { h, ..VIEW }, Scale(4.0), Duration::ZERO);
        assert!(surface.row_rect(322).unwrap().y <= surface.row_rect(385).unwrap().y);
        assert!(surface.row_rect(386).unwrap().contains(point));
        assert_eq!(
            surface.hit(point).map(|hit| hit.id),
            Some(386),
            "height={h}"
        );
    }
}

#[test]
fn a_center_after_a_large_scroll_keeps_the_earlier_covering_row() {
    // one, two and three left siblings on the path to the anchor.
    for (tiny, first, height, a, b) in [
        (0, 256, 2_097_152.0, 0x3d7f_fff0, 0x3dd5_555e),
        (128, 192, 8_388_608.0, 0x3d7f_ffd2, 0x3dd5_555f),
        (384, 448, 8_388_608.0, 0x3d7f_ffd2, 0x3dd5_555f),
    ] {
        let mut heights = vec![0.125; 1024];
        heights[..tiny].fill(2.0_f32.powi(-31));
        heights[tiny..first].fill(height);
        heights[first..first + 3].copy_from_slice(&[
            f32::from_bits(a),
            f32::from_bits(b),
            f32::from_bits(0x3300_0000),
        ]);
        let pool = Rig::new().inline_pool();
        let rows = crate::surface_support::rows(heights.len());
        let mut surface = Surface::new(Arc::new(Heights(heights)), &pool);
        surface.set_rows(rows.clone(), &crate::surface_support::everything(&rows));
        let id = u64::try_from(first).unwrap() + 1;
        surface.scroll_to(Anchor::Row { id, offset: 0.0 });
        let point = Point::new(4.0, 0.5 / 3.0);
        for h in [4.0, 68.0, 4.0] {
            surface.layout(Rect { h, ..VIEW }, Scale(3.0), Duration::ZERO);
            assert!(surface.row_rect(id + 1).unwrap().contains(point));
            assert!(!surface.row_rect(id + 2).unwrap().contains(point));
            assert_eq!(
                surface.hit(point).map(|hit| hit.id),
                Some(id + 1),
                "anchor={id}, height={h}"
            );
            assert!(surface.shown_rows().any(|row| row.id == id + 1));
        }
    }
}

#[test]
fn the_first_pixel_can_belong_to_a_later_row_at_local_zero() {
    let point = Point::new(4.0, 0.5);
    // align the tie with a subtree after 2^30 units. only its second
    // row covers the first center, even with thousands of tied starts.
    for (prefix, row_height, count) in [(64, 16_777_216.0, 0), (65_536, 16_384.0, 50_000)] {
        let mut heights = vec![0.125; prefix + count + 960];
        heights[..prefix].fill(row_height);
        let tail = &mut heights[prefix..];
        tail[0] = 2.0_f32.powi(-27);
        tail[1] = 2.0_f32.powi(-24);
        tail[2..2 + count].fill(2.0_f32.powi(-50));
        tail[2 + count..6 + count].fill(2.0_f32.powi(-26));
        let (pool, mut surface) = height_fixture(heights);
        let id = prefix as u64 + 2;
        surface.scroll_to(Anchor::Row {
            id: id - 1,
            offset: 0.0,
        });
        for h in [4.0, 68.0, 4.0] {
            let view = Rect { y: 0.5, h, ..VIEW };
            surface.reset_index_steps();
            surface.layout(view, Scale(1.0), Duration::ZERO);
            let steps = surface.index_steps();
            eprintln!("count={count}, height={h}, steps={steps}");
            assert!(steps < 8192, "count={count}, height={h}, steps={steps}");
            assert!(surface.row_rect(id).unwrap().contains(point));
            assert_eq!(surface.hit(point).map(|hit| hit.id), Some(id), "height={h}");
            assert!(surface.shown_rows().any(|row| row.id == id));
            pool.run_pending(usize::MAX);
            surface.layout(view, Scale(1.0), Duration::ZERO);
            assert_eq!(surface.hit(point).and_then(|hit| hit.hit), Some(id));
        }
    }
}

#[test]
fn a_clipped_predecessor_cannot_claim_a_rounded_first_pixel() {
    let step = 2.0_f32.powi(-22);
    let mut heights = vec![0.125; 1024];
    heights[..64].fill(16_777_216.0);
    heights[64] = 0.625 * step;
    heights[65] = 0.25 * step;
    heights[66..78].fill(step / 16.0);
    let (_pool, mut surface) = height_fixture(heights);
    surface.scroll_to(Anchor::Row {
        id: 65,
        offset: -step,
    });
    let point = Point::new(4.0, 0.5);
    for h in [4.0, 68.0, 4.0] {
        let view = Rect { y: 0.5, h, ..VIEW };
        let layout = surface.layout(view, Scale(1.0), Duration::ZERO);
        assert!(layout.rows_in_view.start > 65);
        assert!(surface.row_rect(66).unwrap().contains(point));
        assert!(surface.hit(point).is_none(), "height={h}");
        assert_eq!(surface.presented_rect(66), None, "height={h}");
    }
}

#[test]
fn a_small_row_after_a_long_prefix_keeps_its_center_on_resize() {
    let mut heights = vec![0.5_f32 / 89.0; 1024];
    heights[..64].fill(65_536.0);
    let pool = Rig::new().inline_pool();
    let rows = crate::surface_support::rows(heights.len());
    let mut surface = Surface::new(Arc::new(Heights(heights)), &pool);
    surface.set_rows(rows.clone(), &crate::surface_support::everything(&rows));
    surface.scroll_to(Anchor::Row {
        id: 65,
        offset: 0.0,
    });
    let point = Point::new(4.0, 0.5);
    drain(&pool, &mut surface, Rect { h: 4.0, ..VIEW });
    let expected = surface.hit(point).unwrap();
    assert!(surface.row_rect(expected.id).unwrap().contains(point));
    for h in [1.0, 1.0, 4.0] {
        drain(&pool, &mut surface, Rect { h, ..VIEW });
        assert_eq!(surface.hit(point), Some(expected.clone()));
    }
}

#[test]
fn a_prepared_sample_at_a_rounded_chunk_boundary_keeps_its_action() {
    let d = 2.0_f32.powi(-20);
    let e = 2.0_f32.powi(-48);
    let mut heights = vec![0.125; 1024];
    heights[256..448].fill(0.0);
    heights[256..258].copy_from_slice(&[0.25, e]);
    heights[384..387].copy_from_slice(&[3.0 * d, e, 0.25 - d]);
    let surface = measured_heights(heights, VIEW, Scale(1.0));
    let point = Point::new(4.0, 32.5);
    assert!(surface.row_rect(387).unwrap().contains(point));
    assert_eq!(surface.hit(point).and_then(|hit| hit.hit), Some(387));
}

#[test]
fn a_rounded_tall_row_end_cannot_skip_the_next_sample() {
    for count in [256, 1024] {
        let mut heights = vec![0.0625; count];
        heights[..64].fill(0.0);
        heights[0] = 31.0;
        heights[1] = 2.0_f32.powi(-48);
        heights[64..67].copy_from_slice(&[1.0, 2.0_f32.powi(-52), 1.5 + 2.0_f32.powi(-19)]);
        let surface = measured_heights(heights, VIEW, Scale(1.0));
        let point = Point::new(4.0, 33.5);
        assert!(surface.row_rect(68).unwrap().contains(point));
        assert_eq!(surface.hit(point).and_then(|hit| hit.hit), Some(68));
    }
}

#[test]
fn a_rounded_overlap_keeps_a_narrow_row_at_zoom() {
    // adjacent device centers fall inside rows 85 and 87. row 85's
    // rounded bottom also covers the only center in row 86.
    let view = Rect::new(4.0, 0.0, 64.0, 51.2);
    let mut heights = vec![0.1; 513];
    heights[85] = 0.04;
    let surface = measured_heights(heights, view, Scale(11.0));
    for (y, id) in [(8.5_f32.next_down(), 85), (8.5, 86), (8.6, 87)] {
        let hit = surface.hit(Point::new(view.x, y)).unwrap();
        assert_eq!((hit.id, hit.hit), (id, Some(id)));
        assert!(surface.hit_is_current(&hit));
    }
    assert!(surface.hit(Point::new(view.x.next_down(), 8.5)).is_none());
    assert!(surface.hit(Point::new(view.x, view.h)).is_none());
}

#[test]
fn a_rounded_bottom_edge_cannot_select_a_zero_height_tail() {
    let mut heights = vec![2.0_f32.powi(-80); 512];
    heights.extend([3.0 * 2.0_f32.powi(-50), 10.0]);
    heights.resize(576, 0.0);
    let mut surface = measured_heights(heights, VIEW, Scale(1.0));
    let last = surface.layout(VIEW, Scale(1.0), BUDGET);
    assert_eq!(last.rows_in_view.end, 514);
    assert!(!last.needs_frame);
    assert_eq!(surface.stats().prepares_pool, 576);
}

#[test]
fn a_fractional_origin_keeps_the_same_hit_across_collapsed_rows() {
    let u = 2.0_f32.powi(-27);
    let view = Rect { y: 0.1, ..VIEW };
    for (count, height) in [(120, u), (560, u), (1536, 1.0e-13)] {
        let mut heights = vec![1.4_f32.next_down(), 9.0 * u, 9.0 * u];
        heights.resize(3 + count, height);
        if count > 560 {
            // move the last tall row beyond the center after a long tie.
            heights.extend([u; 64]);
        }
        heights.push(32.0);
        let surface = measured_heights(heights, view, Scale(1.0));
        let at = Point::new(4.0, 1.5);
        let hit = surface.hit(at).unwrap();
        assert_eq!((hit.id, hit.hit), (3, Some(3)));
        assert!(surface.hit_is_current(&hit));
    }
}

#[test]
fn a_rounded_offset_into_the_last_chunk_cannot_select_a_padding_leaf() {
    struct Fractional;
    impl Prepare for Fractional {
        type Row = R;
        fn estimate(&self, row: &R, _: f32) -> f32 {
            if row.id <= 512 {
                3.0 * 2.0_f32.powi(-64)
            } else {
                5.0 / 1024.0
            }
        }
        fn prepare(&self, _: &R, _: &mut PrepareCx<'_>) -> Prepared {
            unreachable!("held inline pool")
        }
    }
    let (pool, _, rows) = fixture(576, 1.0, false);
    let mut surface = Surface::new(Arc::new(Fractional), &pool);
    surface.set_rows(
        rows,
        &[Change {
            old: 0..0,
            new: 0..576,
        }],
    );
    let layout = surface.layout(VIEW, Scale(1.0), Duration::ZERO);
    assert_eq!(layout.rows_in_view, 0..576);
    assert_eq!(surface.shown_rows().last().unwrap().id, 576);
}

#[test]
fn superseded_visible_jobs_cannot_run_ahead_of_the_new_view() {
    let (pool, mut surface, _) = fixture(300, 32.0, false);
    surface.scroll_to_top();
    surface.layout(VIEW, Scale(1.0), BUDGET);
    surface.scroll_by(96.0);
    surface.layout(VIEW, Scale(1.0), BUDGET);
    assert_eq!(pool.run_pending(3), 3);
    surface.layout(VIEW, Scale(1.0), BUDGET);
    assert_hit(&surface, 16.0, 4);
    assert_hit(&surface, 48.0, 5);
    assert_hit(&surface, 80.0, 6);
}

#[test]
fn bounded_snapshot_carry_reaches_the_far_bookend() {
    let (pool, mut surface, list) = fixture(5000, 0.0, true);
    drain(&pool, &mut surface, VIEW);
    let mut built = Surface::new(
        Arc::new(Painter {
            middle: 0.0,
            inline: false,
        }),
        &pool,
    );
    built.fill(list, [], VIEW.w);
    let anchor = surface.anchor();
    surface.adopt(&mut built, &[]);
    let layout = surface.layout(VIEW, Scale(1.0), BUDGET);
    assert_eq!(surface.anchor(), anchor);
    assert_eq!(layout.placeholders, 0);
    assert_hit(&surface, 48.0, 5002);
}

#[test]
fn a_stopped_budget_clock_cannot_admit_an_unbounded_inline_round() {
    let (pool, _, list) = fixture(5000, 1.0, false);
    let mut surface = Surface::new(
        Arc::new(Painter {
            middle: 1.0,
            inline: true,
        }),
        &pool,
    );
    surface.set_rows(
        list,
        &[Change {
            old: 0..0,
            new: 0..5000,
        }],
    );
    surface.set_clock(Arc::new(|| Duration::ZERO));
    let layout = surface.layout(Rect { h: 3000.0, ..VIEW }, Scale(1.0), BUDGET);
    assert_eq!(layout.visible_rows, 3000);
    assert!(surface.stats().prepares_inline <= 512);
    assert!(pool.queued() <= 512);
    assert!(layout.needs_frame);
}

#[test]
fn parked_resize_bursts_bound_all_jobs_including_unconsumed_results() {
    let (pool, mut surface, _) = fixture(50_000, 1.0, false);
    let mut ran = 0;
    let mut consumed = 0;
    let mut peak = 0;
    for i in 0..32u16 {
        let view = Rect {
            w: VIEW.w + f32::from(i),
            h: 1024.0,
            ..VIEW
        };
        let layout = surface.layout(view, Scale(1.0), BUDGET);
        let stats = surface.stats();
        let total = stats.prepares_pool + stats.stale_results;
        assert!(total - consumed <= 256);
        consumed = total;
        assert!(pool.queued() <= 512);
        let outstanding = ran + pool.queued() as u64 - consumed;
        peak = peak.max(outstanding);
        assert!(outstanding <= 1024);
        assert!(layout.needs_frame);
        ran += pool.run_pending(usize::MAX) as u64;
    }
    assert!(peak > 512);
    assert!(surface.stats().stale_results > 0);
    drain(&pool, &mut surface, VIEW);
    assert_eq!(
        surface.shown_rows().filter(|r| r.chunk.is_some()).count(),
        96
    );
}

/// run this test alone in release with `-- --ignored --nocapture`.
/// wall time of the UI work on a paced thread, excluding fixtures,
/// sleeping, worker execution, rendering and presentation.
#[test]
#[ignore = "paced native CPU measurement"]
fn paced_surface_layout() {
    use std::time::Instant;

    const SAMPLES: u32 = 240;
    for hz in [60, 120] {
        let mut cases = Vec::new();
        for (n, height) in [(0, 0.0), (5000, 0.0), (50_000, 0.0), (50_000, TINY)] {
            for motion in ["held", "resize", "scroll"] {
                let (pool, mut surface, _) = fixture(n, height, true);
                surface.scroll_to_top();
                let start = Instant::now();
                let layout = surface.layout(VIEW, Scale(1.0), BUDGET);
                let first = start.elapsed();
                cases.push((
                    n,
                    height,
                    motion,
                    pool,
                    surface,
                    first,
                    layout.visible_rows,
                    Vec::with_capacity(SAMPLES as usize),
                ));
            }
        }
        let epoch = Instant::now();
        for frame in 0..SAMPLES {
            let deadline = epoch + Duration::from_secs_f64(f64::from(frame) / f64::from(hz));
            std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
            for (_, _, motion, pool, surface, _, _, samples) in &mut cases {
                let mut view = VIEW;
                if *motion == "resize" {
                    view.w += f32::from(u16::try_from(frame % 32).unwrap());
                } else if *motion == "scroll" {
                    view.h = 48.0; // the 64 px list needs a real scroll range
                }
                let start = Instant::now();
                if *motion == "scroll" {
                    surface.scroll_by(if frame % 32 < 16 { 1.0 } else { -1.0 });
                }
                std::hint::black_box(surface.layout(view, Scale(1.0), BUDGET));
                samples.push(start.elapsed());
                assert!(pool.queued() <= 512);
            }
        }
        for (n, height, motion, pool, _, first, visible, mut samples) in cases {
            samples.sort_unstable();
            let pct = |p: usize| samples[(samples.len() * p).div_ceil(100) - 1];
            eprintln!(
                "{hz} Hz n={n} h={height} {motion} visible={visible} queued={} first={first:?} min={:?} p95={:?} p99={:?} worst={:?}",
                pool.queued(),
                samples[0],
                pct(95),
                pct(99),
                pct(100)
            );
        }
    }
}
