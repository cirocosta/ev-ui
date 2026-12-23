//! Scroll events made by the operating system's event machinery and handed
//! to the view, for measuring input latency end to end with no person at
//! the trackpad.
//!
//! An event made here is a `CGEvent` scroll wheel event with the
//! timestamp of the moment the caller asked for it, turned into an
//! `NSEvent` and sent to the content view of the application's first
//! window with `scrollWheel:`, from a block on the main queue. It carries
//! what a trackpad's event carries (pixel deltas, an OS timestamp, a
//! location) and takes the host's own path from the view on, but it does
//! not travel through the window server: `CGEventPostToPid` was tried
//! first and delivered nothing to a window that was not under the real
//! pointer, even with the process trusted for accessibility and the pointer
//! moved over the window. So the numbers it gives leave out the delivery
//! from the window server to the application, which is a few hundred
//! microseconds on the machine this was measured on.

use dispatch2::DispatchQueue;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSEvent, NSScreen};
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{CGEvent, CGScrollEventUnit};
use objc2_quartz_core::CACurrentMediaTime;

use crate::Time;

/// Sends scroll events to the first window from any thread.
#[derive(Clone, Copy, Debug)]
pub struct ScrollInjector {
    x: f64,
    y: f64,
}

impl ScrollInjector {
    /// An injector whose events carry the location of the center of the
    /// main display, which is inside a window that the host centered and
    /// that is large enough. Call it on the main thread; the injector can
    /// then be used anywhere.
    pub fn at_main_display_center() -> Option<Self> {
        let mtm = MainThreadMarker::new()?;
        let frame = NSScreen::screens(mtm).firstObject()?.frame();
        Some(Self {
            x: frame.size.width / 2.0,
            y: frame.size.height / 2.0,
        })
    }

    /// Sends one pixel scroll of `pixels` (positive scrolls the content
    /// down, as a wheel turned away from the user does), stamped with the
    /// time of this call. It returns at once; the main thread delivers it
    /// the next time its run loop takes the queue.
    pub fn scroll(&self, pixels: i32) {
        self.scroll_inner(pixels, None::<fn(Option<Time>)>);
    }

    /// Like scroll, but calls completion on the main queue after the
    /// delivery attempt. A successful delivery reports the exact stamp
    /// the host reads from the `NSEvent`; a missing event or view reports
    /// None. The callback does not claim the frame was presented.
    pub fn scroll_with_completion(
        &self,
        pixels: i32,
        completion: impl FnOnce(Option<Time>) + Send + 'static,
    ) {
        self.scroll_inner(pixels, Some(completion));
    }

    fn scroll_inner(
        &self,
        pixels: i32,
        completion: Option<impl FnOnce(Option<Time>) + Send + 'static>,
    ) {
        let nanos = super::host::media_time(CACurrentMediaTime()).as_nanos();
        let (x, y) = (self.x, self.y);
        DispatchQueue::main().exec_async(move || {
            let delivered = (|| {
                let mtm = MainThreadMarker::new()?;
                let event = CGEvent::new_scroll_wheel_event2(
                    None,
                    CGScrollEventUnit::Pixel,
                    1,
                    pixels,
                    0,
                    0,
                )?;
                CGEvent::set_location(Some(&event), CGPoint::new(x, y));
                CGEvent::set_timestamp(Some(&event), nanos);
                let view = NSApplication::sharedApplication(mtm)
                    .windows()
                    .firstObject()
                    .as_deref()
                    .and_then(super::window::view_for_window)?;
                let event = NSEvent::eventWithCGEvent(&event)?;
                let stamp = completion.as_ref().map(|_| super::input::stamp(&event));
                view.scrollWheel(&event);
                stamp
            })();
            if let Some(completion) = completion {
                completion(delivered);
            }
        });
    }
}
