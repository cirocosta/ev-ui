//! A window's frame clock: when frames are delivered and of which kind.
//!
//! Contract:
//!
//! - With no request the display link is paused and nothing runs. The
//!   callback that delivers a frame pauses the link when the handler did
//!   not ask for another, so there is no extra tick.
//! - An explicit clock request resumes a paused link for one tick if
//!   the view can receive it. Otherwise it follows ordinary scheduling.
//! - An ordinary request on a paused link delivers an `Immediate` frame as
//!   soon as the running callback and the events queued behind it are done,
//!   and resumes the link if the handler asks again. Overdue wheel
//!   bursts and input that arrives after a submission for that refresh
//!   wait for the link to avoid blocking pending input callbacks.
//! - A request while the link runs waits for its tick. With a frame lead
//!   the tick arms a timer for `target - lead`. Overdue wheel bursts draw
//!   at the tick to give the input a full refresh to catch up.
//! - Initial geometry and external size changes wait for the display
//!   link, including during live resize. `AppKit` can update the edge
//!   without waiting for Metal.
//!   A resize without a usable display link presents in a transaction.
//! - A submission owns its refresh even across a pause and a new
//!   request. A drawable that blocked through the target can own the
//!   following refresh instead. Leave demand pending for the next tick.
//!
//! With a link, nothing here allocates per frame: the frame is a `Copy`
//! value, the link and the timer are made once. Without one, each requested
//! follow-up allocates a delayed main-queue closure so timers and input run.

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use dispatch2::{DispatchQueue, DispatchTime};
use objc2::MainThreadMarker;
use objc2_app_kit::{NSScreen, NSWindow};
use objc2_quartz_core::CADisplayLink;

use super::app::{Fallback, Queued, post};
use super::host::{media_time, now};
use super::link::Link;
use super::view::EvView;
use super::window::WindowShared;
use crate::{Event, FrameKind, FrameTime, Scroll, ScrollPhase, Time};

mod feedback;
use feedback::Feedback;

/// 120 Hz, until the screen or a tick says otherwise.
const DEFAULT_INTERVAL: u64 = 8_333_333;
/// A tick spacing outside this range is not a refresh interval.
const PLAUSIBLE: std::ops::RangeInclusive<u64> = 1_000_000..=100_000_000;
/// A late-latch timer for a moment that has all but passed is not worth
/// arming: deliver at once.
const MIN_ARM: Duration = Duration::from_micros(100);

/// `target` moved to the first refresh after `now`, on the same cadence:
/// `target` itself while it is ahead. An estimate made when a frame was
/// queued is for the refresh that followed that moment; a frame that waited
/// in the queue past it has to be given the one after.
pub(super) fn refresh_after(now: Time, target: Time, interval: u64) -> Time {
    if target > now || interval == 0 {
        return target;
    }
    let steps = now.since(target).as_nanos() / u128::from(interval) + 1;
    let ahead = u64::try_from(steps).unwrap_or(0).saturating_mul(interval);
    target + Duration::from_nanos(ahead)
}

fn suppress_after_immediate(
    now: Time,
    target: Time,
    immediate: (Time, Time),
    interval: u64,
) -> bool {
    let half = Duration::from_nanos(interval / 2);
    now.since(immediate.0) < half && target.since(immediate.1) < half
}

