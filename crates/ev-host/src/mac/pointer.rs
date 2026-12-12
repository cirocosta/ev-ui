//! Pure translations for pointer and scroll events and for drops, kept
//! apart from the view so that they can be tested without a window.

use std::path::PathBuf;

use objc2_app_kit::{NSEvent, NSEventPhase, NSPasteboard, NSPasteboardTypeFileURL};
use objc2_foundation::{NSString, NSURL};

use crate::{Button, ScrollPhase};

/// An `NSEvent` coordinate or delta as the handler's `f32`.
#[allow(clippy::cast_possible_truncation)]
pub(super) fn to_f32(value: f64) -> f32 {
    value as f32
}

pub(super) fn other_button(event: &NSEvent) -> Button {
    Button::Other(u8::try_from(event.buttonNumber().max(0)).unwrap_or(u8::MAX))
}

/// Maps the two `AppKit` phases onto one. Momentum wins: a trackpad flick
/// reports an ended gesture phase while momentum phases carry on. A
/// cancelled gesture and a hint that a gesture may begin keep their own
/// phases; a cancelled momentum ends like a finished one.
pub(super) fn scroll_phase(phase: NSEventPhase, momentum: NSEventPhase) -> ScrollPhase {
    if momentum.contains(NSEventPhase::Began) {
        ScrollPhase::MomentumBegan
    } else if momentum.contains(NSEventPhase::Changed) {
        ScrollPhase::Momentum
    } else if momentum.contains(NSEventPhase::Ended) || momentum.contains(NSEventPhase::Cancelled) {
        ScrollPhase::MomentumEnded
    } else if phase.contains(NSEventPhase::MayBegin) {
        ScrollPhase::MayBegin
    } else if phase.contains(NSEventPhase::Began) {
        ScrollPhase::Began
    } else if phase.contains(NSEventPhase::Changed) {
        ScrollPhase::Changed
    } else if phase.contains(NSEventPhase::Cancelled) {
        ScrollPhase::Cancelled
    } else if phase.contains(NSEventPhase::Ended) {
        ScrollPhase::Ended
    } else {
        ScrollPhase::None
    }
}

/// The file paths on a dragging pasteboard.
pub(super) fn dropped_paths(board: &NSPasteboard) -> Vec<PathBuf> {
    let Some(items) = board.pasteboardItems() else {
        return Vec::new();
    };
    // SAFETY: NSPasteboardTypeFileURL is a constant that AppKit defines.
    let kind = unsafe { NSPasteboardTypeFileURL };
    items
        .iter()
        .filter_map(|item| item.stringForType(kind))
        .filter_map(|s| NSURL::URLWithString(&NSString::from_str(&s.to_string())))
        .filter_map(|url| url.path())
        .map(|p| PathBuf::from(p.to_string()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn momentum_phases_win_over_gesture_phases() {
        let none = NSEventPhase::None;
        assert_eq!(scroll_phase(none, none), ScrollPhase::None);
        assert_eq!(scroll_phase(NSEventPhase::Began, none), ScrollPhase::Began);
        assert_eq!(
            scroll_phase(NSEventPhase::Changed, none),
            ScrollPhase::Changed
        );
        assert_eq!(scroll_phase(NSEventPhase::Ended, none), ScrollPhase::Ended);
        assert_eq!(
            scroll_phase(none, NSEventPhase::Began),
            ScrollPhase::MomentumBegan
        );
        assert_eq!(
            scroll_phase(none, NSEventPhase::Changed),
            ScrollPhase::Momentum
        );
        assert_eq!(
            scroll_phase(none, NSEventPhase::Ended),
            ScrollPhase::MomentumEnded
        );
        assert_eq!(
            scroll_phase(none, NSEventPhase::Cancelled),
            ScrollPhase::MomentumEnded
        );
    }

    #[test]
    fn may_begin_and_cancelled_are_their_own_phases() {
        let none = NSEventPhase::None;
        assert_eq!(
            scroll_phase(NSEventPhase::MayBegin, none),
            ScrollPhase::MayBegin
        );
        assert_eq!(
            scroll_phase(NSEventPhase::Cancelled, none),
            ScrollPhase::Cancelled
        );
    }
}
