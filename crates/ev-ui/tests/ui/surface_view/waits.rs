//! a real worker, two drivers on one scripted host and no application wake
//! override. the channels control ordering independently of the wall clock.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};

use ev_draw::render::NullRenderer;
use ev_host::{Command, Handler, Script, WindowId, WindowOptions};
use ev_ui::{App, Driver, LogicalFlow, LogicalLayoutCx, NullPresenter, PaintCx, Theme};

use super::*;

const TIMEOUT: Duration = Duration::from_secs(5);

struct Held {
    started: Sender<(f32, Sender<()>)>,
    inline: bool,
}

impl Prepare for Held {
    type Row = R;

    fn estimate(&self, _: &R, _: f32) -> f32 {
        ROW
    }

    fn allow_inline(&self, row: &R) -> bool {
        row.0 != 1 || self.inline
    }

    fn prepare(&self, row: &R, cx: &mut PrepareCx<'_>) -> Prepared {
        if row.0 == 1 {
            let (release, gate) = channel();
            self.started.send((cx.width, release)).unwrap();
            gate.recv_timeout(TIMEOUT).unwrap();
        }
        Lines.prepare(row, cx)
    }
}

struct Delayed {
    view: SurfaceView<List, Held>,
    flow: Option<LogicalFlow>,
}

impl App for Delayed {
    fn build(&mut self, ui: &mut Ui) {
        if let Some(flow) = &mut self.flow {
            ui.logical_flow(Id::new("page"), flow, &Style::column().grow(), |ui| {
                self.view.declare_in_flow(ui);
            });
        } else {
            self.view.declare(ui);
        }
    }

    fn logical_layout(&mut self, cx: &mut LogicalLayoutCx<'_>) {
        let flow = self.flow.as_mut().unwrap();
        let area = cx.work_area(flow, VIEW, None).unwrap();
        let work = self.view.surface_mut().work_external(&area, TIMEOUT);
        cx.set_span_extent(VIEW, self.view.surface().content_extent());
        cx.resolve(flow, None);
        assert!(self.view.place_in_flow(cx, work));
    }

    fn paint(&mut self, cx: &mut PaintCx<'_>) {
        if self.flow.is_some() {
            self.view
                .paint_in_flow(cx, self.view.surface().shown_viewport());
        } else {
            self.view.paint(cx);
        }
    }
}

struct Windows {
    idle: common::TestDriver,
    feed: Driver<Delayed, NullPresenter>,
}

impl Handler for Windows {
    fn start(&mut self, host: &mut dyn Host) {
        self.idle.start(host);
        self.feed.start(host);
    }

    fn event(&mut self, host: &mut dyn Host, id: WindowId, event: Event) {
        self.idle.event(host, id, event.clone());
        self.feed.event(host, id, event);
    }

    fn command(&mut self, _: &mut dyn Host, _: Command) {}

    fn wake(&mut self, host: &mut dyn Host) {
        self.idle.wake(host);
        self.feed.wake(host);
    }
}

