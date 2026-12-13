//! bounded recovery when the display explicitly drops a visible scene.

use super::*;

#[test]
fn an_idle_drop_waits_for_a_new_tick_at_startup_and_after_resize() {
    let mut script = script_with(true, Atlas::default());
    let window = script.windows()[0];
    let tick = Duration::from_millis(10);
    script.set_refresh_interval(tick);
    for resize in [false, true] {
        if resize {
            assert!(script.resize(window, (240.0, 160.0), 2.0));
        } else {
            assert!(script.frame(window));
        }
        let dropped_at = script.host().now();
        let serial = script.handler().presenter().serial();
        script.handler().presenter().report_drop(serial);
        assert!(script.wake_pending());
        assert!(script.frame(window));
        assert_eq!(script.host().now(), dropped_at + tick);
        assert_eq!(script.handler().stats().cause.kind, "retry");
        assert_eq!(script.handler().presenter().serial(), serial + 1);
        assert!(!script.frame(window));
        assert!(script.next_timer_delay().is_none());
    }
}

#[test]
fn a_window_can_lose_its_first_two_draws_but_stops_after_the_third() {
    startup_drops(false);
}

#[test]
fn deferred_uploads_do_not_spend_the_startup_drop_retry() {
    startup_drops(true);
}

fn startup_drops(deferred: bool) {
    let mut script = script_with(true, Atlas::default());
    let window = script.windows()[0];
    let tick = Duration::from_millis(10);
    script.set_refresh_interval(tick);
    if deferred {
        script.handler_mut().presenter_mut().next = Presentation::Deferred;
        assert!(script.frame(window));
        assert_eq!(script.handler().presenter().serial(), 0);
    }
    assert!(script.frame(window));
    for serial in 1..=2 {
        let dropped_at = script.host().now();
        script.handler().presenter().report_drop(serial);
        assert!(script.wake_pending(), "no wake for startup draw {serial}");
        assert!(script.frame(window));
        assert_eq!(script.host().now(), dropped_at + tick);
        assert_eq!(script.handler().presenter().serial(), serial + 1);
        assert!(!script.frame(window));
        script.handler_mut().reset_latency();
    }
    script.handler().presenter().report_drop(3);
    assert!(!script.wake_pending());
    script.host().waker().wake();
    assert!(script.wake_pending());
    assert!(!script.frame(window));
    assert!(script.next_timer_delay().is_none());
}

#[test]
fn a_later_resize_still_gets_only_one_drop_retry() {
    let mut script = script();
    let window = script.windows()[0];
    assert!(script.frame(window));
    assert!(script.resize(window, (240.0, 160.0), 2.0));
    script.handler().presenter().report_drop(2);
    assert!(script.wake_pending());
    assert!(script.frame(window));
    script.handler().presenter().report_drop(3);
    assert!(!script.wake_pending());
    assert!(!script.frame(window));
}

#[test]
fn a_drop_during_submit_retries_once_then_parks_on_unavailable() {
    let mut script = script();
    let window = script.windows()[0];
    script.handler_mut().presenter_mut().drop_at = Some(DropAt::Submit(Presentation::Unavailable));
    assert!(script.frame(window));
    assert!(script.wake_pending());
    assert!(script.frame(window));
    assert_eq!(
        script.handler().last_presentation(),
        Some(Presentation::Unavailable)
    );
    assert!(!script.wake_pending());
    assert!(!script.frame(window));
    assert!(script.next_timer_delay().is_none());

    // independent work after a parked retry can be watched again.
    script.command(Command::Menu(1));
    assert!(script.frame(window));
    script.handler().presenter().report_drop(2);
    assert!(script.wake_pending());
    assert!(script.frame(window));
    assert_eq!(script.handler().presenter().serial(), 3);
    assert!(!script.frame(window));
}

