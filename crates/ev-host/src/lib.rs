//! Platform services: the application run loop, windows, the frame
//! clock, input, the clipboard, menus, and wakes from other threads, plus
//! a scripted host for tests.
//!
//! Contract: the application implements [`Handler`]; every callback runs
//! on the main thread and receives a [`Host`] to call back into. Nothing
//! outside `mac` contains unsafe code or an OS type, so the handler, the
//! scripted host ([`Script`]) and its tests build on Linux. Time comes
//! from [`Host::now`], never from the clock, so a script can fake it.

mod browser;
pub mod code;
mod event;
mod keys;
#[cfg(target_os = "macos")]
pub mod mac;
mod script;
mod semantics;
pub mod signpost;
mod types;
mod waker;

use std::any::Any;
use std::time::Duration;

pub use browser::{
    BROWSER_BLANK_URL, BrowserCommand, BrowserError, BrowserEvent, BrowserEventKind,
    BrowserFocusDirection, BrowserId, BrowserNavigation, BrowserNotice, BrowserPlacement,
    BrowserPreviewKey, BrowserShortcut, MAX_BROWSER_TABS, MAX_STATIC_HTML_BYTES,
    native_browser_available,
};
pub use event::{
    Button, Event, FrameKind, FrameTime, KeyEvent, KeyState, Magnify, Pointer, PointerKind, Scroll,
    ScrollPhase, ScrollUnit, TextEvent,
};
pub use keys::{Key, Modifiers};
pub use script::{Script, ScriptHost, ScriptWindow, SecureCount};
pub use semantics::{SemanticAction, SemanticNode, SemanticRole, Semantics};
pub use types::{
    Appearance, ClipboardImage, Command, Cursor, ImageSource, Menu, MenuItem, Rect, Shortcut,
    TextInput, Time, WindowId, WindowOptions,
};
pub use waker::Waker;

/// What the application implements. One handler serves the whole process
/// and every callback runs on the main thread, so it needs no locks.
pub trait Handler {
    /// The host is ready: create windows here.
    fn start(&mut self, host: &mut dyn Host);
    /// One event for one window.
    fn event(&mut self, host: &mut dyn Host, window: WindowId, event: Event);
    /// Another thread called [`Waker::wake`]. Coalesced: many wakes before
    /// the main thread runs give one call.
    fn wake(&mut self, host: &mut dyn Host);
    /// A menu item, a timer, or a system request (quit, reopen, open URLs).
    fn command(&mut self, host: &mut dyn Host, command: Command);
}

/// What a handler can ask of the OS. It is object safe so that the
/// scripted host can stand in for the real one.
pub trait Host {
    /// Opens a window and returns its id at once. The window's first
    /// [`Event::Resized`] arrives after the current callback returns.
    /// on macOS the initial size schedules a frame on the display clock
    /// when available. requests before that tick coalesce with it.
    fn open_window(&mut self, options: WindowOptions) -> WindowId;
    /// Closes a window. No event follows; the handler already knows.
    fn close_window(&mut self, window: WindowId);
    /// The window with this id, if it is still open.
    fn window(&mut self, window: WindowId) -> Option<&mut dyn Window>;
    /// A handle other threads use to wake the main thread.
    fn waker(&self) -> Waker;
    /// Monotonic time, in the same timebase as [`FrameTime`].
    fn now(&self) -> Time;
    /// Delivers `Command::Timer(token)` once, at `at`. Setting a token
    /// that is already pending moves it; the earlier setting never fires.
    fn set_timer(&mut self, at: Time, token: u64);
    /// Drops a pending timer. Unknown tokens are ignored.
    fn cancel_timer(&mut self, token: u64);
    /// The clipboard's plain text, if it has any.
    fn clipboard_text(&mut self) -> Option<String>;
    /// Replaces the clipboard with plain text.
    fn set_clipboard_text(&mut self, text: &str);
    /// The clipboard's image (PNG, or TIFF when the source offered no
    /// PNG), if it holds one. The bytes stay in the OS's data object
    /// until [`ClipboardImage::to_vec`], which a worker calls; decoding
    /// is its work too, off the UI thread.
    fn clipboard_image(&mut self) -> Option<ClipboardImage>;
    /// Replaces the application menus that follow the host's own
    /// application menu.
    fn set_menus(&mut self, menus: &[Menu]);
    /// Whether the application menu's Quit answers Cmd-Q, as it does until
    /// this says otherwise. An application whose keys can be changed turns
    /// it off and puts its own Quit, or another command, on that key. The
    /// next [`Host::set_menus`] shows the change.
    fn set_quit_key(&mut self, _on: bool) {}
    /// Opens a URL with the system's handler.
    fn open_url(&mut self, url: &str);
    /// Brings the application forward: activates it even when another
    /// application is frontmost (a second launch asks the running one to
    /// show itself), un-minimizes its window if needed, and makes the
    /// window key and front. The window then receives `Focus(true)` (and
    /// `Visibility(true)` if it was minimized) after the current callback.
    fn activate(&mut self);
    /// Brings this window to the front and activates the application.
    fn activate_window(&mut self, _window: WindowId) {
        self.activate();
    }
    /// The current system appearance.
    fn appearance(&self) -> Appearance;
    /// Ends the run loop after the current callback. When the system asked
    /// to quit (`Command::QuitRequested`, from Cmd-Q, the Dock, or a logout)
    /// this also answers yes to the system, which then ends the process
    /// from inside `AppKit`: `run` does not return in that case, so clean
    /// up before calling `quit`. A `QuitRequested` callback that returns
    /// without calling `quit` answers no, which cancels the logout.
    fn quit(&mut self);
    /// Keep the current system quit request pending after this callback.
    /// Returns no token outside a system quit callback or on unsupported hosts.
    fn defer_quit(&mut self) -> Option<u64> {
        None
    }
    /// Resolve the deferred request. An expired or already settled token is ignored.
    fn resolve_quit(&mut self, _token: u64, _accept: bool) {}
    /// Whether callbacks already queued by the host have been dispatched.
    fn input_drained(&self) -> bool {
        true
    }
    /// Wake the handler even while the system's termination loop is running.
    fn quit_waker(&self) -> Waker {
        self.waker()
    }
}

