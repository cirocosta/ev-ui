//! Native focus and shortcuts only for windows with browser views.

use std::cell::{Cell, RefCell};
use std::ptr::{self, NonNull};

use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{DefinedClass, MainThreadOnly, Message, sel};
use objc2_app_kit::{
    NSApplication, NSEvent, NSEventMask, NSEventModifierFlags, NSEventType, NSSelectionDirection,
    NSView, NSWindow,
};
use objc2_foundation::NSObjectProtocol;

use super::super::app::{Queued, post};
use super::super::guard::guard;
use super::super::view::EvView;
use super::{BrowserRoot, BrowserView};
use crate::{
    BrowserError, BrowserEvent, BrowserEventKind, BrowserFocusDirection, BrowserId,
    BrowserShortcut, Event, Key,
};

/// The outer native key loop joins the canvas and the page currently
/// receiving keyboard input. `WebKit` still owns focus within the page.
#[derive(Default)]
pub(super) struct Keyboard {
    linked: RefCell<Option<Retained<BrowserView>>>,
    origin: Cell<Option<BrowserId>>,
}

impl Keyboard {
    fn link(&self, canvas: &EvView, browser: &BrowserView) {
        if self
            .linked
            .borrow()
            .as_deref()
            .is_some_and(|linked| ptr::eq(linked, browser))
        {
            return;
        }
        self.clear(canvas);
        // SAFETY: the root keeps the canvas and linked browser alive.
        unsafe {
            canvas.setNextKeyView(Some(browser));
            browser.setNextKeyView(Some(canvas));
        }
        *self.linked.borrow_mut() = Some(browser.retain());
    }

    fn clear(&self, canvas: &EvView) {
        self.origin.set(None);
        let Some(browser) = self.linked.borrow_mut().take() else {
            return;
        };
        let browser_view: &NSView = &browser;
        let canvas_view: &NSView = canvas;
        // SAFETY: both linked endpoints remain retained while removing
        // the two external links that we own.
        unsafe {
            if canvas
                .nextKeyView()
                .as_deref()
                .is_some_and(|next| ptr::eq(next, browser_view))
            {
                canvas.setNextKeyView(None);
            }
            if browser
                .nextKeyView()
                .as_deref()
                .is_some_and(|next| ptr::eq(next, canvas_view))
            {
                browser.setNextKeyView(None);
            }
        }
    }

    pub(super) fn unlink(&self, canvas: &EvView, id: BrowserId) {
        let linked = self
            .linked
            .borrow()
            .as_deref()
            .is_some_and(|browser| browser.ivars().id == id);
        if linked {
            self.clear(canvas);
        }
    }

    pub(super) fn suspend(&self, canvas: &EvView) {
        self.clear(canvas);
        restore_canvas(canvas);
    }

    fn tabbing(&self, canvas: &EvView, browser: &BrowserView) {
        self.link(canvas, browser);
        self.origin.set(Some(browser.ivars().id));
    }

    pub(super) fn enter(
        &self,
        canvas: &EvView,
        browser: &BrowserView,
        window: &NSWindow,
        direction: BrowserFocusDirection,
    ) -> Result<(), BrowserError> {
        self.link(canvas, browser);
        match direction {
            BrowserFocusDirection::Forward => window.selectKeyViewFollowingView(canvas),
            BrowserFocusDirection::Backward => window.selectKeyViewPrecedingView(canvas),
        }
        if !focused_browser(window).is_some_and(|focused| ptr::eq(&raw const *focused, browser)) {
            self.clear(canvas);
            return Err(BrowserError::Denied);
        }
        self.origin.set(Some(browser.ivars().id));
        Ok(())
    }
}

pub(super) struct Monitor(Retained<AnyObject>);

