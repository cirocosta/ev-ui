//! C2a work/place prototype: explicit passes and deterministic inline pool gates.

use std::time::Duration;

use ev_draw::geom::{Point, Rect, Scale, Size};
use ev_ui::surface::{ExternalStale, SurfaceWorkArea};
use ev_ui::{FlowAnchor, SpanViewport};

use crate::logical_flow_support::{FIRST, Window};
use crate::surface_support::*;

// Real logical_layout produces work hints. No synthetic rectangle authorizes work.
fn area(width: f32, scale: f32, offset: f64) -> (SurfaceWorkArea, SpanViewport) {
    area_at(width, scale, offset, 0.0)
}

fn area_at(width: f32, scale: f32, offset: f64, pad: f32) -> (SurfaceWorkArea, SpanViewport) {
    let mut w = Window::new(16_777_216.5, scale);
    let app = w.script.handler_mut().app_mut();
    app.flow_size = Some((width, 240.0));
    if pad > 0.0 {
        app.ancestor_clip = Some((320.0, 240.0));
        app.ancestor_pad = pad;
    }
    app.anchor = Some(FlowAnchor {
        block: FIRST,
        within: offset,
        viewport_y: 0.0,
    });
    w.frame();
    let app = w.script.handler_mut().app_mut();
    (app.work_areas[0].take().unwrap(), app.spans[0].unwrap())
}

struct Fixture {
    rig: Rig,
    pool: ev_ui::surface::Pool,
    surface: TestSurface,
    list: TestList,
}
impl Fixture {
    fn new() -> Self {
        let rig = Rig::with_atlas(
            TextPrepare::new(),
            ev_draw::atlas::Atlas::with_page_limit(512, 1),
        );
        let pool = rig.inline_pool();
        let mut surface = rig.surface(&pool);
        let list = rows(100);
        surface.set_rows(list.clone(), &everything(&list));
        Self {
            rig,
            pool,
            surface,
            list,
        }
    }
    fn placed(&mut self) {
        let (area, span) = area(299.5, 1.0, 0.0);
        let work = self.surface.work_external(&area, BIG);
        self.surface.place_external(work, span, Scale(1.0)).unwrap();
    }
}

#[test]
fn place_is_geometry_only_and_records_the_prepared_final_width() {
    for (scale, pad) in [(1.0, 0.0), (2.0, 0.0), (1.0, 0.5), (2.0, 0.5)] {
        let mut f = Fixture::new();
        let (area, span) = area_at(299.5, scale, 0.0, pad);
        let work = f.surface.work_external(&area, BIG);
        let prepares = f.rig.prepare.log.lock().unwrap().len();
        assert!(prepares > 0);
        assert!(
            f.surface.shown_rows().next().is_none(),
            "work publishes no geometry"
        );
        let result = f.surface.place_external(work, span, Scale(scale)).unwrap();
        assert_eq!(result.placeholders, 0);
        assert_eq!(f.rig.prepare.log.lock().unwrap().len(), prepares);
        assert!(
            f.rig
                .prepare
                .log
                .lock()
                .unwrap()
                .iter()
                .all(|r| r.2 == span.full_width.to_bits())
        );
        assert!(f.surface.external_current());
        assert!(
            f.surface
                .shown_rows()
                .all(|r| r.rect.w.to_bits() == span.full_width.to_bits())
        );
        let work = f.surface.work_external(&area, Duration::ZERO);
        let result = f.surface.place_external(work, span, Scale(scale)).unwrap();
        assert!(
            !result.needs_frame,
            "matched widths converge without stale retry"
        );
    }
}

#[test]
fn indexed_context_mutation_after_work_empties_old_presentation() {
    let mut f = Fixture::new();
    f.placed();
    let (area, span) = area(299.5, 1.0, 0.0);
    let work = f.surface.work_external(&area, Duration::ZERO);
    let (next, changes) = grow(&f.list, 0, 0); // same text; action context rev changed
    f.surface.set_rows(next, &changes);
    assert_eq!(
        f.surface.place_external(work, span, Scale(1.0)).err(),
        Some(ExternalStale)
    );
    assert!(f.surface.shown_rows().next().is_none());
    assert!(f.surface.hit(Point::new(5.0, 10.0)).is_none());
    assert!(!f.surface.external_current());
}

