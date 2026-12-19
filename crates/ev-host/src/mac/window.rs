//! One macOS window: the `NSWindow`, its view, and the state that the
//! view, the window delegate and the frame clock share.
//!
//! Contract: `WindowShared` is the only state `AppKit` callbacks read. It
//! sits behind `Rc` with interior mutability so that a callback never
//! needs the host, which the running handler may be borrowing. Every
//! delegate method body runs inside `guard`.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
    NSApplication, NSBackingStoreType, NSWindow, NSWindowButton, NSWindowDelegate,
    NSWindowOcclusionState, NSWindowStyleMask, NSWindowTitleVisibility,
};
use objc2_foundation::{
    NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, NSUserDefaults,
};
use objc2_metal::MTLPixelFormat;
use objc2_quartz_core::CAMetalLayer;

use super::app::{Queued, post};
use super::clock::Clock;
use super::cursor;
use super::guard::{guard, try_appkit};
use super::input::{self, Marked};
use super::resize::Resize;
use super::view::EvView;
use crate::{
    Appearance, Cursor, Event, FrameTime, Modifiers, TextInput, Time, Window, WindowId,
    WindowOptions,
};

/// State shared by the window's callbacks. See the module contract.
pub(super) struct WindowShared {
    pub(super) id: WindowId,
    pub(super) layer: Retained<CAMetalLayer>,
    /// Only a third drawable can hide an extra frame from acquisition.
    pub(super) triple_buffered: bool,
    /// The frame clock.
    pub(super) clock: Clock,
    /// The input method description, `None` when text input is off.
    pub(super) input: RefCell<Option<TextInput>>,
    /// Composition in progress.
    pub(super) marked: RefCell<Option<Marked>>,
    /// a discarded commit ended the last mark seen by the handler.
    pub(super) composition_ended: Cell<bool>,
    /// An input method callback ran during the current `keyDown`.
    pub(super) touched: Cell<bool>,
    /// An input method callback issued a command during the current
    /// `keyDown`.
    pub(super) commanded: Cell<bool>,
    /// Key codes (bit per code) whose down the handler saw and whose up it
    /// has not: an up without a down is dropped, a down gets one up.
    pub(super) held: Cell<u128>,
    /// The timestamp of the key press the input method is interpreting.
    pub(super) event_time: Cell<Option<Time>>,
    /// Modifiers at the last `flagsChanged`, to tell press from release.
    pub(super) modifiers: Cell<Modifiers>,
    pub(super) cursor: Cell<Cursor>,
    pub(super) cursor_hidden: Cell<bool>,
    /// The last visibility sent to the handler.
    visible: Cell<bool>,
    /// The size and scale last sent as `Resized`, to send changes only.
    pub(super) reported: Cell<((f32, f32), f32)>,
    /// `Window::set_size` is running: the program is resizing its own
    /// window, and no one drags an edge that a frame must follow.
    pub(super) programmatic: Cell<bool>,
    /// Drawable capacity during a drag or a burst of size requests.
    pub(super) resize: Resize,
    /// A file drag over the view carries files.
    pub(super) drag_has_files: Cell<bool>,
    /// Where the close button sits, when the program placed the traffic
    /// lights: `AppKit` lays them out again on every resize.
    pub(super) traffic_lights: Cell<Option<(f32, f32)>>,
    /// This window's share of secure event input.
    pub(super) secure: super::secure::Secure,
    /// The screen reader's elements under the content view, built from
    /// the last `set_semantics`; `None` leaves the view a bare group.
    pub(super) elements: RefCell<Option<Rc<super::semantics::Elements>>>,
}

impl WindowShared {
    pub(super) fn new(id: WindowId, layer: Retained<CAMetalLayer>) -> Rc<Self> {
        Rc::new(Self {
            id,
            triple_buffered: layer.maximumDrawableCount() > 2,
            layer,
            clock: Clock::new(),
            input: RefCell::new(None),
            marked: RefCell::new(None),
            composition_ended: Cell::new(false),
            touched: Cell::new(false),
            commanded: Cell::new(false),
            held: Cell::new(0),
            event_time: Cell::new(None),
            modifiers: Cell::new(Modifiers::NONE),
            cursor: Cell::new(Cursor::Arrow),
            cursor_hidden: Cell::new(false),
            visible: Cell::new(true),
            reported: Cell::new(((0.0, 0.0), 0.0)),
            programmatic: Cell::new(false),
            resize: Resize::default(),
            drag_has_files: Cell::new(false),
            traffic_lights: Cell::new(None),
            secure: super::secure::Secure::default(),
            elements: RefCell::new(None),
        })
    }

