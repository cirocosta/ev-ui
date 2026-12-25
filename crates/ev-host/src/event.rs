//! The events a window delivers. They own their data and carry no OS
//! type, so portable code can build, match and fake every one.

use std::path::PathBuf;

use crate::code;
use crate::keys::{Key, Modifiers};
use crate::types::{Appearance, Time};

/// One event for one window.
///
/// Input events (`Pointer`, `Scroll`, `Key`, `Text`) carry the time the OS
/// stamped them with, in the timebase of `Host::now`, so a toolkit can
/// measure from input to the frame that shows it. [`Event::time`] reads it.
#[derive(Clone, Debug)]
pub enum Event {
    /// Draw now.
    Frame(FrameTime),
    /// The content size or scale changed. On macOS external changes,
    /// including a live resize, share the next display clock tick.
    /// When the clock cannot tick, a [`FrameKind::Resize`] frame presents
    /// in the window transaction. After [`crate::Window::set_size`], call
    /// [`crate::Window::request_frame`] in response to this event.
    Resized {
        /// Content size in logical pixels.
        size: (f32, f32),
        /// Device pixels per logical pixel.
        scale: f32,
    },
    /// The pointer moved, entered, left, or a button changed.
    Pointer(Pointer),
    /// A scroll wheel or trackpad delta. Never coalesced or dropped.
    Scroll(Scroll),
    /// A pinch on the trackpad, delivered to what the pointer is over as
    /// the wheel is. Never coalesced or dropped.
    Magnify(Magnify),
    /// A key went down or up. Every delivered down has an up, unless the
    /// window loses focus first: then `Focus(false)` stands for the ups.
    Key(KeyEvent),
    /// The input method produced or changed text, and when.
    Text(TextEvent, Time),
    /// The window gained or lost key focus.
    Focus(bool),
    /// A native browser changed or completed a request.
    Browser(crate::BrowserEvent),
    /// The system appearance changed.
    Appearance(Appearance),
    /// The window became visible (true) or fully occluded or minimized.
    Visibility(bool),
    /// Files were dropped on the window.
    FilesDropped {
        /// Drop position in logical pixels.
        position: (f32, f32),
        /// The dropped files.
        paths: Vec<PathBuf>,
    },
    /// Files are being dragged over the window.
    FilesHover {
        /// Current position in logical pixels.
        position: (f32, f32),
    },
    /// A file drag left the window without dropping.
    FilesLeft,
    /// The user asked to close the window. The handler decides; closing
    /// happens through `Host::close_window`.
    CloseRequested,
    /// A screen reader asked the element `key` of the last
    /// [`crate::Semantics`] snapshot for `action`.
    Semantic {
        /// The element's key.
        key: u64,
        /// What it asked.
        action: crate::SemanticAction,
    },
}

impl Event {
    /// The OS timestamp of an input event; `None` for the rest.
    pub fn time(&self) -> Option<Time> {
        match self {
            Event::Pointer(p) => Some(p.time),
            Event::Scroll(s) => Some(s.time),
            Event::Magnify(m) => Some(m.time),
            Event::Key(k) => Some(k.time),
            Event::Text(_, time) => Some(*time),
            _ => None,
        }
    }
}

/// Why a frame is delivered, and so what the renderer must do with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FrameKind {
    /// The display clock asked for it, about one refresh before `target`
    /// (or `Window` options' `frame_lead` before it). Acquire the drawable
    /// late, draw, and present it normally.
    Clock,
    /// A frame delivered without waiting for the clock, after the running
    /// callback and events queued behind it. `target` estimates the next
    /// refresh. Present it normally.
    Immediate,
    /// A resize whose display clock is unavailable uses a frame with the
    /// layer's `presentsWithTransaction` set. This can also run when a
    /// pending resize loses its display.
    /// The renderer must draw at the size of the latest `Resized`,
    /// `commit` the command buffer, call
    /// `waitUntilScheduled`, and then call `present` on the drawable itself
    /// (not `presentDrawable` on the command buffer), so that the new
    /// frame and the new window edge reach the screen in one transaction.
    /// The flag is off during `Clock` and `Immediate` callbacks, including
    /// redraws at a held size during a live resize.
    Resize,
}