fn wheel_waits_for_clock(
    now: Time,
    previous: Option<(Time, bool)>,
    stamp: Time,
    interval: Duration,
) -> bool {
    let Some((previous, waiting)) = previous else {
        return false;
    };
    // measure continuity between requests and delay from the original event stamp.
    now.since(previous) <= interval * 2
        && stamp != Time::default()
        && stamp <= now
        && (waiting || now.since(stamp) >= interval)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Deferred {
    /// attachment reports geometry before a display link can exist.
    Opening,
    /// The resize waits for the clock even when an immediate frame was queued earlier.
    Resize,
    /// an overdue wheel burst or new input for a refresh that already
    /// has a drawable. the ticket identifies a queued hidden-view fallback.
    Input { fallback: Option<u64> },
}

/// The state of one window's frame clock. See the module contract.
pub(super) struct Clock {
    /// A frame was asked for and not yet started.
    requested: Cell<bool>,
    /// The request joined an earlier request for the same frame.
    requests_coalesced: Cell<bool>,
    pub(super) current_coalesced: Cell<Option<bool>>,
    /// The link ticks.
    running: Cell<bool>,
    link: RefCell<Option<Link>>,
    live_resize: Cell<bool>,
    #[cfg(feature = "perf")]
    pub(super) resize_gesture: Cell<(usize, Option<Time>)>,
    deferred: Cell<Option<Deferred>>,
    /// Most recent wheel demand and whether its burst has switched to the clock.
    last_wheel_request: Cell<Option<(Time, bool)>>,
    wheel_dispatch: Cell<Option<(Time, ScrollPhase)>>,
    next_input_fallback: Cell<u64>,
    in_frame: Cell<bool>,
    /// one no-clock follow-up is queued; cleared only when it is delivered.
    fallback_pending: Cell<bool>,
    /// Last immediate frame, until a display tick or a new external request.
    last_immediate: Cell<Option<(Time, Time)>>,
    /// a layer submission has already filled this refresh.
    claimed: Cell<Option<Time>>,
    /// The next refresh at submission time, used only if the link pauses.
    on_pause: Cell<Option<Time>>,
    /// one optional recovery for a queue observed in presentation receipts.
    drain: Cell<Option<Time>>,
    feedback: Cell<Feedback>,
    /// The last tick's target and the refresh interval in nanoseconds.
    refresh: Cell<(Time, u64)>,
    lead: Cell<Option<Duration>>,
    /// The target and interval of the frame the timer will deliver.
    armed: Cell<Option<(Time, u64)>>,
    /// The timer actually delayed delivery of this target.
    latched: Cell<Option<Time>>,
}

impl Clock {
    pub(super) fn new() -> Self {
        Self {
            requested: Cell::new(false),
            requests_coalesced: Cell::new(false),
            current_coalesced: Cell::new(None),
            running: Cell::new(false),
            link: RefCell::new(None),
            live_resize: Cell::new(false),
            #[cfg(feature = "perf")]
            resize_gesture: Cell::new((0, None)),
            deferred: Cell::new(None),
            last_wheel_request: Cell::new(None),
            wheel_dispatch: Cell::new(None),
            next_input_fallback: Cell::new(0),
            in_frame: Cell::new(false),
            fallback_pending: Cell::new(false),
            last_immediate: Cell::new(None),
            claimed: Cell::new(None),
            on_pause: Cell::new(None),
            drain: Cell::new(None),
            feedback: Cell::new(Feedback::default()),
            refresh: Cell::new((Time::default(), DEFAULT_INTERVAL)),
            lead: Cell::new(None),
            armed: Cell::new(None),
            latched: Cell::new(None),
        }
    }

    // a committed drawable can be waiting for scanout even after the GPU
    // finished. presentation receipts can lag by another refresh, so they
    // cannot reliably distinguish a healthy pipeline from a backed-up one.
    fn submitted(
        &self,
        frame: FrameTime,
        acquisition: &Range<Time>,
        submitted_at: impl FnOnce() -> Option<Time>,
    ) {
        if frame.interval == 0 || frame.kind == FrameKind::Resize {
            return;
        }
        // ignore misses before acquisition or during encode. layout can
        // take much of the frame before we even ask for a drawable.
        if frame.kind == FrameKind::Clock
            && (acquisition.start >= frame.target || acquisition.end < frame.target)
        {
            return;
        }
        let Some(at) = submitted_at() else { return };
        // If the CPU work alone would have missed, skipping another
        // tick would penalize a slow producer without draining a queue.
        let wait = acquisition.end - acquisition.start;
        if frame.kind == FrameKind::Immediate || at.since(frame.target) < wait {
            self.claimed
                .set(Some(refresh_after(at, frame.target, frame.interval)));
        }
    }

    pub(super) fn reset_pacing(&self) {
        self.claimed.set(None);
        self.on_pause.set(None);
        self.latched.set(None);
        self.last_immediate.set(None);
        self.reset_feedback();
    }

    fn reset_feedback(&self) {
        self.drain.set(None);
        self.feedback.set(Feedback::default());
    }

    fn suppress_tick(&self, now: Time, target: Time, interval: u64) -> bool {
        let recent = self
            .last_immediate
            .take()
            .is_some_and(|immediate| suppress_after_immediate(now, target, immediate, interval));
        let owns = |t: Time| t.as_nanos().abs_diff(target.as_nanos()) < interval / 2;
        let drain = self.drain.take();
        self.claimed.take().is_some_and(owns) || drain.is_some_and(owns) || recent
    }

    pub(super) fn defer_input(&self, wheel: bool, can_tick: impl FnOnce() -> bool) -> bool {
        (wheel || self.claimed.get().is_some_and(|target| now() < target)) && can_tick()
    }

    pub(super) fn begin_wheel_dispatch(&self, scroll: &Scroll) {
        if matches!(
            scroll.phase,
            ScrollPhase::MayBegin
                | ScrollPhase::Began
                | ScrollPhase::MomentumBegan
                | ScrollPhase::Ended
                | ScrollPhase::Cancelled
                | ScrollPhase::MomentumEnded
        ) {
            self.last_wheel_request.set(None);
        }
        self.wheel_dispatch.set(Some((scroll.time, scroll.phase)));
    }

    pub(super) fn end_wheel_dispatch(&self) {
        self.wheel_dispatch.set(None);
    }

    pub(super) fn wheel_demand_waits(&self) -> bool {
        let Some((stamp, phase)) = self.wheel_dispatch.take() else {
            return false;
        };
        if matches!(
            phase,
            ScrollPhase::Ended | ScrollPhase::Cancelled | ScrollPhase::MomentumEnded
        ) {
            return false;
        }
        let now = now();
        let waits = wheel_waits_for_clock(
            now,
            self.last_wheel_request.get(),
            stamp,
            Duration::from_nanos(self.refresh.get().1),
        );
        self.last_wheel_request.set(Some((now, waits)));
        waits
    }

    pub(super) fn set_lead(&self, lead: Option<Duration>) {
        if self.lead.replace(lead) != lead {
            self.reset_feedback();
        }
        if lead.is_none() {
            self.armed.set(None);
            self.with_link(Link::disarm);
        }
    }

    pub(super) fn running(&self) -> bool {
        self.running.get()
    }

    // a paused link can still have a drawable in flight. allow two
    // refreshes after the last target before retiring its pool.
    pub(super) fn recent_target(&self, now: Time) -> bool {
        let (tick, interval) = self.refresh.get();
        let target = self
            .last_immediate
            .get()
            .map_or(tick, |(_, at)| at.max(tick));
        let target = self.claimed.get().map_or(target, |at| at.max(target));
        target != Time::default() && now.since(target) < Duration::from_nanos(interval) * 2
    }

    pub(super) fn drawing(&self, now: Time) -> bool {
        self.in_frame.get() || self.requested.get() || self.running() || self.recent_target(now)
    }

    fn with_link(&self, f: impl FnOnce(&Link)) {
        if let Some(link) = self.link.borrow().as_ref() {
            f(link);
        }
    }

    /// Stops the clock for good.
    pub(super) fn teardown(&self) {
        self.requested.set(false);
        self.deferred.set(None);
        self.running.set(false);
        self.armed.set(None);
        if let Some(link) = self.link.borrow_mut().take() {
            link.invalidate();
        }
    }
}

/// The screen's refresh interval in nanoseconds, if it reports one.
fn screen_interval(window: Option<&NSWindow>) -> Option<u64> {
    let seconds = window?.screen()?.minimumRefreshInterval();
    // a refresh interval is a few milliseconds; the cast cannot overflow.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let nanos = (seconds * 1e9).round() as u64;
    PLAUSIBLE.contains(&nanos).then_some(nanos)
}

/// The highest refresh rate of the window's screen, or of any screen.
fn max_rate(mtm: MainThreadMarker, window: Option<&NSWindow>) -> f32 {
    let own = window
        .and_then(NSWindow::screen)
        .map(|s| s.maximumFramesPerSecond());
    let best = own.unwrap_or_else(|| {
        NSScreen::screens(mtm)
            .iter()
            .map(|s| s.maximumFramesPerSecond())
            .max()
            .unwrap_or(0)
    });
    // refresh rates are small integers, so the conversion is exact.
    #[allow(clippy::cast_precision_loss)]
    if best > 0 { best as f32 } else { 120.0 }
}

impl WindowShared {
    pub(super) fn frame_submitted(
        &self,
        frame: FrameTime,
        acquisition: Range<Time>,
        serial: u64,
        presented_at: impl FnOnce(u64) -> Option<Time>,
    ) {
        let clock = &self.clock;
        if !clock.in_frame.get() || clock.live_resize.get() {
            return;
        }
        // a late submit still occupies the next refresh when we pause.
        // sample here, before the rest of the callback can cross a tick.
        let at = now();
        if frame.kind == FrameKind::Clock && frame.interval != 0 {
            clock
                .on_pause
                .set(Some(refresh_after(at, frame.target, frame.interval)));
        }
        clock.submitted(frame, &acquisition, || {
            self.layer.displaySyncEnabled().then_some(at)
        });
        if frame.kind != FrameKind::Clock
            || clock.claimed.get().is_some()
            || !PLAUSIBLE.contains(&frame.interval)
        {
            clock.reset_feedback();
            return;
        }
        let mut feedback = clock.feedback.get();
        // Any delay until the timer fires can hide the entire wait.
        let latched = clock.latched.take() == Some(frame.target);
        // At the tick, two drawables stall acquisition through the target
        // when a refresh is queued. Receipts prove nothing there: neither
        // read them nor judge a later latched frame by them.
        if !self.triple_buffered && !latched {
            feedback.forget();
            clock.feedback.set(feedback);
            return;
        }
        // At an ordinary tick, receipts can shift by a refresh even while
        // the layer hands out drawables immediately. Require pressure.
        let wait = acquisition.end - acquisition.start;
        let pressure = latched || wait >= Duration::from_nanos(frame.interval / 100);
        if feedback.observe(frame, serial, pressure, presented_at)
            && self.layer.displaySyncEnabled()
        {
            clock
                .drain
                .set(Some(frame.target + Duration::from_nanos(frame.interval)));
        }
        clock.feedback.set(feedback);
    }

    /// reserve one initial frame before `AppKit` can report geometry.
    pub(super) fn begin_opening(&self) {
        self.clock.requested.set(true);
        self.clock.deferred.set(Some(Deferred::Opening));
    }

    /// attach the display link after the view joins its window.
    pub(super) fn install_clock(self: &Rc<Self>, mtm: MainThreadMarker, view: &EvView) {
        let window = view.window();
        let clock = &self.clock;
        let rate = max_rate(mtm, window.as_deref());
        if let Some(nanos) = screen_interval(window.as_deref()) {
            clock.refresh.set((Time::default(), nanos));
        }
        *clock.link.borrow_mut() = Link::new(mtm, view, Rc::downgrade(self), rate);
        let linked = clock.link.borrow().is_some();
        if !linked {
            eprintln!("ev-host: window {}: no frame clock (no timer)", self.id.0);
        }
        self.finish_opening(linked && self.is_visible() && view.display_link_can_tick());
    }

    fn finish_opening(&self, can_tick: bool) {
        // transfer the pending request to the resize path. asking for a
        // second frame here would count one opening as two requests.
        self.clock.deferred.set(Some(Deferred::Resize));
        if can_tick {
            self.resume();
        } else {
            self.release_deferred_frame();
        }
    }

    /// The window moved to another screen or changed scale: follow its
    /// refresh interval and top rate.
    pub(super) fn screen_changed(&self, window: Option<&NSWindow>) {
        let clock = &self.clock;
        clock.reset_pacing();
        if let Some(nanos) = screen_interval(window) {
            let (target, _) = clock.refresh.get();
            clock.refresh.set((target, nanos));
        }
        if let Some(mtm) = MainThreadMarker::new() {
            let rate = max_rate(mtm, window);
            clock.with_link(|link| link.set_max_rate(rate));
        }
    }

    /// Asks for one frame. See the module contract.
    pub(super) fn request_frame(&self, defer_input: impl FnOnce() -> bool) {
        let clock = &self.clock;
        let pending = clock.requested.replace(true);
        clock.requests_coalesced.set(pending);
        if clock.in_frame.get() {
            // asked from inside a frame: `end_frame` resumes the link.
            return;
        }
        // new input can replace an unsubmitted immediate, but cannot
        // reclaim a refresh with a committed drawable.
        clock.last_immediate.set(None);
        if pending || clock.running.get() {
            return;
        }
        if clock.live_resize.get() {
            // the link draws both geometry changes and held-size updates.
            self.resume();
            return;
        }
        if clock.link.borrow().is_some() && defer_input() {
            clock.deferred.set(Some(Deferred::Input { fallback: None }));
            self.resume();
            return;
        }
        self.post_frame(FrameKind::Immediate);
    }

    fn resume(&self) {
        let clock = &self.clock;
        let link = clock.link.borrow();
        clock.running.set(link.is_some());
        if let Some(link) = link.as_ref() {
            link.set_paused(false);
        } else if clock.requested.get() {
            // no display callback can answer a request made inside a frame.
            self.post_fallback_frame();
        }
    }

    fn pause(&self) {
        let clock = &self.clock;
        clock.reset_feedback();
        clock.running.set(false);
        clock.armed.set(None);
        clock.with_link(|link| {
            link.set_paused(true);
            link.disarm();
        });
        self.resize.clock_paused();
    }

    /// The target of the next refresh after `now`: on the phase of the
    /// last tick, or one interval away when no tick was seen.
    fn estimate(&self, now: Time) -> (Time, u64) {
        let (reference, interval) = self.clock.refresh.get();
        if reference == Time::default() || interval == 0 {
            return (now + Duration::from_nanos(interval), interval);
        }
        if now <= reference {
            return (reference, interval);
        }
        let steps = now.since(reference).as_nanos() / u128::from(interval) + 1;
        let ahead = u64::try_from(steps).unwrap_or(0).saturating_mul(interval);
        (reference + Duration::from_nanos(ahead), interval)
    }

    /// Queues a frame whose target is estimated.
    fn post_frame(&self, kind: FrameKind) {
        post(Queued::Event(self.id, Event::Frame(self.frame_time(kind))));
    }

    fn frame_time(&self, kind: FrameKind) -> FrameTime {
        let now = now();
        let (target, interval) = self.estimate(now);
        FrameTime {
            now,
            target,
            interval,
            kind,
        }
    }

    /// yield between no-clock frames even when a handler keeps requesting.
    fn post_fallback_frame(&self) {
        if self.clock.fallback_pending.replace(true) {
            return;
        }
        let id = self.id;
        let frame = self.frame_time(FrameKind::Immediate);
        let interval = frame.interval.clamp(*PLAUSIBLE.start(), *PLAUSIBLE.end());
        let when = DispatchTime::try_from(Duration::from_nanos(interval))
            .expect("bounded fallback interval");
        DispatchQueue::main()
            .after(when, move || {
                post(Queued::FallbackFrame(id, frame, Fallback::Timer));
            })
            .expect("bounded main-queue deadline");
    }

    /// release the pending callback before its handler can request another.
    pub(super) fn begin_fallback(&self) -> bool {
        self.clock.fallback_pending.replace(false)
    }

    /// Defers an external resize when a display clock is available. Pre-arm
    /// before sending `Resized`, so the handler cannot draw in the callback.
    pub(super) fn defer_resize_frame(&self, displayed: bool) -> bool {
        let clock = &self.clock;
        if clock.deferred.get() == Some(Deferred::Opening) {
            return true;
        }
        if !displayed || clock.link.borrow().is_none() {
            return false;
        }
        clock.deferred.set(Some(Deferred::Resize));
        clock.requests_coalesced.set(clock.requested.replace(true));
        clock.last_immediate.set(None);
        if !clock.running.get() && !clock.in_frame.get() {
            self.resume();
        }
        true
    }

    /// Answer pending demand if the view cannot wait for a display link tick.
    pub(super) fn release_deferred_frame(&self) {
        let clock = &self.clock;
        clock.reset_pacing();
        match clock.deferred.get() {
            Some(Deferred::Resize) => {
                clock.deferred.set(None);
                self.post_resize_frame();
            }
            Some(Deferred::Input { fallback: None }) if !clock.live_resize.get() => {
                let ticket = clock.next_input_fallback.get();
                clock.next_input_fallback.set(ticket.wrapping_add(1));
                clock.deferred.set(Some(Deferred::Input {
                    fallback: Some(ticket),
                }));
                post(Queued::FallbackFrame(
                    self.id,
                    self.frame_time(FrameKind::Immediate),
                    Fallback::Input(ticket),
                ));
            }
            _ => {}
        }
    }

    /// A queued callback cannot consume demand that an earlier frame already answered.
    pub(super) fn begin_input_fallback(&self, ticket: u64) -> bool {
        let clock = &self.clock;
        if clock.deferred.get()
            != Some(Deferred::Input {
                fallback: Some(ticket),
            })
        {
            return false;
        }
        if clock.live_resize.get() {
            clock.deferred.set(Some(Deferred::Input { fallback: None }));
            return false;
        }
        true
    }

    /// Queues a transactional resize, including the unavailable-clock fallback.
    pub(super) fn post_resize_frame(&self) {
        self.post_frame(FrameKind::Resize);
    }

    /// Whether the frame about to run is still wanted; if so the clock is
    /// in the frame. A resize frame is always wanted and answers any
    /// request made before it.
    pub(super) fn begin_frame(&self, frame: FrameTime) -> bool {
        let clock = &self.clock;
        match frame.kind {
            FrameKind::Resize => {
                clock.deferred.set(None);
                clock.requested.set(false);
                self.layer.setPresentsWithTransaction(true);
            }
            FrameKind::Immediate if clock.deferred.get() == Some(Deferred::Resize) => return false,
            FrameKind::Immediate | FrameKind::Clock => {
                if !clock.requested.replace(false) {
                    return false;
                }
                clock.deferred.set(None);
                // a fallback can leave the flag on until the next ordinary draw.
                if clock.live_resize.get() && self.layer.presentsWithTransaction() {
                    self.layer.setPresentsWithTransaction(false);
                }
            }
        }
        clock.claimed.set(None);
        clock.on_pause.set(None);
        clock
            .last_immediate
            .set((frame.kind == FrameKind::Immediate).then_some((frame.now, frame.target)));
        clock
            .current_coalesced
            .set(Some(clock.requests_coalesced.take()));
        clock.in_frame.set(true);
        true
    }

    /// The frame callback returned: keep the link running if the handler
    /// asked for more, else pause it at once.
    pub(super) fn end_frame(&self) {
        let clock = &self.clock;
        clock.in_frame.set(false);
        clock.current_coalesced.set(None);
        // during a drag a fallback can still be inside AppKit's transaction.
        if !clock.live_resize.get() {
            self.layer.setPresentsWithTransaction(false);
        }
        match (clock.requested.get(), clock.running.get()) {
            (true, false) => self.resume(),
            (false, true) => {
                // Data can wake us before this drawable reaches the screen.
                // Query the layer only when stopping continuous redraws.
                if clock.claimed.get().is_none()
                    && let Some(target) = clock.on_pause.take()
                    && self.layer.displaySyncEnabled()
                {
                    clock.claimed.set(Some(target));
                }
                self.pause();
            }
            _ => {}
        }
    }

    pub(super) fn live_resize(&self) -> bool {
        self.clock.live_resize.get()
    }

    /// A live resize starts or ends.
    pub(super) fn set_live_resize(&self, on: bool) {
        self.clock.reset_pacing();
        #[cfg(not(feature = "perf"))]
        self.clock.live_resize.set(on);
        #[cfg(feature = "perf")]
        if self.clock.live_resize.replace(on) != on {
            let (sequence, _) = self.clock.resize_gesture.get();
            self.clock.resize_gesture.set(if on {
                (sequence + 1, None)
            } else {
                (sequence, Some(now()))
            });
        }
        if !on {
            self.layer.setPresentsWithTransaction(false);
        }
    }

    /// One tick of the display link, about one refresh before `target`.
    pub(super) fn tick(&self, link: &CADisplayLink) {
        let clock = &self.clock;
        let now = now();
        let (stamp, target_seconds) = (link.timestamp(), link.targetTimestamp());
        let target = media_time(target_seconds);
        // the gap between the last refresh and the next is the interval the
        // link runs at, which a variable-rate display changes.
        let measured = media_time(target_seconds - stamp).as_nanos();
        let interval = if PLAUSIBLE.contains(&measured) {
            measured
        } else {
            clock.refresh.get().1
        };
        clock.refresh.set((target, interval));
        if !clock.requested.get() {
            self.pause();
            return;
        }
        // keep the link and demand alive if a submission took this refresh.
        if clock.suppress_tick(now, target, interval) {
            return;
        }
        // a drag can start while input waits for the clock, then hold
        // the original size indefinitely. a real tick can serve both.
        if !clock.live_resize.get()
            && !matches!(clock.deferred.get(), Some(Deferred::Input { .. }))
            && let Some(lead) = clock.lead.get()
        {
            let at = target.since(now).saturating_sub(lead);
            if at > MIN_ARM {
                clock.armed.set(Some((target, interval)));
                clock.with_link(|link| link.arm(at));
                return;
            }
        }
        self.deliver_clock(target, interval);
    }

    /// The late-latch timer fired: deliver the frame the tick held back.
    pub(super) fn late_fire(&self) {
        let clock = &self.clock;
        let Some((target, interval)) = clock.armed.take() else {
            return;
        };
        if clock.requested.get() && !clock.live_resize.get() {
            clock.latched.set(Some(target));
            self.deliver_clock(target, interval);
        }
    }

    fn deliver_clock(&self, target: Time, interval: u64) {
        let frame = FrameTime {
            now: now(),
            target,
            interval,
            kind: FrameKind::Clock,
        };
        post(Queued::Event(self.id, Event::Frame(frame)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acquire(frame: FrameTime, micros: u64) -> Range<Time> {
        frame.now..frame.now + Duration::from_micros(micros)
    }

    #[test]
    fn pool_retirement_waits_for_demand_and_recent_targets() {
        let clock = Clock::new();
        let ms = |n| Time::from_nanos(n * 1_000_000u64);
        assert!(!clock.recent_target(ms(0)));
        clock.refresh.set((ms(100), 16_000_000));
        assert!(clock.drawing(ms(131)));
        assert!(!clock.drawing(ms(132)));
        clock.last_immediate.set(Some((ms(135), ms(148))));
        assert!(clock.drawing(ms(179)));
        assert!(!clock.drawing(ms(180)));
        clock.claimed.set(Some(ms(164)));
        assert!(clock.drawing(ms(195)));
        assert!(!clock.drawing(ms(196)));
        clock.claimed.set(None);
        for flag in [&clock.running, &clock.requested, &clock.in_frame] {
            flag.set(true);
            assert!(clock.drawing(ms(200)));
            flag.set(false);
        }
    }

    #[test]
    fn a_resize_with_the_same_pool_and_scale_preserves_the_claimed_refresh() {
        use objc2_foundation::{NSPoint, NSRect, NSSize};
        use objc2_quartz_core::CAMetalLayer;

        let shared = WindowShared::new(crate::WindowId(1), CAMetalLayer::new());
        let large = NSSize::new(760., 480.);
        let small = NSSize::new(650., 420.);
        let sync = |size, scale| {
            shared.sync_drawable(NSRect::new(NSPoint::ZERO, size), scale, Some(large))
        };
        assert!(sync(large, 1.));
        shared.programmatic.set(true);
        shared.resize.set_size_returned();
        let target = now() + Duration::from_secs(1);
        shared.clock.claimed.set(Some(target));
        shared.clock.on_pause.set(Some(target));
        assert!(sync(small, 1.));
        shared.resize.invalidate();
        assert_eq!(shared.layer.drawableSize(), large);
        assert_eq!(shared.clock.claimed.get(), Some(target));
        assert_eq!(shared.clock.on_pause.get(), Some(target));

        // release spare capacity without a new logical size.
        shared.programmatic.set(false);
        assert!(!sync(small, 1.));
        assert_eq!(shared.layer.drawableSize(), small);
        assert!(shared.clock.claimed.get().is_none());
        assert!(shared.clock.on_pause.get().is_none());

        // the same pixel extent on a different scale starts a new cadence.
        shared.clock.claimed.set(Some(target));
        assert!(sync(NSSize::new(325., 210.), 2.));
        assert_eq!(shared.layer.drawableSize(), small);
        assert!(shared.clock.claimed.get().is_none());
    }

    #[test]
    fn releasing_a_drag_protects_the_last_draw_but_not_a_pending_request() {
        use objc2_foundation::{NSPoint, NSRect, NSSize};
        use objc2_quartz_core::CAMetalLayer;

        let large = NSSize::new(760., 480.);
        let small = NSSize::new(644., 416.);
        for recent in [false, true] {
            let shared = WindowShared::new(crate::WindowId(1), CAMetalLayer::new());
            let sync =
                |size| shared.sync_drawable(NSRect::new(NSPoint::ZERO, size), 1., Some(large));
            sync(large);
            shared.set_live_resize(true);
            sync(small);
            assert_eq!(shared.layer.drawableSize(), large);
            if recent {
                // keep the target ahead even on a slow test runner.
                shared
                    .clock
                    .refresh
                    .set((now() + Duration::from_secs(1), 16_000_000));
            } else {
                // the first movement after an idle hold is waiting for its tick.
                shared.clock.requested.set(true);
                shared.clock.running.set(true);
            }
            shared.set_live_resize(false);
            shared.settle_resize();
            shared.resize.invalidate();
            assert_eq!(
                shared.layer.drawableSize(),
                if recent { large } else { small }
            );
            assert_eq!(shared.clock.requested.get(), !recent);
        }
    }

    #[test]
    fn initial_size_waits_for_clock_installation() {
        use objc2_quartz_core::CAMetalLayer;

        let shared = WindowShared::new(crate::WindowId(1), CAMetalLayer::new());
        assert!(!shared.clock.requested.get());
        shared.begin_opening();
        // attachment and ordering can both report geometry before the
        // display link exists. neither should queue a transaction yet.
        assert!(shared.defer_resize_frame(false));
        shared.release_deferred_frame();
        assert!(shared.defer_resize_frame(true));
        // a handler asking for a frame while the fallback is queued
        // should find the opening demand already pending.
        let clock = &shared.clock;
        assert!(clock.requested.get());
        assert!(!clock.running.get());
        shared.finish_opening(false);
        assert!(clock.deferred.get().is_none());
        assert!(clock.requested.get());
        assert!(!shared.defer_resize_frame(true));
        assert!(!shared.defer_resize_frame(false));
        let frame = FrameTime::new(Time::default(), Time::default(), DEFAULT_INTERVAL);
        assert!(shared.begin_frame(frame.with_kind(FrameKind::Resize)));
        shared.end_frame();
        assert!(!clock.requested.get());
        assert!(!shared.begin_frame(frame)); // a late tick has no work left.
    }

    #[test]
    fn an_overdue_wheel_burst_waits_for_the_clock_until_quiet() {
        let ms = |millis: u64| Time::from_nanos(millis * 1_000_000);
        let now = ms(100);
        let interval = Duration::from_millis(16);
        let recent = Some((ms(90), false));
        let waiting = Some((ms(90), true));
        assert!(wheel_waits_for_clock(now, recent, ms(84), interval));
        assert!(wheel_waits_for_clock(now, waiting, ms(95), interval));
        assert!(!wheel_waits_for_clock(now, None, ms(84), interval));
        assert!(!wheel_waits_for_clock(
            now,
            Some((ms(67), true)),
            ms(84),
            interval
        ));
        assert!(!wheel_waits_for_clock(now, recent, ms(85), interval));
        assert!(!wheel_waits_for_clock(now, waiting, ms(0), interval));
        assert!(!wheel_waits_for_clock(now, waiting, ms(101), interval));
    }

    #[test]
    fn deferred_input_can_draw_while_a_resize_holds_its_size() {
        use objc2_quartz_core::CAMetalLayer;

        for fallback in [None, Some(7)] {
            let shared = WindowShared::new(crate::WindowId(1), CAMetalLayer::new());
            let clock = &shared.clock;
            clock.running.set(true);
            clock.requested.set(true);
            clock.deferred.set(Some(Deferred::Input { fallback }));
            shared.set_live_resize(true);
            shared.request_frame(|| false);
            let frame = shared.frame_time(FrameKind::Clock);
            assert!(shared.begin_frame(frame));
            shared.end_frame();
            assert!(!clock.running.get());
            assert!(!shared.begin_input_fallback(7));
            assert!(!shared.begin_frame(frame));
        }
    }

    #[test]
    fn a_hidden_input_fallback_waits_for_the_end_of_live_resize() {
        use objc2_quartz_core::CAMetalLayer;

        let shared = WindowShared::new(crate::WindowId(1), CAMetalLayer::new());
        let clock = &shared.clock;
        clock.requested.set(true);
        clock
            .deferred
            .set(Some(Deferred::Input { fallback: Some(7) }));
        shared.set_live_resize(true);
        assert!(!shared.begin_input_fallback(7));
        assert!(clock.requested.get());
        assert!(matches!(
            clock.deferred.get(),
            Some(Deferred::Input { fallback: None })
        ));
        assert!(!shared.begin_input_fallback(7));
    }

    #[test]
    fn a_paused_link_cannot_serve_a_hidden_view() {
        let clock = Clock::new();
        assert!(!clock.defer_input(false, || panic!("no display query for ordinary input")));
        assert!(!clock.defer_input(true, || false));
        assert!(clock.defer_input(true, || true));
        let start = now();
        let immediate = FrameTime::new(start, start + Duration::from_secs(1), DEFAULT_INTERVAL)
            .with_kind(FrameKind::Immediate);
        clock.submitted(immediate, &(start..start), || Some(start));
        assert!(!clock.running.get());
        assert!(!clock.defer_input(false, || false));
        assert!(clock.defer_input(false, || true));
        clock.reset_pacing();
        assert!(!clock.defer_input(false, || true));
    }

    #[test]
    fn pacing_only_claims_synchronized_window_draws() {
        let clock = Clock::new();
        let t = Time::from_nanos(DEFAULT_INTERVAL);
        let target = Time::from_nanos(2 * DEFAULT_INTERVAL);
        let mut frame = FrameTime::new(t, target, DEFAULT_INTERVAL).with_kind(FrameKind::Immediate);
        clock.submitted(frame, &(t..t), || None);
        assert!(!clock.suppress_tick(t, target, DEFAULT_INTERVAL));
        frame.kind = FrameKind::Resize;
        clock.submitted(frame, &(t..target), || panic!("resize"));
        frame.kind = FrameKind::Clock;
        clock.submitted(frame, &(t..t), || panic!("normal acquisition"));
        frame.interval = 0;
        clock.submitted(frame, &(t..target), || panic!("no interval"));
        assert!(!clock.suppress_tick(t, target, DEFAULT_INTERVAL));
    }

    #[test]
    fn a_submitted_clock_frame_keeps_its_target_when_paused() {
        use objc2_quartz_core::CAMetalLayer;

        for (sync, submitted) in [(true, true), (false, true), (true, false)] {
            let layer = CAMetalLayer::new();
            layer.setDisplaySyncEnabled(sync);
            let shared = WindowShared::new(crate::WindowId(1), layer);
            let clock = &shared.clock;
            clock.running.set(true);
            clock.requested.set(true);
            let start = now();
            let frame = FrameTime::new(start, start + Duration::from_secs(1), DEFAULT_INTERVAL);
            assert!(shared.begin_frame(frame));
            if submitted {
                shared.frame_submitted(frame, acquire(frame, 5), 1, |_| None);
            }
            shared.end_frame();
            assert!(!clock.running.get());
            assert_eq!(clock.defer_input(false, || true), sync && submitted);
            assert!(!clock.defer_input(false, || false));
            assert_eq!(
                clock.suppress_tick(start, frame.target, frame.interval),
                sync && submitted
            );
            assert!(!clock.defer_input(false, || true));
        }
    }

    #[test]
    fn a_late_cpu_frame_reserves_a_future_refresh_only_when_pausing() {
        use objc2_quartz_core::CAMetalLayer;

        let shared = WindowShared::new(crate::WindowId(1), CAMetalLayer::new());
        let clock = &shared.clock;
        let ms = |n| Time::from_nanos(n * 1_000_000u64);
        let frame = FrameTime::new(ms(0), ms(16), 16_000_000);
        for acquisition in [ms(19)..ms(20), ms(12)..ms(13), ms(14)..ms(17)] {
            for keep_running in [true, false] {
                clock.requested.set(true);
                clock.running.set(true);
                assert!(shared.begin_frame(frame));
                let before = now();
                shared.frame_submitted(frame, acquisition.clone(), 1, |_| None);
                let after = now();
                if keep_running {
                    shared.request_frame(|| false);
                }
                shared.end_frame();
                if keep_running {
                    assert!(clock.claimed.get().is_none());
                } else {
                    let claimed = clock.claimed.get().unwrap();
                    assert!(claimed > before, "expired target {claimed:?} at {before:?}");
                    assert!(claimed <= after + Duration::from_nanos(frame.interval));
                    assert_eq!(claimed.as_nanos() % frame.interval, 0);
                    assert!(clock.suppress_tick(before, claimed, frame.interval));
                    assert!(!clock.suppress_tick(before, claimed, frame.interval));
                }
            }
        }
    }

    #[test]
    fn a_committed_immediate_keeps_its_refresh_across_new_input() {
        use objc2_quartz_core::CAMetalLayer;

        for interval in [8_333_333, 16_666_667] {
            let shared = WindowShared::new(crate::WindowId(1), CAMetalLayer::new());
            let clock = &shared.clock;
            clock.running.set(true);
            let frame = FrameTime {
                kind: FrameKind::Immediate,
                now: Time::from_nanos(interval),
                target: Time::from_nanos(2 * interval),
                interval,
            };
            shared.request_frame(|| false);
            assert!(shared.begin_frame(frame));
            clock.submitted(frame, &acquire(frame, 0), || Some(frame.now));
            shared.request_frame(|| false);
            shared.end_frame();
            shared.request_frame(|| false);
            assert!(clock.suppress_tick(frame.now, frame.target, interval));
            assert!(clock.requested.get() && clock.running.get());
            assert!(!clock.suppress_tick(frame.now, frame.target, interval));
        }
    }

    #[test]
    fn a_stalled_drawable_recovers_one_tick_without_waiting_for_feedback() {
        for interval in [8_333_333, 16_666_667] {
            let clock = Clock::new();
            let frame = FrameTime {
                kind: FrameKind::Clock,
                now: Time::from_nanos(interval),
                target: Time::from_nanos(2 * interval),
                interval,
            };
            let done = frame.target + Duration::from_micros(800);
            let next = Time::from_nanos(3 * interval);
            let slow = frame.now..frame.target;
            clock.submitted(frame, &slow, || Some(done));
            assert!(clock.suppress_tick(done, next, interval));
            assert!(!clock.suppress_tick(done, next, interval));
            // a late tick without a blocked acquire needs no recovery.
            clock.submitted(frame, &acquire(frame, 320), || Some(done));
            assert!(!clock.suppress_tick(done, next, interval));
            // if the tick itself was missed the queue has drained.
            clock.submitted(frame, &slow, || Some(done));
            assert!(!clock.suppress_tick(next, Time::from_nanos(4 * interval), interval));
        }
    }

    #[test]
    fn acquisition_after_expensive_prep_can_still_take_the_target() {
        let clock = Clock::new();
        let ms = |n| Time::from_nanos(n * 1_000_000u64);
        let frame = FrameTime::new(ms(16), ms(32), 16_000_000);
        // Ten milliseconds of layout followed by a wait from 26 to 33.
        // Without that wait this submission would be on time.
        clock.submitted(frame, &(ms(26)..ms(33)), || Some(ms(34)));
        assert!(clock.suppress_tick(ms(34), ms(48), frame.interval));
        // Even a long wait cannot account for a later CPU miss.
        clock.submitted(frame, &(ms(20)..ms(33)), || Some(ms(45)));
        assert!(!clock.suppress_tick(ms(46), ms(48), frame.interval));
        // A CPU miss on either side of the call needs no layer query.
        clock.submitted(frame, &(ms(32)..ms(41)), || panic!("late start"));
        clock.submitted(frame, &(ms(18)..ms(31)), || panic!("late encode"));
    }

    #[test]
    fn compositor_lag_alone_does_not_spend_a_tick() {
        for interval in [8_333_333, 16_666_667] {
            // two drawables routinely take a few percent of a tick.
            // a third is usually free, with occasional slower calls.
            let double = replay(interval, 2, None, |_| (2, 25));
            let triple = replay(interval, 3, None, |i| {
                let wait = if i % 5 == 0 { 30 } else { 2 };
                (2, wait)
            });
            assert_eq!((double, triple), (vec![], vec![]));
        }
    }

    #[test]
    fn a_later_drawable_stall_still_reaches_a_drain() {
        for interval in [8_333_333, 16_666_667] {
            let skipped = replay(interval, 3, None, |i| if i < 40 { (2, 2) } else { (3, 25) });
            assert_eq!(skipped.len(), 1);
            assert!((42..=47).contains(&skipped[0]), "{skipped:?}");
        }
    }

    #[test]
    fn a_late_latch_can_hide_the_entire_wait() {
        for (interval, ms) in [(8_333_333, 6), (16_666_667, 10)] {
            for count in [2, 3] {
                for lead in [Duration::from_millis(3), Duration::from_millis(ms)] {
                    let skipped = replay(interval, count, Some(lead), |_| (2, 2));
                    assert_eq!(skipped.len(), 1, "{count}, {interval} ns, {lead:?} lead");
                }
                // A configured lead that never arms cannot mask pressure.
                let whole = Duration::from_nanos(interval);
                assert_eq!(replay(interval, count, Some(whole), |_| (2, 2)), []);
            }
        }
    }

    #[test]
    fn a_latched_window_recovers_from_each_slip_once() {
        let lead = Some(Duration::from_millis(6));
        for count in [2, 3] {
            // one refresh behind for seven ticks, twice, healthy between.
            let skipped = replay(16_666_667, count, lead, |i| {
                let behind = (20..27).contains(&i) || (45..52).contains(&i);
                (if behind { 2 } else { 1 }, 4)
            });
            assert_eq!(skipped.len(), 2, "{count}: {skipped:?}");
            assert!((22..=28).contains(&skipped[0]), "{skipped:?}");
            assert!((47..=53).contains(&skipped[1]), "{skipped:?}");
            // one late frame is no queue.
            let once = replay(16_666_667, count, lead, |i| {
                (if i == 20 { 2 } else { 1 }, 4)
            });
            assert_eq!(once, []);
        }
    }

    #[test]
    fn two_drawables_judge_latched_frames_only_by_latched_ones() {
        for interval in [8_333_333, 16_666_667] {
            let lead = Some(Duration::from_millis(3));
            // late receipts from tick-drawn frames, on time once latched
            let skipped = replay_mixed(
                interval,
                2,
                lead,
                |i| i > 20,
                |i| (if i <= 20 { 2 } else { 1 }, 2),
            );
            assert_eq!(skipped, []);
            // a compositor that is always late costs one tick, even when
            // tick-drawn frames come between
            let skipped = replay_mixed(interval, 2, lead, |i| i % 20 != 0, |_| (2, 2));
            assert_eq!(skipped.len(), 1, "{skipped:?}");
        }
    }

    // (presentation delay past target in ticks, acquire in 1/1000 ticks).
    fn replay(
        interval: u64,
        count: usize,
        lead: Option<Duration>,
        sample: impl Fn(u64) -> (u64, u64),
    ) -> Vec<u64> {
        replay_mixed(interval, count, lead, |_| true, sample)
    }

    // `latches` tells which ticks hold their frame back for the lead.
    fn replay_mixed(
        interval: u64,
        count: usize,
        lead: Option<Duration>,
        latches: impl Fn(u64) -> bool,
        sample: impl Fn(u64) -> (u64, u64),
    ) -> Vec<u64> {
        use objc2_quartz_core::CAMetalLayer;

        let layer = CAMetalLayer::new();
        layer.setMaximumDrawableCount(count);
        layer.setDisplaySyncEnabled(true);
        let shared = WindowShared::new(crate::WindowId(1), layer);
        let clock = &shared.clock;
        clock.running.set(true);
        clock.set_lead(lead);
        let mut skipped = Vec::new();
        for tick in 1..=64 {
            let target = Time::from_nanos((tick + 1) * interval);
            let lead = lead.filter(|_| latches(tick));
            let budget = lead.unwrap_or(Duration::from_nanos(interval));
            let now =
                Time::from_nanos(target.as_nanos() - u64::try_from(budget.as_nanos()).unwrap());
            let frame = FrameTime::new(now, target, interval);
            shared.request_frame(|| false);
            if clock.suppress_tick(now, target, interval) {
                assert!(clock.requested.get());
                skipped.push(tick);
                continue;
            }
            if Duration::from_nanos(interval).saturating_sub(budget) > MIN_ARM {
                clock.latched.set(Some(target));
            }
            assert!(shared.begin_frame(frame));
            let wait = Duration::from_nanos(interval * sample(tick).1 / 1000);
            shared.frame_submitted(frame, frame.now..frame.now + wait, tick, |serial| {
                assert!(
                    count == 3 || lead.is_some(),
                    "two drawables need no receipt polling at a tick"
                );
                let shown = Time::from_nanos((serial + 1 + sample(serial).0) * interval);
                (shown < now).then_some(shown)
            });
            shared.request_frame(|| false);
            shared.end_frame();
        }
        skipped
    }

    #[test]
    fn an_extra_buffer_can_hide_a_full_queue_from_acquisition_timing() {
        for interval in [8_333_333, 16_666_667] {
            // Even a display that always takes an extra refresh gets one
            // recovery attempt until there is evidence of healthy pacing.
            assert_eq!(replay(interval, 3, None, |_| (2, 25)), [8]);
        }
    }

    #[test]
    fn feedback_cannot_delay_idle_input_or_cross_a_resize() {
        use objc2_quartz_core::CAMetalLayer;

        let shared = WindowShared::new(crate::WindowId(1), CAMetalLayer::new());
        let clock = &shared.clock;
        for reset in [false, true] {
            clock.running.set(true);
            let target = now() + Duration::from_nanos(DEFAULT_INTERVAL);
            clock.drain.set(Some(target));
            assert!(!clock.defer_input(false, || panic!("no view lookup")));
            if reset {
                shared.set_live_resize(true);
            } else {
                shared.pause();
            }
            assert!(!clock.suppress_tick(now(), target, DEFAULT_INTERVAL));
        }
    }

    #[test]
    fn a_late_latch_recovers_when_acquisition_consumes_the_lead() {
        let clock = Clock::new();
        let interval = 16_666_667;
        let target = Time::from_nanos(2 * interval);
        let frame = FrameTime {
            now: Time::from_nanos(2 * interval - 2_000_000),
            target,
            interval,
            kind: FrameKind::Clock,
        };
        let done = target + Duration::from_micros(940);
        let next = Time::from_nanos(3 * interval);
        clock.submitted(frame, &acquire(frame, 2_890), || Some(done));
        assert!(clock.suppress_tick(done, next, interval));
        // unrelated work using the remaining time is not a drawable stall.
        clock.submitted(frame, &acquire(frame, 25), || Some(done));
        assert!(!clock.suppress_tick(done, next, interval));
        // acquiring just before the deadline does not take the next tick.
        let early = frame.now + Duration::from_micros(1_880);
        clock.submitted(frame, &acquire(frame, 1_840), || Some(early));
        assert!(!clock.suppress_tick(early, next, interval));
    }

    #[test]
    fn new_input_keeps_the_next_tick_even_with_a_follow_up_pending() {
        use objc2_quartz_core::CAMetalLayer;

        let ms = |value| Time::from_nanos(value * 1_000_000u64);
        for fresh in [false, true] {
            let shared = WindowShared::new(crate::WindowId(1), CAMetalLayer::new());
            let clock = &shared.clock;
            // stand in for the display link so the test schedules no callbacks.
            clock.running.set(true);
            shared.request_frame(|| false);
            assert!(shared.begin_frame(FrameTime {
                kind: FrameKind::Immediate,
                now: ms(9),
                target: ms(16),
                interval: 16_000_000,
            }));
            shared.request_frame(|| false);
            shared.end_frame();
            if fresh {
                shared.request_frame(|| false);
            }
            assert!(clock.requested.get());
            assert_eq!(clock.suppress_tick(ms(12), ms(16), 16_000_000), !fresh);
            assert!(!clock.suppress_tick(ms(13), ms(16), 16_000_000));
        }
    }

    #[test]
    fn coalescing_is_scoped_to_the_delivered_frame() {
        use objc2_quartz_core::CAMetalLayer;

        let shared = WindowShared::new(crate::WindowId(1), CAMetalLayer::new());
        let clock = &shared.clock;
        // a running link, without scheduling any callbacks.
        clock.running.set(true);
        let tick = FrameTime::new(Time::default(), Time::default(), 16_000_000);
        shared.request_frame(|| false);
        shared.request_frame(|| false);
        assert!(shared.begin_frame(tick));
        assert_eq!(clock.current_coalesced.get(), Some(true));
        shared.request_frame(|| false);
        assert_eq!(clock.current_coalesced.get(), Some(true));
        shared.end_frame();
        assert_eq!(clock.current_coalesced.get(), None);
        assert!(shared.begin_frame(tick));
        assert_eq!(clock.current_coalesced.get(), Some(false));
        shared.end_frame();
        assert!(!shared.begin_frame(tick));
    }

    #[test]
    fn a_recent_immediate_does_not_suppress_a_different_refresh_target() {
        let immediate = (Time::from_nanos(9_000_000), Time::from_nanos(16_000_000));
        assert!(!suppress_after_immediate(
            Time::from_nanos(16_000_000),
            Time::from_nanos(32_000_000),
            immediate,
            16_000_000,
        ));
        assert!(suppress_after_immediate(
            Time::from_nanos(12_000_000),
            Time::from_nanos(16_000_000),
            immediate,
            16_000_000,
        ));
        assert!(!suppress_after_immediate(
            Time::from_nanos(17_000_000),
            Time::from_nanos(16_000_000),
            immediate,
            16_000_000,
        ));
    }

    #[test]
    fn an_estimate_the_queue_outwaited_moves_to_the_next_refresh() {
        let interval = 8_333_333;
        let target = Time::from_nanos(1_000_000_000);
        // still ahead: kept
        let early = Time::from_nanos(999_000_000);
        assert_eq!(refresh_after(early, target, interval), target);
        // 37 us past it: the next refresh
        let late = Time::from_nanos(1_000_037_752);
        let next = refresh_after(late, target, interval);
        assert_eq!(next, Time::from_nanos(1_000_000_000 + interval));
        // many refreshes past it: still ahead of now, on the cadence
        let long = Time::from_nanos(1_000_000_000 + 5 * interval + 1);
        let after = refresh_after(long, target, interval);
        assert_eq!(after, Time::from_nanos(1_000_000_000 + 6 * interval));
        assert!(after > long);
    }
}
