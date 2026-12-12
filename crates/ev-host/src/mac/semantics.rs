//! The screen reader's elements of a window: one `NSAccessibilityElement`
//! per node of the application's [`Semantics`] snapshot, under the content
//! view (see `Window::set_semantics`).
//!
//! Elements are built when a snapshot arrives and kept until the next; a
//! frame never touches them. Each knows its node's key, and what a reader
//! asks of it (`AXPress`, focus, a named custom action) is posted to the
//! handler as [`Event::Semantic`], so the application applies it through
//! its own operations. A node keeps its rectangle in the view's space and
//! answers its screen frame when asked, so it follows the window as it
//! moves; the view is flipped, which `NSAccessibilityElement`'s own parent
//! space frame does not account for.

use std::rc::{Rc, Weak};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2::{
    AllocAnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
};
use objc2_app_kit::{
    NSAccessibilityAnnouncementKey, NSAccessibilityAnnouncementRequestedNotification,
    NSAccessibilityCustomAction, NSAccessibilityElement, NSAccessibilityLayoutChangedNotification,
    NSAccessibilityPostNotification, NSAccessibilityPostNotificationWithUserInfo, NSView,
};
use objc2_foundation::{NSArray, NSDictionary, NSPoint, NSRect, NSSize, NSString};

use super::guard::{guard, guard_or};
use super::window::WindowShared;
use crate::{Event, SemanticAction, SemanticNode, SemanticRole, Semantics};

/// What an element knows of its node.
pub(super) struct Node {
    shared: Weak<WindowShared>,
    key: u64,
    focused: bool,
    enabled: bool,
    /// The content view, and the node's rectangle in its space.
    view: objc2::rc::Weak<NSView>,
    rect: NSRect,
}

impl Node {
    /// The node's rectangle on the screen, where the view is now.
    fn screen_frame(&self) -> NSRect {
        let Some(view) = self.view.load() else {
            return NSRect::ZERO;
        };
        let Some(window) = view.window() else {
            return NSRect::ZERO;
        };
        window.convertRectToScreen(view.convertRect_toView(self.rect, None))
    }

    fn ask(&self, action: SemanticAction) -> bool {
        let Some(shared) = self.shared.upgrade() else {
            return false;
        };
        shared.post(Event::Semantic {
            key: self.key,
            action,
        });
        true
    }
}

define_class!(
    // SAFETY: NSAccessibilityElement's subclassing requirements are met:
    // the overrides below take and return what AppKit declares, and the
    // class has no Drop.
    #[unsafe(super = NSAccessibilityElement)]
    #[thread_kind = MainThreadOnly]
    #[ivars = Node]
    #[name = "EvAccessibilityNode"]
    pub(super) struct AxNode;

    impl AxNode {
        #[unsafe(method(isAccessibilityElement))]
        fn is_accessibility_element(&self) -> bool {
            guard(|| true)
        }

        #[unsafe(method(accessibilityPerformPress))]
        fn perform_press(&self) -> bool {
            guard(|| self.ivars().enabled && self.ivars().ask(SemanticAction::Press))
        }

        #[unsafe(method(accessibilityFrame))]
        fn frame(&self) -> NSRect {
            guard_or(|| NSRect::ZERO, || self.ivars().screen_frame())
        }

        #[unsafe(method(isAccessibilityFocused))]
        fn is_focused(&self) -> bool {
            guard(|| self.ivars().focused)
        }

        #[unsafe(method(setAccessibilityFocused:))]
        fn set_focused(&self, focused: bool) {
            guard(|| {
                if focused {
                    self.ivars().ask(SemanticAction::Focus);
                }
            });
        }
    }
);

/// The role string `AppKit` names for `role`.
fn role_name(role: SemanticRole) -> &'static str {
    match role {
        SemanticRole::TextArea => "AXTextArea",
        SemanticRole::List => "AXList",
        // an attachment is pressed to edit it, and offers its other
        // actions by name
        SemanticRole::Item | SemanticRole::Button => "AXButton",
    }
}

/// The name a reader hears for a custom action.
fn action_name(action: SemanticAction) -> &'static str {
    match action {
        SemanticAction::Press => "Press",
        SemanticAction::Focus => "Focus",
        SemanticAction::Edit => "Edit",
        SemanticAction::Remove => "Remove",
        SemanticAction::KeepAsText => "Keep as text",
    }
}

