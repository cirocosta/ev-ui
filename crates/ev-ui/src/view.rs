//! [`SurfaceView`]: a surface shown in a reserved node, with the input
//! every list needs, so that an application does not write it again.
//!
//! One frame, in order: `declare` (during `App::build`) reserves the node
//! with [`Role::List`], applies the frame's scroll and key events to the
//! surface and consumes them, and reports the click and the hit under the
//! pointer; `paint` (during `App::paint`) lays the surface out for the
//! node's rectangle and draws it. Because the events are applied in the
//! build, a wheel step scrolls in the frame it arrives in.
//!
//! Contract:
//!
//! - Scroll: a trackpad or precise wheel delta is applied as it is, in
//!   logical pixels; a notched wheel's lines count `line_height` each.
//!   There is no smoothing and no easing, so the view is where the input
//!   put it. Phases: `MayBegin` carries no delta and is ignored; after
//!   `Cancelled`, momentum is dropped until the next gesture begins.
//! - Keys, when the node has focus: Page Up and Page Down scroll by 90%
//!   of the node's height, Home goes to the first row, End to the tail,
//!   and the arrows scroll by a line.
//! - the view asks for another frame when the UI can advance work. a
//!   worker-owned row wakes only the window waiting for it. pointer
//!   movement over the node still gives a frame for hover and the cursor.
//! - Inline budget: rows in view with no chunk are prepared on the UI
//!   thread for at most `budget` (2 ms by default), cut down to what is
//!   left of the frame's time before its refresh target less `margin`;
//!   never below zero.
//! - Hits: a hit id from a row's chunk with the [`LINK`] bit set marks a
//!   link or button; the cursor is the pointing hand over it.
//!
//! - a click lands on a row the last `paint` presented, even when it has
//!   no matching hit region. `SurfaceHit::present` is false if a snapshot
//!   removed that row. hover can also report precise geometry between
//!   sampled rows while the index is unchanged.
//!
//! - Programmatic scrolling: [`Surface`] never requests a frame, whatever
//!   moves its anchor. The view's own `scroll_to`, `scroll_by`, `reveal`,
//!   `scroll_to_top` and `jump_to_latest` do: each takes the [`Ui`],
//!   [`EventCx`](crate::EventCx) or [`PaintCx`] the caller has, and asks
//!   for a frame through it. Moving the anchor through `surface_mut()`
//!   leaves that to the caller.
//!
//! One ordinary click is reported per frame (the last one).

use std::time::Duration;

use ev_draw::color::Paint;
use ev_draw::frame::Slot;
use ev_draw::geom::{Point, Rect};
use ev_draw::instance::Instance;
use ev_host::{Cursor, Event, Key, KeyEvent, KeyState, PointerKind, ScrollPhase, ScrollUnit};

use crate::LogicalLayoutCx;
use crate::id::Id;
use crate::input::Response;
use crate::paint::PaintCx;
use crate::style::{Role, Sizing};
use crate::surface::selection::{CopyRow, TextSelection};
use crate::surface::{Anchor, Prepare, RowList, Surface, SurfaceHit, SurfaceLayout, SurfaceWork};
use crate::ui::Ui;

/// The bit of a hit id that flags a link or a button: the cursor over it
/// is the pointing hand.
pub const LINK: u64 = 1 << 63;

/// The default most that inline prepares may take in a frame.
pub const DEFAULT_BUDGET: Duration = Duration::from_millis(2);
/// The default time kept free for the renderer, out of the time left.
pub const DEFAULT_MARGIN: Duration = Duration::from_millis(1);
/// The default height of a line, for notched wheels and arrow keys.
pub const DEFAULT_LINE: f32 = 40.0;

/// What can ask for a frame: the context a caller has when it moves a
/// view from code.
pub trait FrameRequest {
    /// Asks for a frame, like the context's own `request_frame`.
    #[track_caller]
    fn request_frame(&mut self);
}

impl FrameRequest for Ui<'_> {
    #[track_caller]
    fn request_frame(&mut self) {
        Ui::request_frame(self);
    }
}

