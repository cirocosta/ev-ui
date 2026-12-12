//! What the application can read about input: the frame's [`Input`], the
//! ordered [`UiEvent`] queue, and the per-node [`Response`] that a widget
//! call returns.
//!
//! A `Response` is computed from the interaction state that the events
//! since the last frame produced; the widget call does not look at events.
//! `clicks`, `double_clicked`, `secondary_clicked` and the drag delta hold
//! for exactly one frame. A widget that handles events itself (a text
//! field) reads [`Ui::events`](crate::Ui::events) instead and consumes
//! what it uses.

use std::cell::Cell;

use ev_draw::geom::{Point, Rect, Scale, Size};
use ev_host::{Event, Key, Modifiers, Time};

use crate::id::Id;

/// A key that went down since the last frame.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct KeyPress {
    /// The key.
    pub key: Key,
    /// Modifiers that were down.
    pub modifiers: Modifiers,
    /// The press came from auto-repeat.
    pub repeat: bool,
}

/// a named range belongs to a publication. a mark started at the
/// selection belongs to the target that received its first callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ImeBinding {
    Named,
    Selection,
    Continuation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Delivery {
    Available,
    /// blur hides a valid field edit until explicit overlay replay.
    ReplayOnly,
    Consumed,
}

/// One event of the frame, in arrival order. A widget that uses it calls
/// [`UiEvent::consume`]; what is still unconsumed after the build goes to
/// `App::event`. Of the pointer events, every button down and up is
/// listed, with its button and the node under the pointer (`None` over
/// nothing interactive); the toolkit marks consumed the primary ones that
/// pressed or released an interactive node, whose meaning is in the
/// responses. Moves are not listed unless they changed interaction state,
/// and never reach `App::event`.
#[derive(Clone, Debug)]
pub struct UiEvent {
    /// The host's event.
    pub event: Event,
    /// Arrival order within the frame, also used by control activations.
    pub order: usize,
    /// The node under the pointer, or holding focus for keys and text.
    pub target: Option<Id>,
    // only for pointer events: the primary press owner when routed, before Up
    // releases it. a later unpressed move must not inherit an earlier drag.
    pub(crate) pointer_press: Option<Id>,
    pub(crate) pointer_dragging: bool,
    // a consumed wheel sample that can yield its slot on overflow.
    pub(crate) stationary: bool,
    // apply cancellation between pointer events, not before their older history.
    pub(crate) pointer_epoch: u64,
    pub(crate) selection_scene: Option<std::num::NonZeroU64>,
    // an earlier key or text commit for a field that can have lost focus by frame time
    pub(crate) forwarded: bool,
    pub(crate) ime: Option<ImeBinding>,
    // whether text claimed in pre_input before this callback left a
    // native mark open. the claimed text itself never enters the queue.
    pub(crate) claimed_mark: Option<bool>,
    delivery: Cell<Delivery>,
}

impl UiEvent {
    pub(crate) fn is_public(&self) -> bool {
        self.selection_scene.is_none()
    }

    /// The primary press owner when this pointer event was routed, including
    /// the owner just released by an Up event. Other events have no owner.
    pub fn press_owner(&self) -> Option<Id> {
        self.pointer_press
    }

    /// The cancellation epoch when this pointer event was routed. Process
    /// queued pointer history before comparing with `Ui::press_epoch`.
    pub fn press_epoch(&self) -> u64 {
        self.pointer_epoch
    }

    pub(crate) fn new(event: Event, order: usize, target: Option<Id>, consumed: bool) -> Self {
        Self {
            event,
            order,
            target,
            pointer_press: None,
            pointer_dragging: false,
            stationary: false,
            pointer_epoch: 0,
            selection_scene: None,
            forwarded: false,
            ime: None,
            claimed_mark: None,
            delivery: Cell::new(if consumed {
                Delivery::Consumed
            } else {
                Delivery::Available
            }),
        }
    }

    /// Whether the toolkit or a widget has dealt with the event.
    pub fn consumed(&self) -> bool {
        self.delivery.get() != Delivery::Available
    }

    pub(crate) fn hold_for_replay(&self) {
        if !self.consumed() {
            self.delivery.set(Delivery::ReplayOnly);
        }
    }

    /// only blur can be lifted by replay. a mismatched or consumed
    /// callback remains unavailable to the field.
    pub(crate) fn replay(&mut self) -> bool {
        if self.delivery.get() == Delivery::Consumed {
            return false;
        }
        self.delivery.set(Delivery::Available);
        self.forwarded = true;
        true
    }

    /// Says a widget dealt with the event: nobody after it sees it as
    /// unconsumed, and the application does not get it.
    pub fn consume(&self) {
        self.delivery.set(Delivery::Consumed);
    }
}