fn hold_across_resize(logical: bool) {
    let (started, jobs) = channel();
    let (signal, signals) = channel();
    let mut script =
        Script::with_wake_signal(Arc::new(move || signal.send(()).unwrap()), |waker| {
            let heap = Arc::new(HeapBlocks::new());
            let arena = Arena::new(heap.clone(), 1 << 14);
            let atlas = Atlas::default();
            let shaper = Arc::new(FixedShaper);
            let pool = Pool::new(
                1,
                shaper.clone(),
                atlas.clone(),
                arena.clone(),
                Arc::new(move || waker.wake()),
            );
            let mut surface = Surface::new(
                Arc::new(Held {
                    started,
                    inline: false,
                }),
                &pool,
            );
            surface.set_rows(
                List(Arc::new(vec![R(1, 0)])),
                &[Change {
                    old: 0..0,
                    new: 0..1,
                }],
            );
            let app = Delayed {
                view: SurfaceView::new(VIEW, surface),
                flow: logical.then(|| LogicalFlow::new(&[VIEW])),
            };
            let presenter = NullPresenter(NullRenderer::new(arena.clone(), heap, atlas.clone()));
            let options = WindowOptions {
                size: (320.0, 200.0),
                ..WindowOptions::default()
            };
            Windows {
                idle: common::driver(Box::new(|_| {}), 100.0, 100.0),
                feed: Driver::new(
                    app,
                    presenter,
                    shaper.clone(),
                    atlas,
                    arena,
                    options,
                    Theme::dark(&*shaper),
                ),
            }
        });
    let [other, feed] = script.windows()[..] else {
        unreachable!()
    };
    // the other window lost focus when the feed opened.
    assert!((0..5).any(|_| !script.frame(other)));
    let idle_frames = script.frames_delivered(other);
    assert!(script.frame(feed));
    let (width, release) = jobs.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(width, 320.0);
    let layout = script.handler().feed.app().view.layout().unwrap();
    assert_eq!(layout.placeholders, 1);
    assert!(layout.awaiting_worker && layout.needs_frame);
    for _ in 0..120 {
        script.advance(Duration::from_nanos(8_333_333));
        assert!(!script.frame(feed));
        assert!(!script.frame(other));
    }
    assert_eq!(script.frames_delivered(feed), 1);
    assert!(script.resize(feed, (480.0, 200.0), 2.0));
    assert!(!script.frame(feed));
    // the old width produces a process wake but no driver may repaint.
    release.send(()).unwrap();
    let (width, release) = jobs.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(width, 480.0);
    signals.recv_timeout(TIMEOUT).unwrap();
    assert!(script.wake_pending());
    assert!(!script.frame(other));
    assert!(!script.frame(feed));
    // the stale result still occupies the queue. a matching completion
    // must wake the view even without a second empty-to-nonempty edge.
    release.send(()).unwrap();
    signals.recv_timeout(TIMEOUT).unwrap();
    assert!(script.wake_pending());
    assert!(script.frame(feed));
    assert!(!script.frame(feed));
    assert!(!script.frame(other));
    assert_eq!(script.frames_delivered(other), idle_frames);
    assert_eq!(script.frames_delivered(feed), 3);
    let view = &script.handler().feed.app().view;
    let layout = view.layout().unwrap();
    assert_eq!(layout.placeholders, 0);
    assert!(!layout.awaiting_worker && !layout.needs_frame);
    assert_eq!(view.surface().stats().stale_results, 1);
    assert_eq!(
        view.surface().shown_rows().next().unwrap().prepared_width,
        Some(width)
    );
}

#[test]
fn a_worker_wakes_only_the_view_awaiting_the_current_width() {
    hold_across_resize(false);
}

#[test]
fn a_logical_span_waits_for_the_current_width_without_polling() {
    hold_across_resize(true);
}

#[test]
fn replacing_a_surface_retires_its_wait_before_the_next_paint() {
    let (started, jobs) = channel();
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 14);
    let atlas = Atlas::default();
    let pool = Pool::new(
        1,
        Arc::new(FixedShaper),
        atlas.clone(),
        arena.clone(),
        Arc::new(|| {}),
    );
    let prepare = Arc::new(Held {
        started,
        inline: false,
    });
    let make = || {
        let mut surface = Surface::new(prepare.clone(), &pool);
        surface.set_rows(
            List(Arc::new(vec![R(1, 0)])),
            &[Change {
                old: 0..0,
                new: 0..1,
            }],
        );
        surface
    };
    let view = Rc::new(RefCell::new(SurfaceView::new(VIEW, make())));
    let build = view.clone();
    let mut rig = Rig::with_parts(320., 200., 1., (atlas, arena, heap), move |ui| {
        build.borrow_mut().declare(ui);
    });
    let painted = view.clone();
    rig.app().paint = Some(Box::new(move |cx| {
        painted.borrow_mut().paint(cx);
    }));
    rig.send(Event::Visibility(true));
    assert!(rig.frame());
    let (_, release) = jobs.recv_timeout(TIMEOUT).unwrap();
    assert!(view.borrow().layout().unwrap().awaiting_worker);
    *view.borrow_mut().surface_mut() = make();
    // queue a sentinel without painting. once it starts, the same worker
    // has already finished publishing the old result.
    view.borrow_mut().surface_mut().layout(
        Rect::new(0., 0., 320., 200.),
        ev_draw::geom::Scale(1.),
        Duration::ZERO,
    );
    release.send(()).unwrap();
    let (_, next) = jobs.recv_timeout(TIMEOUT).unwrap();
    next.send(()).unwrap();
    assert!(
        !rig.script.wake_pending(),
        "dropped surface woke its driver"
    );
    assert!(!rig.wants_frame());
}