    /// Sends an event to the handler, now or after the running callback.
    pub(super) fn post(&self, event: Event) {
        post(Queued::Event(self.id, event));
    }

    /// Reports a visibility change, if there is one.
    fn set_visible(&self, visible: bool) {
        if self.visible.replace(visible) != visible {
            self.post(Event::Visibility(visible));
        }
        if !visible {
            self.release_deferred_frame();
        }
    }

    pub(super) fn is_visible(&self) -> bool {
        self.visible.get()
    }

    fn teardown(&self) {
        self.clock.teardown();
        self.resize.invalidate();
        cursor::release(&self.cursor_hidden);
        self.secure.release();
    }
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements and the class has
    // no Drop.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = Weak<WindowShared>]
    struct WindowDelegate;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for WindowDelegate {}

    // SAFETY: the signatures match the NSWindowDelegate ones.
    unsafe impl NSWindowDelegate for WindowDelegate {
        #[unsafe(method(windowShouldClose:))]
        fn window_should_close(&self, _sender: &NSWindow) -> bool {
            guard(|| {
                // the handler decides, through `Host::close_window`.
                self.with(|shared| shared.post(Event::CloseRequested));
                false
            })
        }

        #[unsafe(method(windowDidBecomeKey:))]
        fn did_become_key(&self, _n: &NSNotification) {
            guard(|| {
                self.with(|shared| {
                    shared.secure.key_changed(true);
                    shared.post(Event::Focus(true));
                });
            });
        }

        #[unsafe(method(windowDidResignKey:))]
        fn did_resign_key(&self, _n: &NSNotification) {
            guard(|| {
                self.with(|shared| {
                    cursor::release(&shared.cursor_hidden);
                    // key ups now go to another window.
                    input::release_all(shared);
                    // the switch is for the key window only
                    shared.secure.key_changed(false);
                    shared.post(Event::Focus(false));
                });
            });
        }

        #[unsafe(method(windowDidChangeScreen:))]
        fn did_change_screen(&self, n: &NSNotification) {
            guard(|| {
                let object = n.object();
                let window = object.and_then(|o| o.downcast::<NSWindow>().ok());
                self.with(|shared| shared.screen_changed(window.as_deref()));
                if let Some(view) = window.as_deref().and_then(view_for_window) {
                    view.sync_layer();
                }
            });
        }

        // AppKit lays the title bar's buttons out again after a resize
        // and after full screen: the program's place is put back.
        #[unsafe(method(windowDidResize:))]
        fn did_resize(&self, n: &NSNotification) {
            guard(|| self.keep_traffic_lights(n));
        }

        #[unsafe(method(windowDidExitFullScreen:))]
        fn did_exit_full_screen(&self, n: &NSNotification) {
            guard(|| self.keep_traffic_lights(n));
        }

        #[unsafe(method(windowDidChangeOcclusionState:))]
        fn did_change_occlusion(&self, n: &NSNotification) {
            guard(|| self.visibility(n));
        }

        #[unsafe(method(windowDidMiniaturize:))]
        fn did_miniaturize(&self, n: &NSNotification) {
            guard(|| self.visibility(n));
        }

        #[unsafe(method(windowDidDeminiaturize:))]
        fn did_deminiaturize(&self, n: &NSNotification) {
            guard(|| self.visibility(n));
        }
    }
);

impl WindowDelegate {
    fn new(mtm: MainThreadMarker, shared: Weak<WindowShared>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(shared);
        // SAFETY: NSObject's `init` has this signature.
        unsafe { msg_send![super(this), init] }
    }

    fn with(&self, f: impl FnOnce(&WindowShared)) {
        if let Some(shared) = self.ivars().upgrade() {
            f(&shared);
        }
    }

    fn keep_traffic_lights(&self, notification: &NSNotification) {
        let object = notification.object();
        let Some(window) = object.and_then(|o| o.downcast::<NSWindow>().ok()) else {
            return;
        };
        self.with(|shared| {
            if let Some(at) = shared.traffic_lights.get() {
                place_traffic_lights(&window, at);
            }
        });
    }