/// Builds the elements of `semantics` for `view`; the top-level ones are
/// returned, in order, with their children set under them.
fn build(
    view: &NSView,
    shared: &Rc<WindowShared>,
    semantics: &Semantics,
) -> Retained<NSArray<AnyObject>> {
    let mtm = MainThreadMarker::from(view);
    let view_ref = objc2::rc::Weak::from(view);
    let mut made: Vec<Retained<AxNode>> = Vec::with_capacity(semantics.nodes.len());
    let mut children: Vec<Vec<Retained<AnyObject>>> = vec![Vec::new(); semantics.nodes.len()];
    let mut top: Vec<Retained<AnyObject>> = Vec::new();
    for node in &semantics.nodes {
        let element = element(mtm, shared, &view_ref, node);
        let any: Retained<AnyObject> =
            Retained::into_super(Retained::into_super(element.clone())).into();
        if let Some(parent) = node.parent.filter(|&p| p < made.len()) {
            // SAFETY: the parent is a live accessibility element.
            let _: () = unsafe { msg_send![&*element, setAccessibilityParent: &*made[parent]] };
            children[parent].push(any);
        } else {
            // SAFETY: the parent is the live content view.
            let _: () = unsafe { msg_send![&*element, setAccessibilityParent: view] };
            top.push(any);
        }
        made.push(element);
    }
    for (element, children) in made.iter().zip(children) {
        if !children.is_empty() {
            let array = NSArray::from_retained_slice(&children);
            // SAFETY: an array of accessibility elements.
            let _: () = unsafe { msg_send![&**element, setAccessibilityChildren: &*array] };
        }
    }
    NSArray::from_retained_slice(&top)
}

/// One node's element: its role, words, frame and named actions.
fn element(
    mtm: MainThreadMarker,
    shared: &Rc<WindowShared>,
    view: &objc2::rc::Weak<NSView>,
    node: &SemanticNode,
) -> Retained<AxNode> {
    let rect = NSRect::new(
        NSPoint::new(f64::from(node.rect.x), f64::from(node.rect.y)),
        NSSize::new(f64::from(node.rect.width), f64::from(node.rect.height)),
    );
    let this = AxNode::alloc(mtm).set_ivars(Node {
        shared: Rc::downgrade(shared),
        key: node.key,
        focused: node.focused,
        enabled: node.enabled,
        view: view.clone(),
        rect,
    });
    // SAFETY: NSAccessibilityElement's `init` has this signature.
    let element: Retained<AxNode> = unsafe { msg_send![super(this), init] };
    let role = NSString::from_str(role_name(node.role));
    let label = NSString::from_str(&node.label);
    // SAFETY: the setters of the NSAccessibility protocol, which the
    // element implements, with the types they declare.
    unsafe {
        let _: () = msg_send![&*element, setAccessibilityRole: &*role];
        let _: () = msg_send![&*element, setAccessibilityLabel: &*label];
        let _: () = msg_send![&*element, setAccessibilityEnabled: node.enabled];
        if !node.value.is_empty() {
            let value = NSString::from_str(&node.value);
            let _: () = msg_send![&*element, setAccessibilityValue: &*value];
        }
    }
    if !node.actions.is_empty() {
        let actions: Vec<Retained<NSAccessibilityCustomAction>> = node
            .actions
            .iter()
            .map(|&action| custom_action(shared, node.key, action))
            .collect();
        let array = NSArray::from_retained_slice(&actions);
        // SAFETY: an array of custom actions.
        let _: () = unsafe { msg_send![&*element, setAccessibilityCustomActions: &*array] };
    }
    element
}

/// A named action that posts `action` for `key`.
fn custom_action(
    shared: &Rc<WindowShared>,
    key: u64,
    action: SemanticAction,
) -> Retained<NSAccessibilityCustomAction> {
    let shared = Rc::downgrade(shared);
    let handler = RcBlock::new(move || -> Bool {
        guard(|| {
            let Some(shared) = shared.upgrade() else {
                return Bool::NO;
            };
            shared.post(Event::Semantic { key, action });
            Bool::YES
        })
    });
    let name = NSString::from_str(action_name(action));
    NSAccessibilityCustomAction::initWithName_handler(
        NSAccessibilityCustomAction::alloc(),
        &name,
        Some(&handler),
    )
}

/// Replaces the view's elements with those of `semantics`, says its
/// announcement, and tells the reader the layout changed.
pub(super) fn update(view: &NSView, shared: &Rc<WindowShared>, semantics: Option<&Semantics>) {
    let elements = semantics.map(|s| build(view, shared, s));
    shared.elements.replace(elements);
    // SAFETY: a notification AppKit declares, about the live view.
    unsafe { NSAccessibilityPostNotification(view, NSAccessibilityLayoutChangedNotification) };
    if let Some(said) = semantics
        .map(|s| s.announcement.as_str())
        .filter(|s| !s.is_empty())
    {
        announce(view, said);
    }
}

/// Asks the reader to say `text` now.
fn announce(view: &NSView, text: &str) {
    let text = NSString::from_str(text);
    // SAFETY: the announcement key takes a string.
    let info = unsafe {
        NSDictionary::<NSString, AnyObject>::from_slices(
            &[NSAccessibilityAnnouncementKey],
            &[&*Retained::into_super(Retained::into_super(text))],
        )
    };
    // the window, as `AppKit` asks for an announcement; the view without one
    let window = view.window();
    let element: &AnyObject = window.as_deref().map_or(view.as_ref(), |w| w.as_ref());
    // SAFETY: a notification AppKit declares, with the user info its
    // documentation gives, about a live window or view.
    unsafe {
        NSAccessibilityPostNotificationWithUserInfo(
            element,
            NSAccessibilityAnnouncementRequestedNotification,
            Some(&info),
        );
    }
}