#[test]
fn a_dequeued_row_waits_for_the_builder_without_polling() {
    check_dequeued_row(false);
}

#[test]
fn another_surface_reusing_the_slot_does_not_make_a_dequeued_row_claimable() {
    check_dequeued_row(true);
}

fn check_dequeued_row(reuse: bool) {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 14);
    let atlas = Atlas::default();
    let pool = Arc::new(Pool::inline(
        Arc::new(FixedShaper),
        atlas.clone(),
        arena.clone(),
    ));
    let (started, jobs) = channel();
    let mut surface = Surface::new(
        Arc::new(Held {
            started,
            inline: false,
        }),
        &pool,
    );
    surface.set_rows(
        List(Arc::new(vec![R(1, 0), R(2, 0)])),
        &[Change {
            old: 0..0,
            new: 0..2,
        }],
    );
    let rect = Rect::new(0., 0., 320., 200.);
    let scale = ev_draw::geom::Scale(1.);
    assert_eq!(surface.layout(rect, scale, Duration::ZERO).placeholders, 2);
    let run_one = || {
        let pool = pool.clone();
        std::thread::spawn(move || pool.run_pending(1))
    };
    let first = run_one();
    let (_, release) = jobs.recv_timeout(TIMEOUT).unwrap();
    let second = run_one();
    // the first prepare holds the shared builder. the second runner has
    // popped its job but cannot take its parked row until the first exits.
    let deadline = Instant::now() + TIMEOUT;
    while pool.queued() != 0 {
        assert!(Instant::now() < deadline, "second runner did not dequeue");
        std::thread::yield_now();
    }
    let mut sibling = Surface::new(Arc::new(Lines), &pool);
    if reuse {
        sibling.set_rows(
            List(Arc::new(vec![R(3, 0)])),
            &[Change {
                old: 0..0,
                new: 0..1,
            }],
        );
        sibling.layout(rect, scale, Duration::ZERO);
        // retire the first key so only the second result can wake the
        // driver, even though the first result arrives on an empty queue.
        surface.set_rows(
            List(Arc::new(vec![R(2, 0)])),
            &[Change {
                old: 0..1,
                new: 0..0,
            }],
        );
    }
    let mut rig = Rig::with_parts(320., 200., 1., (atlas, arena, heap), |_| {});
    let surface = Rc::new(RefCell::new(surface));
    let paint = surface.clone();
    rig.app().paint = Some(Box::new(move |cx| {
        let mut surface = paint.borrow_mut();
        surface.layout_in(cx, rect, TIMEOUT);
        surface.paint(cx.frame());
    }));
    rig.send(Event::Visibility(true));
    assert!(rig.frame());
    let polling = rig.wants_frame();
    release.send(()).unwrap();
    assert_eq!(first.join().unwrap(), 1);
    assert_eq!(second.join().unwrap(), 1);
    assert!(!polling, "dequeued job requested another frame");
    assert!(rig.script.wake_pending());
    assert_eq!(rig.settle(), 1);
    let surface = surface.borrow();
    assert_eq!(surface.stats().stale_results, u64::from(reuse));
    assert_eq!(surface.stats().prepares_pool, 2 - u64::from(reuse));
    assert_eq!(surface.stats().prepares_inline, 0);
    assert_eq!(pool.queued(), usize::from(reuse));
}