    fn visibility(&self, notification: &NSNotification) {
        let object = notification.object();
        let Some(window) = object.and_then(|o| o.downcast::<NSWindow>().ok()) else {
            return;
        };
        self.with(|shared| {
            if !window.isVisible() || window.isMiniaturized() {
                // minimization may follow an occlusion event that already
                // set the portable visibility flag to false.
                post(Queued::BrowserHidden(shared.id));
            }
            shared.set_visible(window_visible(&window));
        });
    }
}

/// Puts the close button's top-left corner at `(x, y)` from the window's
/// top-left corner, and the minimize and zoom buttons after it at the
/// spacing the system laid them out with. The buttons live in the title
/// bar's own view, whose y axis points up and whose height is the
/// window's frame less its content layout area.
pub(super) fn place_traffic_lights(window: &NSWindow, (x, y): (f32, f32)) {
    // the system places them itself in full screen
    if window.styleMask().contains(NSWindowStyleMask::FullScreen) {
        return;
    }
    let (Some(close), Some(minimize), Some(zoom)) = (
        window.standardWindowButton(NSWindowButton::CloseButton),
        window.standardWindowButton(NSWindowButton::MiniaturizeButton),
        window.standardWindowButton(NSWindowButton::ZoomButton),
    ) else {
        return;
    };
    let bar = window.frame().size.height - window.contentLayoutRect().size.height;
    let mut frame = close.frame();
    // the spacing is read before the buttons move
    let step = minimize.frame().origin.x - frame.origin.x;
    let mut at = NSPoint::new(f64::from(x), bar - f64::from(y) - frame.size.height);
    for button in [&close, &minimize, &zoom] {
        frame = button.frame();
        frame.origin = at;
        button.setFrame(frame);
        at.x += step;
    }
}

/// Visible means at least partly on screen and not in the dock.
fn window_visible(window: &NSWindow) -> bool {
    window
        .occlusionState()
        .contains(NSWindowOcclusionState::Visible)
        && !window.isMiniaturized()
}

/// A window on macOS. Reach it from a `&mut dyn Window` through
/// [`metal_layer`] or `Window::as_any`.
pub struct MacWindow {
    shared: Rc<WindowShared>,
    window: Retained<NSWindow>,
    view: Retained<EvView>,
    browsers: Option<super::browser::Tabs>,
    // the window holds its delegate weakly.
    _delegate: Retained<WindowDelegate>,
}

impl Drop for MacWindow {
    fn drop(&mut self) {
        // a retained view can outlive the window or even the host loop.
        // quitting the loop can drop a window without an explicit close.
        self.shared.resize.invalidate();
        self.shared.elements.take();
    }
}

impl MacWindow {
    pub(super) fn open(mtm: MainThreadMarker, id: WindowId, options: &WindowOptions) -> Self {
        let layer = CAMetalLayer::new();
        layer.setFramebufferOnly(true);
        layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        layer.setOpaque(true);
        // two drawables by default, not the system's three: a third one
        // queues a frame behind the others, which costs latency. Measured
        // with wheel events on an M4 Pro at 120 Hz: about 4 ms more than
        // with two.
        layer.setMaximumDrawableCount(usize::from(options.drawable_count.clamp(2, 3)));
        // old contents stay put during a resize instead of stretching.
        layer.setContentsGravity(&NSString::from_str("topLeft"));
        let shared = WindowShared::new(id, layer);
        shared.begin_opening();

        let (width, height) = (f64::from(options.size.0), f64::from(options.size.1));
        let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(width, height));
        let view = EvView::new(mtm, Rc::clone(&shared), rect);

