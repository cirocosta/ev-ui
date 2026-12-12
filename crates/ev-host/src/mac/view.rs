//! `EvView`: the layer-hosting `NSView` that receives a window's input.
//!
//! Contract: the view turns `AppKit` callbacks into [`Event`]s and posts
//! them; it never calls the handler directly and keeps all state in
//! `WindowShared`. Positions are logical pixels from the top-left: the
//! view is flipped, so `AppKit` converts for us. Keys and text go through
//! `input`. Every method body runs inside `guard`, so a panic aborts
//! instead of unwinding into `AppKit`.

use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{
    AllocAnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
};
use objc2_app_kit::{
    NSAppearanceCustomization, NSDragOperation, NSDraggingDestination, NSDraggingInfo, NSEvent,
    NSEventPhase, NSPasteboardTypeFileURL, NSTextInputClient, NSTrackingArea,
    NSTrackingAreaOptions, NSView, NSViewLayerContentsPlacement, NSViewLayerContentsRedrawPolicy,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSAttributedStringKey, NSObjectProtocol, NSPoint, NSRange,
    NSRangePointer, NSRect, NSSize, NSString, NSUInteger,
};
use objc2_quartz_core::CATransaction;

use super::guard::{guard, guard_or};
use super::host::appearance_of;
use super::pointer::{dropped_paths, other_button, scroll_phase, to_f32};
use super::window::WindowShared;
use super::{cursor, input};
use crate::{Button, Event, Magnify, Pointer, PointerKind, Scroll, ScrollUnit};