impl Monitor {
    pub(super) fn install(root: &BrowserRoot) -> Option<Self> {
        let root = root.retain();
        let handle = RcBlock::new(move |event: NonNull<NSEvent>| {
            guard(|| {
                // SAFETY: AppKit lends the event for this synchronous call.
                let current = unsafe { event.as_ref() };
                let Some(window) = root.window() else {
                    return event.as_ptr();
                };
                if current.windowNumber() != window.windowNumber() {
                    return event.as_ptr();
                }
                if current.r#type() == NSEventType::LeftMouseDown {
                    let host = root.ivars();
                    // a native Tab reply can outlive a click into another pane.
                    host.keyboard.clear(&host.canvas);
                    let pos = current.locationInWindow();
                    // SAFETY: the root and its live AppKit hierarchy are
                    // owned on this main thread for the monitor callback.
                    let point = unsafe { root.superview() }
                        .map_or(pos, |view| view.convertPoint_fromView(pos, None));
                    if let Some(browser) = root.hitTest(point).and_then(browser_ancestor) {
                        send(&browser, BrowserEventKind::Focused);
                    }
                    return event.as_ptr();
                }
                // Only Tab traversal, Command/Control shortcuts and a bound
                // return to the source need the native responder.
                if !root.ivars().returns.get()
                    && current.keyCode() != crate::code::TAB
                    && !current
                        .modifierFlags()
                        .intersects(NSEventModifierFlags::Command | NSEventModifierFlags::Control)
                {
                    return event.as_ptr();
                }
                if !window.isKeyWindow() {
                    return event.as_ptr();
                }
                let Some(responder) = window
                    .firstResponder()
                    .and_then(|r| r.downcast::<NSView>().ok())
                else {
                    return event.as_ptr();
                };
                let Some(browser) = browser_ancestor(responder.clone()) else {
                    return event.as_ptr();
                };
                let Some(shortcut) = shortcut(current, browser.ivars().return_to_source.get())
                else {
                    return event.as_ptr();
                };
                if browser.isHiddenOrHasHiddenAncestor() {
                    return ptr::null_mut();
                }
                match shortcut {
                    Shortcut::ReturnToSource(key) => {
                        if !current.isARepeat() {
                            send(&browser, BrowserEventKind::ReturnToSource(key));
                        }
                    }
                    Shortcut::Tab => {
                        let host = root.ivars();
                        host.keyboard.tabbing(&host.canvas, &browser);
                        return event.as_ptr();
                    }
                    Shortcut::Toolbar(key) => send(&browser, BrowserEventKind::Shortcut(key)),
                    Shortcut::Edit(action) => {
                        if !responder.respondsToSelector(action) {
                            return event.as_ptr();
                        }
                        // SAFETY: the verified web responder implements this standard edit action.
                        let handled = unsafe {
                            NSApplication::sharedApplication(root.mtm()).sendAction_to_from(
                                action,
                                Some(&responder),
                                None,
                            )
                        };
                        if !handled {
                            return event.as_ptr();
                        }
                    }
                    action @ (Shortcut::Undo | Shortcut::Redo) => {
                        let Some(manager) = browser.undoManager() else {
                            return event.as_ptr();
                        };
                        match action {
                            Shortcut::Undo if manager.canUndo() => manager.undo(),
                            Shortcut::Redo if manager.canRedo() => manager.redo(),
                            _ => return event.as_ptr(),
                        }
                    }
                }
                ptr::null_mut()
            })
        });
        // SAFETY: the block returns only the borrowed event or null to
        // consume a recognized browser shortcut.
        unsafe {
            NSEvent::addLocalMonitorForEventsMatchingMask_handler(
                NSEventMask::LeftMouseDown | NSEventMask::KeyDown,
                &handle,
            )
        }
        .map(Self)
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        // SAFETY: this is the retained token from installing the monitor.
        unsafe { NSEvent::removeMonitor(&self.0) };
    }
}

fn browser_ancestor(mut view: Retained<NSView>) -> Option<Retained<BrowserView>> {
    loop {
        match view.downcast::<BrowserView>() {
            Ok(browser) => return Some(browser),
            // SAFETY: the live view hierarchy is traversed on the main
            // thread, and the returned parent is retained.
            Err(parent) => view = unsafe { parent.superview() }?,
        }
    }
}

fn focused_browser(window: &NSWindow) -> Option<Retained<BrowserView>> {
    browser_ancestor(window.firstResponder()?.downcast::<NSView>().ok()?)
}

pub(in crate::mac) fn focused_from_canvas(canvas: &EvView) -> bool {
    canvas
        .window()
        .as_deref()
        .and_then(focused_browser)
        .is_some()
}

pub(in crate::mac) fn restore_canvas(canvas: &EvView) {
    if let Some(window) = canvas.window()
        && focused_browser(&window).is_some()
    {
        window.makeFirstResponder(Some(canvas));
    }
}