        let mut style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable;
        if options.resizable {
            style |= NSWindowStyleMask::Resizable;
        }
        if options.transparent_titlebar {
            style |= NSWindowStyleMask::FullSizeContentView;
        }
        // SAFETY: the rect and style are valid, and `setReleasedWhenClosed`
        // below stops AppKit from releasing a window that Rust also owns.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect,
                style,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: the window is owned by `Retained`; AppKit must not also
        // free it when it closes.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str(&options.title));
        let min = NSSize::new(f64::from(options.min_size.0), f64::from(options.min_size.1));
        window.setContentMinSize(min);
        if options.transparent_titlebar {
            window.setTitlebarAppearsTransparent(true);
            window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
        }
        window.setAcceptsMouseMovedEvents(true);
        window.setContentView(Some(&view));
        let delegate = WindowDelegate::new(mtm, Rc::downgrade(&shared));
        window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        window.center();
        window.makeKeyAndOrderFront(None);
        window.makeFirstResponder(Some(&view));
        shared.clock.set_lead(options.frame_lead);
        view.sync_layer();
        shared.install_clock(mtm, &view);
        Self {
            shared,
            window,
            view,
            browsers: None,
            _delegate: delegate,
        }
    }

    /// Closes the window and stops its frame clock.
    pub(super) fn close(&mut self) {
        drop(self.browsers.take());
        self.shared.teardown();
        self.window.setDelegate(None);
        self.window.close();
    }

    /// Un-minimizes the window if needed and makes it key and front.
    pub(super) fn bring_forward(&self) {
        if self.window.isMiniaturized() {
            self.window.deminiaturize(None);
        }
        self.window.makeKeyAndOrderFront(None);
    }

    pub(super) fn shared(&self) -> &Rc<WindowShared> {
        &self.shared
    }

    pub(super) fn retire_composition(&mut self) {
        self.shared.composition_ended.set(true);
        // a queued end can arrive just after the current draw committed.
        self.request_frame();
    }

    pub(super) fn suspend_browsers(&self) {
        if let Some(tabs) = &self.browsers {
            tabs.suspend();
        }
    }

    /// The window's Metal layer. The renderer sets its device before it
    /// asks the layer for a drawable. During a drag or a burst of
    /// [`Window::set_size`] calls the drawable can exceed the visible
    /// area. Spare capacity can outlast the resize while recent frames
    /// reach the display. Animation can retain up to 8 MiB per drawable
    /// until it pauses. For larger surpluses the host schedules a trim
    /// within one second of mouse-up or the last programmatic size change.
    /// Use [`Window::size`] and [`Window::scale`] for the viewport at its
    /// top left.
    pub fn metal_layer(&self) -> Retained<CAMetalLayer> {
        self.shared.layer.clone()
    }

    /// Report a frame committed to this window's layer during its callback.
    /// `acquisition` spans just `nextDrawable` on the host clock. `serial`
    /// identifies the submission. Return a previous serial's display time on the
    /// host clock, or `None` for a missing or dropped receipt. Never wait
    /// for a timestamp. The clock can use it to drain a queued drawable.
    pub fn frame_submitted(
        &self,
        frame: FrameTime,
        acquisition: std::ops::Range<Time>,
        serial: u64,
        presented_at: impl FnOnce(u64) -> Option<Time>,
    ) {
        self.shared
            .frame_submitted(frame, acquisition, serial, presented_at);
    }

    /// `AppKit` live-resize state and the layer's transaction flag.
    #[cfg(feature = "perf")]
    pub fn measured_resize_state(&self) -> (bool, bool) {
        (
            self.window.inLiveResize(),
            self.shared.layer.presentsWithTransaction(),
        )
    }

    /// The latest live resize number and the time `AppKit` ended it.
    /// Sequence zero indicates that no native resize gesture has started.
    #[cfg(feature = "perf")]
    pub fn measured_resize_gesture(&self) -> (usize, Option<Time>) {
        self.shared.clock.resize_gesture.get()
    }

    #[cfg(feature = "perf")]
    pub(super) fn window_number(&self) -> isize {
        self.window.windowNumber()
    }
}

/// Gets the Metal canvas from either supported `AppKit` content roots.
pub(super) fn view_for_window(window: &NSWindow) -> Option<Retained<EvView>> {
    match window.contentView()?.downcast::<EvView>() {
        Ok(canvas) => Some(canvas),
        Err(content) => content
            .downcast::<super::browser::BrowserRoot>()
            .ok()
            .map(|root| root.canvas()),
    }
}

/// The Metal layer of a window from the host, if it is a macOS window.
/// See [`MacWindow::metal_layer`] for the viewport during a resize.
pub fn metal_layer(window: &mut dyn Window) -> Option<Retained<CAMetalLayer>> {
    window
        .as_any()
        .downcast_mut::<MacWindow>()
        .map(|w| w.metal_layer())
}

