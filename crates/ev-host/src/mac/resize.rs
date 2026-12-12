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

fn reserve(prior: NSSize, needed: NSSize, limit: NSSize) -> NSSize {
    if needed.width <= 0.
        || needed.height <= 0.
        || needed.width > limit.width
        || needed.height > limit.height
    {
        return needed;
    }
    let held = NSSize::new(prior.width.min(limit.width), prior.height.min(limit.height));
    if needed.width <= held.width && needed.height <= held.height {
        return held;
    }

    // A diagonal drag can grow one axis and shrink the other. Keep both
    // extents if they fit the budget, so reversing direction is cheap.
    let area = |size: NSSize| size.width * size.height;
    let budget = area(needed) + EXTRA_PIXELS;
    let both = NSSize::new(held.width.max(needed.width), held.height.max(needed.height));
    let base = if area(both) <= budget { both } else { needed };
    let growth = (budget / area(base)).sqrt().min(2.);
    NSSize::new(
        (base.width * growth).floor().min(limit.width),
        (base.height * growth).floor().min(limit.height),
    )
}

#[derive(Default)]
pub(super) struct Resize {
    last_request: Cell<Option<Time>>,
    timer: OnceCell<Option<CFRetained<CFRunLoopTimer>>>,
}

impl Resize {
    // Programmatic resizes have no equivalent of viewDidEndLiveResize.
    const QUIET: Duration = Duration::from_millis(150);

    pub(super) fn set_size_returned(&self) {
        self.last_request.set(Some(now()));
    }

    fn repeated(&self) -> bool {
        self.last_request
            .get()
            .is_some_and(|last| now().since(last) < Self::QUIET)
    }

    fn arm(&self, window: &Rc<WindowShared>) -> bool {
        let Some(timer) = self
            .timer
            .get_or_init(|| make_timer(Rc::downgrade(window), WindowShared::settle_resize))
        else {
            return false;
        };
        timer.set_next_fire_date(CFAbsoluteTimeGetCurrent() + Self::QUIET.as_secs_f64());
        true
    }

    pub(super) fn invalidate(&self) {
        if let Some(Some(timer)) = self.timer.get() {
            timer.invalidate();
        }
    }
}

impl WindowShared {
    pub(super) fn sync_drawable(
        self: &Rc<Self>,
        bounds: NSRect,
        scale: f64,
        screen: Option<NSSize>,
    ) {
        let exact = pixels(bounds.size, scale);
        let mut drawable = exact;
        if let Some(screen) = screen
            && self.reported.get().1.to_bits() == to_f32(scale).to_bits()
            && (self.live_resize() || (self.programmatic.get() && self.resize.repeated()))
        {
            let capacity = reserve(self.layer.drawableSize(), exact, pixels(screen, scale));
            // Only a repeated programmatic resize needs a timer, and only
            // if it left spare pixels. Fall back to exact if creation fails.
            if capacity != exact && (self.live_resize() || self.resize.arm(self)) {
                drawable = capacity;
            }
        }
        // implicit animations would make the layer trail the window edge.
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.layer.setFrame(bounds);
        self.layer.setContentsScale(scale);
        self.set_drawable_size(drawable);
        CATransaction::commit();
    }

    pub(super) fn settle_resize(&self) {
        // A drag can begin before the last programmatic timer fires.
        if !self.live_resize() {
            self.set_drawable_size(pixels(self.layer.bounds().size, self.layer.contentsScale()));
        }
    }

    fn set_drawable_size(&self, size: NSSize) {
        if self.layer.drawableSize() != size {
            self.layer.setDrawableSize(size);
        }
    }
}

#[cfg(test)]
mod tests {
    use objc2_foundation::NSPoint;
    use objc2_quartz_core::CAMetalLayer;

    use super::*;
    use crate::WindowId;

    #[test]
    fn only_a_visible_same_scale_burst_keeps_spare_pixels() {
        let shared = WindowShared::new(WindowId(1), CAMetalLayer::new());
        let screen = Some(NSSize::new(1512., 982.));
        let sync = |points: NSSize, scale, display| {
            shared.sync_drawable(NSRect::new(NSPoint::ZERO, points), scale, display);
            let size = (to_f32(points.width), to_f32(points.height));
            shared.reported.set((size, to_f32(scale)));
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
            shared.settle_resize(); // a timer from an earlier burst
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
    fn the_first_growth_holds_a_full_sweep_without_resizing_the_pool_again() {
        let screen = NSSize::new(3024., 1964.);
        let start = NSSize::new(880., 600.);
        let first = reserve(start, NSSize::new(882., 600.), screen);
        for size in [
            NSSize::new(884., 602.),
            NSSize::new(1520., 960.),
            NSSize::new(940., 952.),
            start,
        ] {
            assert_eq!(reserve(first, size, screen), first);
        }
    }

    #[test]
    fn reversing_a_diagonal_drag_can_reuse_both_extents() {
        let screen = NSSize::new(3024., 1964.);
        let wide = NSSize::new(2000., 500.);
        let square = NSSize::new(1000., 1000.);
        let first = reserve(wide, square, screen);
        assert_eq!(reserve(first, wide, screen), first);
        assert_eq!(reserve(first, square, screen), first);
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
                let cap = reserve(prior, needed, screen);
                assert!(cap.width >= needed.width && cap.height >= needed.height);
                assert!(cap.width <= screen.width && cap.height <= screen.height);
                assert!(cap.width * cap.height <= needed.width * needed.height + EXTRA_PIXELS);
            }
        }
    }

    #[test]
    fn moving_to_a_smaller_screen_respects_the_visible_size() {
        let prior = NSSize::new(3024., 1964.);
        let small = NSSize::new(1920., 1080.);
        let needed = NSSize::new(800., 600.);
        assert_eq!(reserve(prior, needed, small), small);
        for size in [
            NSSize::ZERO,
            NSSize::new(2500., 600.),
            NSSize::new(100., 1200.),
        ] {
            assert_eq!(reserve(prior, size, small), size);
        }
    }
}
