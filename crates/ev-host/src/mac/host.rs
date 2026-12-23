//! `MacHost`: the [`Host`] the handler talks to on macOS. It owns the
//! windows, the pending timers and the menu target.
//!
//! Timers are one `NSTimer` per token in the common run loop modes, so a
//! caret blink keeps going while a menu is open. A fired timer reaches
//! the handler through `app::post` like every other event, tagged with the
//! generation that armed it so that a fire queued before the token moved
//! is ignored.

use std::collections::HashMap;
use std::ptr::NonNull;

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication, NSWorkspace,
};
use objc2_foundation::{NSArray, NSRunLoop, NSRunLoopCommonModes, NSString, NSTimer, NSURL};
use objc2_quartz_core::CACurrentMediaTime;

use super::app::{self, AppDelegate, Queued};
use super::guard::guard;
use super::timers::Timers;
use super::window::MacWindow;
use super::{clipboard, menu};
use crate::{Appearance, Host, Menu, Time, Waker, Window, WindowId, WindowOptions};

/// Window, timer and menu state. Only the main thread touches it.
pub(super) struct MacHost {
    mtm: MainThreadMarker,
    pub(super) windows: HashMap<WindowId, MacWindow>,
    next_window: u64,
    pub(super) timers: Timers<Retained<NSTimer>>,
    target: Retained<AppDelegate>,
    waker: Waker,
    quit_key: bool,
}

impl MacHost {
    pub(super) fn new(mtm: MainThreadMarker, target: Retained<AppDelegate>, waker: Waker) -> Self {
        Self {
            mtm,
            windows: HashMap::new(),
            next_window: 1,
            timers: Timers::new(),
            target,
            waker,
            quit_key: true,
        }
    }
}

/// Monotonic time in the timebase of `CACurrentMediaTime`, which is also
/// the one of `NSEvent` timestamps and `CADisplayLink` timestamps.
pub(super) fn media_time(seconds: f64) -> Time {
    // f64 to u64 saturates, and the clock is never negative.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Time::from_nanos((seconds * 1e9) as u64)
}

/// Light or dark, from an `NSAppearance`.
pub(super) fn appearance_of(appearance: &NSAppearance) -> Appearance {
    // SAFETY: reads constants that AppKit defines and never changes.
    let (aqua, dark) = unsafe { (NSAppearanceNameAqua, NSAppearanceNameDarkAqua) };
    let names = NSArray::from_slice(&[aqua, dark]);
    match appearance.bestMatchFromAppearancesWithNames(&names) {
        Some(name) if &*name == dark => Appearance::Dark,
        _ => Appearance::Light,
    }
}

impl Host for MacHost {
    fn open_window(&mut self, options: WindowOptions) -> WindowId {
        let id = WindowId(self.next_window);
        self.next_window += 1;
        let window = MacWindow::open(self.mtm, id, &options);
        // `open` already queued the first `Resized`, with the final scale.
        self.windows.insert(id, window);
        id
    }

    fn close_window(&mut self, window: WindowId) {
        if let Some(mut window) = self.windows.remove(&window) {
            window.close();
        }
    }

    fn window(&mut self, window: WindowId) -> Option<&mut dyn Window> {
        self.windows.get_mut(&window).map(|w| w as &mut dyn Window)
    }

    fn waker(&self) -> Waker {
        self.waker.clone()
    }

    fn now(&self) -> Time {
        media_time(CACurrentMediaTime())
    }

    fn set_timer(&mut self, at: Time, token: u64) {
        self.cancel_timer(token);
        let generation = self.timers.next_generation();
        let delay = at.since(self.now()).as_secs_f64();
        let fire = RcBlock::new(move |_timer: NonNull<NSTimer>| {
            guard(|| app::post(Queued::Timer { token, generation }));
        });
        // SAFETY: the block is `'static` and runs on the main thread, where
        // the timer is scheduled.
        let timer = unsafe { NSTimer::timerWithTimeInterval_repeats_block(delay, false, &fire) };
        timer.setTolerance(0.0);
        // SAFETY: `NSRunLoopCommonModes` is a constant AppKit defines.
        let mode = unsafe { NSRunLoopCommonModes };
        // SAFETY: the timer is new and not yet on any run loop.
        unsafe { NSRunLoop::currentRunLoop().addTimer_forMode(&timer, mode) };
        self.timers.insert(token, generation, timer);
    }

    fn cancel_timer(&mut self, token: u64) {
        if let Some(timer) = self.timers.cancel(token) {
            timer.invalidate();
        }
    }

    fn clipboard_text(&mut self) -> Option<String> {
        clipboard::text()
    }

    fn set_clipboard_text(&mut self, text: &str) {
        clipboard::set_text(text);
    }

    fn clipboard_image(&mut self) -> Option<crate::ClipboardImage> {
        clipboard::image()
    }

    fn set_menus(&mut self, menus: &[Menu]) {
        menu::install(self.mtm, &self.target, menus, self.quit_key);
    }

    fn set_quit_key(&mut self, on: bool) {
        self.quit_key = on;
    }

    fn open_url(&mut self, url: &str) {
        if let Some(url) = NSURL::URLWithString(&NSString::from_str(url)) {
            NSWorkspace::sharedWorkspace().openURL(&url);
        }
    }

    fn activate(&mut self) {
        // ignoring other apps: the request comes from a second launch,
        // while another application is frontmost.
        #[allow(deprecated)]
        NSApplication::sharedApplication(self.mtm).activateIgnoringOtherApps(true);
        for window in self.windows.values() {
            window.bring_forward();
        }
    }

    fn activate_window(&mut self, window: WindowId) {
        #[allow(deprecated)]
        NSApplication::sharedApplication(self.mtm).activateIgnoringOtherApps(true);
        if let Some(window) = self.windows.get(&window) {
            window.bring_forward();
        }
    }

    fn appearance(&self) -> Appearance {
        appearance_of(&NSApplication::sharedApplication(self.mtm).effectiveAppearance())
    }

    fn quit(&mut self) {
        app::quit(self.mtm);
    }

    fn input_drained(&self) -> bool {
        app::input_drained()
    }

    fn quit_waker(&self) -> Waker {
        app::quit_waker().unwrap_or_else(|| self.waker())
    }

    fn defer_quit(&mut self) -> Option<u64> {
        app::defer_quit()
    }

    fn resolve_quit(&mut self, token: u64, accept: bool) {
        app::resolve_quit(token, accept);
    }
}

/// The current time in the host's timebase.
pub(super) fn now() -> Time {
    media_time(CACurrentMediaTime())
}

/// The same monotonic clock used by native input and presentation.
#[cfg(feature = "perf")]
pub fn measurement_now() -> Time {
    now()
}
