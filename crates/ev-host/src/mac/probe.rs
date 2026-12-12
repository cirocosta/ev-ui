//! Hooks for the integration test, which sends synthesized `NSEvent`s and
//! input method calls to a real window. They are not part of the API a
//! toolkit should use.

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, msg_send};
use objc2_app_kit::{NSTextInputClient, NSWindow};
use objc2_foundation::{NSNotFound, NSRange, NSString};

use super::window::view_for_window;

/// Removes the display link on a fixture window to exercise resize fallback.
#[doc(hidden)]
pub fn remove_frame_clock(window: &NSWindow) -> bool {
    let Some(view) = view_for_window(window) else {
        return false;
    };
    view.ivars().clock.teardown();
    true
}

/// The window's content view as an input method client.
#[doc(hidden)]
pub fn input_client(window: &NSWindow) -> Option<Retained<ProtocolObject<dyn NSTextInputClient>>> {
    let view = view_for_window(window)?;
    Some(ProtocolObject::from_retained(view))
}

/// Calls `setMarkedText:selectedRange:replacementRange:` on the window's
/// view, as an input method does; `None` for the replacement means "not
/// found".
#[doc(hidden)]
pub fn set_marked_text(
    window: &NSWindow,
    text: &str,
    selected: (usize, usize),
    replacement: Option<(usize, usize)>,
) {
    let Some(client) = input_client(window) else {
        return;
    };
    let string = NSString::from_str(text);
    let replacement = replacement.map_or(NSRange::new(NSNotFound.cast_unsigned(), 0), |(a, b)| {
        NSRange::new(a, b - a)
    });
    // SAFETY: the string is an NSString, which the method accepts, and
    // both ranges are plain values.
    unsafe {
        client.setMarkedText_selectedRange_replacementRange(
            &string,
            NSRange::new(selected.0, selected.1 - selected.0),
            replacement,
        );
    }
}

/// The window's content view as Accessibility sees it: `(role, label,
/// is an element)`.
#[doc(hidden)]
pub fn accessibility(window: &NSWindow) -> Option<(Option<String>, Option<String>, bool)> {
    let view = view_for_window(window)?;
    // SAFETY: these are NSAccessibility methods of NSView, which take no
    // arguments and return an optional NSString or a BOOL.
    unsafe {
        let role: Option<Retained<NSString>> = msg_send![&*view, accessibilityRole];
        let label: Option<Retained<NSString>> = msg_send![&*view, accessibilityLabel];
        let element: bool = msg_send![&*view, isAccessibilityElement];
        Some((
            role.map(|s| s.to_string()),
            label.map(|s| s.to_string()),
            element,
        ))
    }
}
