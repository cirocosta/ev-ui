//! `AppKit` hosts the `WebKit` viewport as a sibling of the layer-hosting `EvView`.

mod input;
mod navigation;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ptr;
use std::rc::Rc;

use block2::DynBlock;
use objc2::ffi::{
    OBJC_ASSOCIATION_RETAIN_NONATOMIC, objc_getAssociatedObject, objc_setAssociatedObject,
};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send};
use objc2_app_kit::{NSAutoresizingMaskOptions, NSEvent, NSMenu, NSView, NSWindow};
use objc2_foundation::{
    NSArray, NSError, NSObject, NSObjectProtocol, NSOperatingSystemVersion, NSPoint, NSProcessInfo,
    NSRect, NSSize, NSURL, NSUndoManager,
};
use objc2_web_kit::{
    WKFrameInfo, WKMediaCaptureType, WKNavigation, WKNavigationAction, WKNavigationActionPolicy,
    WKNavigationDelegate, WKNavigationResponse, WKNavigationResponsePolicy, WKOpenPanelParameters,
    WKPermissionDecision, WKSecurityOrigin, WKUIDelegate, WKWebView, WKWebViewConfiguration,
    WKWebsiteDataStore, WKWindowFeatures,
};

use super::app::{Queued, post};
use super::guard::guard;
use super::view::EvView;
use crate::{
    BrowserCommand, BrowserError, BrowserEvent, BrowserEventKind, BrowserFocusDirection, BrowserId,
    BrowserNotice, BrowserPlacement, Event, Rect, WindowId,
};

use self::input::{Keyboard, Monitor};
pub(super) use self::input::{canvas_focused, focused_from_canvas, restore_canvas};
pub(super) use self::navigation::address;
use self::navigation::{show_location, static_html_action, static_html_response};

static UNDO_MANAGER_KEY: u8 = 0;

pub(crate) fn available() -> bool {
    NSProcessInfo::processInfo().isOperatingSystemAtLeastVersion(NSOperatingSystemVersion {
        majorVersion: 15,
        minorVersion: 6,
        patchVersion: 0,
    })
}

define_class!(
    // SAFETY: this class uses the designated NSView initializer and does
    // not override any of its layout or ownership rules.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "EvBrowserRoot"]
    #[ivars = BrowserRootState]
    pub(super) struct BrowserRoot;

    impl BrowserRoot {
        #[unsafe(method(isFlipped))]
        fn flipped(&self) -> bool {
            true
        }
    }
);

pub(super) struct BrowserRootState {
    canvas: Retained<EvView>,
    keyboard: Keyboard,
    /// Whether a visible static page has a shortcut back to its source,
    /// which can be any key.
    returns: Cell<bool>,
}

impl BrowserRoot {
    fn install(window: &NSWindow, canvas: &EvView) -> Retained<Self> {
        let this = Self::alloc(canvas.mtm()).set_ivars(BrowserRootState {
            canvas: canvas.retain(),
            keyboard: Keyboard::default(),
            returns: Cell::new(false),
        });
        // SAFETY: the frame is the current content view's local bounds.
        let root: Retained<Self> =
            unsafe { msg_send![super(this), initWithFrame: canvas.bounds()] };
        root.setClipsToBounds(true);
        window.setContentView(Some(&root));
        canvas.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        canvas.setFrame(root.bounds());
        root.addSubview(canvas);
        canvas.sync_layer();
        window.makeFirstResponder(Some(canvas));
        root
    }

    pub(super) fn canvas(&self) -> Retained<EvView> {
        self.ivars().canvas.clone()
    }
}

define_class!(
    // SAFETY: uses the designated WKWebView initializer. Does not expose
    // WebKit's download or external application menu.
    #[unsafe(super(WKWebView, NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "EvNativeBrowserView"]
    #[ivars = Rc<State>]
    struct BrowserView;

    impl BrowserView {
        #[unsafe(method_id(undoManager))]
        fn undo_manager(&self) -> Option<Retained<NSUndoManager>> {
            guard(|| {
                // SAFETY: this key holds only the view's own NSUndoManager.
                // WebKit can ask during teardown, after Rust ivars are gone.
                unsafe {
                    let manager = objc_getAssociatedObject(
                        ptr::from_ref::<AnyObject>(self),
                        ptr::from_ref(&UNDO_MANAGER_KEY).cast(),
                    );
                    Retained::retain(manager.cast::<NSUndoManager>().cast_mut())
                }
            })
        }

        #[unsafe(method_id(menuForEvent:))]
        fn menu_for_event(&self, _event: &NSEvent) -> Option<Retained<NSMenu>> {
            None
        }

    }
);

