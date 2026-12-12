//! Cursor shapes. The view's cursor rect makes `AppKit` restore the shape
//! as the pointer moves; `apply` also sets it at once, because rects only
//! refresh on the next pointer move. A hidden cursor uses the balanced
//! hide and unhide calls, so a flag keeps them paired.

use std::cell::Cell;

use objc2::rc::Retained;
use objc2_app_kit::NSCursor;

use crate::Cursor;

/// The `NSCursor` for a shape. `Hidden` gives the arrow: it is what the
/// cursor rect holds while `apply` hides the cursor.
// the replacements for the two resize cursors need macOS 15; the host
// supports 14.
#[allow(deprecated)]
pub(super) fn ns_cursor(cursor: Cursor) -> Retained<NSCursor> {
    match cursor {
        Cursor::Arrow | Cursor::Hidden => NSCursor::arrowCursor(),
        Cursor::IBeam => NSCursor::IBeamCursor(),
        Cursor::Crosshair => NSCursor::crosshairCursor(),
        Cursor::PointingHand => NSCursor::pointingHandCursor(),
        Cursor::ResizeHorizontal => NSCursor::resizeLeftRightCursor(),
        Cursor::ResizeVertical => NSCursor::resizeUpDownCursor(),
        Cursor::OpenHand => NSCursor::openHandCursor(),
        Cursor::ClosedHand => NSCursor::closedHandCursor(),
    }
}

/// Makes `cursor` current. `hidden` records whether this window has an
/// outstanding `NSCursor::hide`, so hides never pile up.
pub(super) fn apply(cursor: Cursor, hidden: &Cell<bool>) {
    let want_hidden = cursor == Cursor::Hidden;
    if want_hidden && !hidden.replace(true) {
        NSCursor::hide();
    } else if !want_hidden && hidden.replace(false) {
        NSCursor::unhide();
    }
    ns_cursor(cursor).set();
}

/// Gives back an outstanding hide, for when the pointer leaves.
pub(super) fn release(hidden: &Cell<bool>) {
    if hidden.replace(false) {
        NSCursor::unhide();
    }
}