#[test]
fn an_empty_snapshot_diff_still_invalidates_external_work() {
    let mut f = Fixture::new();
    let (area, span) = area(299.5, 1.0, 0.0);
    let work = f.surface.work_external(&area, BIG);
    f.surface.set_rows(f.list.clone(), &[]);
    assert_eq!(
        f.surface.place_external(work, span, Scale(1.0)).err(),
        Some(ExternalStale)
    );
}

#[test]
fn another_surface_second_work_and_ordinary_fast_paths_reject_old_tokens() {
    let mut f = Fixture::new();
    let (area, span) = area(299.5, 1.0, 0.0);
    let work = f.surface.work_external(&area, BIG);
    let mut other = f.rig.surface(&f.pool);
    assert_eq!(
        other.place_external(work, span, Scale(1.0)).err(),
        Some(ExternalStale)
    );
    let old = f.surface.work_external(&area, Duration::ZERO);
    let current = f.surface.work_external(&area, Duration::ZERO);
    assert_eq!(
        f.surface.place_external(old, span, Scale(1.0)).err(),
        Some(ExternalStale)
    );
    f.surface.place_external(current, span, Scale(1.0)).unwrap();
    let work = f.surface.work_external(&area, Duration::ZERO);
    f.surface.layout(
        Rect::new(0.0, 0.0, span.full_width, 240.0),
        Scale(1.0),
        Duration::ZERO,
    );
    assert_eq!(
        f.surface.place_external(work, span, Scale(1.0)).err(),
        Some(ExternalStale)
    );
    let work = f.surface.work_external(&area, Duration::ZERO);
    f.surface
        .warm(Size::new(span.full_width, 240.0), Scale(1.0));
    assert_eq!(
        f.surface.place_external(work, span, Scale(1.0)).err(),
        Some(ExternalStale)
    );
}

#[test]
fn final_width_scale_fold_and_atlas_changes_reject_work() {
    let mut f = Fixture::new();
    let (area, span) = area(299.5, 1.0, 0.0);
    let work = f.surface.work_external(&area, BIG);
    let mut wider = span;
    wider.full_width += 1.0;
    assert_eq!(
        f.surface.place_external(work, wider, Scale(1.0)).err(),
        Some(ExternalStale)
    );
    let work = f.surface.work_external(&area, Duration::ZERO);
    assert_eq!(
        f.surface.place_external(work, span, Scale(2.0)).err(),
        Some(ExternalStale)
    );
    let work = f.surface.work_external(&area, Duration::ZERO);
    f.surface.set_folded(1, true);
    assert_eq!(
        f.surface.place_external(work, span, Scale(1.0)).err(),
        Some(ExternalStale)
    );
    let work = f.surface.work_external(&area, Duration::ZERO);
    bump_epoch(&f.rig.atlas);
    assert_eq!(
        f.surface.place_external(work, span, Scale(1.0)).err(),
        Some(ExternalStale)
    );
    assert!(f.surface.shown_rows().next().is_none());
}

#[test]
fn placement_exposure_is_placeholder_only_then_next_work_converges() {
    let mut f = Fixture::new();
    // Second span is wholly clipped by this first-span position.
    let mut w = Window::new(16_777_216.5, 1.0);
    w.script.handler_mut().app_mut().anchor = Some(FlowAnchor {
        block: FIRST,
        within: 0.0,
        viewport_y: 0.0,
    });
    w.frame();
    let app = w.script.handler_mut().app_mut();
    let hidden = app.work_areas[1].take().unwrap();
    assert!(!hidden.is_visible());
    let work = f.surface.work_external(&hidden, BIG);
    assert_eq!(f.rig.prepare.log.lock().unwrap().len(), 0);
    assert_eq!(f.pool.queued(), 0);
    let (_, mut span) = area(320.0, 1.0, 0.0);
    span.content_offset = 0.0;
    let result = f.surface.place_external(work, span, Scale(1.0)).unwrap();
    assert!(result.placeholders > 0 && result.needs_frame && !result.awaiting_worker);
    assert_eq!(
        f.rig.prepare.log.lock().unwrap().len(),
        0,
        "place cannot prepare or schedule"
    );
    assert_eq!(f.pool.queued(), 0);
    let (visible, _) = area(320.0, 1.0, 0.0);
    let work = f.surface.work_external(&visible, BIG);
    let result = f.surface.place_external(work, span, Scale(1.0)).unwrap();
    assert_eq!(result.placeholders, 0);
    assert!(!result.needs_frame);
}

