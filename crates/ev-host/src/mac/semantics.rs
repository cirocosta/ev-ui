//! The screen reader's elements of a window: one `NSAccessibilityElement`
//! per node of the application's [`Semantics`] snapshot, under the content
//! view (see `Window::set_semantics`).
//!
//! an element survives a relayout while its key and role remain live.
//! a reader can keep the element or just a named action, so both check
//! the current publication before posting [`Event::Semantic`].
//! a node converts the published rectangle to screen space when asked,
//! so it follows window moves and accounts for the flipped content view.

use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::Arc;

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

/// the view and the action bridge read one publication. a duplicate key
/// has no unambiguous target.
pub(super) struct Elements {
    snapshot: Arc<Semantics>,
    index: HashMap<u64, Option<usize>>,
    objects: Vec<Retained<AxNode>>,
    pub(super) top: Retained<NSArray<AnyObject>>,
}

impl Elements {
    fn lookup(&self, key: u64) -> Option<(&Retained<AxNode>, &SemanticNode)> {
        let at = self.index.get(&key).copied().flatten()?;
        Some((&self.objects[at], &self.snapshot.nodes[at]))
    }
}

/// What an element knows of its node.
pub(super) struct Node {
    shared: Weak<WindowShared>,
    key: u64,
    view: objc2::rc::Weak<NSView>,
}

impl Node {
    /// a key can be reused after removal. only the element currently
    /// published under that key belongs to this lifetime.
    fn current<'a>(&self, live: Option<(&Self, &'a SemanticNode)>) -> Option<&'a SemanticNode> {
        let (element, node) = live?;
        std::ptr::eq(self, element).then_some(node)
    }

    fn read<T>(&self, f: impl FnOnce(&SemanticNode) -> T) -> Option<T> {
        let shared = self.shared.upgrade()?;
        let published = shared.elements.borrow();
        let entry = published.as_ref()?.lookup(self.key);
        self.current(entry.map(|(object, node)| (object.ivars(), node)))
            .map(f)
    }

    /// The node's rectangle on the screen, where the view is now.
    fn screen_frame(&self) -> NSRect {
        let Some(view) = self.view.load() else {
            return NSRect::ZERO;
        };
        let Some(window) = view.window() else {
            return NSRect::ZERO;
        };
        let Some(rect) = self.read(|node| node.rect) else {
            return NSRect::ZERO;
        };
        let rect = NSRect::new(
            NSPoint::new(f64::from(rect.x), f64::from(rect.y)),
            NSSize::new(f64::from(rect.width), f64::from(rect.height)),
        );
        window.convertRectToScreen(view.convertRect_toView(rect, None))
    }

    fn ask(&self, request: Request) -> bool {
        let Some(action) = self.read(|node| request.resolve(node)).flatten() else {
            return false;
        };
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

/// a named action must still be offered by name, even for a node that
/// also implements the corresponding default operation.
#[derive(Clone, Copy)]
enum Request {
    Press,
    Focus,
    Named(SemanticAction),
}

impl Request {
    fn resolve(self, node: &SemanticNode) -> Option<SemanticAction> {
        if !node.enabled || node.role == SemanticRole::StaticText {
            return None;
        }
        match self {
            Self::Press => matches!(node.role, SemanticRole::Button | SemanticRole::Item)
                .then_some(SemanticAction::Press),
            Self::Focus => Some(SemanticAction::Focus),
            Self::Named(action) => node.actions.contains(&action).then_some(action),
        }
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
            guard(|| self.ivars().ask(Request::Press))
        }

        #[unsafe(method(accessibilityFrame))]
        fn frame(&self) -> NSRect {
            guard_or(|| NSRect::ZERO, || self.ivars().screen_frame())
        }

        #[unsafe(method(isAccessibilityFocused))]
        fn is_focused(&self) -> bool {
            guard(|| self.ivars().read(|node| node.focused).unwrap_or(false))
        }

        #[unsafe(method(setAccessibilityFocused:))]
        fn set_focused(&self, focused: bool) {
            guard(|| {
                if focused {
                    self.ivars().ask(Request::Focus);
                }
            });
        }
    }
);