/// One window, as the handler sees it.
pub trait Window {
    /// Content size in logical pixels.
    fn size(&self) -> (f32, f32);
    /// Device pixels per logical pixel.
    fn scale(&self) -> f32;
    /// Sets the title bar text.
    fn set_title(&mut self, title: &str);
    /// Requests a content size in logical pixels. The system may clamp it
    /// to the screen and to [`WindowOptions::min_size`]. If the size changes,
    /// [`Event::Resized`] reports the actual size after the current callback
    /// returns. Call [`Self::request_frame`] in response to draw the new size.
    ///
    /// On macOS the layer can change immediately. For a sweep use a timer
    /// between frames so layout and submission see the same geometry.
    fn set_size(&mut self, width: f32, height: f32);
    /// Asks for one [`Event::Frame`]. Idempotent until the frame arrives.
    /// While the clock runs the frame comes with the next available
    /// refresh, or `frame_lead` before it. When idle it comes at once, as
    /// a [`FrameKind::Immediate`] frame, as soon as the running callback
    /// and the events queued behind it are done, and the clock then runs
    /// for as long as frames keep being requested. Without a request the
    /// clock stops, so an idle window costs nothing. On macOS, live
    /// resize, overdue wheel input and a refresh that already has a
    /// submitted drawable can resume the clock instead. The clock can
    /// leave a request pending for one tick to drain a queued drawable.
    fn request_frame(&mut self);
    /// Asks for one [`Event::Frame`] on the next available display tick, even if
    /// the clock is idle. An existing request keeps its timing. Hosts
    /// without a usable clock fall back to [`Self::request_frame`].
    fn request_clock_frame(&mut self) {
        self.request_frame();
    }
    /// During [`Event::Frame`], whether the host combined multiple requests
    /// for this frame, including [`Self::request_clock_frame`]. Requests
    /// made inside the callback count toward the next frame. Returns
    /// `None` outside the callback or if the host cannot tell.
    fn frame_requests_coalesced(&self) -> Option<bool> {
        None
    }
    /// Sets the display's vertical sync: on (the default) a frame waits for
    /// the next refresh, off (`displaySyncEnabled = false` on macOS) it
    /// goes to the screen as soon as it is ready. Off trades tearing for
    /// latency. The latency gain is measured by `presentedTime`, which
    /// reported about 2 ms against about 21 ms with sync on; it is not
    /// verified physically (for example with a camera), so treat it as
    /// unconfirmed.
    fn set_display_sync(&mut self, enabled: bool);
    /// Changes `WindowOptions::frame_lead` while the window lives, for an
    /// application that tunes it, or sweeps it, at run time.
    fn set_frame_lead(&mut self, lead: Option<Duration>);
    /// Sets the pointer's shape while it is over the window.
    fn set_cursor(&mut self, cursor: Cursor);
    /// Turns the input method on (`Some`) or off. While on, key presses go
    /// through it, so dead keys and composition work, and `AppKit` reads the
    /// caret rectangle from here between frames.
    fn set_text_input(&mut self, input: Option<TextInput>);
    /// publishes a field and its accepted mark together. `mark` gives the
    /// start and end in UTF-16 units of `input.text`. a host retaining
    /// native composition must update its range and selection before
    /// answering queries, or discard the mark for `None`. the default
    /// delegates to [`Window::set_text_input`] for hosts without a mark.
    fn set_text_input_with_mark(&mut self, input: TextInput, _mark: Option<(usize, usize)>) {
        self.set_text_input(Some(input));
    }
    /// Ends the composition in progress now, if any, and tells the input
    /// method to drop its marked text, without any event: the application
    /// has already taken the marked text as typed. Call it before
    /// `set_text_input` hands the input method to another owner, so that
    /// the old owner's composition does not carry into the new one; the
    /// host only drops it by itself when the input method goes off.
    fn end_composition(&mut self);
    /// Returns true once if the host discarded a stale commit but the
    /// input method ended the published mark. Accept that mark as typed
    /// before the next field input or frame. The host requests a
    /// frame when this happens. Hosts without deferred callbacks can
    /// keep the default.
    fn take_composition_end(&mut self) -> bool {
        false
    }
    /// Asks for the system's secure event input while `on`: no other
    /// process can read the keys typed into the application (a secret is
    /// being typed). It is process-global and counted by the system, so
    /// the host keeps it balanced by itself: it is on only while the
    /// window is on and is the key window, and goes off when the window
    /// stops being key, closes, or the host goes away. Asking twice for
    /// the same state does nothing.
    fn set_secure_input(&mut self, on: bool);
    /// immediately replaces the screen reader's snapshot of the current
    /// content. `None` clears it. each call speaks a nonempty announcement
    /// once, even when the nodes are unchanged. this requests no frame.
    /// readers' actions come back as [`Event::Semantic`] while the target
    /// is live, enabled and still offers the operation.
    fn set_semantics(&mut self, _semantics: Option<std::sync::Arc<Semantics>>) {}
    /// Whether the window is the key window.
    fn is_focused(&self) -> bool;
    /// False when the window is hidden, fully occluded or minimized.
    fn is_visible(&self) -> bool;
    /// Hides the retained window. `Host::activate` brings it forward again.
    /// Losing focus releases held keys and secure event input as usual.
    fn hide(&mut self);
    /// Minimizes to the dock.
    fn minimize(&mut self);
    /// Enters or leaves full screen.
    fn toggle_fullscreen(&mut self);
    /// Starts moving the window with the pointer, for a custom title bar.
    /// Call it from a pointer-down event.
    fn start_drag(&mut self);
    /// Does what a double click on the title bar does: zoom the window,
    /// minimize it, or nothing, as the user's system setting says
    /// (`AppleActionOnDoubleClick`). Call it from a pointer-down event
    /// with `clicks == 2` on a custom title bar.
    fn titlebar_double_click(&mut self);
    /// Places the close, minimize and zoom buttons of a window with a
    /// transparent title bar: `position` is where the close button's
    /// top-left corner sits, in logical pixels from the window's top-left
    /// corner; the other two follow at the system's spacing. The window
    /// keeps them there across resizes and full screen. Without a
    /// transparent title bar it moves them inside the title bar.
    fn set_traffic_lights(&mut self, position: (f32, f32));
    /// Makes the window light or dark whatever the system is, for the
    /// title bar's buttons and the system's own controls. It does not
    /// change `Host::appearance`.
    fn set_appearance(&mut self, appearance: Appearance);
    /// Sends a typed command to an optional native browser.
    fn browser_command(
        &mut self,
        _id: BrowserId,
        _command: BrowserCommand,
    ) -> Result<(), BrowserError> {
        Err(BrowserError::Unsupported)
    }
    /// Places visible browsers in logical window coordinates. Omitted
    /// browsers are hidden while retaining their pages.
    fn place_browsers(&mut self, _placements: &[BrowserPlacement]) {}
    /// The concrete window, so a platform module can reach what the
    /// portable trait leaves out (on macOS, the Metal layer).
    fn as_any(&mut self) -> &mut dyn Any;
}