#[test]
fn last_placed_epoch_and_current_clip_gate_hits_without_preparing() {
    let mut f = Fixture::new();
    let (area, mut span) = area(299.5, 1.0, 0.0);
    span.clip = Rect::new(20.0, 50.0, 80.0, 70.0);
    let work = f.surface.work_external(&area, BIG);
    f.surface.place_external(work, span, Scale(1.0)).unwrap();
    let hit = f.surface.hit(Point::new(30.0, 60.0)).unwrap();
    assert!(f.surface.hit_is_current(&hit));
    assert!(f.surface.hit(Point::new(10.0, 60.0)).is_none());
    assert!(f.surface.hit(Point::new(30.0, 121.0)).is_none());
    let before = f.rig.prepare.log.lock().unwrap().len();
    bump_epoch(&f.rig.atlas);
    assert!(!f.surface.external_current());
    assert!(f.surface.shown_rows().next().is_none());
    assert!(f.surface.hit(Point::new(30.0, 60.0)).is_none());
    assert_eq!(f.rig.prepare.log.lock().unwrap().len(), before);
}

#[test]
fn retained_same_body_chunk_cannot_authorize_a_changed_action_context() {
    let mut f = Fixture::new();
    f.placed();
    let old = f.surface.hit(Point::new(10.0, 10.0)).unwrap();
    assert!(f.surface.hit_is_current(&old));
    let (next, changes) = grow(&f.list, 0, 0);
    f.surface.set_rows(next, &changes);
    assert!(!f.surface.hit_is_current(&old));
    let (area, span) = area(299.5, 1.0, 0.0);
    let work = f.surface.work_external(&area, Duration::ZERO);
    f.surface.place_external(work, span, Scale(1.0)).unwrap();
    assert!(
        f.surface.external_current(),
        "placement context itself is current"
    );
    let retained = f.surface.hit(Point::new(10.0, 10.0)).unwrap();
    assert_eq!(retained.id, old.id);
    assert!(
        retained.hit.is_some(),
        "same body still draws until replacement"
    );
    assert!(
        !f.surface.hit_is_current(&retained),
        "action revision is independent"
    );
}

#[test]
fn no_area_this_frame_never_reuses_last_placed_geometry() {
    fn present(f: &mut Fixture, w: &mut Window, placed: &mut Vec<bool>) -> (usize, usize) {
        placed.clear();
        let app = w.script.handler_mut().app_mut();
        if let Some(area) = app.work_areas[0].take() {
            let work = f.surface.work_external(&area, BIG);
            if f.surface
                .place_external(work, app.spans[0].unwrap(), Scale(1.0))
                .is_ok()
            {
                placed.push(true);
            }
        }
        f.rig.frame.begin(
            Size::new(320.0, 240.0),
            Scale(1.0),
            ev_draw::color::Rgba::TRANSPARENT,
        );
        let mut effects = 0;
        for _ in placed {
            if f.surface.external_current() {
                f.surface.paint(&mut f.rig.frame);
                effects += usize::from(f.surface.hit(Point::new(10.0, 10.0)).is_some());
            }
        }
        (f.rig.frame.slots().len(), effects)
    }
    let mut f = Fixture::new();
    let mut w = Window::new(16_777_216.5, 1.0);
    w.script.handler_mut().app_mut().anchor = Some(FlowAnchor {
        block: FIRST,
        within: 0.0,
        viewport_y: 0.0,
    });
    w.frame();
    let mut placed_this_frame = Vec::new();
    let first = present(&mut f, &mut w, &mut placed_this_frame);
    assert!(first.0 > 0 && first.1 > 0);
    w.script.handler_mut().app_mut().floating = true;
    w.frame();
    assert!(
        w.script
            .handler()
            .app()
            .work_areas
            .iter()
            .all(Option::is_none)
    );
    let second = present(&mut f, &mut w, &mut placed_this_frame);
    assert!(
        f.surface.external_current(),
        "last placement can remain current"
    );
    assert_eq!(
        second,
        (0, 0),
        "current-frame placement list gates paint and effects"
    );
}