/// Timing of one frame. Times share the timebase of `Host::now`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameTime {
    /// When the callback began.
    pub now: Time,
    /// When the next refresh happens: the display link's target timestamp.
    /// A frame committed in time is on screen then. An estimate for
    /// `Immediate` and `Resize` frames.
    pub target: Time,
    /// The display's refresh interval in nanoseconds, as the link or the
    /// screen reports it; it follows the window to another screen.
    pub interval: u64,
    /// Why this frame comes.
    pub kind: FrameKind,
}

impl FrameTime {
    /// A clock frame.
    pub fn new(now: Time, target: Time, interval: u64) -> Self {
        Self {
            now,
            target,
            interval,
            kind: FrameKind::Clock,
        }
    }

    /// The same frame with another kind.
    #[must_use]
    pub fn with_kind(mut self, kind: FrameKind) -> Self {
        self.kind = kind;
        self
    }
}

/// A pointer button.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Button {
    /// Primary.
    Left,
    /// Secondary.
    Right,
    /// Middle or any further button, by its platform number.
    Other(u8),
}

/// What the pointer did.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PointerKind {
    /// Moved, or dragged when `button` is set.
    Moved,
    /// A button went down.
    Down,
    /// A button went up.
    Up,
    /// The pointer entered the window.
    Entered,
    /// The pointer left the window.
    Left,
}

/// A pointer event.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pointer {
    /// What happened.
    pub kind: PointerKind,
    /// Logical pixels from the content's top-left corner.
    pub position: (f32, f32),
    /// The button that changed, or the one held during a drag.
    pub button: Option<Button>,
    /// Consecutive clicks at this spot, 1 for a single click; 0 when no
    /// button is involved.
    pub clicks: u8,
    /// Modifiers down.
    pub modifiers: Modifiers,
    /// When the OS stamped the event.
    pub time: Time,
}

impl Pointer {
    /// A pointer event with no button, no clicks, no modifiers and time
    /// zero; the `with_` methods set the rest.
    pub fn new(kind: PointerKind, position: (f32, f32)) -> Self {
        Self {
            kind,
            position,
            button: None,
            clicks: 0,
            modifiers: Modifiers::NONE,
            time: Time::default(),
        }
    }

    /// Sets the button.
    #[must_use]
    pub fn with_button(mut self, button: Button) -> Self {
        self.button = Some(button);
        self
    }

    /// Sets the click count.
    #[must_use]
    pub fn with_clicks(mut self, clicks: u8) -> Self {
        self.clicks = clicks;
        self
    }

    /// Sets the modifiers.
    #[must_use]
    pub fn with_modifiers(mut self, modifiers: Modifiers) -> Self {
        self.modifiers = modifiers;
        self
    }

    /// Sets the timestamp.
    #[must_use]
    pub fn with_time(mut self, time: Time) -> Self {
        self.time = time;
        self
    }
}

/// The unit of a scroll delta.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollUnit {
    /// Logical pixels: a trackpad or a precise wheel.
    Pixels,
    /// Lines: a notched wheel.
    Lines,
}

/// Where a scroll is in a trackpad gesture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollPhase {
    /// A wheel: no gesture.
    None,
    /// Fingers rest on the trackpad and may start a scroll; the event has
    /// no delta. A toolkit can use it to stop a running momentum.
    MayBegin,
    /// Fingers touched down and began to move.
    Began,
    /// Fingers are moving.
    Changed,
    /// Fingers lifted.
    Ended,
    /// The system cancelled the gesture, for example because the window
    /// lost focus. Treat it as an end that did not finish.
    Cancelled,
    /// Momentum began after the fingers lifted.
    MomentumBegan,
    /// Momentum continues.
    Momentum,
    /// Momentum ended.
    MomentumEnded,
}