impl FrameRequest for crate::EventCx<'_> {
    fn request_frame(&mut self) {
        crate::EventCx::request_frame(self);
    }
}

impl FrameRequest for PaintCx<'_> {
    #[track_caller]
    fn request_frame(&mut self) {
        PaintCx::request_frame(self);
    }
}

/// A click on a row.
#[derive(Clone, Debug, PartialEq)]
pub struct Click {
    /// Where it landed.
    pub hit: SurfaceHit,
    /// It was the second click of a double click.
    pub double: bool,
}

/// What the view's node and rows saw this frame.
#[derive(Clone, Debug)]
pub struct ViewResponse {
    /// The reserved node's response.
    pub response: Response,
    /// The row and hit region under the pointer, when it is over the node.
    pub hover: Option<SurfaceHit>,
    /// The primary click on a displayed row since the last frame, if any.
    pub click: Option<Click>,
    /// The arrival order and plain text of a selected-text copy request.
    pub selection_copy: Option<(usize, String)>,
    /// Selectable text owns a live drag.
    pub selection_dragging: bool,
}

/// A surface in a reserved node. See the module documentation.
pub struct SurfaceView<L: RowList, P: Prepare<Row = L::Row>> {
    id: Id,
    full: Id,
    surface: Surface<L, P>,
    line_height: f32,
    budget: Duration,
    margin: Duration,
    highlight: Option<Paint>,
    pointer: Option<Point>,
    hover: Option<SurfaceHit>,
    /// A trackpad gesture was cancelled: its momentum is dropped.
    cancelled: bool,
    last: Option<SurfaceLayout>,
    /// Names a row for the layout dump.
    describe: Option<fn(&L::Row) -> String>,
    selection: Option<TextSelection<L>>,
    selection_pointer: Option<Point>,
    // The last frame's effective clip, including application chrome.
    presented_clip: Rect,
    flow_edge: Option<Point>,
    flow_placed: bool,
    selection_scene: Option<Box<crate::surface::scene::SelectionScene>>,
}

/// The inline budget for a frame: at most `max`, and at most what is left
/// of the frame's time after `margin`.
pub fn inline_budget(max: Duration, remaining: Duration, margin: Duration) -> Duration {
    max.min(remaining.saturating_sub(margin))
}

impl<L: RowList, P: Prepare<Row = L::Row>> SurfaceView<L, P> {
    /// A view that shows `surface` in the node `id`.
    pub fn new(id: Id, surface: Surface<L, P>) -> Self {
        Self {
            id,
            full: id,
            surface,
            line_height: DEFAULT_LINE,
            budget: DEFAULT_BUDGET,
            margin: DEFAULT_MARGIN,
            highlight: None,
            pointer: None,
            hover: None,
            cancelled: false,
            last: None,
            describe: None,
            selection: None,
            selection_pointer: None,
            presented_clip: Rect::default(),
            flow_edge: None,
            flow_placed: false,
            selection_scene: None,
        }
    }

    /// The surface, for `set_rows`, folds and scrolling.
    pub fn surface(&self) -> &Surface<L, P> {
        &self.surface
    }

    /// The surface, mutably.
    pub fn surface_mut(&mut self) -> &mut Surface<L, P> {
        &mut self.surface
    }

    /// Whether the view retains a nonempty text selection. This only
    /// checks the endpoints; copy still validates the selected rows.
    pub fn has_selection(&self) -> bool {
        self.selection
            .as_ref()
            .is_some_and(TextSelection::has_range)
    }

    /// Reads the same selection text that the copy command would offer.
    #[cfg(feature = "perf")]
    pub fn measured_selection(&mut self) -> Option<String> {
        self.selection.as_mut()?.copy(&self.surface)
    }

    /// Sets what a line is: the step of a notched wheel and of the arrow
    /// keys.
    pub fn set_line_height(&mut self, height: f32) {
        self.line_height = height;
    }

    /// Sets the inline budget and the margin that is kept from the frame's
    /// remaining time.
    pub fn set_budget(&mut self, max: Duration, margin: Duration) {
        self.budget = max;
        self.margin = margin;
    }