#[test]
fn canonical_page_row_is_installed_before_adopt_then_captured_before_provisional_work() {
    let mut f = Fixture::new();
    let canonical = 20;
    let within = 0.5;
    let top = f.surface.row_content_top(canonical).unwrap();
    f.surface.set_external_offset(top + within);
    let (provisional, mut span) = area(299.5, 1.0, 0.0);
    let _discarded = f.surface.work_external(&provisional, Duration::ZERO);
    assert_ne!(
        f.surface.anchor(),
        ev_ui::surface::Anchor::Row {
            id: canonical,
            offset: -0.5
        }
    );
    // No wheel: PAGE identity must still be reinstalled in the OLD index.
    f.surface
        .set_external_offset(f.surface.row_content_top(canonical).unwrap() + within);
    let (next, changes) = remove(&f.list, 19..20);
    let mut built = f.rig.surface(&f.pool);
    built.fill(next, [], span.full_width);
    f.surface.adopt(&mut built, &changes);
    let repaired = f.surface.anchor();
    let ev_ui::surface::Anchor::Row { id, offset } = repaired else {
        panic!("real repaired row")
    };
    assert_eq!((id, offset), (21, -0.5));
    let exact = f.surface.row_content_top(id).unwrap() - f64::from(offset);
    let work = f.surface.work_external(&provisional, Duration::ZERO);
    assert_ne!(
        f.surface.anchor(),
        repaired,
        "work row is not PAGE identity"
    );
    span.content_offset = exact;
    f.surface.place_external(work, span, Scale(1.0)).unwrap();
    assert_eq!(f.surface.anchor(), repaired);
    assert_eq!(f.surface.presented_rect(id).unwrap().y, -0.5);
}

#[test]
fn canonical_page_child_repaired_to_fold_before_work_without_navigation() {
    let mut f = Fixture::new();
    let mut list = (*f.list.0).clone();
    list[19] = row(20, 0);
    list[20] = row(21, 1);
    list[21] = row(22, 1);
    f.list = TestList(std::sync::Arc::new(list));
    f.surface.set_rows(
        f.list.clone(),
        &[ev_ui::surface::Change {
            old: 19..22,
            new: 19..22,
        }],
    );
    f.surface
        .set_external_offset(f.surface.row_content_top(21).unwrap() + 0.5);
    let (provisional, mut span) = area(299.5, 1.0, 0.0);
    let _discarded = f.surface.work_external(&provisional, Duration::ZERO);
    f.surface
        .set_external_offset(f.surface.row_content_top(21).unwrap() + 0.5);
    f.surface.set_folded(20, true);
    let repaired = f.surface.anchor();
    let ev_ui::surface::Anchor::Row { id, offset } = repaired else {
        panic!("real folded row")
    };
    assert_eq!(id, 20);
    assert_eq!(f.surface.row_content_top(21), None);
    let exact = f.surface.row_content_top(id).unwrap() - f64::from(offset);
    let work = f.surface.work_external(&provisional, Duration::ZERO);
    span.content_offset = exact;
    f.surface.place_external(work, span, Scale(1.0)).unwrap();
    // PAGE keeps the repaired fold identity even when its offset names a
    // later visible row; C0 placement selects that actual row, not a fake id.
    assert_eq!(
        repaired,
        ev_ui::surface::Anchor::Row {
            id: 20,
            offset: -40.5
        }
    );
    assert_eq!(f.surface.row_top(id), Some(offset));
    assert_eq!(
        f.surface.anchor(),
        ev_ui::surface::Anchor::Row {
            id: 23,
            offset: -0.5
        }
    );
    assert_eq!(f.surface.presented_rect(23).unwrap().y, -0.5);
}