/// What a drop target sees while a drag that carries a payload runs, and
/// in the frame the drag ends.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct DropState {
    /// The pointer is over the target while the drag runs.
    pub hovered: bool,
    /// The drag ended on this target in this frame.
    pub released: bool,
    /// What the dragging widget set with `Ui::set_drag_payload`.
    pub payload: u64,
}

/// Pointer, keys and time, for the frame being built.
#[derive(Clone, Debug)]
pub struct Input {
    /// Where the pointer is, in window coordinates; `None` outside the
    /// window.
    pub pointer: Option<Point>,
    /// Modifiers down at the last pointer, scroll, magnify or key event.
    pub modifiers: Modifiers,
    /// Keys pressed since the last frame, in order, that the toolkit did
    /// not consume (Tab traversal and the keys of focused widgets are
    /// not here). A widget that consumes keys in the build does so after
    /// reading this list, so use [`Ui::events`](crate::Ui::events) when
    /// consumption order matters.
    pub keys: Vec<KeyPress>,
    /// When the frame started, in the host's timebase.
    pub time: Time,
    /// The window's content size in logical pixels.
    pub size: Size,
    /// Device pixels per logical pixel.
    pub scale: Scale,
}

impl Default for Input {
    fn default() -> Self {
        Self {
            pointer: None,
            modifiers: Modifiers::NONE,
            keys: Vec::new(),
            time: Time::from_nanos(0),
            size: Size::default(),
            scale: Scale::default(),
        }
    }
}

impl Input {
    /// Whether `key` went down since the last frame.
    pub fn pressed(&self, key: Key) -> bool {
        self.keys.iter().any(|k| k.key == key)
    }
}

/// A drag of the pressed node.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Drag {
    /// Where the press happened.
    pub start: Point,
    /// Where the pointer is now (or was at release).
    pub current: Point,
    /// How far the pointer moved since the last frame.
    pub delta: Point,
    /// The button went up in this frame's events.
    pub ended: bool,
}

/// What happened to a node, as of the frame being built.
#[derive(Copy, Clone, Debug, PartialEq)]
// independent facts about one node, not a state machine.
#[allow(clippy::struct_excessive_bools)]
pub struct Response {
    /// The node's id, scope included.
    pub id: Id,
    /// The node's rectangle in the frame on screen; `None` for a node
    /// that frame did not have.
    pub rect: Option<Rect>,
    /// The pointer is over the node and no other node holds the pointer.
    pub hovered: bool,
    /// The primary button is down and went down on this node, wherever
    /// the pointer is now.
    pub pressed: bool,
    /// How many times the primary button went down and up on this node
    /// since the last frame (also for Enter or Space on the focused
    /// node). Two quick clicks between frames count twice.
    pub clicks: u32,
    /// Whether `clicks` is above zero.
    pub clicked: bool,
    /// The click was the second of a double click on this node.
    pub double_clicked: bool,
    /// The secondary button went down and up on this node.
    pub secondary_clicked: bool,
    /// The middle button went down and up on this node.
    pub middle_clicked: bool,
    /// The node holds keyboard focus.
    pub focused: bool,
    /// The press on this node became a drag: the pointer moved more than
    /// the theme's `drag_threshold` from where it went down.
    pub drag: Option<Drag>,
}

impl Response {
    /// The node's id.
    pub fn id(&self) -> Id {
        self.id
    }

    /// The node's rectangle in the frame on screen.
    pub fn rect(&self) -> Option<Rect> {
        self.rect
    }

    /// The pointer is over the node.
    pub fn hovered(&self) -> bool {
        self.hovered
    }

    /// The primary button is down on this node.
    pub fn pressed(&self) -> bool {
        self.pressed
    }

    /// The node was clicked since the last frame.
    pub fn clicked(&self) -> bool {
        self.clicks > 0
    }

    /// How many clicks the node got since the last frame.
    pub fn clicks(&self) -> u32 {
        self.clicks
    }

    /// The node was double clicked since the last frame.
    pub fn double_clicked(&self) -> bool {
        self.double_clicked
    }

    /// The node was clicked with the secondary button.
    pub fn secondary_clicked(&self) -> bool {
        self.secondary_clicked
    }

    /// The node was clicked with the middle button (button number 2 of
    /// the host, `Button::Other(2)`).
    pub fn middle_clicked(&self) -> bool {
        self.middle_clicked
    }

    /// The node holds keyboard focus.
    pub fn focused(&self) -> bool {
        self.focused
    }

    /// The drag in progress or just ended.
    pub fn drag(&self) -> Option<Drag> {
        self.drag
    }
}