pub(in crate::mac) fn canvas_focused(canvas: &EvView) {
    // SAFETY: the view's live parent is retained on the same thread.
    let Some(root) =
        unsafe { canvas.superview() }.and_then(|parent| parent.downcast::<BrowserRoot>().ok())
    else {
        return;
    };
    let keyboard = &root.ivars().keyboard;
    let origin = keyboard.origin.get();
    let window = canvas.window();
    let selection = window
        .as_ref()
        .map(|window| window.keyViewSelectionDirection());
    keyboard.clear(canvas);
    let Some((id, window)) = origin.zip(window) else {
        return;
    };
    if !window.isKeyWindow() || !window.isVisible() || window.isMiniaturized() {
        return;
    }
    let direction = match selection {
        Some(NSSelectionDirection::SelectingNext) => BrowserFocusDirection::Forward,
        Some(NSSelectionDirection::SelectingPrevious) => BrowserFocusDirection::Backward,
        _ => return,
    };
    canvas.ivars().post(Event::Browser(BrowserEvent {
        id,
        kind: BrowserEventKind::FocusReturned(direction),
    }));
}

enum Shortcut {
    Tab,
    ReturnToSource(crate::BrowserPreviewKey),
    Toolbar(BrowserShortcut),
    Edit(Sel),
    Undo,
    Redo,
}

fn matches_preview(binding: crate::BrowserPreviewKey, event: &NSEvent) -> bool {
    use super::super::input::{key_of, modifiers};
    let actual = modifiers(event.modifierFlags());
    let exact = actual == binding.modifiers;
    let shifted_symbol =
        !binding.modifiers.shift() && actual == (binding.modifiers | crate::Modifiers::SHIFT);
    if !exact && !shifted_symbol {
        return false;
    }
    let key = key_of(event);
    let lowercase = |c: char| {
        let mut lowered = c.to_lowercase();
        match (lowered.next(), lowered.next()) {
            (Some(one), None) => one,
            _ => c,
        }
    };
    match (binding.key, key) {
        (Key::Char { typed: target, .. }, Key::Char { typed, .. }) => {
            let typed = lowercase(typed);
            (exact && (typed == target || binding.physical == Some(event.keyCode())))
                || (shifted_symbol && !typed.is_alphabetic() && typed == target)
        }
        (target, key) => exact && target == key,
    }
}

fn shortcut(event: &NSEvent, preview: Option<crate::BrowserPreviewKey>) -> Option<Shortcut> {
    if let Some(key) = preview.filter(|key| matches_preview(*key, event)) {
        return Some(Shortcut::ReturnToSource(key));
    }

    let navigation = NSEventModifierFlags::Command
        | NSEventModifierFlags::Control
        | NSEventModifierFlags::Option
        | NSEventModifierFlags::Shift;
    let modifiers = event.modifierFlags() & navigation;
    if (modifiers.is_empty() || modifiers == NSEventModifierFlags::Shift)
        && super::super::input::key_from_code(event.keyCode()) == Some(Key::Tab)
    {
        return Some(Shortcut::Tab);
    }
    let command = NSEventModifierFlags::Command;
    let shifted = modifiers == (command | NSEventModifierFlags::Shift);
    if modifiers != command && !shifted {
        return None;
    }
    let key = event.charactersIgnoringModifiers()?.to_string();
    if shifted {
        return matches!(key.as_str(), "z" | "Z").then_some(Shortcut::Redo);
    }
    Some(match key.as_str() {
        "l" | "L" => Shortcut::Toolbar(BrowserShortcut::Address),
        "[" => Shortcut::Toolbar(BrowserShortcut::Back),
        "]" => Shortcut::Toolbar(BrowserShortcut::Forward),
        "r" | "R" => Shortcut::Toolbar(BrowserShortcut::Reload),
        "a" | "A" => Shortcut::Edit(sel!(selectAll:)),
        "c" | "C" => Shortcut::Edit(sel!(copy:)),
        "v" | "V" => Shortcut::Edit(sel!(paste:)),
        "x" | "X" => Shortcut::Edit(sel!(cut:)),
        "z" | "Z" => Shortcut::Undo,
        _ => return None,
    })
}

fn send(view: &BrowserView, kind: BrowserEventKind) {
    let state = view.ivars();
    let (window, id) = (state.window, state.id);
    // queue after AppKit has made the clicked page its native responder.
    DispatchQueue::main().exec_async(move || {
        post(Queued::Event(
            window,
            Event::Browser(BrowserEvent { id, kind }),
        ));
    });
}