#[test]
fn two_surfaces_share_one_elapsed_prepare_budget_and_place_consumes_none() {
    use std::sync::atomic::{AtomicU64, Ordering};
    let clock = std::sync::Arc::new(AtomicU64::new(0));
    let prepare = TextPrepare {
        clock: clock.clone(),
        step: Duration::from_millis(1),
        ..TextPrepare::new()
    };
    let rig = Rig::with(prepare);
    let pool = rig.inline_pool();
    let mut surfaces = [rig.surface(&pool), rig.surface(&pool)];
    let list = rows(100);
    let (area, span) = area(299.5, 1.0, 0.0);
    let limit = Duration::from_millis(3);
    let start = Duration::from_nanos(clock.load(Ordering::SeqCst));
    for surface in &mut surfaces {
        surface.set_rows(list.clone(), &everything(&list));
        let elapsed = Duration::from_nanos(clock.load(Ordering::SeqCst))
            .checked_sub(start)
            .expect("monotonic fixture clock");
        let work = surface.work_external(&area, limit.saturating_sub(elapsed));
        let before = clock.load(Ordering::SeqCst);
        surface.place_external(work, span, Scale(1.0)).unwrap();
        assert_eq!(clock.load(Ordering::SeqCst), before);
    }
    assert_eq!(rig.prepare.log.lock().unwrap().len(), 3);
    assert_eq!(clock.load(Ordering::SeqCst), 3_000_000);
}

#[test]
fn completed_pool_results_wait_for_next_work_instead_of_mutating_frozen_geometry() {
    let mut f = Fixture::new();
    let (area, span) = area(299.5, 1.0, 0.0);
    let work = f.surface.work_external(&area, BIG);
    assert!(f.pool.queued() > 0);
    let extent = f.surface.content_extent();
    let absorbed = f.surface.stats().prepares_pool;
    let ran = f.pool.run_pending(usize::MAX);
    assert!(ran > 0);
    assert_eq!(f.surface.content_extent(), extent);
    f.surface.place_external(work, span, Scale(1.0)).unwrap();
    assert_eq!(f.surface.content_extent(), extent);
    assert_eq!(f.surface.stats().prepares_pool, absorbed);
    assert!(f.surface.external_current());
    let work = f.surface.work_external(&area, Duration::ZERO);
    assert_eq!(
        f.surface.stats().prepares_pool - absorbed,
        u64::try_from(ran).unwrap()
    );
    f.surface.place_external(work, span, Scale(1.0)).unwrap();
}

#[test]
fn nonindexed_policy_changes_do_not_invalidate_work() {
    let mut f = Fixture::new();
    let (area, span) = area(299.5, 1.0, 0.0);
    let work = f.surface.work_external(&area, BIG);
    f.surface.set_reach(0.0, 0.0, 1.0); // touch is broader than indexed authority
    f.surface.place_external(work, span, Scale(1.0)).unwrap();
    assert!(f.surface.external_current());
}

#[test]
fn work_at_a_new_width_presents_placeholders_instead_of_old_width_chunks() {
    let mut f = Fixture::new();
    f.placed();
    let (area, span) = area(280.0, 1.0, 0.0);
    let work = f.surface.work_external(&area, Duration::ZERO);
    let before = f.rig.prepare.log.lock().unwrap().len();
    let result = f.surface.place_external(work, span, Scale(1.0)).unwrap();
    assert!(result.placeholders > 0 && result.needs_frame && result.awaiting_worker);
    assert!(f.surface.shown_rows().all(|row| row.chunk.is_none()));
    assert_eq!(f.rig.prepare.log.lock().unwrap().len(), before);
    let work = f.surface.work_external(&area, BIG);
    let result = f.surface.place_external(work, span, Scale(1.0)).unwrap();
    assert_eq!(result.placeholders, 0);
    assert!(!result.needs_frame);
}

#[test]
fn empty_external_placement_then_append_keeps_real_origin_without_tail_follow() {
    let mut f = Fixture::new();
    f.surface.set_rows(
        rows(0),
        &[ev_ui::surface::Change {
            old: 0..100,
            new: 0..0,
        }],
    );
    let (initial, mut span) = area(299.5, 1.0, 0.0);
    span.clip = Rect::default();
    let work = f.surface.work_external(&initial, BIG);
    let result = f.surface.place_external(work, span, Scale(1.0)).unwrap();
    assert_eq!(result.visible_rows, 0);
    assert_eq!(f.surface.content_extent(), 0.0);
    f.surface.set_rows(f.list.clone(), &everything(&f.list));
    let (area, span) = area(299.5, 1.0, 0.0);
    let work = f.surface.work_external(&area, BIG);
    f.surface.place_external(work, span, Scale(1.0)).unwrap();
    assert_eq!(
        f.surface.anchor(),
        ev_ui::surface::Anchor::Row { id: 1, offset: 0.0 }
    );
    assert_eq!(f.surface.presented_rect(1).unwrap().y, 0.0);
}