#[derive(Clone, Copy)]
enum BrowserHistory {
    Back,
    Forward,
    Reload,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Loading,
    Ready,
    Failed,
    Closed,
}

struct State {
    window: WindowId,
    id: BrowserId,
    phase: Cell<Phase>,
    navigation: RefCell<Option<Retained<WKNavigation>>>,
    static_html: bool,
    static_action_pending: Cell<bool>,
    return_to_source: Cell<Option<crate::BrowserPreviewKey>>,
}

impl State {
    fn notify(&self, kind: BrowserEventKind) {
        post(Queued::Event(
            self.window,
            Event::Browser(BrowserEvent { id: self.id, kind }),
        ));
    }

    fn notify_private_action(&self, notice: BrowserNotice) {
        if self.phase.get() == Phase::Ready {
            self.notify(BrowserEventKind::Notice(notice));
        }
    }

    fn failed(&self, kind: BrowserEventKind) {
        if !matches!(self.phase.get(), Phase::Closed | Phase::Failed) {
            self.phase.set(Phase::Failed);
            self.navigation.borrow_mut().take();
            self.notify(kind);
        }
    }

    fn matches_navigation(&self, event: Option<&WKNavigation>) -> bool {
        match (self.navigation.borrow().as_deref(), event) {
            (Some(current), Some(event)) => ptr::eq(current, event),
            (None, None) => true,
            _ => false,
        }
    }

    fn load_failed(&self, web: &WKWebView, nav: Option<&WKNavigation>) {
        if self.phase.get() == Phase::Loading && self.matches_navigation(nav) {
            self.failed(BrowserEventKind::Failed);
            show_location(self, web, false);
        }
    }
}