/// Whether `AppKit` has reported occlusion and the native window is still covered.
pub fn is_confirmed_occluded(window: &mut dyn Window) -> bool {
    window
        .as_any()
        .downcast_mut::<MacWindow>()
        .is_some_and(|w| {
            // an initial native visibility read can precede the first notification.
            !w.shared.is_visible() && !window_visible(&w.window)
        })
}

impl Window for MacWindow {
    fn size(&self) -> (f32, f32) {
        let size = self.view.bounds().size;
        // logical pixels are small; f32 holds them exactly enough.
        #[allow(clippy::cast_possible_truncation)]
        (size.width as f32, size.height as f32)
    }

    fn scale(&self) -> f32 {
        #[allow(clippy::cast_possible_truncation)]
        let scale = self.window.backingScaleFactor() as f32;
        scale
    }

    fn set_title(&mut self, title: &str) {
        let title = NSString::from_str(title);
        try_appkit("set title", || self.window.setTitle(&title));
    }

    fn set_size(&mut self, width: f32, height: f32) {
        // the view reports the new size to the handler, queued until the
        // running callback returns
        self.shared.programmatic.set(true);
        let size = NSSize::new(f64::from(width), f64::from(height));
        let result = try_appkit("set content size", || self.window.setContentSize(size));
        self.shared.programmatic.set(false);
        if result.is_some() {
            self.shared.resize.set_size_returned();
        }
    }

    fn request_clock_frame(&mut self) {
        // share the deferred frame and its hidden-view fallback with input.
        self.shared.request_frame(|| {
            self.shared.is_visible()
                && try_appkit("clock display availability", || {
                    self.view.display_link_can_tick()
                })
                .unwrap_or(false)
        });
    }

    fn request_frame(&mut self) {
        let wait = self.shared.clock.wheel_demand_waits();
        self.shared.request_frame(|| {
            self.shared.clock.defer_input(wait, || {
                self.shared.is_visible()
                    && try_appkit("input display availability", || {
                        self.view.display_link_can_tick()
                    })
                    .unwrap_or(false)
            })
        });
    }

    fn frame_requests_coalesced(&self) -> Option<bool> {
        self.shared.clock.current_coalesced.get()
    }

    fn set_display_sync(&mut self, enabled: bool) {
        if self.shared.layer.displaySyncEnabled() != enabled {
            self.shared.clock.reset_pacing();
            self.shared.layer.setDisplaySyncEnabled(enabled);
        }
    }

    fn set_frame_lead(&mut self, lead: Option<Duration>) {
        self.shared.clock.set_lead(lead);
    }

    fn set_cursor(&mut self, cursor: Cursor) {
        if self.shared.cursor.replace(cursor) == cursor {
            return;
        }
        self.window.invalidateCursorRectsForView(&self.view);
        cursor::apply(cursor, &self.shared.cursor_hidden);
    }

    fn set_text_input(&mut self, input: Option<TextInput>) {
        super::input::update(&self.view, &self.shared, input);
    }

    fn set_text_input_with_mark(&mut self, input: TextInput, mark: Option<(usize, usize)>) {
        input::update_field(&self.view, &self.shared, input, mark);
    }

    fn end_composition(&mut self) {
        super::input::end_composition(&self.view, &self.shared);
    }

    fn take_composition_end(&mut self) -> bool {
        self.shared.composition_ended.replace(false)
    }

    fn set_secure_input(&mut self, on: bool) {
        self.shared.secure.want(on, self.window.isKeyWindow());
    }

    fn set_semantics(&mut self, semantics: Option<std::sync::Arc<crate::Semantics>>) {
        super::semantics::update(&self.view, &self.shared, semantics.as_ref());
    }

    fn is_focused(&self) -> bool {
        self.window.isKeyWindow()
    }

    fn is_visible(&self) -> bool {
        window_visible(&self.window)
    }

    fn hide(&mut self) {
        self.window.orderOut(None);
        self.suspend_browsers();
        self.shared.set_visible(false);
    }

    fn minimize(&mut self) {
        self.window.miniaturize(None);
    }

    fn toggle_fullscreen(&mut self) {
        self.window.toggleFullScreen(None);
    }

    fn start_drag(&mut self) {
        let mtm = self.view.mtm();
        if let Some(event) = NSApplication::sharedApplication(mtm).currentEvent() {
            self.window.performWindowDragWithEvent(&event);
        }
    }