#[test]
fn a_running_inline_eligible_job_cannot_be_claimed_by_another_frame() {
    check_held_first(true);
}

#[test]
fn a_worker_only_row_does_not_consume_the_next_rows_inline_budget() {
    check_held_first(false);
}

fn check_held_first(inline: bool) {
    let (started, jobs) = channel();
    let (ready, wakes) = channel();
    let rig = crate::surface_support::Rig::new();
    let pool = rig.thread_pool(
        1,
        Arc::new(move || {
            let _ = ready.send(());
        }),
    );
    let mut surface = Surface::new(Arc::new(Held { started, inline }), &pool);
    surface.set_rows(
        List(Arc::new(vec![R(1, 0), R(2, 0)])),
        &[Change {
            old: 0..0,
            new: 0..2,
        }],
    );
    let rect = Rect::new(0.0, 0.0, 320.0, 200.0);
    let scale = ev_draw::geom::Scale(2.0);
    let tick = AtomicU64::new(0);
    surface.set_clock(Arc::new(move || {
        Duration::from_nanos(tick.fetch_add(1, Ordering::Relaxed))
    }));
    assert_eq!(surface.layout(rect, scale, Duration::ZERO).placeholders, 2);
    let (_, release) = jobs.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(pool.queued(), 1);
    let budget = Duration::from_nanos(1);
    let busy = surface.layout(rect, scale, budget);
    assert_eq!(busy.placeholders, 1);
    assert_eq!(surface.stats().prepares_inline, 1);
    assert_eq!(pool.queued(), 0);
    assert!(busy.awaiting_worker && busy.needs_frame);
    surface.reset_index_steps();
    for _ in 0..120 {
        assert_eq!(surface.layout(rect, scale, budget), busy);
    }
    assert_eq!(surface.index_steps(), 0, "unchanged waits reused layout");
    release.send(()).unwrap();
    wakes.recv_timeout(TIMEOUT).unwrap();
    assert!(!surface.layout(rect, scale, budget).needs_frame);
    assert_eq!(surface.stats().prepares_pool, 1);
}

fn queued() -> Env {
    let mut env = env(1, |atlas, arena| {
        Pool::inline(Arc::new(FixedShaper), atlas.clone(), arena.clone())
    });
    env.view
        .borrow_mut()
        .set_budget(Duration::ZERO, Duration::ZERO);
    assert!(env.rig.frame());
    assert!(!env.rig.wants_frame());
    env
}

#[test]
fn a_result_arriving_between_layout_and_parking_is_delivered() {
    let mut env = queued();
    let view = env.view.clone();
    let pool = env.pool.clone();
    env.rig.app().paint = Some(Box::new(move |cx| {
        let mut view = view.borrow_mut();
        let rect = view.visible_rect(cx).unwrap();
        let surface = view.surface_mut();
        let layout = surface.layout(rect, cx.scale(), Duration::ZERO);
        if layout.awaiting_worker {
            assert_eq!(pool.run_pending(1), 1);
        }
        surface.request_progress(cx);
        surface.paint(cx.frame());
    }));
    env.rig.send(Event::Visibility(true));
    assert!(env.rig.frame());
    assert!(!env.rig.wants_frame());
    assert!(env.rig.script.wake_pending());
    assert_eq!(env.rig.app().wakes, 1);
    assert!(env.rig.frame());
    assert_eq!(env.view.borrow().surface().stats().prepares_pool, 1);
    assert!(!env.rig.wants_frame());
}

#[test]
fn an_unchanged_frame_rearms_the_wait_and_hiding_retires_it() {
    for hidden in [false, true] {
        let mut env = queued();
        env.rig.send(Event::Visibility(true));
        assert!(env.rig.frame());
        if hidden {
            env.rig.send(Event::Visibility(false));
        }
        assert_eq!(env.pool.run_pending(1), 1);
        assert_eq!(env.rig.script.wake_pending(), !hidden);
        assert_eq!(env.rig.frame(), !hidden);
        if hidden {
            env.rig.send(Event::Visibility(true));
            assert!(env.rig.frame());
        }
        assert_eq!(env.view.borrow().layout().unwrap().placeholders, 0);
        assert!(!env.rig.wants_frame());
    }
}