#[test]
fn a_coalesced_app_change_keeps_its_missing_drawable_retry() {
    let mut script = script_with(true, Atlas::default());
    let window = script.windows()[0];
    script.handler_mut().presenter_mut().drop_at = Some(DropAt::Submit(Presentation::Unavailable));
    assert!(script.frame(window));
    let app = script.handler_mut().app_mut();
    app.build = scene(Some("fresh"));
    app.wake_result = true;
    script.host().waker().wake();
    assert!(script.wake_pending());
    assert!(!script.wake_pending());
    assert_eq!(script.handler().app().wakes, 1);
    script.handler_mut().app_mut().wake_result = false;
    let woke_at = script.host().now();
    assert!(script.frame(window));
    assert_eq!(script.host().now(), woke_at, "fresh work stays immediate");
    assert_eq!(
        script.handler().last_presentation(),
        Some(Presentation::Unavailable)
    );
    assert!(script.frame(window), "the app's new scene lost its retry");
    assert_eq!(script.handler().presenter().serial(), 2);
    assert_eq!(script.window(window).unwrap().announcements(), ["fresh"]);
    assert!(!script.frame(window));
}

// get past the extra allowance for a drop during startup.
fn after_startup(script: &mut Script<Driver<TestApp, Tracking>>) -> ev_host::WindowId {
    let window = script.windows()[0];
    assert!(script.frame(window));
    script.handler_mut().force_present();
    script.command(Command::Menu(1));
    window
}

#[test]
fn uploads_preserve_a_drop_retry_without_rearming_it() {
    for (startup, fresh) in [(false, false), (true, false), (false, true)] {
        let mut script = script();
        let window = if startup {
            script.windows()[0]
        } else {
            after_startup(&mut script)
        };
        script.handler_mut().presenter_mut().drop_at = Some(DropAt::Submit(Presentation::Deferred));
        assert!(script.frame(window));
        assert!(script.wake_pending());
        assert!(script.frame(window));
        assert_eq!(
            script.handler().last_presentation(),
            Some(Presentation::Deferred)
        );
        if fresh {
            script.host_mut().window(window).unwrap().request_frame();
        }
        assert!(script.frame(window));
        let serial = if startup { 2 } else { 3 };
        assert_eq!(script.handler().presenter().serial(), serial);
        script.handler().presenter().report_drop(serial);
        assert_eq!(script.wake_pending(), startup || fresh);
        assert_eq!(script.frame(window), startup || fresh);
        if startup || fresh {
            script.handler().presenter().report_drop(serial + 1);
            assert!(!script.wake_pending());
        }
        assert!(!script.frame(window));
    }
}

#[test]
fn a_missing_drawable_cannot_renew_the_upload_budget() {
    let atlas = Atlas::with_page_limit(1, 1);
    let mut script = script_with(false, atlas.clone());
    let window = script.windows()[0];
    for _ in 0..9 {
        atlas.image(1, 1, &[255; 4]);
        script.handler_mut().presenter_mut().next = Presentation::Deferred;
        assert!(script.frame(window));
    }
    script.handler_mut().presenter_mut().next = Presentation::Unavailable;
    assert!(script.frame(window));
    atlas.image(1, 1, &[255; 4]);
    script.handler_mut().presenter_mut().next = Presentation::Deferred;
    assert!(script.frame(window));
    assert!(!script.frame(window));

    script.command(Command::Menu(1));
    script.handler_mut().presenter_mut().next = Presentation::Deferred;
    assert!(script.frame(window));
    assert!(script.frame(window));
    assert_eq!(script.handler().presenter().serial(), 1);
    assert!(!script.frame(window));
}