define_class!(
    // SAFETY: NSView's subclassing requirements are met: the overrides below
    // call super where AppKit requires it, and the class has no Drop.
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = Rc<WindowShared>]
    #[name = "EvHostView"]
    pub(super) struct EvView;

    impl EvView {
        // ev explicitly starts window drags only from unclaimed titlebar space.
        #[unsafe(method(mouseDownCanMoveWindow))]
        fn mouse_down_can_move_window(&self) -> bool {
            guard(|| false)
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            guard(|| true)
        }

        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            guard(|| {
                // SAFETY: preserves the inherited focus behavior.
                let focused: bool = unsafe { msg_send![super(self), becomeFirstResponder] };
                if focused {
                    super::browser::canvas_focused(self);
                }
                focused
            })
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            guard(|| true)
        }

        // the view is one group named for the window. AppKit supplies its
        // frame (so a scripted click can find the content rectangle); a
        // screen reader or System Events then gets a stable answer to the
        // standard queries instead of a bare view. Its children are the
        // application's snapshot, when it gave one (see the module docs
        // of `mac`).
        #[unsafe(method(isAccessibilityElement))]
        fn is_accessibility_element(&self) -> bool {
            guard(|| true)
        }

        #[unsafe(method_id(accessibilityRole))]
        fn accessibility_role(&self) -> Option<Retained<NSString>> {
            // the value of NSAccessibilityGroupRole.
            guard(|| Some(NSString::from_str("AXGroup")))
        }

        #[unsafe(method_id(accessibilityLabel))]
        fn accessibility_label(&self) -> Option<Retained<NSString>> {
            guard(|| self.window().map(|window| window.title()))
        }

        // the application's snapshot of the active page, when it gave one
        // (see `semantics`): built when it arrived, not here
        #[unsafe(method_id(accessibilityChildren))]
        fn accessibility_children(&self) -> Option<Retained<NSArray<AnyObject>>> {
            guard(|| self.ivars().elements.borrow().as_ref().map(|e| e.top.clone()))
        }

        // top-left origin, so view coordinates are the handler's.
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            guard(|| true)
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            guard(|| {
                // SAFETY: forwards to NSView's own implementation, same arguments.
                let _: () = unsafe { msg_send![super(self), setFrameSize: size] };
                self.sync_layer();
            });
        }

        #[unsafe(method(viewDidChangeBackingProperties))]
        fn did_change_backing(&self) {
            guard(|| {
                // SAFETY: forwards to NSView's own implementation.
                let _: () = unsafe { msg_send![super(self), viewDidChangeBackingProperties] };
                self.ivars().screen_changed(self.window().as_deref());
                self.sync_layer();
            });
        }

        #[unsafe(method(viewDidHide))]
        fn did_hide(&self) {
            guard(|| {
                // SAFETY: forwards to NSView's own implementation.
                let _: () = unsafe { msg_send![super(self), viewDidHide] };
                self.ivars().release_deferred_frame();
            });
        }

        #[unsafe(method(viewDidMoveToWindow))]
        fn did_move_to_window(&self) {
            guard(|| {
                // SAFETY: forwards to NSView's own implementation.
                let _: () = unsafe { msg_send![super(self), viewDidMoveToWindow] };
                if !self.display_link_can_tick() {
                    self.ivars().release_deferred_frame();
                }
            });
        }

        // use the display clock while AppKit tracks the edge.
        #[unsafe(method(viewWillStartLiveResize))]
        fn will_start_live_resize(&self) {
            guard(|| {
                // SAFETY: forwards to NSView's own implementation.
                let _: () = unsafe { msg_send![super(self), viewWillStartLiveResize] };
                self.ivars().set_live_resize(true);
            });
        }

        #[unsafe(method(viewDidEndLiveResize))]
        fn did_end_live_resize(&self) {
            guard(|| {
                // SAFETY: forwards to NSView's own implementation.
                let _: () = unsafe { msg_send![super(self), viewDidEndLiveResize] };
                let shared = self.ivars();
                shared.set_live_resize(false);
                // give the settled size a frame if one is not already owed.
                shared.request_frame(|| false);
                if !shared.is_visible() || !self.display_link_can_tick() {
                    shared.release_deferred_frame();
                }
            });
        }

        #[unsafe(method(viewDidChangeEffectiveAppearance))]
        fn did_change_appearance(&self) {
            guard(|| {
                let appearance = appearance_of(&self.effectiveAppearance());
                self.ivars().post(Event::Appearance(appearance));
            });
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            guard(|| {
                let shape = cursor::ns_cursor(self.ivars().cursor.get());
                self.addCursorRect_cursor(self.bounds(), &shape);
            });
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            guard(|| self.button(event, PointerKind::Down, Some(Button::Left)));
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            guard(|| self.button(event, PointerKind::Up, Some(Button::Left)));
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            guard(|| self.button(event, PointerKind::Down, Some(Button::Right)));
        }

        #[unsafe(method(rightMouseUp:))]
        fn right_mouse_up(&self, event: &NSEvent) {
            guard(|| self.button(event, PointerKind::Up, Some(Button::Right)));
        }

        #[unsafe(method(otherMouseDown:))]
        fn other_mouse_down(&self, event: &NSEvent) {
            guard(|| self.button(event, PointerKind::Down, Some(other_button(event))));
        }

        #[unsafe(method(otherMouseUp:))]
        fn other_mouse_up(&self, event: &NSEvent) {
            guard(|| self.button(event, PointerKind::Up, Some(other_button(event))));
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            guard(|| self.pointer(event, PointerKind::Moved, None, 0));
        }

        // a drag is a move with the button held.
        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            guard(|| self.pointer(event, PointerKind::Moved, Some(Button::Left), 0));
        }

        #[unsafe(method(rightMouseDragged:))]
        fn right_mouse_dragged(&self, event: &NSEvent) {
            guard(|| self.pointer(event, PointerKind::Moved, Some(Button::Right), 0));
        }

        #[unsafe(method(otherMouseDragged:))]
        fn other_mouse_dragged(&self, event: &NSEvent) {
            guard(|| self.pointer(event, PointerKind::Moved, Some(other_button(event)), 0));
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, event: &NSEvent) {
            guard(|| {
                let shared = self.ivars();
                if shared.cursor.get() == crate::Cursor::Hidden {
                    cursor::apply(crate::Cursor::Hidden, &shared.cursor_hidden);
                }
                self.pointer(event, PointerKind::Entered, None, 0);
            });
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, event: &NSEvent) {
            guard(|| {
                cursor::release(&self.ivars().cursor_hidden);
                self.pointer(event, PointerKind::Left, None, 0);
            });
        }

        // every delta is delivered; nothing is coalesced here.
        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            guard(|| {
                let precise = event.hasPreciseScrollingDeltas();
                let scroll = Scroll {
                    delta: (to_f32(event.scrollingDeltaX()), to_f32(event.scrollingDeltaY())),
                    unit: if precise { ScrollUnit::Pixels } else { ScrollUnit::Lines },
                    phase: scroll_phase(event.phase(), event.momentumPhase()),
                    position: self.position(event),
                    modifiers: input::modifiers(event.modifierFlags()),
                    inverted: event.isDirectionInvertedFromDevice(),
                    time: input::stamp(event),
                };
                self.ivars().post(Event::Scroll(scroll));
            });
        }

        #[unsafe(method(magnifyWithEvent:))]
        fn magnify_with_event(&self, event: &NSEvent) {
            guard(|| {
                let magnify = Magnify {
                    amount: to_f32(event.magnification()),
                    phase: scroll_phase(event.phase(), NSEventPhase::empty()),
                    position: self.position(event),
                    modifiers: input::modifiers(event.modifierFlags()),
                    time: input::stamp(event),
                };
                self.ivars().post(Event::Magnify(magnify));
            });
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            guard(|| input::key_down(self, event));
        }

        #[unsafe(method(keyUp:))]
        fn key_up(&self, event: &NSEvent) {
            guard(|| input::key_up(self.ivars(), event));
        }

        #[unsafe(method(flagsChanged:))]
        fn flags_changed(&self, event: &NSEvent) {
            guard(|| input::flags_changed(self.ivars(), event));
        }

        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            guard(|| {
                if super::browser::focused_from_canvas(self) {
                    return false;
                }
                input::key_equivalent(self, event)
            })
        }
    }

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for EvView {}

    // SAFETY: the signatures match the NSTextInputClient ones.
    unsafe impl NSTextInputClient for EvView {
        #[unsafe(method(insertText:replacementRange:))]
        fn insert_text(&self, string: &objc2::runtime::AnyObject, range: NSRange) {
            guard(|| input::text_edit(self, input::string_of(string), None, range));
        }

        #[unsafe(method(doCommandBySelector:))]
        fn do_command_by_selector(&self, _selector: objc2::runtime::Sel) {
            // not consumed: the key then arrives as a `Key` event. Handling
            // it here keeps AppKit from beeping.
            guard(|| input::command_issued(self.ivars()));
        }

        #[unsafe(method(setMarkedText:selectedRange:replacementRange:))]
        fn set_marked_text(
            &self,
            string: &objc2::runtime::AnyObject,
            selected: NSRange,
            replacement: NSRange,
        ) {
            guard(|| {
                input::text_edit(self, input::string_of(string), Some(selected), replacement);
            });
        }

        #[unsafe(method(unmarkText))]
        fn unmark_text(&self) {
            guard(|| input::unmark_text(self.ivars()));
        }

        #[unsafe(method(selectedRange))]
        fn selected_range(&self) -> NSRange {
            guard(|| input::selected_range(self.ivars()))
        }

        #[unsafe(method(markedRange))]
        fn marked_range(&self) -> NSRange {
            guard(|| input::marked_range(self.ivars()))
        }

        #[unsafe(method(hasMarkedText))]
        fn has_marked_text(&self) -> bool {
            guard(|| self.ivars().marked.borrow().is_some())
        }

        #[unsafe(method_id(attributedSubstringForProposedRange:actualRange:))]
        fn attributed_substring(
            &self,
            range: NSRange,
            actual: NSRangePointer,
        ) -> Option<Retained<NSAttributedString>> {
            guard(|| input::substring(self.ivars(), range, actual))
        }

        #[unsafe(method_id(validAttributesForMarkedText))]
        fn valid_attributes(&self) -> Retained<NSArray<NSAttributedStringKey>> {
            guard(NSArray::new)
        }

        #[unsafe(method(firstRectForCharacterRange:actualRange:))]
        fn first_rect(&self, range: NSRange, actual: NSRangePointer) -> NSRect {
            guard(|| input::caret_rect(self, range, actual))
        }

        #[unsafe(method(characterIndexForPoint:))]
        fn character_index(&self, _point: NSPoint) -> NSUInteger {
            // the host does not lay out text; no index answers "not found".
            guard(|| objc2_foundation::NSNotFound.cast_unsigned())
        }
    }

    // SAFETY: the signatures match the NSDraggingDestination ones.
    unsafe impl NSDraggingDestination for EvView {
        #[unsafe(method(draggingEntered:))]
        fn dragging_entered(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            guard_or(|| NSDragOperation::None, || {
                let has_files = !dropped_paths(&sender.draggingPasteboard()).is_empty();
                self.ivars().drag_has_files.set(has_files);
                self.hover(sender, has_files)
            })
        }

        #[unsafe(method(draggingUpdated:))]
        fn dragging_updated(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            guard_or(
                || NSDragOperation::None,
                || self.hover(sender, self.ivars().drag_has_files.get()),
            )
        }

        #[unsafe(method(draggingExited:))]
        fn dragging_exited(&self, _sender: Option<&ProtocolObject<dyn NSDraggingInfo>>) {
            guard(|| {
                if self.ivars().drag_has_files.replace(false) {
                    self.ivars().post(Event::FilesLeft);
                }
            });
        }

        #[unsafe(method(performDragOperation:))]
        fn perform_drag(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
            guard(|| {
                self.ivars().drag_has_files.set(false);
                let paths = dropped_paths(&sender.draggingPasteboard());
                let accepted = !paths.is_empty();
                if accepted {
                    let position = self.window_point(sender.draggingLocation());
                    self.ivars().post(Event::FilesDropped { position, paths });
                }
                accepted
            })
        }
    }
);