    fn titlebar_double_click(&mut self) {
        // the user's choice in System Settings; zoom when none is set
        let action = NSUserDefaults::standardUserDefaults()
            .stringForKey(&NSString::from_str("AppleActionOnDoubleClick"))
            .map(|s| s.to_string());
        match action.as_deref() {
            Some("None") => {}
            Some("Minimize") => self.window.miniaturize(None),
            _ => self.window.zoom(None),
        }
    }

    fn set_traffic_lights(&mut self, position: (f32, f32)) {
        self.shared.traffic_lights.set(Some(position));
        place_traffic_lights(&self.window, position);
    }

    fn set_appearance(&mut self, appearance: Appearance) {
        // SAFETY: the names are AppKit's own constants.
        let name = unsafe {
            match appearance {
                Appearance::Light => NSAppearanceNameAqua,
                Appearance::Dark => NSAppearanceNameDarkAqua,
            }
        };
        self.window
            .setAppearance(NSAppearance::appearanceNamed(name).as_deref());
    }

    fn browser_command(
        &mut self,
        id: crate::BrowserId,
        command: crate::BrowserCommand,
    ) -> Result<(), crate::BrowserError> {
        use crate::{BrowserCommand, BrowserError, native_browser_available};

        if id.0 == 0 {
            return Err(BrowserError::InvalidId);
        }
        match command {
            BrowserCommand::Open { url } => {
                if !native_browser_available() {
                    return Err(BrowserError::Unsupported);
                }
                let url = super::browser::address(&url)?;
                let tabs = self
                    .browsers
                    .get_or_insert_with(|| super::browser::Tabs::new(&self.window, &self.view));
                tabs.open(self.shared.id, id, super::browser::Source::Address(&url))
            }
            BrowserCommand::OpenStaticHtml { html } => {
                if !native_browser_available() {
                    return Err(BrowserError::Unsupported);
                }
                if html.len() > crate::MAX_STATIC_HTML_BYTES {
                    return Err(BrowserError::InvalidInput);
                }
                let tabs = self
                    .browsers
                    .get_or_insert_with(|| super::browser::Tabs::new(&self.window, &self.view));
                tabs.open(
                    self.shared.id,
                    id,
                    super::browser::Source::StaticHtml(&html),
                )
            }
            BrowserCommand::Close => self
                .browsers
                .as_mut()
                .ok_or(BrowserError::Missing)?
                .close(id, &self.window),
            BrowserCommand::Focus(direction) => self
                .browsers
                .as_ref()
                .ok_or(BrowserError::Missing)?
                .focus(id, &self.window, direction),
            command => self
                .browsers
                .as_ref()
                .ok_or(BrowserError::Missing)?
                .command(id, command, &self.window),
        }
    }

    fn place_browsers(&mut self, placements: &[crate::BrowserPlacement]) {
        if let Some(tabs) = &mut self.browsers {
            tabs.place(placements, &self.window);
        }
    }

    fn as_any(&mut self) -> &mut dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FrameKind, FrameTime};

    #[test]
    fn live_resize_uses_the_delivered_frames_presentation_mode() {
        // a detached layer, with frame delivery driven directly rather than
        // by AppKit or a display link.
        let shared = WindowShared::new(WindowId(1), CAMetalLayer::new());
        let frame = |kind| FrameTime {
            kind,
            now: Time::default(),
            target: Time::default(),
            interval: 8_333_333,
        };
        let tx = || shared.layer.presentsWithTransaction();
        let resize = frame(FrameKind::Resize);
        shared.set_live_resize(true);
        assert!(shared.begin_frame(resize));
        assert!(tx(), "size changes present with the window edge");
        shared.request_frame(|| false);
        shared.end_frame();
        assert!(tx(), "the AppKit transaction may still be open");

        let held = frame(FrameKind::Clock);
        assert!(shared.begin_frame(held));
        assert!(!tx(), "held-size redraws present normally");
        shared.end_frame();
        assert!(!shared.begin_frame(held), "the request was consumed");

        assert!(shared.begin_frame(resize));
        assert!(tx(), "changing size again restores the transaction mode");
        shared.end_frame();
        assert!(!shared.begin_frame(held), "an idle hold does not draw");
        assert!(tx(), "a rejected frame does not change the layer mode");
        shared.set_live_resize(false);
        assert!(!tx(), "release restores ordinary presentation");
    }
}