#[test]
fn a_completion_requests_a_frame_for_an_unfocused_visible_window() {
    check_completion(completed_unfocused(), true);
}

#[test]
fn hiding_after_completion_before_wake_delivery_parks_the_result() {
    let mut env = completed_unfocused();
    let window = env.rig.window;
    env.rig.script.host_mut().window(window).unwrap().hide();
    check_completion(env, false);
}

#[test]
fn hiding_in_host_wake_parks_the_completed_result() {
    let mut env = completed_unfocused();
    let window = env.rig.window;
    env.rig.app().on_wake = Some(Box::new(move |host| host.window(window).unwrap().hide()));
    check_completion(env, false);
}

fn completed_unfocused() -> Env {
    let mut env = queued();
    env.rig.send(Event::Focus(false));
    env.rig.settle();
    assert_eq!(env.pool.run_pending(1), 1);
    env
}

fn check_completion(mut env: Env, visible: bool) {
    assert!(env.rig.script.wake_pending());
    assert_eq!(env.rig.app().wakes, 1);
    assert_eq!(env.rig.wants_frame(), visible);
    if !visible {
        env.rig.send(Event::Visibility(true));
    }
    assert_eq!(env.rig.settle(), 1);
    assert_eq!(env.view.borrow().layout().unwrap().placeholders, 0);
    assert_eq!(env.view.borrow().surface().stats().prepares_pool, 1);
    assert_eq!(env.pool.queued(), 0);
}

#[test]
fn a_frame_delivered_after_hiding_does_not_rearm_the_wait() {
    let mut env = queued();
    env.rig.send(Event::Focus(false));
    env.rig.send(Event::Visibility(false));
    assert!(env.rig.frame());
    assert_eq!(env.pool.run_pending(1), 1);
    assert!(
        !env.rig.script.wake_pending(),
        "hidden frame rearmed its wait"
    );
    env.rig.send(Event::Visibility(true));
    assert!(env.rig.frame());
    assert_eq!(env.view.borrow().layout().unwrap().placeholders, 0);
    assert!(!env.rig.wants_frame());
}

#[test]
fn a_driver_adopting_a_hidden_window_does_not_arm_a_wait() {
    let mut env = queued();
    env.rig.send(Event::Visibility(false));
    let mut driver = common::driver(Box::new(|_| {}), 400., 300.);
    driver.adopt_window(env.rig.window);
    *env.rig.driver_mut() = driver;
    check_hidden_paint(env);
}

#[test]
fn hiding_in_after_build_retires_the_wait_before_paint() {
    let mut env = queued();
    // settle the independent frame request from losing keyboard focus.
    env.rig.send(Event::Focus(false));
    env.rig.settle();
    env.rig.app().after_build = Some(Box::new(|cx| cx.native_window().unwrap().hide()));
    check_hidden_paint(env);
}

fn check_hidden_paint(mut env: Env) {
    let view = env.view.clone();
    let pool = env.pool.clone();
    env.rig.app().paint = Some(Box::new(move |cx| {
        let mut view = view.borrow_mut();
        let rect = Rect::new(0., 0., 400., 300.);
        let layout = view.surface_mut().layout_in(cx, rect, Duration::ZERO);
        if layout.awaiting_worker {
            // finish before the host can deliver any visibility event
            assert_eq!(pool.run_pending(1), 1);
        }
    }));
    env.rig.script.command(Command::Menu(1));
    assert!(env.rig.frame());
    assert_eq!(env.pool.queued(), 0);
    assert!(!env.rig.script.wake_pending(), "hidden paint armed a wake");
    env.rig.app().after_build = None;
    env.rig.send(Event::Visibility(true));
    assert!(env.rig.frame());
    assert_eq!(env.view.borrow().surface().stats().prepares_pool, 1);
    assert!(!env.rig.wants_frame());
}