impl EvView {
    pub(super) fn new(
        mtm: MainThreadMarker,
        shared: Rc<WindowShared>,
        frame: NSRect,
    ) -> Retained<Self> {
        let layer = shared.layer.clone();
        let this = Self::alloc(mtm).set_ivars(shared);
        // SAFETY: NSView's designated initializer has this signature.
        let view: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        // layer-hosting: the layer goes in first, then wantsLayer, so that
        // AppKit keeps ours and never swaps in a backing layer.
        view.setLayer(Some(&layer));
        view.setWantsLayer(true);
        view.setLayerContentsRedrawPolicy(NSViewLayerContentsRedrawPolicy::DuringViewResize);
        view.setLayerContentsPlacement(NSViewLayerContentsPlacement::TopLeft);
        let options = NSTrackingAreaOptions::InVisibleRect
            | NSTrackingAreaOptions::ActiveAlways
            | NSTrackingAreaOptions::MouseMoved
            | NSTrackingAreaOptions::MouseEnteredAndExited;
        // SAFETY: the owner is the view itself, which implements the
        // mouse methods the area sends, and outlives the area.
        let area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                NSRect::ZERO,
                options,
                Some(&view),
                None,
            )
        };
        view.addTrackingArea(&area);
        // SAFETY: NSPasteboardTypeFileURL is a constant that AppKit defines.
        let file_url = unsafe { NSPasteboardTypeFileURL };
        view.registerForDraggedTypes(&NSArray::from_slice(&[file_url]));
        view
    }

    /// Makes the layer match the view: frame, scale and drawable size, then
    /// tells the handler. External size changes wait for the display clock
    /// when it can tick.
    pub(super) fn sync_layer(&self) {
        self.keep_traffic_lights();
        let shared = self.ivars();
        // before the view joins a window its scale is a guess; the sync
        // that follows the attach reports the real one.
        let Some(window) = self.window() else {
            shared.release_deferred_frame();
            return;
        };
        let displayed = self.display_link_can_tick();
        let bounds = self.bounds();
        let scale = window.backingScaleFactor();
        // implicit animations would make the layer trail the window edge.
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        shared.layer.setFrame(bounds);
        shared.layer.setContentsScale(scale);
        shared.layer.setDrawableSize(NSSize::new(
            (bounds.size.width * scale).round(),
            (bounds.size.height * scale).round(),
        ));
        CATransaction::commit();
        let size = (to_f32(bounds.size.width), to_f32(bounds.size.height));
        let reported = (size, to_f32(scale));
        if shared.reported.replace(reported) != reported {
            shared.clock.reset_pacing();
            // Arm the clock before reporting the size: the handler may ask
            // for a frame while processing the event.
            let deferred = !shared.programmatic.get() && shared.defer_resize_frame(displayed);
            shared.post(Event::Resized {
                size,
                scale: reported.1,
            });
            // an unavailable clock needs a transaction. The program's own
            // set_size uses the frame requested by its Resized event instead.
            if !deferred && !shared.programmatic.get() {
                shared.post_resize_frame();
            }
        }
        // display availability can change without changing the size or scale.
        if !displayed {
            shared.release_deferred_frame();
        }
    }

    pub(super) fn display_link_can_tick(&self) -> bool {
        !self.isHiddenOrHasHiddenAncestor()
            && self
                .window()
                .is_some_and(|window| window.isVisible() && window.screen().is_some())
    }

    /// The system lays the title bar's buttons out again when the window
    /// changes size: put them back where the program placed them.
    fn keep_traffic_lights(&self) {
        if let (Some(at), Some(window)) = (self.ivars().traffic_lights.get(), self.window()) {
            super::window::place_traffic_lights(&window, at);
        }
    }

    fn window_point(&self, point: NSPoint) -> (f32, f32) {
        let local = self.convertPoint_fromView(point, None);
        (to_f32(local.x), to_f32(local.y))
    }

    fn position(&self, event: &NSEvent) -> (f32, f32) {
        self.window_point(event.locationInWindow())
    }

    fn pointer(&self, event: &NSEvent, kind: PointerKind, button: Option<Button>, clicks: u8) {
        let pointer = Pointer {
            kind,
            position: self.position(event),
            button,
            clicks,
            modifiers: input::modifiers(event.modifierFlags()),
            time: input::stamp(event),
        };
        self.ivars().post(Event::Pointer(pointer));
    }

    fn button(&self, event: &NSEvent, kind: PointerKind, button: Option<Button>) {
        if kind == PointerKind::Down {
            super::browser::restore_canvas(self);
        }
        let clicks = u8::try_from(event.clickCount().max(0)).unwrap_or(u8::MAX);
        self.pointer(event, kind, button, clicks);
    }

    fn hover(
        &self,
        sender: &ProtocolObject<dyn NSDraggingInfo>,
        has_files: bool,
    ) -> NSDragOperation {
        if !has_files {
            return NSDragOperation::None;
        }
        let position = self.window_point(sender.draggingLocation());
        self.ivars().post(Event::FilesHover { position });
        NSDragOperation::Copy
    }
}
