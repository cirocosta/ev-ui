//! Input resolved against the geometry table of the frame on screen.
//!
//! Each event is applied the moment it arrives, in order, so a down and
//! an up that both come between two frames still produce one click, and
//! two clicks between frames produce two. The result is interaction state
//! (hover, press, focus, drag) plus edge events (clicks) that the next
//! build turns into [`Response`]s and the end of that build clears. Every
//! method reports whether it changed anything the screen can show, which
//! is what lets the driver stay idle.
//!
//! Rules: the pressed node captures the pointer, so only it can be hovered
//! until the button goes up; a drag starts once the pointer is more than
//! the theme's `drag_threshold` away from the press point, and a press
//! that became a drag does not click; a click needs the pointer still over
//! the pressed node on release; a double click is a click with the host's
//! click count of two or more on the node the previous click was on; Tab
//! and Shift-Tab walk focusable nodes in declaration order and wrap;
//! Enter and Space click the focused node.
//!
//! A drag with a payload (`Ui::set_drag_payload`) keeps resolving the node
//! under the pointer as a drop target, survives its source node going
//! away, and ends at the release, which names the node it landed on.
//!
//! A modal float blocks pointer and wheel input below it, confines Tab,
//! Enter, Space and the keys it hands the application to its own subtree,
//! and takes Escape as a dismissal. Focus outside the topmost modal's
//! subtree is suspended while the modal is open (focus is cleared, the
//! node is remembered per modal) and comes back when that modal closes,
//! if the node still exists; with stacked modals only the topmost counts.
//!
//! Limits: one pressed node (the primary button); the secondary and the
//! middle button (`Button::Other(2)`) only click.

use ev_draw::geom::{Point, Rect};
use ev_host::{Button, Key, KeyEvent, KeyState, Pointer, PointerKind, Scroll, ScrollUnit};

use crate::id::Id;
use crate::input::{Drag, DropState, Input, Response};
use crate::node::{Table, flag};
use crate::state::{ScrollState, StateStore};
use crate::style::Role;
use crate::text_field::FieldOverlay;

#[derive(Copy, Clone, PartialEq)]
enum Edge {
    Click,
    Double,
    Secondary,
    Middle,
}

#[derive(Copy, Clone, PartialEq)]
struct DragState {
    id: Id,
    start: Point,
    current: Point,
    reported: Point,
    /// The pointer went past the threshold.
    started: bool,
    /// This press belongs to an opt-in immediate handle.
    immediate: bool,
    ended: bool,
    payload: Option<u64>,
    /// The node under a release that came before the payload.
    released_on: Option<Id>,
}

impl DragState {
    fn started_at(&self, at: Point, threshold: f32) -> bool {
        self.started || distance(self.start, at) > if self.immediate { 0.0 } else { threshold }
    }
}

#[derive(PartialEq)]
struct Snapshot {
    hover: Option<Id>,
    pressed: Option<Id>,
    focus: Option<Id>,
    focus_visible: bool,
    drag: Option<DragState>,
    drop_hover: Option<Id>,
    edges: usize,
}

/// What became of a key or a scroll.
pub(crate) enum Routed {
    /// The toolkit used it; `changed` says whether pixels may differ.
    Consumed {
        changed: bool,
        /// only a built-in scroller with no offset or interaction change.
        stationary: Option<Id>,
    },
    /// Nobody here wanted it: offer it to the application.
    ToApp { target: Option<Id> },
}

/// How many frames in a row hover may ask for on its own.
const MAX_HOVER_FRAMES: u8 = 4;