#[test]
fn removing_a_pending_target_cancels_the_wait() {
    let mut env = queued();
    env.view.borrow_mut().surface_mut().set_rows(
        List(Arc::new(Vec::new())),
        &[Change {
            old: 0..1,
            new: 0..0,
        }],
    );
    env.rig.send(Event::Visibility(true));
    assert!(env.rig.frame());
    assert!(!env.view.borrow().layout().unwrap().awaiting_worker);
    assert_eq!(env.pool.run_pending(1), 0);
    assert!(!env.rig.script.wake_pending());
    assert!(!env.rig.wants_frame());
}

#[test]
fn a_removed_staged_row_requires_a_fresh_reflow() {
    for adopt in [false, true] {
        let mut env = inline_env(2);
        let view = env.view.clone();
        let pool = env.pool.clone();
        env.rig.app().paint = Some(Box::new(move |cx| {
            let mut view = view.borrow_mut();
            let rect = view.visible_rect(cx).unwrap();
            view.stage_reflow(cx, rect);
            assert!(view.reflow_ready());

            let rows = List(Arc::new(vec![R(1, 0)]));
            let changes = [Change {
                old: 1..2,
                new: 1..1,
            }];
            if adopt {
                let mut built = Surface::new(Arc::new(Lines), &pool);
                built.fill(rows, [], rect.w);
                view.surface_mut().adopt(&mut built, &changes);
            } else {
                view.surface_mut().set_rows(rows, &changes);
            }
            assert!(!view.reflow_ready());
            // an edit can also land between a peer readiness check and commit.
            view.commit_reflow();
            assert_eq!(view.surface().shown_rows().count(), 2);
            assert_eq!(view.layout().unwrap().visible_rows, 2);

            view.stage_reflow(cx, rect);
            assert!(view.reflow_ready());
            view.commit_reflow();
            assert_eq!(view.surface().shown_rows().count(), 1);
            assert_eq!(view.layout().unwrap().visible_rows, 1);
        }));
        env.rig.send(Event::Visibility(true));
        assert!(env.rig.frame());
        assert!(!env.rig.wants_frame());
    }
}

#[test]
fn leaving_an_external_origin_invalidates_a_staged_reflow() {
    for id in [100, 101] {
        let mut env = inline_env(0);
        let view = env.view.clone();
        let pool = env.pool.clone();
        env.rig.app().paint = Some(Box::new(move |cx| {
            let mut view = view.borrow_mut();
            let rect = view.visible_rect(cx).unwrap();
            view.surface_mut().set_external_offset(0.0);
            view.stage_reflow(cx, rect);
            assert!(view.reflow_ready());
            view.surface_mut().scroll_to_top();
            assert!(!view.reflow_ready());

            view.surface_mut().set_external_offset(0.0);
            view.surface_mut().set_rows(
                List(Arc::new((1..=100).map(|id| R(id, 0)).collect())),
                &[Change {
                    old: 0..0,
                    new: 0..100,
                }],
            );
            view.stage_reflow(cx, rect);
            pool.run_pending(usize::MAX);
            view.stage_reflow(cx, rect);
            assert!(view.reflow_ready());

            // both an already visible target and a missing one can leave
            // the anchor unchanged while restoring ordinary tail-follow.
            view.surface_mut().reveal(id);
            assert!(!view.reflow_ready());
            view.commit_reflow();
            assert_eq!(view.surface().shown_rows().count(), 0);
            view.stage_reflow(cx, rect);
            assert!(!view.reflow_ready());
            pool.run_pending(usize::MAX);
            view.stage_reflow(cx, rect);
            assert!(view.reflow_ready());
            view.commit_reflow();
            assert_eq!(view.surface().shown_rows().last().unwrap().id, 100);
            assert!(view.surface().shown_rows().all(|row| row.chunk.is_some()));
        }));
        env.rig.send(Event::Visibility(true));
        assert!(env.rig.frame());
    }
}

