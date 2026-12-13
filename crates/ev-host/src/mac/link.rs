//! The OS pieces of a window's frame clock: a `CADisplayLink` that the
//! view makes, and the timer that implements the late latch.
//!
//! Contract: the link runs in the common run loop modes on the main run
//! loop, so menus, sheets and a live resize do not stop it. It starts
//! paused; `clock` pauses and resumes it, because a paused link costs
//! nothing. The link produces no drawable: the renderer asks the layer for
//! one as late as it can. The timer is one `CFRunLoopTimer` per window,
//! created once and re-armed with a new fire date each frame, so the frame
//! path allocates nothing.

use std::rc::Weak;
use std::time::Duration;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::NSView;
use objc2_core_foundation::{
    CFAbsoluteTimeGetCurrent, CFRetained, CFRunLoop, CFRunLoopTimer, kCFRunLoopCommonModes,
};
use objc2_foundation::{NSObject, NSObjectProtocol, NSRunLoop, NSRunLoopCommonModes};
use objc2_quartz_core::{CADisplayLink, CAFrameRateRange};

use super::guard::guard;
use super::window::WindowShared;

/// Seconds to the far future, which is what a disarmed timer waits for.
const FAR: f64 = 1e9;

/// The link, its target, and the late-latch timer.
pub(super) struct Link {
    display: Retained<CADisplayLink>,
    // the link retains its target, and the target holds the window weakly,
    // so there is no cycle; the field documents who needs it.
    _target: Retained<LinkTarget>,
    timer: CFRetained<CFRunLoopTimer>,
}

impl Link {
    /// Makes a paused link for the view's screen and the timer. `None` if
    /// `CoreFoundation` refuses to make the timer.
    pub(super) fn new(
        mtm: MainThreadMarker,
        view: &NSView,
        shared: Weak<WindowShared>,
        max_rate: f32,
    ) -> Option<Self> {
        let timer = make_timer(shared.clone(), WindowShared::late_fire)?;
        let target = LinkTarget::new(mtm, shared);
        let target_object: &AnyObject = &target;
        // SAFETY: `tick:` is implemented by `LinkTarget` with the one
        // argument a display link passes.
        let display = unsafe { view.displayLinkWithTarget_selector(target_object, sel!(tick:)) };
        display.setPaused(true);
        let this = Self {
            display,
            _target: target,
            timer,
        };
        this.set_max_rate(max_rate);
        // SAFETY: the main run loop and the common modes constant are
        // valid for the life of the process, and this runs on the main
        // thread, the loop's own thread.
        unsafe {
            this.display
                .addToRunLoop_forMode(&NSRunLoop::mainRunLoop(), NSRunLoopCommonModes);
        }
        Some(this)
    }

    /// Lets the link run up to `max` frames per second.
    pub(super) fn set_max_rate(&self, max: f32) {
        // the low end lets ProMotion save power when the app is slow, but
        // 2/3 of the maximum keeps animation smooth.
        self.display.setPreferredFrameRateRange(CAFrameRateRange {
            minimum: (max * 2.0 / 3.0).floor(),
            maximum: max,
            preferred: max,
        });
    }

    /// Starts or stops the ticks.
    pub(super) fn set_paused(&self, paused: bool) {
        self.display.setPaused(paused);
    }

    /// Fires the timer once, `delay` from now.
    pub(super) fn arm(&self, delay: Duration) {
        self.timer
            .set_next_fire_date(CFAbsoluteTimeGetCurrent() + delay.as_secs_f64());
    }

    /// Cancels a pending fire.
    pub(super) fn disarm(&self) {
        self.timer
            .set_next_fire_date(CFAbsoluteTimeGetCurrent() + FAR);
    }

    /// Stops the link and the timer for good and drops their run loop
    /// registrations.
    pub(super) fn invalidate(&self) {
        self.display.invalidate();
        self.timer.invalidate();
    }
}

/// Starts disarmed. Moving the next fire date reuses the same timer.
pub(super) fn make_timer(
    shared: Weak<WindowShared>,
    fire: impl Fn(&WindowShared) + 'static,
) -> Option<CFRetained<CFRunLoopTimer>> {
    let fire = RcBlock::new(move |_timer: *mut CFRunLoopTimer| {
        guard(|| {
            if let Some(shared) = shared.upgrade() {
                fire(&shared);
            }
        });
    });
    // SAFETY: the block is `'static` and the allocator may be the default.
    let timer = unsafe {
        CFRunLoopTimer::with_handler(
            None,
            CFAbsoluteTimeGetCurrent() + FAR,
            FAR,
            0,
            0,
            Some(&fire),
        )
    }?;
    // SAFETY: zero tolerance is a valid value; it asks for exact firing.
    unsafe { timer.set_tolerance(0.0) };
    // SAFETY: the constant is valid for the life of the process.
    let mode = unsafe { kCFRunLoopCommonModes };
    CFRunLoop::main()?.add_timer(Some(&timer), mode);
    Some(timer)
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements and the class has
    // no Drop.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = Weak<WindowShared>]
    struct LinkTarget;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for LinkTarget {}

    impl LinkTarget {
        // the display link's selector: one tick per refresh while running.
        #[unsafe(method(tick:))]
        fn tick(&self, link: &CADisplayLink) {
            guard(|| {
                if let Some(shared) = self.ivars().upgrade() {
                    shared.tick(link);
                }
            });
        }
    }
);

impl LinkTarget {
    fn new(mtm: MainThreadMarker, shared: Weak<WindowShared>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(shared);
        // SAFETY: NSObject's `init` has this signature.
        unsafe { msg_send![super(this), init] }
    }
}
