//! A change to `drawableSize` retires frames already submitted to Metal.
//! Keep the layer's frame and scale exact, but reuse the drawable pool
//! across nearby sizes. The view anchors its contents at the top left.

use std::cell::{Cell, OnceCell};
use std::rc::Rc;
use std::time::Duration;

use objc2_core_foundation::{CFAbsoluteTimeGetCurrent, CFRetained, CFRunLoopTimer};
use objc2_foundation::{NSRect, NSSize};
use objc2_quartz_core::CATransaction;

use super::host::now;
use super::link::make_timer;
use super::pointer::to_f32;
use super::window::WindowShared;
use crate::Time;

// Up to 8 MiB of additional BGRA storage per drawable on a growth step.
const EXTRA_PIXELS: f64 = 2_097_152.;

fn pixels(size: NSSize, scale: f64) -> NSSize {
    NSSize::new((size.width * scale).round(), (size.height * scale).round())
}

fn area(size: NSSize) -> f64 {
    size.width * size.height
}

// The pool can be larger than every viewport it has served. Carry the
// observed extents separately so speculative padding never displaces one.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Pool {
    capacity: NSSize,
    seen: NSSize,
}

impl Pool {
    fn exact(size: NSSize) -> Self {
        Self {
            capacity: size,
            seen: size,
        }
    }

    fn reserve(self, needed: NSSize, limit: NSSize) -> Self {
        if needed.width <= 0.
            || needed.height <= 0.
            || needed.width > limit.width
            || needed.height > limit.height
        {
            return Self::exact(needed);
        }
        let Self {
            capacity: prior,
            seen,
        } = self;
        let held = NSSize::new(prior.width.min(limit.width), prior.height.min(limit.height));
        let both = if seen.width <= limit.width && seen.height <= limit.height {
            NSSize::new(seen.width.max(needed.width), seen.height.max(needed.height))
        } else {
            needed
        };
        if needed.width <= held.width && needed.height <= held.height {
            return Self {
                capacity: held,
                seen: both,
            };
        }

        // A diagonal drag can grow one axis and shrink the other. Keep both
        // extents if they fit the budget, so reversing direction is cheap.
        let budget = area(needed) + EXTRA_PIXELS;
        let base = if area(both) <= budget { both } else { needed };
        let growth = (budget / area(base)).sqrt().min(2.);
        let capacity = NSSize::new(
            (base.width * growth).floor().min(limit.width),
            (base.height * growth).floor().min(limit.height),
        );
        Self {
            capacity,
            seen: base,
        }
    }
}

#[derive(Default)]
pub(super) struct Resize {
    pool: Cell<Pool>,
    // a sweep can start at the current size. count that request for
    // burst detection, but only move the trim deadline on a real change.
    last_request: Cell<Option<Time>>,
    last_change: Cell<Option<Time>>,
    wait_for_pause: Cell<bool>,
    timer: OnceCell<Option<CFRetained<CFRunLoopTimer>>>,
}

impl Resize {
    // allow recent frames to reach the display before trimming the pool.
    const QUIET: Duration = Duration::from_millis(150);
    // a large shrink can leave more than the growth allowance.
    const MAX_OVER_BUDGET: Duration = Duration::from_secs(1);

    pub(super) fn set_size_returned(&self) {
        self.last_request.set(Some(now()));
    }

    fn repeated(&self) -> bool {
        self.last_request
            .get()
            .is_some_and(|last| now().since(last) < Self::QUIET)
    }

    fn arm(&self, window: &Rc<WindowShared>) -> bool {
        self.timer
            .get_or_init(|| make_timer(Rc::downgrade(window), WindowShared::settle_when_idle));
        self.last_change.set(Some(now()));
        self.schedule(Self::QUIET)
    }

    fn schedule(&self, delay: Duration) -> bool {
        let Some(Some(timer)) = self.timer.get() else {
            return false;
        };
        timer.set_next_fire_date(CFAbsoluteTimeGetCurrent() + delay.as_secs_f64());
        true
    }