    /// Paints the row under the pointer with `paint` over its background,
    /// under its text; `None` (the default) paints nothing.
    pub fn set_highlight(&mut self, paint: Option<Paint>) {
        self.highlight = paint;
    }

    /// Enables read-only drag selection. The callback appends the separator
    /// after the previous selectable row, if any, and this row's byte range.
    /// It receives whether conditional text was presented for this row and
    /// reports whether the row participates in copying.
    pub fn enable_selection(&mut self, paint: Paint, copy_row: CopyRow<L::Row>) {
        self.selection = Some(TextSelection::new(paint, copy_row));
    }

    /// Sets how a row is named in the layout dump (its kind and the first
    /// words of its text). Only called while tracing is on.
    pub fn set_describe(&mut self, describe: fn(&L::Row) -> String) {
        self.describe = Some(describe);
    }

    /// What the last `paint` found: the scroll position, the rows in view,
    /// the placeholders.
    pub fn layout(&self) -> Option<&SurfaceLayout> {
        self.last.as_ref()
    }

    /// The row and hit under the pointer, as of the last `paint`.
    pub fn hover(&self) -> Option<&SurfaceHit> {
        self.hover.as_ref()
    }

    /// Declares the node (filling its parent) and handles the frame's
    /// input. Call it from `App::build`.
    pub fn declare(&mut self, ui: &mut Ui) -> ViewResponse {
        self.declare_sized(ui, Sizing::GROW, Sizing::GROW)
    }

    /// Like [`SurfaceView::declare`], with the node's size.
    pub fn declare_sized(&mut self, ui: &mut Ui, width: Sizing, height: Sizing) -> ViewResponse {
        self.declare_with_label(ui, width, height, "", None)
    }

    /// Declares the list with a label for its current keyboard target.
    pub fn declare_labeled(&mut self, ui: &mut Ui, label: &str) -> ViewResponse {
        self.declare_with_label(ui, Sizing::GROW, Sizing::GROW, label, None)
    }

    /// Declares the list and offers its retained selection for Copy
    /// shortcuts addressed to `target`, in arrival order. These candidates
    /// do not consume input or write the clipboard: the target's own
    /// field hook decides whether to use a candidate at its exact order.
    /// `target` is the field's fully scoped ID; the buffer is cleared
    /// before this declaration. No candidate is produced for an empty or
    /// invalid range. The field must replay the corresponding Copy event
    /// in order to use it, and owns clipboard publication.
    pub fn declare_with_copy_candidates(
        &mut self,
        ui: &mut Ui,
        width: Sizing,
        height: Sizing,
        target: Id,
        candidates: &mut Vec<(usize, String)>,
    ) -> ViewResponse {
        candidates.clear();
        self.declare_with_label(ui, width, height, "", Some((target, candidates)))
    }

    fn declare_with_label(
        &mut self,
        ui: &mut Ui,
        width: Sizing,
        height: Sizing,
        label: &str,
        candidates: Option<(Id, &mut Vec<(usize, String)>)>,
    ) -> ViewResponse {
        self.full = ui.scoped(self.id);
        let response = ui.reserve_labeled(
            self.id,
            Role::List,
            width,
            height,
            crate::FocusIndicator::Custom,
            label,
        );
        self.read_input(ui, response, true, candidates)
    }

    /// Declares a virtual span in a logical flow. Pointer input and selection
    /// use the last presented rows. The page owns wheel and navigation keys.
    pub fn declare_in_flow(&mut self, ui: &mut Ui) -> ViewResponse {
        let response = self.declare_flow_span(ui);
        self.read_input(ui, response, false, None)
    }

    /// Routes input to the last presented span without declaring a new one.
    /// Call once per frame in the same ID scope as `declare_flow_span`.
    pub fn read_flow_input(&mut self, ui: &mut Ui) -> ViewResponse {
        self.full = ui.scoped(self.id);
        self.read_input(ui, ui.response(self.id), false, None)
    }