/// The role string `AppKit` names for `role`.
fn role_name(role: SemanticRole) -> &'static str {
    match role {
        SemanticRole::TextArea => "AXTextArea",
        SemanticRole::StaticText => "AXStaticText",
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

/// reattach the elements in snapshot order, keeping the same object
/// under a reader's focus through moves and edits.
fn build(
    view: &NSView,
    shared: &Rc<WindowShared>,
    snapshot: Arc<Semantics>,
    previous: Option<&Elements>,
) -> Elements {
    let mtm = MainThreadMarker::from(view);
    let view_ref = objc2::rc::Weak::from(view);
    let count = snapshot.nodes.len();
    let mut index = HashMap::with_capacity(count);
    let mut made: Vec<Retained<AxNode>> = Vec::with_capacity(count);
    let mut children: Vec<Vec<Retained<AnyObject>>> = vec![Vec::new(); count];
    let mut top: Vec<Retained<AnyObject>> = Vec::new();
    for (i, node) in snapshot.nodes.iter().enumerate() {
        let unique = index
            .entry(node.key)
            .and_modify(|at| *at = None)
            .or_insert(Some(i));
        let old = previous
            .and_then(|p| p.lookup(node.key))
            .filter(|(_, prior)| unique.is_some() && prior.role == node.role);
        let element = element(mtm, shared, &view_ref, node, old);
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
        let array = (!children.is_empty()).then(|| NSArray::from_retained_slice(&children));
        // SAFETY: an array of accessibility elements or nil after the last child left.
        let _: () = unsafe { msg_send![&**element, setAccessibilityChildren: array.as_deref()] };
    }
    Elements {
        snapshot,
        index,
        objects: made,
        top: NSArray::from_retained_slice(&top),
    }
}

/// update only changed properties. geometry and focus are queried live.
fn element(
    mtm: MainThreadMarker,
    shared: &Rc<WindowShared>,
    view: &objc2::rc::Weak<NSView>,
    node: &SemanticNode,
    previous: Option<(&Retained<AxNode>, &SemanticNode)>,
) -> Retained<AxNode> {
    let element = if let Some((old, _)) = previous {
        old.clone()
    } else {
        let this = AxNode::alloc(mtm).set_ivars(Node {
            shared: Rc::downgrade(shared),
            key: node.key,
            view: view.clone(),
        });
        // SAFETY: NSAccessibilityElement's `init` has this signature.
        let element: Retained<AxNode> = unsafe { msg_send![super(this), init] };
        let role = NSString::from_str(role_name(node.role));
        // SAFETY: a role string defined by the accessibility protocol.
        let _: () = unsafe { msg_send![&*element, setAccessibilityRole: &*role] };
        element
    };
    let old = previous.map(|(_, old)| old);
    // SAFETY: the setters of the NSAccessibility protocol, which the
    // element implements, with the types they declare.
    unsafe {
        if old.is_none_or(|prior| prior.label != node.label) {
            let label = NSString::from_str(&node.label);
            let _: () = msg_send![&*element, setAccessibilityLabel: &*label];
        }
        if old.is_none_or(|prior| prior.enabled != node.enabled) {
            let _: () = msg_send![&*element, setAccessibilityEnabled: node.enabled];
        }
        if old.map_or(
            node.role == SemanticRole::StaticText || !node.value.is_empty(),
            |prior| prior.value != node.value,
        ) {
            let value = (node.role == SemanticRole::StaticText || !node.value.is_empty())
                .then(|| NSString::from_str(&node.value));
            let _: () = msg_send![&*element, setAccessibilityValue: value.as_deref()];
        }
    }
    if node.role != SemanticRole::StaticText
        && old.map_or(&[][..], |prior| &prior.actions) != node.actions
    {
        let actions: Vec<Retained<NSAccessibilityCustomAction>> = node
            .actions
            .iter()
            .map(|&action| custom_action(&element, action))
            .collect();
        let array = NSArray::from_retained_slice(&actions);
        // SAFETY: an array of custom actions.
        let _: () = unsafe { msg_send![&*element, setAccessibilityCustomActions: &*array] };
    }
    element
}

/// a reader can retain a named action independently of its element.
fn custom_action(
    element: &AxNode,
    action: SemanticAction,
) -> Retained<NSAccessibilityCustomAction> {
    let element = objc2::rc::Weak::from(element);
    let handler = RcBlock::new(move || -> Bool {
        guard(|| {
            Bool::new(
                element
                    .load()
                    .is_some_and(|ax| ax.ivars().ask(Request::Named(action))),
            )
        })
    });
    let name = NSString::from_str(action_name(action));
    NSAccessibilityCustomAction::initWithName_handler(
        NSAccessibilityCustomAction::alloc(),
        &name,
        Some(&handler),
    )
}

/// announcements are one-shot events, independent of layout changes.
pub(super) fn update(view: &NSView, shared: &Rc<WindowShared>, semantics: Option<&Arc<Semantics>>) {
    let previous = shared.elements.borrow().clone();
    let before = previous.as_ref().map(|e| &e.snapshot);
    let snapshot = semantics.filter(|s| !s.nodes.is_empty());
    if !same_nodes(before, snapshot) {
        let elements =
            snapshot.map(|s| Rc::new(build(view, shared, s.clone(), previous.as_deref())));
        shared.elements.replace(elements);
        // SAFETY: a notification AppKit declares, about the live view.
        unsafe { NSAccessibilityPostNotification(view, NSAccessibilityLayoutChangedNotification) };
    }
    if let Some(said) = semantics
        .map(|s| s.announcement.as_str())
        .filter(|s| !s.is_empty())
    {
        announce(view, said);
    }
}

fn same_nodes(a: Option<&Arc<Semantics>>, b: Option<&Arc<Semantics>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a.nodes == b.nodes,
        (None, None) => true,
        _ => false,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn item() -> SemanticNode {
        SemanticNode {
            key: 7,
            role: SemanticRole::Item,
            parent: None,
            label: "source".into(),
            value: String::new(),
            rect: crate::Rect::default(),
            actions: vec![SemanticAction::Remove],
            focused: false,
            enabled: true,
        }
    }

    #[test]
    fn retained_actions_follow_the_live_element_only() {
        let element = || Node {
            shared: Weak::new(),
            key: 7,
            view: objc2::rc::Weak::default(),
        };
        let old = element();
        let replacement = element();
        let mut node = item();
        node.rect.x += 20.0;
        let disabled = SemanticNode {
            enabled: false,
            ..item()
        };
        let requests = [
            Request::Press,
            Request::Focus,
            Request::Named(SemanticAction::Remove),
        ];
        for request in requests {
            let resolve = |current| old.current(current).and_then(|n| request.resolve(n));
            assert!(resolve(Some((&old, &node))).is_some());
            assert_eq!(resolve(None), None);
            assert_eq!(resolve(Some((&replacement, &node))), None);
            assert_eq!(resolve(Some((&old, &disabled))), None);
        }
    }

    #[test]
    fn only_the_current_actions_and_role_are_available() {
        let mut node = item();
        let remove = Request::Named(SemanticAction::Remove);
        assert_eq!(remove.resolve(&node), Some(SemanticAction::Remove));
        node.actions.clear();
        assert_eq!(remove.resolve(&node), None);
        assert_eq!(Request::Press.resolve(&node), Some(SemanticAction::Press));
        assert_eq!(Request::Named(SemanticAction::Press).resolve(&node), None);
        node.role = SemanticRole::TextArea;
        assert_eq!(Request::Press.resolve(&node), None);
        assert_eq!(Request::Focus.resolve(&node), Some(SemanticAction::Focus));
    }

    #[test]
    fn static_text_is_readable_without_button_actions() {
        let node = SemanticNode {
            role: SemanticRole::StaticText,
            ..item()
        };
        assert_eq!(role_name(node.role), "AXStaticText");
        assert_eq!(Request::Press.resolve(&node), None);
        assert_eq!(Request::Focus.resolve(&node), None);
        assert_eq!(Request::Named(SemanticAction::Remove).resolve(&node), None);
    }

    #[test]
    fn announcements_do_not_invalidate_layout() {
        let a = Arc::new(Semantics {
            nodes: vec![item()],
            announcement: String::new(),
        });
        let mut b = a.clone();
        assert!(same_nodes(Some(&a), Some(&b)));
        Arc::make_mut(&mut b).announcement = "attached".into();
        assert!(same_nodes(Some(&a), Some(&b)));
        Arc::make_mut(&mut b).nodes[0].enabled = false;
        assert!(!same_nodes(Some(&a), Some(&b)));
        assert!(!same_nodes(Some(&a), None));
        assert!(same_nodes(None, None));
    }
}