    // stop polling during animation. only a running link will notify us
    // when it pauses, so recent one-off frames need a timer.
    fn defer(&self, exact: NSSize, running: bool, elapsed: Duration) -> bool {
        if area(self.pool.get().capacity) <= area(exact) + EXTRA_PIXELS {
            if running {
                self.wait_for_pause.set(true);
                return true;
            }
            return self.schedule(Self::QUIET);
        }
        let delay = Self::MAX_OVER_BUDGET.saturating_sub(elapsed);
        !delay.is_zero() && self.schedule(delay.min(Self::QUIET))
    }

    pub(super) fn clock_paused(&self) {
        if self.wait_for_pause.take() {
            self.schedule(Self::QUIET);
        }
    }

    pub(super) fn invalidate(&self) {
        if let Some(Some(timer)) = self.timer.get()
            && timer.is_valid()
        {
            timer.invalidate();
        }
    }
}

impl WindowShared {
    /// Update the layer and return whether to send a resize event.
    pub(super) fn sync_drawable(
        self: &Rc<Self>,
        bounds: NSRect,
        scale: f64,
        screen: Option<NSSize>,
    ) -> bool {
        // implicit animations would make the layer trail the window edge.
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.layer.setFrame(bounds);
        self.layer.setContentsScale(scale);
        self.sync_pool(bounds.size, scale, screen);
        CATransaction::commit();
        let size = (to_f32(bounds.size.width), to_f32(bounds.size.height));
        let reported = (size, to_f32(scale));
        let previous = self.reported.replace(reported);
        if previous.1.to_bits() != reported.1.to_bits() {
            self.clock.reset_pacing();
        }
        previous != reported
    }

    fn sync_pool(self: &Rc<Self>, size: NSSize, scale: f64, screen: Option<NSSize>) {
        let exact = pixels(size, scale);
        let (previous, prior_scale) = self.reported.get();
        let mut pool = Pool::exact(exact);
        if let Some(screen) = screen
            && prior_scale.to_bits() == to_f32(scale).to_bits()
            && (self.live_resize() || self.programmatic.get())
        {
            let current = self.resize.pool.get();
            let reserve = current.reserve(exact, pixels(screen, scale));
            // AppKit may call `setFrameSize:` even when it clamped the
            // request to the current size. keep any pending trim or pause.
            if !self.live_resize()
                && previous == (to_f32(size.width), to_f32(size.height))
                && current == reserve
            {
                return;
            }
            // during tracking, wait for mouse-up to decide whether the
            // last drawable needs a grace period.
            if reserve.capacity != exact
                && (self.live_resize() || (self.resize.repeated() && self.resize.arm(self)))
            {
                pool = reserve;
            }
        }
        self.set_drawable_size(pool);
    }

    fn settle_when_idle(&self) {
        // another drag can begin before the timer fires.
        if self.live_resize() {
            return;
        }
        let exact = pixels(self.layer.bounds().size, self.layer.contentsScale());
        if self.resize.pool.get().capacity == exact {
            return;
        }
        let now = now();
        if self.clock.drawing(now)
            && let Some(last) = self.resize.last_change.get()
            && self
                .resize
                .defer(exact, self.clock.running(), now.since(last))
        {
            return;
        }
        self.set_drawable_size(Pool::exact(exact));
    }

    pub(super) fn settle_resize(self: &Rc<Self>) {
        let exact = pixels(self.layer.bounds().size, self.layer.contentsScale());
        // changing the pool on release can drop the last moving frames.
        // after a quiet hold, a pending request alone needs no delay.
        let now = now();
        if self.resize.pool.get().capacity != exact
            && self.clock.recent_target(now)
            && self.resize.arm(self)
        {
            self.resize.last_request.set(Some(now));
            return;
        }
        self.set_drawable_size(Pool::exact(exact));
    }

    fn set_drawable_size(&self, pool: Pool) {
        self.resize.wait_for_pause.set(false);
        self.resize.pool.set(pool);
        if self.layer.drawableSize() != pool.capacity {
            // changing the viewport can leave the drawable in flight.
            // replacing its storage retires the old refresh claim.
            self.clock.reset_pacing();
            self.layer.setDrawableSize(pool.capacity);
        }
    }
}