/// A scroll event.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scroll {
    /// How far the content should move, after the user's natural-scrolling
    /// setting; positive x moves content right, positive y down.
    pub delta: (f32, f32),
    /// The unit of `delta`.
    pub unit: ScrollUnit,
    /// The gesture phase.
    pub phase: ScrollPhase,
    /// Pointer position in logical pixels.
    pub position: (f32, f32),
    /// Modifiers down.
    pub modifiers: Modifiers,
    /// The user's natural-scrolling setting flipped `delta` relative to
    /// the device's own direction (`isDirectionInvertedFromDevice`).
    pub inverted: bool,
    /// When the OS stamped the event.
    pub time: Time,
}

impl Scroll {
    /// A wheel scroll at the origin, with no modifiers, not inverted, at
    /// time zero; the `with_` methods set the rest.
    pub fn new(delta: (f32, f32), unit: ScrollUnit) -> Self {
        Self {
            delta,
            unit,
            phase: ScrollPhase::None,
            position: (0.0, 0.0),
            modifiers: Modifiers::NONE,
            inverted: false,
            time: Time::default(),
        }
    }

    /// Sets the gesture phase.
    #[must_use]
    pub fn with_phase(mut self, phase: ScrollPhase) -> Self {
        self.phase = phase;
        self
    }

    /// Sets the pointer position.
    #[must_use]
    pub fn with_position(mut self, position: (f32, f32)) -> Self {
        self.position = position;
        self
    }

    /// Sets the modifiers.
    #[must_use]
    pub fn with_modifiers(mut self, modifiers: Modifiers) -> Self {
        self.modifiers = modifiers;
        self
    }

    /// Sets the timestamp.
    #[must_use]
    pub fn with_time(mut self, time: Time) -> Self {
        self.time = time;
        self
    }
}

/// A pinch: the content should grow by `amount` of its size (0.1 is
/// ten percent larger, a negative amount shrinks it), about `position`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Magnify {
    pub amount: f32,
    /// The gesture phase: `Began`, `Changed`, `Ended` or `Cancelled`.
    pub phase: ScrollPhase,
    /// Pointer position in logical pixels.
    pub position: (f32, f32),
    /// Modifiers down.
    pub modifiers: Modifiers,
    /// When the OS stamped the event.
    pub time: Time,
}

impl Magnify {
    /// A pinch by `amount` at `position`, mid-gesture, with no modifiers,
    /// at time zero: what a test sends to the scripted host.
    pub fn new(amount: f32, position: (f32, f32)) -> Self {
        Self {
            amount,
            phase: ScrollPhase::Changed,
            position,
            modifiers: Modifiers::NONE,
            time: Time::default(),
        }
    }
}

/// Whether a key went down or up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyState {
    /// Pressed.
    Down,
    /// Released.
    Up,
}

/// A key event.
#[derive(Clone, Debug, PartialEq)]
pub struct KeyEvent {
    /// Down or up.
    pub state: KeyState,
    /// Which key.
    pub key: Key,
    /// The hardware key code, which does not depend on the layout: match
    /// it against the constants in [`code`](crate::code) for shortcuts that
    /// must work on any layout. `code::UNKNOWN` when not known.
    pub code: u16,
    /// Modifiers down.
    pub modifiers: Modifiers,
    /// The press came from auto-repeat.
    pub repeat: bool,
    /// The text the press types, only when no input method consumed it
    /// and no command modifier is down. A key that composition consumed
    /// arrives as `Event::Text` instead and has no `Key` event.
    pub text: Option<String>,
    /// When the OS stamped the event.
    pub time: Time,
}