define_class!(
    // SAFETY: a retained delegate with main-thread state. Selector
    // signatures below match the WebKit protocols.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "EvNativeBrowserDelegate"]
    #[ivars = Rc<State>]
    struct Delegate;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Delegate {}

    // SAFETY: all selectors match the corresponding public WK methods.
    unsafe impl WKNavigationDelegate for Delegate {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide_navigation(
            &self,
            _view: &WKWebView,
            action: &WKNavigationAction,
            decide: &DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            guard(|| {
                let state = self.ivars();
                let allowed = if state.static_html {
                    state.phase.get() == Phase::Loading
                        && static_html_action(action)
                        && state.static_action_pending.replace(false)
                } else {
                    navigation::private_action(action)
                };
                let notice = (!state.static_html && !allowed)
                    .then(|| navigation::private_action_notice(action))
                    .flatten();
                decide.call((if allowed {
                    WKNavigationActionPolicy::Allow
                } else {
                    WKNavigationActionPolicy::Cancel
                },));
                if let Some(notice) = notice {
                    state.notify_private_action(notice);
                }
            });
        }

        #[unsafe(method(webView:decidePolicyForNavigationResponse:decisionHandler:))]
        fn decide_response(
            &self,
            _view: &WKWebView,
            response: &WKNavigationResponse,
            decide: &DynBlock<dyn Fn(WKNavigationResponsePolicy)>,
        ) {
            guard(|| {
                let state = self.ivars();
                let allowed = if state.static_html {
                    state.phase.get() == Phase::Loading && static_html_response(response)
                } else {
                    navigation::private_response(response)
                };
                decide.call((if allowed {
                    WKNavigationResponsePolicy::Allow
                } else {
                    WKNavigationResponsePolicy::Cancel
                },));
            });
        }

        #[unsafe(method(webView:didStartProvisionalNavigation:))]
        fn started(&self, view: &WKWebView, navigation: Option<&WKNavigation>) {
            guard(|| {
                let state = self.ivars();
                if state.phase.get() == Phase::Closed {
                    return;
                }
                *state.navigation.borrow_mut() = navigation.map(Message::retain);
                state.phase.set(Phase::Loading);
                show_location(state, view, true);
            });
        }

        #[unsafe(method(webView:didCommitNavigation:))]
        fn committed(&self, view: &WKWebView, navigation: Option<&WKNavigation>) {
            guard(|| {
                let state = self.ivars();
                if state.phase.get() == Phase::Loading && state.matches_navigation(navigation) {
                    show_location(state, view, true);
                }
            });
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn finished(&self, view: &WKWebView, navigation: Option<&WKNavigation>) {
            guard(|| {
                let state = self.ivars();
                if state.phase.get() != Phase::Loading || !state.matches_navigation(navigation) {
                    return;
                }
                state.phase.set(Phase::Ready);
                state.navigation.borrow_mut().take();
                state.notify(BrowserEventKind::Ready);
                show_location(state, view, false);
            });
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn provisional_failed(
            &self,
            view: &WKWebView,
            navigation: Option<&WKNavigation>,
            _error: &NSError,
        ) {
            guard(|| self.ivars().load_failed(view, navigation));
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        fn navigation_failed(
            &self,
            view: &WKWebView,
            navigation: Option<&WKNavigation>,
            _error: &NSError,
        ) {
            guard(|| self.ivars().load_failed(view, navigation));
        }

        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        fn content_terminated(&self, _view: &WKWebView) {
            guard(|| self.ivars().failed(BrowserEventKind::ContentTerminated));
        }
    }

    // SAFETY: the popup selector has the WKUIDelegate signature.
    unsafe impl WKUIDelegate for Delegate {
        #[unsafe(method_id(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        fn create_window(
            &self,
            _view: &WKWebView,
            _configuration: &WKWebViewConfiguration,
            _action: &WKNavigationAction,
            _features: &WKWindowFeatures,
        ) -> Option<Retained<WKWebView>> {
            None
        }

        #[unsafe(method(webView:requestMediaCapturePermissionForOrigin:initiatedByFrame:type:decisionHandler:))]
        fn deny_capture(
            &self,
            _view: &WKWebView,
            _origin: &WKSecurityOrigin,
            _frame: &WKFrameInfo,
            _kind: WKMediaCaptureType,
            decide: &DynBlock<dyn Fn(WKPermissionDecision)>,
        ) {
            guard(|| decide.call((WKPermissionDecision::Deny,)));
        }

        #[unsafe(method(webView:runOpenPanelWithParameters:initiatedByFrame:completionHandler:))]
        fn deny_file_picker(
            &self,
            _view: &WKWebView,
            _params: &WKOpenPanelParameters,
            _frame: &WKFrameInfo,
            complete: &DynBlock<dyn Fn(*mut NSArray<NSURL>)>,
        ) {
            guard(|| {
                complete.call((ptr::null_mut(),));
                // WebKit requires transient user activation to request the panel.
                self.ivars().notify_private_action(BrowserNotice::FilePicker);
            });
        }
    }
);

struct Tab {
    clip: Retained<NSView>,
    view: Retained<BrowserView>,
    state: Rc<State>,
    // WebKit keeps both delegate references weak.
    _delegate: Retained<Delegate>,
    placement: Option<Frames>,
}

impl Tab {
    fn new(mtm: MainThreadMarker, window: WindowId, id: BrowserId, static_html: bool) -> Self {
        let state = Rc::new(State {
            window,
            id,
            phase: Cell::new(Phase::Loading),
            navigation: RefCell::new(None),
            static_html,
            static_action_pending: Cell::new(static_html),
            return_to_source: Cell::new(None),
        });
        let delegate = Delegate::alloc(mtm).set_ivars(Rc::clone(&state));
        // SAFETY: NSObject's init initializes the allocated, main-thread delegate.
        let delegate: Retained<Delegate> = unsafe { msg_send![super(delegate), init] };
        let view = unsafe {
            // SAFETY: the configuration is fresh and remains live across
            // the designated initializer, which copies its data.
            let config = WKWebViewConfiguration::new(mtm);
            config.setWebsiteDataStore(&WKWebsiteDataStore::nonPersistentDataStore(mtm));
            config
                .preferences()
                .setJavaScriptCanOpenWindowsAutomatically(false);
            if static_html {
                config
                    .defaultWebpagePreferences()
                    .setAllowsContentJavaScript(false);
            }
            let this = BrowserView::alloc(mtm).set_ivars(Rc::clone(&state));
            let view: Retained<BrowserView> =
                msg_send![super(this), initWithFrame: NSRect::ZERO, configuration: &*config];
            let manager = NSUndoManager::new(mtm);
            objc_setAssociatedObject(
                ptr::from_ref::<AnyObject>(&view).cast_mut(),
                ptr::from_ref(&UNDO_MANAGER_KEY).cast(),
                ptr::from_ref::<AnyObject>(&manager).cast_mut(),
                OBJC_ASSOCIATION_RETAIN_NONATOMIC,
            );
            view.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            view.setUIDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            view.setAllowsLinkPreview(false);
            view
        };
        let clip = NSView::initWithFrame(NSView::alloc(mtm), NSRect::ZERO);
        clip.setClipsToBounds(true);
        clip.setHidden(true);
        clip.addSubview(&view);
        Self {
            clip,
            view,
            state,
            _delegate: delegate,
            placement: None,
        }
    }

    fn restore_canvas_focus(&self, window: &NSWindow, canvas: &EvView) {
        let focuses_browser = window
            .firstResponder()
            .and_then(|responder| responder.downcast::<NSView>().ok())
            .is_some_and(|view| view.isDescendantOf(&self.view));
        if focuses_browser {
            window.makeFirstResponder(Some(canvas));
        }
    }

    fn place(&mut self, placement: Option<Frames>, window: &NSWindow, canvas: &EvView) {
        if self.placement == placement {
            return;
        }
        self.placement = placement;
        if let Some(frames) = placement {
            self.clip.setFrame(frames.clip);
            self.view.setFrame(frames.page);
            self.clip.setHidden(false);
        } else {
            self.restore_canvas_focus(window, canvas);
            self.clip.setHidden(true);
        }
    }

    fn require_ready(&self) -> Result<(), BrowserError> {
        if self.placement.is_none()
            || !self
                .clip
                .window()
                .is_some_and(|window| window.isVisible() && !window.isMiniaturized())
        {
            return Err(BrowserError::Hidden);
        }
        if self.state.phase.get() != Phase::Ready {
            return Err(BrowserError::Loading);
        }
        Ok(())
    }
}

impl Drop for Tab {
    fn drop(&mut self) {
        self.state.phase.set(Phase::Closed);
        // SAFETY: this is the owning tab, on the main thread. Disable
        // callbacks before stopping the load and detaching the view.
        unsafe {
            self.view.setNavigationDelegate(None);
            self.view.setUIDelegate(None);
            self.view.stopLoading();
        }
        self.clip.removeFromSuperview();
    }
}

#[derive(Clone, Copy)]
pub(super) enum Source<'a> {
    Address(&'a NSURL),
    StaticHtml(&'a str),
}

pub(super) struct Tabs {
    root: Retained<BrowserRoot>,
    views: HashMap<BrowserId, Tab>,
    monitor: Option<Monitor>,
}

impl Tabs {
    pub(super) fn new(window: &NSWindow, canvas: &EvView) -> Self {
        Self {
            root: BrowserRoot::install(window, canvas),
            views: HashMap::new(),
            monitor: None,
        }
    }

    pub(super) fn open(
        &mut self,
        window: WindowId,
        id: BrowserId,
        source: Source<'_>,
    ) -> Result<(), BrowserError> {
        if self.views.contains_key(&id) {
            // opening an address again is harmless. a snapshot has content,
            // and saying it is shown when the old page stays would be false.
            return match source {
                Source::Address(_) => Ok(()),
                Source::StaticHtml(_) => Err(BrowserError::InvalidId),
            };
        }
        if self.views.len() >= crate::MAX_BROWSER_TABS {
            return Err(BrowserError::Limit);
        }
        let tab = Tab::new(
            self.root.mtm(),
            window,
            id,
            matches!(source, Source::StaticHtml(_)),
        );
        match source {
            Source::Address(url) => tab.load(url)?,
            Source::StaticHtml(html) => tab.load_static_html(html)?,
        }
        self.root.addSubview(&tab.clip);
        if self.views.is_empty() {
            self.monitor = Monitor::install(&self.root);
        }
        self.views.insert(id, tab);
        Ok(())
    }

    pub(super) fn close(&mut self, id: BrowserId, window: &NSWindow) -> Result<(), BrowserError> {
        let tab = self.views.remove(&id).ok_or(BrowserError::Missing)?;
        let root = self.root.ivars();
        tab.restore_canvas_focus(window, &root.canvas);
        root.keyboard.unlink(&root.canvas, id);
        drop(tab);
        if self.views.is_empty() {
            self.monitor.take();
        }
        Ok(())
    }

    pub(super) fn focus(
        &self,
        id: BrowserId,
        window: &NSWindow,
        direction: BrowserFocusDirection,
    ) -> Result<(), BrowserError> {
        let tab = self.views.get(&id).ok_or(BrowserError::Missing)?;
        tab.require_ready()?;
        if !window.isKeyWindow() {
            return Err(BrowserError::Hidden);
        }
        let root = self.root.ivars();
        root.keyboard
            .enter(&root.canvas, &tab.view, window, direction)
    }

    pub(super) fn command(
        &self,
        id: BrowserId,
        command: BrowserCommand,
        window: &NSWindow,
    ) -> Result<(), BrowserError> {
        let tab = self.views.get(&id).ok_or(BrowserError::Missing)?;
        if tab.state.static_html && !matches!(command, BrowserCommand::FocusChrome) {
            return Err(BrowserError::Denied);
        }
        match command {
            BrowserCommand::FocusChrome => {
                if !window.makeFirstResponder(Some(&self.root.ivars().canvas)) {
                    return Err(BrowserError::Denied);
                }
            }
            BrowserCommand::Navigate { url } => tab.navigate(&url)?,
            BrowserCommand::Back => tab.navigate_history(BrowserHistory::Back)?,
            BrowserCommand::Forward => tab.navigate_history(BrowserHistory::Forward)?,
            BrowserCommand::Reload => tab.navigate_history(BrowserHistory::Reload)?,
            BrowserCommand::Open { .. }
            | BrowserCommand::OpenStaticHtml { .. }
            | BrowserCommand::Close
            | BrowserCommand::Focus(_) => {
                unreachable!("the window handles browser lifecycle and focus");
            }
        }
        Ok(())
    }

    pub(super) fn suspend(&self) {
        let root = self.root.ivars();
        root.keyboard.suspend(&root.canvas);
    }

    pub(super) fn place(&mut self, placements: &[BrowserPlacement], window: &NSWindow) {
        if self.views.is_empty() {
            return;
        }
        let bounds = self.root.bounds().size;
        let root = self.root.ivars();
        let mut returns = false;
        for (&id, tab) in &mut self.views {
            let placement = placements.iter().find(|placement| placement.id == id);
            let frame = placement.and_then(|p| frames_in_bounds(p.rect, p.clip, bounds));
            let back = placement
                .filter(|_| tab.state.static_html && frame.is_some())
                .and_then(|p| p.return_to_source);
            tab.state.return_to_source.set(back);
            returns |= back.is_some();
            tab.place(frame, window, &root.canvas);
            if frame.is_none() {
                root.keyboard.unlink(&root.canvas, id);
            }
        }
        root.returns.set(returns);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Frames {
    clip: NSRect,
    page: NSRect,
}

fn frames_in_bounds(rect: Rect, clip: Rect, bounds: NSSize) -> Option<Frames> {
    let [x, y, width, height] = [rect.x, rect.y, rect.width, rect.height].map(f64::from);
    let [cx, cy, cw, ch] = [clip.x, clip.y, clip.width, clip.height].map(f64::from);
    if ![x, y, width, height, cx, cy, cw, ch]
        .into_iter()
        .all(f64::is_finite)
    {
        return None;
    }
    let (left, top) = (x.max(cx).max(0.0), y.max(cy).max(0.0));
    let (right, bottom) = (
        (x + width).min(cx + cw).min(bounds.width),
        (y + height).min(cy + ch).min(bounds.height),
    );
    (right > left && bottom > top).then(|| Frames {
        clip: NSRect::new(
            NSPoint::new(left, top),
            NSSize::new(right - left, bottom - top),
        ),
        // the clip is an ordinary, bottom-left AppKit view.
        page: NSRect::new(
            NSPoint::new(x - left, bottom - (y + height)),
            NSSize::new(width, height),
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placement_clips_the_page_without_reflowing_it() {
        let bounds = NSSize::new(80.0, 60.0);
        let rect = Rect {
            x: 40.0,
            y: -10.0,
            width: 60.0,
            height: 35.0,
        };
        let clip = Rect {
            x: 50.0,
            y: -5.0,
            width: 45.0,
            height: 20.0,
        };
        let frames = frames_in_bounds(rect, clip, bounds).unwrap();
        assert_eq!(
            frames.clip,
            NSRect::new(NSPoint::new(50.0, 0.0), NSSize::new(30.0, 15.0))
        );
        assert_eq!(
            frames.page,
            NSRect::new(NSPoint::new(-10.0, -10.0), NSSize::new(60.0, 35.0))
        );
        assert_eq!(
            frames_in_bounds(
                rect,
                Rect {
                    x: f32::NAN,
                    ..clip
                },
                bounds
            ),
            None
        );
        assert_eq!(
            frames_in_bounds(Rect { y: 60.0, ..rect }, clip, bounds),
            None
        );
    }
}