#[test]
fn scrolling_invalidates_a_stage_even_when_the_index_is_unchanged() {
    let mut env = inline_env(10);
    let view = env.view.clone();
    env.rig.app().paint = Some(Box::new(move |cx| {
        let mut view = view.borrow_mut();
        let rect = view.visible_rect(cx).unwrap();
        view.stage_reflow(cx, rect);
        assert!(view.reflow_ready());
        view.surface_mut().scroll_by(ROW);
        assert!(!view.reflow_ready());
        view.commit_reflow();
        assert_eq!(view.layout().unwrap().scroll, 0.0);
        view.stage_reflow(cx, rect);
        assert!(view.reflow_ready());
        view.commit_reflow();
        assert_eq!(view.layout().unwrap().scroll, ROW);
    }));
    env.rig.send(Event::Visibility(true));
    assert!(env.rig.frame());
}

#[test]
fn staged_reflow_wakes_to_commit_the_new_width() {
    let mut env = inline_env(1);
    let view = env.view.clone();
    env.rig.app().paint = Some(Box::new(move |cx| {
        let mut view = view.borrow_mut();
        let mut rect = view.visible_rect(cx).unwrap();
        rect.w = 250.0;
        view.stage_reflow(cx, rect);
        if view.reflow_ready() {
            view.commit_reflow();
        }
    }));
    env.rig.send(Event::Visibility(true));
    assert!(env.rig.frame());
    assert!(env.view.borrow().layout().unwrap().awaiting_worker);
    assert!(!env.rig.wants_frame());
    assert_eq!(env.pool.run_pending(1), 1);
    assert!(env.rig.script.wake_pending());
    assert!(env.rig.frame());
    assert!(!env.view.borrow().layout().unwrap().awaiting_worker);
    assert_eq!(
        env.view
            .borrow()
            .surface()
            .shown_rows()
            .next()
            .unwrap()
            .prepared_width,
        Some(250.0)
    );
    assert!(!env.rig.wants_frame());
}

#[test]
fn a_failed_staged_row_publishes_one_terminal_placeholder() {
    struct Fails;
    impl Prepare for Fails {
        type Row = R;

        fn estimate(&self, _: &R, _: f32) -> f32 {
            ROW
        }

        fn prepare(&self, _: &R, _: &mut PrepareCx<'_>) -> Prepared {
            panic!("deliberate staged prepare failure");
        }
    }

    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 14);
    let atlas = Atlas::default();
    let pool = Pool::inline(Arc::new(FixedShaper), atlas.clone(), arena.clone());
    let mut surface = Surface::new(Arc::new(Fails), &pool);
    surface.set_rows(
        List(Arc::new(vec![R(1, 0)])),
        &[Change {
            old: 0..0,
            new: 0..1,
        }],
    );
    let view = Rc::new(RefCell::new(SurfaceView::new(VIEW, surface)));
    let build = view.clone();
    let mut rig = Rig::with_parts(320., 200., 1., (atlas, arena, heap), move |ui| {
        build.borrow_mut().declare(ui);
    });
    let staged = view.clone();
    rig.app().paint = Some(Box::new(move |cx| {
        let mut view = staged.borrow_mut();
        let rect = view.visible_rect(cx).unwrap();
        view.stage_reflow(cx, rect);
        if view.reflow_ready() {
            view.commit_reflow();
        }
    }));
    rig.send(Event::Visibility(true));
    assert!(rig.frame());
    assert_eq!(pool.run_pending(1), 1);
    assert!(rig.script.wake_pending());
    assert!(rig.frame());
    assert!(!rig.wants_frame());
    let view = view.borrow();
    assert_eq!(view.surface().stats().failed_prepares, 1);
    assert!(view.surface().shown_rows().next().unwrap().chunk.is_none());
    assert_eq!(view.layout().unwrap().placeholders, 1);
}