#[test]
fn uploads_during_a_drawable_retry_keep_the_same_allowance() {
    for next in [Presentation::Unavailable, Presentation::Submitted] {
        let mut script = script();
        let window = after_startup(&mut script);
        let retry = |script: &mut Script<Driver<TestApp, Tracking>>, next| {
            script.handler_mut().presenter_mut().next = next;
            assert!(script.frame(window));
        };
        retry(&mut script, Presentation::Deferred);
        retry(&mut script, Presentation::Unavailable);
        for _ in 0..64 {
            retry(&mut script, Presentation::Deferred);
        }
        retry(&mut script, next);
        if next == Presentation::Submitted {
            script.handler().presenter().report_drop(2);
            assert!(!script.wake_pending());
        }
        assert!(!script.frame(window));
        assert!(script.next_timer_delay().is_none());

        script.command(Command::Menu(1));
        retry(&mut script, Presentation::Submitted);
        let presenter = script.handler().presenter();
        presenter.report_drop(presenter.serial());
        assert!(script.wake_pending());
        assert!(script.frame(window));
        assert!(!script.frame(window));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Arrival {
    BeforeWake,
    BeforeFrame,
    DuringFrame,
}

#[test]
fn a_coalesced_row_completion_arms_the_new_submission() {
    row_completion(Arrival::BeforeWake, RowBatch::Single);
}

#[test]
fn a_completed_row_consumed_before_its_wake_arms_the_new_submission() {
    row_completion(Arrival::BeforeFrame, RowBatch::Single);
}

#[test]
fn a_row_completed_during_paint_arms_the_new_submission() {
    row_completion(Arrival::DuringFrame, RowBatch::Single);
}

#[test]
fn a_stale_first_result_cannot_hide_the_next_watched_row() {
    row_completion(Arrival::DuringFrame, RowBatch::StaleFirst);
}

#[test]
fn draining_a_stale_row_between_layouts_preserves_the_next_watched_row() {
    row_completion(Arrival::DuringFrame, RowBatch::Split);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowBatch {
    Single,
    StaleFirst,
    Split,
}

fn row_completion(arrival: Arrival, batch: RowBatch) {
    use crate::surface_support::{Rig, VIEW, everything, remove, rows};

    let mut script = script();
    let window = after_startup(&mut script);
    let rig = Rig::new();
    let pool = std::rc::Rc::new(rig.inline_pool());
    let mut surface = rig.surface(&pool);
    let stale_first = batch != RowBatch::Single;
    let count = 1 + usize::from(stale_first);
    let list = rows(count);
    surface.set_rows(list.clone(), &everything(&list));
    let worker = pool.clone();
    let mut paints = 0;
    script.handler_mut().app_mut().paint = Some(Box::new(move |cx| {
        paints += 1;
        if paints == 2 && arrival == Arrival::DuringFrame {
            let initial = if batch == RowBatch::Split { 1 } else { count };
            assert_eq!(worker.run_pending(initial), initial);
            if stale_first {
                let first = usize::try_from(rig.prepare.prepared()[0] - 1).unwrap();
                let (shorter, changes) = remove(&list, first..first + 1);
                surface.set_rows(shorter, &changes);
                if batch == RowBatch::Split {
                    let interim = surface.layout(VIEW, cx.scale(), Duration::ZERO);
                    assert!(interim.awaiting_worker);
                    assert_eq!(surface.stats().stale_results, 1);
                    assert_eq!(worker.run_pending(1), 1);
                }
            }
        }
        let layout = surface.layout_in(cx, VIEW, Duration::ZERO);
        if paints == 1 {
            assert_eq!(layout.placeholders, 1 + u32::from(stale_first));
        } else {
            assert_eq!(surface.stats().stale_results, u64::from(stale_first));
            assert_eq!(surface.stats().prepares_pool, 1);
            assert_eq!(layout.placeholders, 0);
            assert!(!layout.needs_frame);
        }
    }));
    assert!(script.frame(window));
    if arrival == Arrival::BeforeWake {
        assert_eq!(pool.run_pending(1), 1);
    }
    script.handler().presenter().report_drop(2);
    assert!(script.wake_pending());
    if arrival == Arrival::BeforeFrame {
        assert_eq!(pool.run_pending(1), 1);
    } else {
        assert!(!script.wake_pending());
    }
    assert!(script.frame(window));
    // the frame may consume the completed row before its wake runs.
    assert_eq!(script.wake_pending(), arrival == Arrival::BeforeFrame);
    assert!(!script.frame(window));
    script.handler().presenter().report_drop(3);
    assert!(
        script.wake_pending(),
        "the prepared row lost its drop watch"
    );
    assert!(script.frame(window));
    assert_eq!(script.handler().presenter().serial(), 4);
    script.handler().presenter().report_drop(4);
    assert!(!script.wake_pending());
    assert!(!script.frame(window));
}

#[test]
fn a_staged_row_completed_during_a_retry_only_arms_when_published() {
    use crate::surface_support::{Rig, everything, rows};
    use ev_draw::geom::Rect;
    use ev_draw::instance::Instance;
    use ev_ui::SurfaceView;
    use std::cell::RefCell;
    use std::rc::Rc;

    for publish in [true, false] {
        let mut script = script();
        let window = after_startup(&mut script);
        let rig = Rig::new();
        let pool = rig.inline_pool();
        let mut surface = rig.surface(&pool);
        let list = rows(1);
        surface.set_rows(list.clone(), &everything(&list));
        let view = Rc::new(RefCell::new(SurfaceView::new(Id::new("rows"), surface)));
        let build = view.clone();
        let app = script.handler_mut().app_mut();
        app.build = Box::new(move |ui| {
            build.borrow_mut().declare(ui);
        });
        let mut paints = 0;
        app.paint = Some(Box::new(move |cx| {
            paints += 1;
            let mut view = view.borrow_mut();
            let rect = view.visible_rect(cx).unwrap();
            if paints == 1 {
                view.surface_mut().layout(rect, cx.scale(), Duration::MAX);
            } else if paints == 2 {
                assert_eq!(pool.run_pending(1), 1);
            }
            let narrow = Rect {
                w: rect.w / 2.0,
                ..rect
            };
            view.stage_reflow(cx, narrow);
            assert_eq!(view.reflow_ready(), paints > 1);
            let expected = if publish && paints > 1 {
                view.commit_reflow();
                narrow.w
            } else {
                rect.w
            };
            let mut drawn = None;
            view.paint_with_layout_width(cx, None, true, |_, _, chunk, frame, slot| {
                let size = chunk.size();
                drawn = Some(size.w);
                let row = Rect::new(0.0, 0.0, size.w, size.h);
                frame.mid(Instance::quad(row, Paint::indexed(1)), slot);
            });
            assert_eq!(drawn, Some(expected));
        }));
        assert!(script.frame(window));
        script.handler().presenter().report_drop(2);
        assert!(script.wake_pending());
        assert!(script.frame(window));
        assert!(!script.wake_pending());
        assert!(!script.frame(window));
        script.handler().presenter().report_drop(3);
        assert_eq!(script.wake_pending(), publish);
        assert_eq!(script.frame(window), publish);
        if publish {
            script.handler().presenter().report_drop(4);
        }
        assert!(!script.wake_pending());
        assert!(!script.frame(window));
    }
}

#[test]
fn only_newly_visible_glyphs_renew_the_drop_watch() {
    use crate::glyph_readiness::{hold, text};

    for (ready, partial) in [(true, false), (true, true), (false, false)] {
        let atlas = Atlas::default();
        let mut script = script_with(false, atlas.clone());
        let window = after_startup(&mut script);
        let mut release = Some(hold(&atlas, 'k', 80));
        let other = partial.then(|| hold(&atlas, 'z', 80));
        let app = script.handler_mut().app_mut();
        app.build = Box::new(move |ui| {
            ui.label(Id::new("pending"), "kk", &text(), false);
            if partial {
                ui.label(Id::new("other"), "zz", &text(), false);
            }
        });
        assert!(script.frame(window));
        assert!(!script.wake_pending());
        script.handler().presenter().report_drop(2);
        assert!(script.wake_pending());
        if ready {
            let mut finish = release.take();
            script.handler_mut().app_mut().after_build = Some(Box::new(move |_| {
                finish.take().unwrap()();
            }));
        }
        assert!(script.frame(window));
        script.handler_mut().app_mut().after_build = None;
        assert!(!script.wake_pending());
        assert_eq!(
            script
                .handler()
                .presenter()
                .inner
                .resolved()
                .filter(|(i, _)| i.glyph_slot().is_some())
                .count(),
            if ready { 2 } else { 0 }
        );
        script.handler().presenter().report_drop(3);
        assert_eq!(script.wake_pending(), ready, "partial={partial}");
        if ready {
            assert!(script.frame(window));
            script.handler().presenter().report_drop(4);
            assert!(!script.wake_pending());
        }
        assert!(!script.frame(window));
        if let Some(finish) = release.or(other) {
            finish();
            assert!(script.wake_pending());
            assert!(script.frame(window));
        }
    }
}

#[test]
fn a_coalesced_image_retry_arms_the_new_submission() {
    image_retry(Arrival::BeforeWake);
}

#[test]
fn an_image_consumed_before_its_wake_arms_the_new_submission() {
    image_retry(Arrival::BeforeFrame);
}

#[test]
fn an_image_slot_released_during_build_arms_the_new_submission() {
    image_retry(Arrival::DuringFrame);
}

fn image_retry(arrival: Arrival) {
    let mut script = script();
    let window = after_startup(&mut script);
    assert!(script.frame(window));
    script.handler().presenter().report_drop(2);
    if arrival != Arrival::BeforeWake {
        assert!(script.wake_pending());
    }
    let ready = script.handler().presenter().image_ready.clone();
    let waker = script.host().waker();
    let release = move || {
        ready.set(true);
        waker.wake();
    };
    if arrival == Arrival::DuringFrame {
        script.handler_mut().app_mut().after_build = Some(Box::new(move |_| release()));
    } else {
        release();
    }
    if arrival == Arrival::BeforeWake {
        assert!(script.wake_pending());
    }
    assert!(script.frame(window));
    script.handler_mut().app_mut().after_build = None;
    assert!(!script.handler().presenter().image_ready.get());
    assert_eq!(script.wake_pending(), arrival != Arrival::BeforeWake);
    assert!(!script.frame(window));
    script.handler().presenter().report_drop(3);
    assert!(script.wake_pending(), "the image lost its drop watch");
    assert!(script.frame(window));
    assert_eq!(script.handler().presenter().serial(), 4);
    script.handler().presenter().report_drop(4);
    assert!(!script.wake_pending());
    assert!(!script.frame(window));
}

#[test]
fn a_missing_drawable_retry_only_arms_for_new_demand() {
    for (new_demand, owner) in [(false, false), (true, false), (true, true)] {
        let mut script = script();
        let window = script.windows()[0];
        script.handler_mut().presenter_mut().next = Presentation::Unavailable;
        assert!(script.frame(window));
        if owner {
            script.host_mut().window(window).unwrap().request_frame();
        } else if new_demand {
            script.send(window, at(pointer_move(50.0, 20.0), 500_000_000));
        }
        assert!(script.frame(window));
        script.handler().presenter().report_drop(1);
        assert_eq!(script.wake_pending(), new_demand);
        assert_eq!(script.frame(window), new_demand);
        script.handler().presenter().report_drop(2);
        assert!(!script.wake_pending());
        assert!(!script.frame(window));
    }
}

#[test]
fn a_callback_without_a_new_submission_cannot_repeat_an_old_retry() {
    let mut script = script();
    let window = script.windows()[0];
    assert!(script.frame(window));
    let presenter = script.handler_mut().presenter_mut();
    presenter.repeat = true;
    presenter.drop_at = Some(DropAt::Submit(Presentation::Submitted));
    script.command(Command::Menu(1));
    assert!(script.frame(window));
    assert_eq!(script.handler().presenter().serial(), 1);
    assert!(script.wake_pending());
    assert!(!script.frame(window));
}

#[test]
fn a_drop_during_reuse_survives_polling_and_reset() {
    let mut script = script_with(true, Atlas::default());
    let window = script.windows()[0];
    script.handler_mut().presenter_mut().drop_at = Some(DropAt::Reuse);
    script.handler_mut().presenter_mut().reports_through = 0;
    assert!(script.frame(window));
    script.send(window, at(pointer_move(50.0, 20.0), 1_500_000_000));
    assert!(script.frame(window));
    assert_eq!(script.handler().latency_counts().pending, 1);
    script.command(Command::Menu(1));
    assert!(script.frame(window));
    assert_eq!(script.handler().elided_frames(), 1);
    assert_eq!(script.handler_mut().poll_latency().dropped, 1);
    script.handler_mut().reset_latency();

    assert!(script.wake_pending());
    assert!(script.frame(window));
    assert_eq!(script.handler().presenter().serial(), 3);
    assert_eq!(script.handler().stats().oldest_input, None);
    assert_eq!(script.handler().latency_counts(), LatencyCounts::default());
    assert!(!script.frame(window));
}

#[test]
fn an_offscreen_capture_advancing_the_serial_cannot_hide_a_drop() {
    let mut script = script();
    let window = script.windows()[0];
    script.handler_mut().presenter_mut().drop_at = Some(DropAt::Capture);
    script.handler_mut().app_mut().paint = Some(Box::new(|cx| cx.capture(1)));
    assert!(script.frame(window));
    assert_eq!(script.handler().presenter().serial(), 2);
    assert!(script.wake_pending());
    assert!(script.frame(window));
    assert_eq!(script.handler().presenter().serial(), 3);
    assert!(!script.frame(window));
}

#[test]
fn a_newer_draw_supersedes_both_in_flight_and_late_feedback() {
    let mut script = script();
    let window = script.windows()[0];
    assert!(script.frame(window));
    script.handler().presenter().report_drop(1);
    assert!(script.resize(window, (200.0, 150.0), 1.0));
    assert!(script.wake_pending());
    assert!(!script.frame(window));
    script.handler().presenter().report_drop(1);
    assert!(!script.wake_pending());
    script.handler().presenter().report_drop(2);
    assert!(script.wake_pending());
    assert!(script.frame(window));
    assert_eq!(script.handler().presenter().serial(), 3);
    assert!(!script.frame(window));
}

#[test]
fn independent_demand_absorbs_the_drop_and_can_arm_a_new_watch() {
    independent_request(false);
}

#[test]
fn a_direct_window_request_arms_the_new_submission() {
    independent_request(true);
}

fn independent_request(owner: bool) {
    for wake_first in [false, true] {
        let mut script = script_with(true, Atlas::default());
        let window = after_startup(&mut script);
        assert!(script.frame(window));
        script.handler().presenter().report_drop(2);
        if wake_first {
            assert!(script.wake_pending());
        }
        if owner {
            script.handler_mut().app_mut().build = scene(Some("fresh"));
            script.host_mut().window(window).unwrap().request_frame();
        } else {
            script.command(Command::Menu(1));
        }
        if !wake_first {
            assert!(script.wake_pending());
        }
        assert!(script.frame(window));
        assert_eq!(script.handler().presenter().serial(), 3);
        if owner {
            assert_eq!(script.window(window).unwrap().announcements(), ["fresh"]);
        }
        assert!(!script.frame(window));
        script.handler().presenter().report_drop(3);
        assert!(script.wake_pending());
        assert!(script.frame(window));
        assert_eq!(script.handler().presenter().serial(), 4);
        script.handler().presenter().report_drop(4);
        assert!(!script.wake_pending());
        assert!(!script.frame(window));
    }
}

#[test]
fn hiding_cancels_the_watch_and_a_queued_retry() {
    let mut script = script();
    let window = script.windows()[0];
    assert!(script.frame(window));
    script.send(window, Event::Visibility(false));
    script.handler().presenter().report_drop(1);
    assert!(!script.wake_pending());
    script.send(window, Event::Visibility(true));
    assert!(script.frame(window));
    script.handler().presenter().report_drop(2);
    assert!(script.wake_pending());
    script.send(window, Event::Visibility(false));
    // the already queued host event cannot be withdrawn. skip its build.
    assert!(script.frame(window));
    assert_eq!(script.handler().app().builds, 2);
    assert!(!script.frame(window));
    script.send(window, Event::Visibility(true));
    assert!(script.frame(window));
    assert_eq!(script.handler().presenter().serial(), 3);
    assert!(!script.frame(window));
}

#[test]
fn canceling_a_drop_retry_cannot_suppress_an_explicit_input_flush() {
    flush_before_callback(false);
}

#[test]
fn an_owner_request_after_a_hidden_input_flush_still_builds() {
    flush_before_callback(true);
}

fn flush_before_callback(request: bool) {
    let mut script = script();
    let window = script.windows()[0];
    assert!(script.frame(window));
    // a press on empty space queues input without requesting a frame.
    script.send(window, common::events::pointer_down(300.0, 250.0));
    assert!(!script.frame(window));
    assert!(script.handler().app().events.is_empty());
    script.handler().presenter().report_drop(1);
    assert!(script.wake_pending());
    script.send(window, Event::Visibility(false));
    let (driver, host) = script.split_mut();
    driver.flush_pending_input(host);
    assert!(matches!(&driver.app().events[..], [(_, Event::Pointer(_))]));
    let before = script.handler().app().builds;
    if request {
        script.host_mut().window(window).unwrap().request_frame();
    }
    assert!(script.frame(window));
    assert_eq!(script.handler().app().builds, before + u32::from(request));
    assert!(!script.frame(window));
}

#[test]
fn a_native_composition_end_supersedes_a_queued_drop_retry() {
    native_composition_end(false, true);
}

#[test]
fn a_queued_composition_end_supersedes_a_drop_in_either_order() {
    native_composition_end(true, true);
    native_composition_end(true, false);
}

fn native_composition_end(queued: bool, wake_first: bool) {
    use common::events::compose;
    use common::field::{FIELD, single_style};
    use ev_ui::TextFieldState;
    use std::cell::RefCell;
    use std::rc::Rc;

    for (hide, flush) in [(true, false), (true, true), (false, false)] {
        let mut script = script();
        let window = script.windows()[0];
        let field = Rc::new(RefCell::new(TextFieldState::new()));
        let state = field.clone();
        script.handler_mut().app_mut().build = Box::new(move |ui| {
            ui.focus(FIELD);
            ui.text_field(FIELD, &mut state.borrow_mut(), "", &single_style());
        });
        while script.frame(window) {}
        script.send(window, compose("k", (1, 1), None));
        while script.frame(window) {}
        assert_eq!(field.borrow().composition(), Some((0, 1)));
        let presenter = script.handler().presenter();
        presenter.report_drop(presenter.serial());
        if wake_first {
            assert!(script.wake_pending());
            assert!(script.window(window).unwrap().frame_requested());
        }
        script.retire_composition(window);
        if queued {
            // a release on empty space moves the claim into the input
            // queue without requesting a frame through the driver.
            script.send(window, common::events::pointer_up(300.0, 250.0));
        }
        if !wake_first {
            assert!(script.wake_pending());
        }
        if hide {
            script.send(window, Event::Visibility(false));
        }
        if flush {
            let (driver, host) = script.split_mut();
            driver.flush_pending_input(host);
        } else {
            assert!(script.frame(window));
        }
        assert_eq!(field.borrow().composition(), None, "flush={flush}");
        assert_eq!(field.borrow().undo_steps(), 1);
        if !hide {
            // the field changed independently of the dropped frame.
            let presenter = script.handler().presenter();
            presenter.report_drop(presenter.serial());
            assert!(script.wake_pending());
            assert!(script.frame(window));
            assert!(!script.frame(window));
        }
    }
}

#[test]
fn the_app_can_hide_the_window_during_the_drop_wake() {
    let mut script = script();
    let window = script.windows()[0];
    // losing focus has its own independent frame request.
    script.send(window, Event::Focus(false));
    while script.frame(window) {}
    let latest = script.handler().presenter().serial();
    script.handler_mut().app_mut().on_wake =
        Some(Box::new(move |host| host.window(window).unwrap().hide()));
    script.handler().presenter().report_drop(latest);
    assert!(script.wake_pending());
    assert_eq!(script.handler().app().wakes, 1);
    assert!(!script.frame(window));
}

#[test]
fn a_presenter_handoff_retires_queued_recovery_even_if_serials_restart() {
    handoff(false);
}

#[test]
fn a_presenter_handoff_preserves_a_direct_window_request() {
    handoff(true);
}

fn handoff(owner: bool) {
    let mut script = script();
    let window = script.windows()[0];
    assert!(script.frame(window));
    script.handler().presenter().report_drop(1);
    assert!(script.wake_pending());
    let presenter = script.handler_mut().presenter_mut();
    presenter.serial = 0;
    presenter.dropped.set([0; 2]);
    script.handler_mut().reset_latency();
    if owner {
        script.handler_mut().app_mut().build = scene(Some("fresh"));
        script.host_mut().window(window).unwrap().request_frame();
    } else {
        assert!(script.frame(window));
        assert_eq!(script.handler().app().builds, 1);
        assert!(!script.frame(window));
        script.command(Command::Menu(1));
    }
    assert!(script.frame(window));
    assert_eq!(script.handler().app().builds, 2);
    assert!(!script.frame(window));
    script.handler().presenter().report_drop(1);
    assert!(script.wake_pending());
    assert!(script.frame(window));
    assert_eq!(script.handler().presenter().serial(), 2);
}

#[test]
fn neither_a_positive_nor_a_missing_receipt_requests_a_frame() {
    for through in [0, 1] {
        let mut script = script();
        let window = script.windows()[0];
        script.handler_mut().presenter_mut().reports_through = through;
        assert!(script.frame(window));
        script.advance(Duration::from_secs(1));
        assert!(!script.wake_pending());
        script.host().waker().wake();
        assert!(script.wake_pending());
        assert!(!script.frame(window));
        assert!(script.next_timer_delay().is_none());
    }
}