    /// Declares the span without replaying input already routed by the caller.
    pub fn declare_flow_span(&mut self, ui: &mut Ui) -> Response {
        self.full = ui.scoped(self.id);
        self.flow_placed = false;
        self.flow_edge = None;
        ui.virtual_span_with(
            self.id,
            self.surface.content_extent(),
            Role::List,
            crate::node::flag::NO_RING | crate::node::flag::TRACK_POINTER,
        )
    }

    #[allow(
        clippy::too_many_lines,
        reason = "keep selection and scroll handling in event order"
    )]
    fn read_input(
        &mut self,
        ui: &mut Ui,
        response: Response,
        scroll_here: bool,
        mut candidates: Option<(Id, &mut Vec<(usize, String)>)>,
    ) -> ViewResponse {
        let view_height = response.rect().map_or(0.0, |r| r.h);
        let mut click_at = None;
        let click_order = ui.last_click_order(self.full);
        let mut selection_copy = None;
        #[cfg(feature = "perf")]
        let measure = crate::selection_measure::observing(ui.window(), Some(self.full))
            .then_some(ui.window());
        // Input here can change the scroll anchor and selection, but cannot
        // replace the presented rows or mutate the model inside this declaration.
        let mut checked_scene = None;
        // Unlike the public event stream, this includes proved asynchronous
        // selection continuations. Only their owning surface may read them.
        for e in &ui.core.events {
            if let Some(selection) = &mut self.selection {
                match &e.event {
                    Event::Pointer(p) => {
                        if let Some(token) = e.selection_scene {
                            if e.press_owner() != Some(self.full) {
                                continue;
                            }
                            let anchor = selection.anchor_row();
                            let current = match checked_scene {
                                Some((checked, current)) if checked == (token, anchor) => current,
                                _ => {
                                    let current =
                                        self.selection_scene.as_mut().is_some_and(|stamp| {
                                            stamp.model_matches(token, anchor, &self.surface)
                                        });
                                    checked_scene = Some(((token, anchor), current));
                                    current
                                }
                            };
                            if !current {
                                // Even a range that existed before this move is
                                // unsafe if folding changed its middle rows.
                                selection.clear(&mut self.surface);
                                continue;
                            }
                        }
                        let suppress = selection.pointer(
                            &mut self.surface,
                            e,
                            p,
                            self.full,
                            #[cfg(feature = "perf")]
                            measure,
                        );
                        if suppress && click_order == Some(e.order) {
                            continue;
                        }
                    }
                    Event::Key(k) if !e.consumed() && selection.has_range() => {
                        if e.target == Some(self.full) && crate::text_field::is_copy(k) {
                            if let Some(text) = selection.copy(&self.surface) {
                                selection_copy = Some((e.order, text));
                            } else {
                                selection.clear(&mut self.surface);
                            }
                            e.consume();
                        } else if !ui.core.input_suppressed
                            && let Some((target, copies)) = candidates.as_mut()
                            && e.target == Some(*target)
                            && crate::text_field::is_copy(k)
                            && let Some(text) = selection.copy(&self.surface)
                        {
                            copies.push((e.order, text));
                        }
                    }
                    _ => {}
                }
            }
            if e.target != Some(self.full) {
                continue;
            }
            // the toolkit marks the primary release of an interactive node
            // consumed (the surface is one), and a click is that release
            if e.consumed() && !matches!(&e.event, Event::Pointer(_)) {
                continue;
            }
            match &e.event {
                Event::Scroll(s) if scroll_here => {
                    self.scroll(s);
                    e.consume();
                }
                Event::Key(k) if scroll_here && k.state == KeyState::Down => {
                    if self.key(k, view_height) {
                        e.consume();
                    }
                }
                Event::Pointer(p) if p.kind == PointerKind::Up && click_order == Some(e.order) => {
                    click_at = Some(Point::new(p.position.0, p.position.1));
                }
                _ => {}
            }
        }
        self.track_selection_drag(ui, &response);
        self.pointer = if response.hovered() {
            ui.input().pointer
        } else {
            None
        };
        let in_clip = |point: &Point| self.presented_clip.contains(*point);
        self.hover = self
            .pointer
            .filter(in_clip)
            .and_then(|p| self.surface.hit(p));
        if self
            .hover
            .as_ref()
            .and_then(|h| h.hit)
            .is_some_and(|h| h & LINK != 0)
        {
            ui.set_cursor(Cursor::PointingHand);
        } else if let Some(point) = self.pointer
            && let Some(selection) = &self.selection
            && self.surface.contains_selectable_text(point, selection.clip)
        {
            ui.set_cursor(Cursor::IBeam);
        }
        let click = click_at
            .filter(|_| response.clicked())
            .filter(in_clip)
            .and_then(|at| self.surface.shown_hit(at))
            .map(|hit| Click {
                hit,
                double: response.double_clicked(),
            });
        ViewResponse {
            response,
            hover: self.hover.clone(),
            click,
            selection_copy,
            selection_dragging: self.selection_pointer.is_some(),
        }
    }

    /// The clip through which the previous paint presented its rows.
    pub fn presented_clip(&self) -> Rect {
        self.presented_clip
    }

    fn track_selection_drag(&mut self, ui: &Ui<'_>, response: &Response) {
        if let Some(selection) = &mut self.selection
            && (selection.press_epoch != ui.press_epoch()
                || ui.pressed() != Some(self.full)
                || !selection.can_extend(&self.surface))
        {
            selection.stop_drag();
        }
        self.selection_pointer = response
            .drag()
            .filter(|drag| !drag.ended && self.selection.as_ref().is_some_and(|s| s.tracking))
            .map(|drag| drag.current);
        if self.selection_pointer.is_some() {
            self.surface.hold_tail();
        }
    }

    /// Moves the surface's anchor and asks for a frame through `cx`.
    pub fn scroll_to(&mut self, cx: &mut impl FrameRequest, anchor: Anchor) {
        self.surface.scroll_to(anchor);
        cx.request_frame();
    }

    /// Scrolls by `dy` logical pixels and asks for a frame through `cx`.
    pub fn scroll_by(&mut self, cx: &mut impl FrameRequest, dy: f32) {
        self.surface.scroll_by(dy);
        cx.request_frame();
    }

    /// Scrolls the minimum needed to show row `id`, unfolding its
    /// ancestors, and asks for a frame through `cx`.
    pub fn reveal(&mut self, cx: &mut impl FrameRequest, id: u64) {
        self.surface.reveal(id);
        cx.request_frame();
    }

    /// Goes to the first row and asks for a frame through `cx`.
    pub fn scroll_to_top(&mut self, cx: &mut impl FrameRequest) {
        self.surface.scroll_to_top();
        cx.request_frame();
    }

    /// Goes to the tail (the latest row, which the view then follows) and
    /// asks for a frame through `cx`.
    pub fn jump_to_latest(&mut self, cx: &mut impl FrameRequest) {
        self.scroll_to(cx, Anchor::Tail);
    }

    /// Applies a wheel or trackpad event, as it is.
    fn scroll(&mut self, s: &ev_host::Scroll) {
        match s.phase {
            ScrollPhase::MayBegin => return,
            ScrollPhase::Began | ScrollPhase::None => self.cancelled = false,
            ScrollPhase::Cancelled => {
                self.cancelled = true;
                return;
            }
            ScrollPhase::MomentumBegan | ScrollPhase::Momentum | ScrollPhase::MomentumEnded
                if self.cancelled =>
            {
                return;
            }
            _ => {}
        }
        let lines = if s.unit == ScrollUnit::Lines {
            self.line_height
        } else {
            1.0
        };
        // content that moves down is the view that moves up
        self.surface.scroll_by(-s.delta.1 * lines);
    }

    /// Applies a key; returns whether the view used it. Chords belong to
    /// the application, except the ones that also mean the ends.
    fn key(&mut self, k: &KeyEvent, view_height: f32) -> bool {
        let m = k.modifiers;
        let ends = matches!(k.key, Key::Home | Key::End);
        if m.alt() || !ends && (m.ctrl() || m.meta()) {
            return false;
        }
        match k.key {
            Key::PageUp => self.surface.scroll_by(-0.9 * view_height),
            Key::PageDown => self.surface.scroll_by(0.9 * view_height),
            Key::Up => self.surface.scroll_by(-self.line_height),
            Key::Down => self.surface.scroll_by(self.line_height),
            Key::Home => self.surface.scroll_to_top(),
            Key::End => self.surface.scroll_to(Anchor::Tail),
            _ => return false,
        }
        true
    }

    /// The full layout rectangle, only when some part of it can paint.
    pub fn visible_rect(&self, cx: &PaintCx) -> Option<Rect> {
        let rect = cx.rect(self.full)?;
        (!rect
            .intersect(cx.clip(self.full).unwrap_or_default())
            .is_empty())
        .then_some(rect)
    }

    /// Stages a change to the given visible rectangle without exposing it.
    pub fn stage_reflow(&mut self, cx: &PaintCx, rect: Rect) {
        let (needs_frame, waiting) = self.surface.stage_reflow(rect, cx);
        if let Some(layout) = &mut self.last {
            layout.needs_frame = needs_frame;
            layout.awaiting_worker = waiting;
        }
    }

    /// Whether all staged rows are ready for presentation.
    /// After a change to the rows or viewport, stage again before checking.
    pub fn reflow_ready(&self) -> bool {
        self.surface.reflow_ready()
    }

    /// Publishes the staged rows. Call only after checking all peers' readiness.
    /// If the stage is no longer ready, the previous presentation stays in place.
    pub fn commit_reflow(&mut self) {
        if self.reflow_ready() {
            self.last = Some(self.surface.commit_reflow());
        }
    }

    /// Lays the surface out for the node's rectangle and draws it. Call it
    /// from `App::paint`. a frame it requests for inline work names the
    /// caller in the frame's cause.
    #[track_caller]
    pub fn paint(&mut self, cx: &mut PaintCx) {
        self.paint_with_layout_width_impl(cx, None, false, true, |_, _, chunk, frame, slot| {
            frame.draw(chunk, slot);
        });
        self.note_selection_scene(cx);
    }

    /// Customizes retained chunk append after placement and row clipping.
    #[track_caller]
    pub fn paint_with(
        &mut self,
        cx: &mut PaintCx,
        draw: impl FnMut(
            &Surface<L, P>,
            u64,
            &ev_draw::chunk::Chunk,
            &mut ev_draw::frame::Frame,
            ev_draw::frame::SlotId,
        ),
    ) {
        self.paint_with_layout_width(cx, None, false, draw);
    }

    /// As in [`Self::paint_with`], with an optional width for row layout only.
    /// The node's live rectangle still determines the clip. With `prepared`,
    /// draw the published layout without preparing rows. dense layouts
    /// can sample retained chunks again when the pixel grid changes.
    /// a row that leaves the sample can lose its published chunk. when
    /// it returns, a placeholder covers the gap. the staged replacement
    /// stays hidden until commit.
    #[track_caller]
    pub fn paint_with_layout_width(
        &mut self,
        cx: &mut PaintCx,
        layout_width: Option<f32>,
        prepared: bool,
        draw: impl FnMut(
            &Surface<L, P>,
            u64,
            &ev_draw::chunk::Chunk,
            &mut ev_draw::frame::Frame,
            ev_draw::frame::SlotId,
        ),
    ) {
        self.paint_with_layout_width_impl(cx, layout_width, prepared, false, draw);
    }

    #[track_caller]
    fn paint_with_layout_width_impl(
        &mut self,
        cx: &mut PaintCx,
        layout_width: Option<f32>,
        prepared: bool,
        reserve_batch: bool,
        draw: impl FnMut(
            &Surface<L, P>,
            u64,
            &ev_draw::chunk::Chunk,
            &mut ev_draw::frame::Frame,
            ev_draw::frame::SlotId,
        ),
    ) {
        let Some(rect) = cx.rect(self.full) else {
            return;
        };
        let clip = rect.intersect(cx.clip(self.full).unwrap_or_default());
        self.presented_clip = clip;
        let mut edge = None;
        if let Some(selection) = &mut self.selection {
            selection.clip = clip;
            edge = selection.scroll_edge(&mut self.surface, self.selection_pointer, cx.now());
        }
        if clip.is_empty() {
            self.hover = None;
            self.last = Some(self.surface.collapse());
            return;
        }
        if prepared {
            self.surface.note_worker_progress(cx);
            if let Some((visible, placeholders)) = self.surface.move_presentation(rect, cx.scale())
                && let Some(layout) = &mut self.last
            {
                layout.visible_rows = visible;
                layout.placeholders = placeholders;
            }
        } else {
            let budget = inline_budget(self.budget, cx.remaining(), self.margin);
            let layout_rect = Rect {
                w: layout_width.unwrap_or(rect.w),
                ..rect
            };
            self.last = Some(self.surface.layout_in(cx, layout_rect, budget));
        }
        self.draw_rows(cx, clip, edge, true, |surface, frame| {
            surface.paint_clipped_with(frame, clip, reserve_batch, draw);
        });
    }

    /// Reports held-selection edge motion to the logical page, without
    /// moving the surface. Take it once before work or final placement.
    /// The caller owns clamping, updating the page anchor and requesting
    /// another frame while motion can continue.
    pub fn flow_edge_delta(&mut self, cx: &LogicalLayoutCx<'_>) -> Option<f32> {
        let motion =
            self.selection
                .as_mut()?
                .edge_motion(&self.surface, self.selection_pointer, cx.now);
        self.flow_edge = motion.map(|(point, _)| point);
        motion.map(|(_, delta)| delta)
    }

    /// Publishes a resolved span. Work comes from [`Surface::work_external`].
    /// Read [`Self::layout`] on success to find the presented range.
    ///
    /// # Panics
    /// Panics if this span has not been declared in the resolved page.
    pub fn place_in_flow(&mut self, cx: &mut LogicalLayoutCx<'_>, work: SurfaceWork) -> bool {
        let span = cx.span(self.id).expect("surface span in resolved page");
        let scale = ev_draw::geom::Scale(cx.env.scale);
        let layout = self.surface.place_external(work, span, scale);
        if let Ok(layout) = layout {
            self.flow_placed = true;
            self.last = Some(layout);
        } else {
            self.flow_placed = false;
            self.last = None;
            cx.request_frame();
        }
        self.flow_placed
    }

    /// Draws only a fresh placement. The additional window-space clip
    /// applies to rows, selection, links and next-frame pointer input.
    /// It can remove the area covered by a sticky header. This never
    /// lays out, prepares or changes the page offset.
    pub fn paint_in_flow(&mut self, cx: &mut PaintCx, content_clip: Rect) {
        let placed = std::mem::take(&mut self.flow_placed);
        let clip = if placed && self.surface.external_current() {
            let span = self.surface.shown_viewport();
            let clip = span.intersect(content_clip);
            // a span awaiting its first pixel has no paint or hit area.
            // a caller can pass the span itself or a broader content clip.
            let measuring = span.w > 0.0
                && span.h == 0.0
                && (content_clip == span
                    || (content_clip.x < span.x + span.w
                        && content_clip.contains(Point::new(span.x.max(content_clip.x), span.y))));
            if !clip.is_empty() || measuring {
                self.surface.request_progress(cx);
            }
            clip
        } else {
            if placed {
                cx.request_frame(); // atlas or live rows changed after placement
            } else {
                self.surface.clear_external();
            }
            self.last = None;
            Rect::default()
        };
        self.presented_clip = clip;
        if let Some(selection) = &mut self.selection {
            selection.clip = clip;
        }
        let edge = self.flow_edge.take();
        if clip.is_empty() {
            self.hover = None;
        } else {
            self.draw_rows(cx, clip, edge, false, |surface, frame| {
                surface.paint_clipped(frame, clip);
            });
        }
    }

    /// Notes the presented selection for scene proofs, after a custom
    /// [`Self::paint_with_layout_width`] as [`Self::paint`] does.
    pub fn note_selection_scene(&mut self, cx: &mut PaintCx) {
        use crate::surface::scene::SelectionScene;

        if cx.scene.is_none() {
            return;
        }
        let Some(selection) = &self.selection else {
            return;
        };
        // An absent or clipped view cannot prove a hit. Retire its old token
        // without spending one of the visible views' proof slots.
        if !SelectionScene::eligible(&self.surface, self.presented_clip)
            || cx.rect(self.full).is_none()
        {
            if let Some(scene) = &mut self.selection_scene {
                scene.invalidate();
            }
            return;
        }
        let scale = cx.scale();
        let Some(guard) = cx.scene.as_mut() else {
            return;
        };
        if !guard.reserve_selection() {
            return;
        }
        let scene = self.selection_scene.get_or_insert_with(Box::default);
        if let Some(token) = scene.update(&self.surface, self.presented_clip, scale) {
            guard.note_selection(self.full, token, self.presented_clip, selection.tracking);
        }
    }

    fn draw_rows(
        &mut self,
        cx: &mut PaintCx,
        clip: Rect,
        edge: Option<Point>,
        owns_edge: bool,
        draw: impl FnOnce(&Surface<L, P>, &mut ev_draw::frame::Frame),
    ) {
        draw(&self.surface, cx.frame());
        if let Some(selection) = &mut self.selection {
            #[cfg(feature = "perf")]
            let measure = crate::selection_measure::observing(cx.window(), Some(self.full));
            if let Some(point) = edge {
                #[cfg(feature = "perf")]
                let before = measure.then(|| selection.extent()).flatten();
                if selection.update_edge(&mut self.surface, point) && owns_edge {
                    cx.request_frame();
                }
                #[cfg(feature = "perf")]
                if measure {
                    crate::selection_measure::edge(cx.window(), before, selection.extent());
                }
            }
            #[cfg(feature = "perf")]
            let mut visible = false;
            selection.paint(
                &self.surface,
                cx.frame(),
                #[cfg(feature = "perf")]
                measure.then_some(&mut visible),
            );
            #[cfg(feature = "perf")]
            if measure {
                match selection.extent() {
                    Some(extent) if visible => {
                        crate::selection_measure::painted(cx.window(), extent);
                    }
                    None => crate::selection_measure::cleared(cx.window()),
                    Some(_) if !selection.can_extend(&self.surface) => {
                        crate::selection_measure::cleared(cx.window());
                    }
                    Some(_) => {}
                }
            }
        }
        if let Some(trace) = cx.trace() {
            trace.surfaces.push(crate::trace::report(
                &self.surface,
                self.full,
                self.describe,
            ));
        }
        // the row under the pointer may have moved with the scroll
        self.hover = self
            .pointer
            .filter(|point| clip.contains(*point))
            .and_then(|p| self.surface.hit(p));
        if let Some(paint) = self.highlight {
            let row = self
                .hover
                .as_ref()
                .and_then(|hit| self.surface.presented_rect(hit.id));
            // keep later surfaces' slots stable when the pointer leaves.
            let clip = row.map_or(clip, |row| row.intersect(clip));
            if !clip.is_empty() {
                let slot = cx.frame().slot(Slot::new(Point::default(), clip, 1.0));
                if let Some(row) = row {
                    cx.frame().mid(Instance::quad(row, paint), slot);
                }
            }
        }
    }

    /// The rectangle the view was last laid out in.
    pub fn rect(&self, cx: &PaintCx) -> Option<Rect> {
        cx.rect(self.full)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_budget_is_what_is_left_less_the_margin_and_never_negative() {
        let ms = Duration::from_millis;
        assert_eq!(inline_budget(ms(2), ms(8), ms(1)), ms(2));
        assert_eq!(inline_budget(ms(2), ms(2), ms(1)), ms(1));
        assert_eq!(inline_budget(ms(2), ms(1), ms(1)), Duration::ZERO);
        assert_eq!(inline_budget(ms(2), Duration::ZERO, ms(1)), Duration::ZERO);
    }
}