impl KeyEvent {
    /// A key event with no code, no modifiers, no text, no repeat and time
    /// zero; the `with_` methods set the rest.
    pub fn new(state: KeyState, key: Key) -> Self {
        Self {
            state,
            key,
            code: code::UNKNOWN,
            modifiers: Modifiers::NONE,
            repeat: false,
            text: None,
            time: Time::default(),
        }
    }

    /// Sets the hardware code.
    #[must_use]
    pub fn with_code(mut self, code: u16) -> Self {
        self.code = code;
        self
    }

    /// Sets the modifiers.
    #[must_use]
    pub fn with_modifiers(mut self, modifiers: Modifiers) -> Self {
        self.modifiers = modifiers;
        self
    }

    /// Sets the typed text.
    #[must_use]
    pub fn with_text(mut self, text: &str) -> Self {
        self.text = Some(text.to_owned());
        self
    }

    /// Marks the press as auto-repeat.
    #[must_use]
    pub fn with_repeat(mut self) -> Self {
        self.repeat = true;
        self
    }

    /// Sets the timestamp.
    #[must_use]
    pub fn with_time(mut self, time: Time) -> Self {
        self.time = time;
        self
    }
}

/// Text from the input method. Offsets count UTF-16 code units.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextEvent {
    /// Final text to insert at the caret, ending any composition.
    /// An empty commit during composition cancels the mark.
    Commit(String),
    /// Final text that replaces the given range of `TextInput::text`, as
    /// the press-and-hold accent menu does. Empty text deletes the given
    /// range. If that range is exactly the mark, it cancels the composition.
    CommitReplacing {
        /// The text.
        text: String,
        /// Start and end of the replaced range.
        range: (usize, usize),
    },
    /// Marked (uncommitted) text and the selection inside it.
    Compose {
        /// The marked text; replaces earlier marked text.
        text: String,
        /// Selected range inside `text`.
        selection: (usize, usize),
        /// The range of `TextInput::text` that the marked text replaces,
        /// when the input method names one, for example to re-open a word
        /// that was already committed. `None` means the marked text goes
        /// where the earlier marked text or the caret is.
        replacement: Option<(usize, usize)>,
    },
    /// The composition ended with nothing to insert.
    CancelCompose,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_time_defaults_to_a_clock_frame() {
        let plain = FrameTime::new(Time::from_nanos(1), Time::from_nanos(9), 8);
        assert_eq!(plain.kind, FrameKind::Clock);
        assert_eq!(plain.with_kind(FrameKind::Resize).kind, FrameKind::Resize);
        assert_eq!(plain.target.as_nanos(), 9);
    }

    #[test]
    fn input_events_report_their_time() {
        let t = Time::from_nanos(77);
        let key = KeyEvent::new(KeyState::Down, Key::Enter).with_time(t);
        assert_eq!(Event::Key(key).time(), Some(t));
        let pointer = Pointer::new(PointerKind::Moved, (1.0, 2.0)).with_time(t);
        assert_eq!(Event::Pointer(pointer).time(), Some(t));
        let scroll = Scroll::new((0.0, 1.0), ScrollUnit::Lines).with_time(t);
        assert_eq!(Event::Scroll(scroll).time(), Some(t));
        assert_eq!(Event::Text(TextEvent::CancelCompose, t).time(), Some(t));
        assert_eq!(Event::Focus(true).time(), None);
    }

    #[test]
    fn builders_set_only_what_they_name() {
        let key = KeyEvent::new(KeyState::Up, Key::char('a'))
            .with_code(code::A)
            .with_repeat();
        assert_eq!((key.code, key.repeat, key.text), (code::A, true, None));
        assert_eq!(KeyEvent::new(KeyState::Up, Key::Tab).code, code::UNKNOWN);
        let p = Pointer::new(PointerKind::Down, (0.0, 0.0))
            .with_button(Button::Left)
            .with_clicks(2);
        assert_eq!((p.button, p.clicks), (Some(Button::Left), 2));
    }
}