#[cfg(test)]
mod tests {
    use objc2_foundation::NSPoint;
    use objc2_quartz_core::CAMetalLayer;

    use super::*;
    use crate::{FrameKind, FrameTime, WindowId};

    fn set_size(shared: &Rc<WindowShared>, size: NSSize) {
        shared.programmatic.set(true);
        shared.sync_drawable(
            NSRect::new(NSPoint::ZERO, size),
            2.,
            Some(NSSize::new(1512., 982.)),
        );
        shared.programmatic.set(false);
        shared.resize.set_size_returned();
    }

    #[test]
    fn repeated_requests_without_a_size_event_cannot_extend_the_budget() {
        let shared = WindowShared::new(WindowId(1), CAMetalLayer::new());
        let large = NSSize::new(1400., 870.);
        let small = NSSize::new(320., 240.);
        set_size(&shared, large);
        set_size(&shared, small);
        assert_eq!(shared.layer.drawableSize(), pixels(large, 2.));

        // age the shrink past the budget without sleeping. AppKit can
        // accept a request at the minimum size without calling the view.
        shared.resize.last_change.set(Some(Time::default()));
        for _ in 0..60 {
            shared.resize.set_size_returned();
        }
        let frame = FrameTime::new(now(), now(), 16_666_667);
        assert!(shared.begin_frame(frame.with_kind(FrameKind::Resize)));
        shared.settle_when_idle();
        shared.end_frame();
        shared.resize.invalidate();
        assert_eq!(shared.layer.drawableSize(), pixels(small, 2.));
    }

    #[test]
    fn same_size_callbacks_leave_the_timer_and_pause_notification_alone() {
        let shared = WindowShared::new(WindowId(1), CAMetalLayer::new());
        let start = NSSize::new(760., 480.);
        let small = NSSize::new(320., 240.);
        // the first request at a sweep endpoint matches the open window.
        shared.sync_drawable(NSRect::new(NSPoint::ZERO, start), 2., Some(start));
        shared.resize.set_size_returned();
        set_size(&shared, small);
        assert_eq!(shared.layer.drawableSize(), pixels(start, 2.));
        let timer = shared.resize.timer.get().unwrap().as_ref().unwrap();
        let deadline = timer.next_fire_date().to_bits();
        set_size(&shared, small);
        let unchanged = timer.next_fire_date().to_bits() == deadline;
        assert!(shared.resize.defer(pixels(small, 2.), true, Resize::QUIET));
        // even after a long hold the next identical request must not
        // retire a drawable while the link is running.
        shared.resize.last_request.set(None);
        set_size(&shared, small);
        let waiting =
            shared.resize.wait_for_pause.get() && shared.layer.drawableSize() == pixels(start, 2.);
        shared.resize.clock_paused();
        shared.settle_when_idle();
        shared.resize.invalidate();
        assert!(unchanged, "unchanged geometry moved the trim timer");
        assert!(waiting, "unchanged geometry lost the pause notification");
        assert_eq!(shared.layer.drawableSize(), pixels(small, 2.));
    }

    #[test]
    fn only_a_visible_same_scale_burst_keeps_spare_pixels() {
        let shared = WindowShared::new(WindowId(1), CAMetalLayer::new());
        let screen = Some(NSSize::new(1512., 982.));
        let sync = |points: NSSize, scale, display| {
            shared.sync_drawable(NSRect::new(NSPoint::ZERO, points), scale, display);
            assert_eq!(shared.layer.bounds().size, points);
            shared.layer.drawableSize()
        };
        let large = NSSize::new(760., 480.);
        let small = NSSize::new(440., 300.);
        assert_eq!(sync(large, 2., screen), pixels(large, 2.));
        shared.programmatic.set(true);
        assert_eq!(sync(small, 2., screen), pixels(small, 2.));
        shared.programmatic.set(false);

        for _ in 0..2 {
            shared.set_live_resize(true);
            let pool = sync(large, 2., screen);
            assert_eq!(sync(small, 2., screen), pool);
            shared.settle_when_idle(); // a timer from an earlier burst
            assert_eq!(shared.layer.drawableSize(), pool);
            shared.set_live_resize(false);
            shared.settle_resize();
            assert_eq!(shared.layer.drawableSize(), pixels(small, 2.));
        }
        shared.set_live_resize(true);
        assert_eq!(sync(large, 1., screen), large);
        assert_eq!(sync(small, 1., None), small);
        assert!(shared.resize.timer.get().is_none());
    }