/// Hover, press, focus, drag, and the clicks since the last frame.
pub(crate) struct Interaction {
    pub hover: Option<Id>,
    /// What the last pointer or wheel event was over, pressed or not: the
    /// driver queues the event to it without hit-testing again.
    pub under: Option<Id>,
    pub pressed: Option<Id>,
    pub focus: Option<Id>,
    /// Focus last moved or acted by key, not by pointer: the focus ring
    /// of [`crate::FocusRing::Keyboard`] shows only then.
    pub focus_visible: bool,
    /// A focus request for a node that may be declared later, with the
    /// frames it may still wait for.
    pub pending_focus: Option<(Id, u8)>,
    /// The last frame moved focus because the application asked, and not
    /// because of what became of a node.
    pub focus_asked: bool,
    pub painted_return: Option<(Id, Id)>,
    /// Frames in a row that were drawn only because hover had moved, and
    /// moved it again.
    hover_frames: u8,
    /// The modal float that Escape asked to close, until the frame's end.
    pub dismissed: Option<Id>,
    secondary: Option<Id>,
    middle: Option<Id>,
    press_clicks: u8,
    drag: Option<DragState>,
    /// The node under the pointer while a drag with a payload runs.
    drop_hover: Option<Id>,
    /// Where the last drag ended: the node, and the payload.
    dropped: Option<(Id, u64)>,
    last_click: Option<Id>,
    edges: Vec<(Id, Edge, usize)>,
    /// Where pointer buttons went down since the last frame.
    downs: Vec<Point>,
    /// What the text fields of the frame being built ask the painter to
    /// draw above and below their text (selection, caret), and the
    /// rectangles those refer to.
    pub overlays: Vec<FieldOverlay>,
    pub overlay_rects: Vec<crate::text_field::FieldRects>,
    /// The focused text field takes Tab as text, not as a focus step.
    pub tabs_in: Option<Id>,
    /// The open modals, bottom first, with the focus each one suspended.
    suspended: Vec<(Id, Option<Id>)>,
}

/// A host's pointer position as a point; a NaN or infinite one, from a
/// broken host, would poison hit tests and lands nowhere instead.
pub(crate) fn point((x, y): (f32, f32)) -> Point {
    if x.is_finite() && y.is_finite() {
        Point::new(x, y)
    } else {
        Point::new(f32::MIN, f32::MIN)
    }
}

fn distance(a: Point, b: Point) -> f32 {
    (a.x - b.x).hypot(a.y - b.y)
}