    #[test]
    fn animation_waits_for_pause_only_within_the_spare_pixel_budget() {
        let resize = Resize::default();
        let viewport = NSSize::new(1024., 1024.);
        resize.pool.set(Pool::exact(NSSize::new(3072., 1024.)));
        assert!(resize.defer(viewport, true, Resize::MAX_OVER_BUDGET));
        assert!(resize.wait_for_pause.get());
        resize.clock_paused();
        assert!(!resize.wait_for_pause.get());
        resize.pool.set(Pool::exact(NSSize::new(3073., 1024.)));
        assert!(!resize.defer(viewport, true, Resize::MAX_OVER_BUDGET));
        assert!(!resize.wait_for_pause.get());
    }

    #[test]
    fn the_first_growth_holds_a_full_sweep_without_resizing_the_pool_again() {
        let screen = NSSize::new(3024., 1964.);
        let start = NSSize::new(880., 600.);
        let mut pool = Pool::exact(start).reserve(NSSize::new(882., 600.), screen);
        let first = pool.capacity;
        for size in [
            NSSize::new(884., 602.),
            NSSize::new(1520., 960.),
            NSSize::new(940., 952.),
            start,
        ] {
            pool = pool.reserve(size, screen);
            assert_eq!(pool.capacity, first);
        }
    }

    #[test]
    fn reversing_a_diagonal_drag_can_reuse_both_extents() {
        let screen = NSSize::new(3024., 1964.);
        let wide = NSSize::new(2000., 500.);
        let square = NSSize::new(1000., 1000.);
        let first = Pool::exact(wide).reserve(square, screen);
        assert_eq!(first.reserve(wide, screen), first);
        assert_eq!(first.reserve(square, screen), first);
    }

    #[test]
    fn diagonal_reversals_keep_real_extents_after_speculative_growth() {
        let shared = WindowShared::new(WindowId(1), CAMetalLayer::new());
        let screen = Some(NSSize::new(3024., 1964.));
        let sync = |size: NSSize| {
            shared.sync_drawable(NSRect::new(NSPoint::ZERO, size), 1., screen);
            shared.layer.drawableSize()
        };
        let tall = NSSize::new(1000., 1600.);
        let wide = NSSize::new(2000., 900.);
        assert_eq!(sync(tall), tall);
        shared.set_live_resize(true);
        sync(NSSize::new(1002., 1598.));
        let capacity = sync(wide);
        for _ in 0..4 {
            assert_eq!(sync(tall), capacity);
            assert_eq!(sync(wide), capacity);
        }
    }

    #[test]
    fn growth_is_bounded_even_on_a_large_display() {
        let screen = NSSize::new(6016., 3384.);
        for prior in [NSSize::ZERO, NSSize::new(5900., 64.)] {
            for needed in [
                NSSize::new(128., 1024.),
                NSSize::new(3025., 1861.),
                NSSize::new(6015., 3000.),
            ] {
                let cap = Pool::exact(prior).reserve(needed, screen).capacity;
                assert!(cap.width >= needed.width && cap.height >= needed.height);
                assert!(cap.width <= screen.width && cap.height <= screen.height);
                assert!(cap.width * cap.height <= needed.width * needed.height + EXTRA_PIXELS);
            }
        }
    }

    #[test]
    fn moving_to_a_smaller_screen_respects_the_visible_size() {
        let prior = Pool::exact(NSSize::new(3024., 1964.));
        let small = NSSize::new(1920., 1080.);
        let needed = NSSize::new(800., 600.);
        assert_eq!(
            prior.reserve(needed, small),
            Pool {
                capacity: small,
                seen: needed
            }
        );
        for size in [
            NSSize::ZERO,
            NSSize::new(2500., 600.),
            NSSize::new(100., 1200.),
        ] {
            assert_eq!(prior.reserve(size, small), Pool::exact(size));
        }
    }
}