impl Interaction {
    pub fn new() -> Self {
        Self {
            hover: None,
            under: None,
            pressed: None,
            focus: None,
            focus_visible: false,
            pending_focus: None,
            focus_asked: false,
            painted_return: None,
            hover_frames: 0,
            dismissed: None,
            secondary: None,
            middle: None,
            press_clicks: 0,
            drag: None,
            drop_hover: None,
            dropped: None,
            last_click: None,
            edges: Vec::new(),
            downs: Vec::new(),
            overlays: Vec::new(),
            overlay_rects: Vec::new(),
            tabs_in: None,
            suspended: Vec::new(),
        }
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            hover: self.hover,
            pressed: self.pressed,
            focus: self.focus,
            focus_visible: self.focus_visible,
            drag: self.drag,
            drop_hover: self.drop_hover,
            edges: self.edges.len(),
        }
    }

    /// The `HIT` node under `at`, if the topmost thing there is one.
    pub fn target(table: &Table, at: Point) -> Option<Id> {
        Self::target_for_hit(table, table.hit(at)?)
    }

    /// The actionable id of a node already found by `Table::hit`.
    pub fn target_for_hit(table: &Table, i: usize) -> Option<Id> {
        table.has(i, flag::HIT).then(|| table.id(i))
    }

    /// Hover follows the pointer, except that a pressed node captures it.
    fn retarget(&mut self, under: Option<Id>) {
        self.under = under;
        self.hover = match self.pressed {
            Some(p) => (under == Some(p)).then_some(p),
            None => under,
        };
        self.drop_hover = self.dragging_payload().then_some(under).flatten();
    }

    /// Whether a drag that started carries a payload.
    fn dragging_payload(&self) -> bool {
        self.drag
            .is_some_and(|d| d.started && !d.ended && d.payload.is_some())
    }

    pub(crate) fn dragging(&self, owner: Option<Id>) -> bool {
        self.drag
            .is_some_and(|drag| Some(drag.id) == owner && drag.started)
    }

    /// Routes a pointer event using the presented hit and reports a visual change.
    pub fn pointer(
        &mut self,
        table: &Table,
        input: &mut Input,
        p: &Pointer,
        threshold: f32,
        order: usize,
        hit: Option<usize>,
    ) -> bool {
        let before = self.snapshot();
        let at = point(p.position);
        let under = hit.and_then(|i| Self::target_for_hit(table, i));
        input.modifiers = p.modifiers;
        match p.kind {
            PointerKind::Moved | PointerKind::Entered => {
                input.pointer = Some(at);
                if let (Some(_), Some(d)) = (self.pressed, &mut self.drag) {
                    d.current = at;
                    d.started = d.started_at(at, threshold);
                }
                self.retarget(under);
            }
            PointerKind::Left => {
                input.pointer = None;
                self.hover = None;
                self.drop_hover = None;
            }
            PointerKind::Down => {
                input.pointer = Some(at);
                self.downs.push(at);
                match p.button {
                    Some(Button::Left) | None => self.press(table, hit, at, p.clicks),
                    Some(Button::Right) => {
                        self.secondary = under;
                        self.retarget(under);
                    }
                    Some(Button::Other(2)) => {
                        self.middle = under;
                        self.retarget(under);
                    }
                    Some(Button::Other(_)) => self.retarget(under),
                }
            }
            PointerKind::Up => {
                input.pointer = Some(at);
                match p.button {
                    Some(Button::Left) | None => self.release(under, at, threshold, order),
                    Some(Button::Right) => {
                        if let Some(id) = self.secondary.take().filter(|&s| Some(s) == under) {
                            self.edges.push((id, Edge::Secondary, order));
                        }
                        self.retarget(under);
                    }
                    Some(Button::Other(2)) => {
                        if let Some(id) = self.middle.take().filter(|&m| Some(m) == under) {
                            self.edges.push((id, Edge::Middle, order));
                        }
                        self.retarget(under);
                    }
                    Some(Button::Other(_)) => self.retarget(under),
                }
            }
        }
        before != self.snapshot()
    }

    fn press(&mut self, table: &Table, hit: Option<usize>, at: Point, clicks: u8) {
        let target = hit.filter(|&i| table.has(i, flag::HIT));
        self.pressed = target.map(|i| table.id(i));
        self.press_clicks = clicks;
        self.hover = self.pressed;
        let immediate = target.is_some_and(|i| table.has(i, flag::DRAG_HANDLE));
        self.drag = self.pressed.map(|id| DragState {
            id,
            start: at,
            current: at,
            reported: at,
            started: false,
            immediate,
            ended: false,
            payload: None,
            released_on: None,
        });
        if !immediate {
            self.focus_visible = false;
            // resolve focus before later key and text events are targeted.
            self.focus = target.and_then(|at| {
                let proxy = table.decl[at]
                    .pointer_focus
                    .and_then(|id| table.find(id))
                    .filter(|&i| table.has(i, flag::FOCUS))
                    .filter(|&i| {
                        table
                            .modal_root()
                            .is_none_or(|root| (root..table.end(root)).contains(&i))
                    });
                proxy
                    .or_else(|| table.has(at, flag::FOCUS).then_some(at))
                    .map(|i| table.id(i))
            });
        }
    }

    pub fn selection_drag_only(&self, at: Point, threshold: f32, kind: PointerKind) -> bool {
        self.drag.is_some_and(|drag| {
            drag.payload.is_none() && (kind == PointerKind::Moved || drag.started_at(at, threshold))
        })
    }

    pub fn primary_click(&self, target: Option<Id>, at: Point, threshold: f32) -> Option<Id> {
        self.pressed.filter(|id| {
            target == Some(*id)
                && !self
                    .drag
                    .as_ref()
                    .is_some_and(|drag| drag.started_at(at, threshold))
        })
    }

    fn release(&mut self, under: Option<Id>, at: Point, threshold: f32, order: usize) {
        let Some(pressed) = self.pressed.take() else {
            return;
        };
        let started = self.drag.as_mut().is_some_and(|d| {
            d.current = at;
            d.started = d.started_at(at, threshold);
            d.ended = true;
            d.started
        });
        if started {
            if let Some(d) = &mut self.drag {
                match d.payload {
                    Some(payload) => self.dropped = under.map(|id| (id, payload)),
                    None => d.released_on = under,
                }
            }
        } else {
            self.drag = None;
            if under == Some(pressed) {
                self.edges.push((pressed, Edge::Click, order));
                if self.press_clicks >= 2 && self.last_click == Some(pressed) {
                    self.edges.push((pressed, Edge::Double, order));
                }
                self.last_click = Some(pressed);
            }
        }
        self.drop_hover = None;
        self.retarget(under);
    }

    /// Sets the payload of the drag in progress. The first one comes after
    /// the pointer was resolved, so it catches up with a target already
    /// under the pointer or the release. Returns whether that needs a
    /// frame, for targets declared earlier in this one: every target can
    /// show that a drag goes on, wherever the pointer is.
    pub fn set_payload(&mut self, payload: u64, pointer_inside: bool) -> bool {
        let Some(d) = &mut self.drag else {
            return false;
        };
        if d.payload.replace(payload).is_some() {
            return false;
        }
        if d.ended {
            return d.released_on.is_some();
        }
        self.drop_hover = self.under.filter(|_| pointer_inside);
        d.started
    }

    /// What a drop target at `id` sees: `None` when no drag carries a
    /// payload.
    pub fn drop_state(&self, id: Id) -> Option<DropState> {
        if let Some((target, payload)) = self.dropped {
            return Some(DropState {
                hovered: false,
                released: target == id,
                payload,
            });
        }
        if !self.dragging_payload() {
            return None;
        }
        let payload = self.drag.and_then(|d| d.payload)?;
        Some(DropState {
            hovered: self.drop_hover == Some(id),
            released: false,
            payload,
        })
    }

    /// Whether a pointer button went down since the last frame outside
    /// the subtree of `id` and outside the floats anchored to it, in the
    /// frame `table` shows.
    pub fn pressed_outside(&self, table: &Table, id: Id) -> bool {
        if self.downs.is_empty() {
            return false;
        }
        let inside = |root: usize, p: Point| {
            (root..table.end(root)).any(|i| table.clip[i].contains(p) && table.rect(i).contains(p))
        };
        let own = table.find(id);
        self.downs.iter().any(|&p| {
            let in_own = own.is_some_and(|i| inside(i, p));
            let in_float = table
                .floats
                .iter()
                .any(|f| f.anchor.node() == Some(id) && inside(f.node as usize, p));
            !in_own && !in_float
        })
    }

    /// A key event: Tab moves focus, Enter and Space click the focused
    /// node, Escape dismisses a modal float, the rest is for the
    /// application.
    pub fn key(&mut self, table: &Table, input: &mut Input, k: &KeyEvent, order: usize) -> Routed {
        let before = self.snapshot();
        input.modifiers = k.modifiers;
        let down = k.state == KeyState::Down;
        if down {
            self.focus_visible = true;
        }
        let plain = !(k.modifiers.ctrl() || k.modifiers.alt() || k.modifiers.meta());
        let modal = table.modal_root();
        let focus = self.focus_in_modal(table, modal);
        let focused = focus.and_then(|id| table.find(id));
        match k.key {
            Key::Tab if plain => {
                let next = self.tab_focus(table, focus, !k.modifiers.shift());
                if next.is_none() {
                    return Routed::ToApp { target: focus };
                }
                if down {
                    self.focus = next;
                }
            }
            // a text field takes Enter and Space itself
            Key::Enter | Key::Space
                if plain
                    && focused.is_some_and(|i| {
                        (table.has(i, flag::HIT)
                            || table.has(i, flag::PAINTED_BUTTON) && table.has(i, flag::FOCUS))
                            && !matches!(
                                table.decl[i].role,
                                Role::TextField | Role::SecureTextField
                            )
                    }) =>
            {
                if let (true, Some(id)) = (down && !k.repeat, focus) {
                    self.edges.push((id, Edge::Click, order));
                    self.last_click = Some(id);
                }
            }
            Key::Escape if modal.is_some() => {
                if let (true, Some(root)) = (down, modal) {
                    self.dismissed = Some(table.id(root));
                }
            }
            _ => return Routed::ToApp { target: focus },
        }
        Routed::Consumed {
            changed: before != self.snapshot(),
            stationary: None,
        }
    }

    // a modal confines keys to its subtree, whatever has focus.
    fn focus_in_modal(&self, table: &Table, modal: Option<usize>) -> Option<Id> {
        self.focus.filter(|&id| {
            modal.is_none_or(|m| {
                table
                    .find(id)
                    .is_some_and(|i| (m..table.end(m)).contains(&i))
            })
        })
    }

    fn tab_focus(&self, table: &Table, focus: Option<Id>, forward: bool) -> Option<Id> {
        if focus.is_some() && focus == self.tabs_in {
            return None;
        }
        table.focus_step(self.focus, forward)
    }

    pub fn tab_destination(&self, table: &Table, key: &KeyEvent) -> Option<Id> {
        if key.state != KeyState::Down
            || key.key != Key::Tab
            || key.modifiers.ctrl()
            || key.modifiers.alt()
            || key.modifiers.meta()
        {
            return None;
        }
        let focus = self.focus_in_modal(table, table.modal_root());
        self.tab_focus(table, focus, !key.modifiers.shift())
    }

    /// A wheel or trackpad delta.
    pub fn scroll(
        &mut self,
        table: &Table,
        states: &mut StateStore,
        input: &mut Input,
        s: &Scroll,
        line: f32,
        under: Option<Id>,
    ) -> Routed {
        let at = point(s.position);
        input.pointer = Some(at);
        input.modifiers = s.modifiers;
        let before = self.snapshot();
        let retargeted = self.under != under;
        self.retarget(under);
        let Some(i) = table.wheel_target(at) else {
            return Routed::ToApp { target: under };
        };
        if table.has(i, flag::WHEEL) {
            return Routed::ToApp {
                target: Some(table.id(i)),
            };
        }
        if !table.has(i, flag::SCROLL) {
            // a floating layer blocks the wheel for what lies below it
            return Routed::Consumed {
                changed: before != self.snapshot(),
                stationary: None,
            };
        }
        let axis = table.style(i).direction.axis();
        let unit = if s.unit == ScrollUnit::Lines {
            line
        } else {
            1.0
        };
        let (dx, dy) = s.delta;
        // a plain vertical wheel also drives a horizontal scroller, but a
        // sideways swipe does not move a vertical one
        let along = if axis == 0 && dx != 0.0 { dx } else { dy };
        let delta = if along.is_finite() { along * unit } else { 0.0 };
        let scroll = table.scroll_of(i).expect("scroll container");
        let state = states.get::<ScrollState>(&[], table.id(i));
        let next = scroll.clamp(state.offset - f64::from(delta));
        let distance = (next - state.offset).abs();
        state.offset = next;
        // tiny steps can cross a pixel even if no single step would wake a frame.
        let changed = distance > 1e-3
            || before != self.snapshot()
            || (distance > 0.0 && !scroll.same_pixel(next, input.scale.0));
        Routed::Consumed {
            changed,
            stationary: (distance == 0.0 && !changed && !retargeted).then(|| table.id(i)),
        }
    }

    /// Resolves a focus request against `table`, re-resolves hover and
    /// drops state that points at nodes the table lacks (a drag that has
    /// started and carries a payload outlives its node). Returns whether
    /// pressed or focus changed, which needs a frame. Hover that moved is
    /// already right for the overlay about to be painted, but a node that
    /// draws its own hover was built with the old one and needs a frame
    /// too. `chasing` says this frame was drawn for that reason: a node
    /// that leaves the pointer whenever it is hovered would go on forever.
    pub fn refresh(&mut self, table: &mut Table, input: &Input, chasing: bool) -> bool {
        let before = self.snapshot();
        if let Some((node, fallback)) = self.painted_return.take()
            && self.pending_focus.is_none()
        {
            self.focus = [node, fallback]
                .into_iter()
                .find(|&id| table.find(id).is_some_and(|at| table.has(at, flag::FOCUS)));
        }
        let mut asked = None;
        if let Some((id, frames)) = self.pending_focus {
            if table.find(id).is_some() {
                asked = Some(id);
                self.focus = asked;
                self.pending_focus = None;
            } else {
                self.pending_focus = frames.checked_sub(1).map(|f| (id, f));
            }
        }
        if let Some(id) = self.pressed
            && table.find(id).is_none()
            && !self.dragging_payload()
        {
            self.pressed = None;
            self.drag = None;
        }
        if self.focus.is_some_and(|id| {
            table
                .find(id)
                .is_none_or(|at| table.has(at, flag::PAINTED_BUTTON) && !table.has(at, flag::FOCUS))
        }) {
            self.focus = None;
        }
        self.settle_modals(table);
        // a modal refuses focus to what is outside of it, and an app can ask
        // again in every frame
        self.focus_asked = asked.is_some() && self.focus == asked && before.focus != asked;
        if let Some(at) = input.pointer {
            self.retarget(Self::target(table, at));
        }
        // a text field that wrapped or scrolled its text for another width
        // than the layout gave it needs one more frame to do it again
        let mut rewrap = false;
        for o in &self.overlays {
            if !o.marks
                && let Some(i) = table.find(o.viewport)
                && let width = table.size[i][0]
                && o.width
                    .is_none_or(|w| (w - width).abs() > 0.01 && o.whole > w.min(width))
            {
                rewrap = true;
                if table.cached.records.is_empty() {
                    break;
                }
                table.cached.pending_fields.push(i);
            }
        }
        table.cached.finish_fields();
        let draws_hover = |id: Id| {
            table
                .find(id)
                .is_some_and(|at| !table.has(at, flag::HIGHLIGHT | flag::WHEEL))
        };
        let rehover = before.hover != self.hover
            && [before.hover, self.hover]
                .into_iter()
                .flatten()
                .any(draws_hover);
        self.hover_frames = match (rehover, chasing) {
            (true, true) => self.hover_frames.saturating_add(1),
            (true, false) => 1,
            (false, _) => 0,
        };
        before.pressed != self.pressed
            || before.focus != self.focus
            || rewrap
            || (rehover && self.hover_frames <= MAX_HOVER_FRAMES)
    }

    /// Keeps focus inside the topmost modal: focus that lies outside its
    /// subtree is suspended with the modal that took it away, and given
    /// back when that modal is gone.
    fn settle_modals(&mut self, table: &Table) {
        let modals = |m: Id| {
            table
                .floats
                .iter()
                .any(|f| f.modal && table.id(f.node as usize) == m)
        };
        // restore, top first, for the modals that closed
        let mut k = self.suspended.len();
        while k > 0 {
            k -= 1;
            let (id, saved) = self.suspended[k];
            if modals(id) {
                continue;
            }
            self.suspended.remove(k);
            if k < self.suspended.len() {
                // closed under another modal: that one gives it back
                let above = &mut self.suspended[k];
                above.1 = saved.or(above.1);
            } else if self.focus.is_none()
                && let Some(back) = saved.filter(|&b| table.find(b).is_some())
            {
                self.focus = Some(back);
            }
        }
        for f in table.floats.iter().filter(|f| f.modal) {
            let id = table.id(f.node as usize);
            if !self.suspended.iter().any(|&(m, _)| m == id) {
                self.suspended.push((id, None));
            }
        }
        let Some(root) = table.modal_root() else {
            return;
        };
        let outside = self
            .focus
            .and_then(|id| table.find(id))
            .is_some_and(|i| !(root..table.end(root)).contains(&i));
        let top = table.id(root);
        if outside && let Some(top) = self.suspended.iter_mut().find(|(m, _)| *m == top) {
            top.1 = self.focus;
            self.focus = None;
        }
    }

    /// Cancels the press, as when the window loses key focus. A release
    /// over a node that came before the payload is no press any more, and
    /// still becomes a drop.
    pub fn cancel_press(&mut self) -> bool {
        let before = self.snapshot();
        self.pressed = None;
        self.secondary = None;
        self.middle = None;
        self.drag = self.drag.filter(|d| d.released_on.is_some());
        self.drop_hover = None;
        before != self.snapshot()
    }

    /// Whether anything of the frame being built was asked for the node
    /// at `range` of `table`, which is how `interacted_within` reads it.
    pub fn touches(&self, table: &Table, range: std::ops::Range<usize>) -> bool {
        let inside = |id: Option<Id>| {
            id.and_then(|id| table.find(id))
                .is_some_and(|i| range.contains(&i))
        };
        inside(self.hover)
            || inside(self.pressed)
            || inside(self.focus)
            || self.edges.iter().any(|&(id, _, _)| inside(Some(id)))
    }

    /// The order of the node's last activation within the frame.
    pub(crate) fn last_click_order(&self, id: Id) -> Option<usize> {
        self.edges.iter().rev().find_map(|&(target, edge, order)| {
            (target == id && edge == Edge::Click).then_some(order)
        })
    }

    /// The response for a node, from the state the events produced.
    pub fn response(&self, id: Id, rect: Option<Rect>) -> Response {
        let count = |e: Edge| {
            let n = self
                .edges
                .iter()
                .filter(|&&(i, k, _)| i == id && k == e)
                .count();
            u32::try_from(n).unwrap_or(u32::MAX)
        };
        let clicks = count(Edge::Click);
        Response {
            id,
            rect,
            hovered: self.hover == Some(id),
            pressed: self.pressed == Some(id),
            clicks,
            clicked: clicks > 0,
            double_clicked: count(Edge::Double) > 0,
            secondary_clicked: count(Edge::Secondary) > 0,
            middle_clicked: count(Edge::Middle) > 0,
            focused: self.focus == Some(id),
            drag: self.drag.filter(|d| d.id == id && d.started).map(|d| Drag {
                start: d.start,
                current: d.current,
                delta: Point::new(d.current.x - d.reported.x, d.current.y - d.reported.y),
                ended: d.ended,
            }),
        }
    }

    /// Ends a frame's build: clicks are used up, drag deltas restart, a
    /// finished drag goes away.
    pub fn end_frame(&mut self) {
        self.edges.clear();
        self.downs.clear();
        self.dismissed = None;
        self.dropped = None;
        if let Some(d) = &mut self.drag {
            d.reported = d.current;
            if d.ended {
                // targets declared before the source missed a payload set
                // in this frame. let all of them see the drop in the next.
                self.dropped = d.released_on.zip(d.payload);
                self.drag = None;
            }
        }
    }
}
