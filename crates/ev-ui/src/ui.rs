//! `Ui`: what `App::build` declares into. Every call appends nodes to the
//! frame's flat array; nothing is boxed and no element objects exist.
//!
//! Ids are scoped, and the scope follows the tree: an id passed to any
//! call here names a node inside the enclosing scope, and every node's id
//! is the scope of its children (a container, a clickable, a scroll
//! container, a float), so the same key in two different parents is two
//! different ids. The root scope keeps ids as written; the full id of a
//! node declared as `b` in a top-level container `a` is
//! `Id::within(Id::new("a"), Id::new("b"))`, which is what
//! `Response::id` and `Ui::scoped` return. [`Ui::scope`] adds a scope
//! without a node. [`Ui::absolute_scope`] starts an identity namespace that
//! stays the same when a resource moves between layout parents.
//!
//! The one rule left: the same id twice under the same parent in one frame
//! is a bug of the application. Debug builds panic naming both nodes;
//! release builds give the later node a derived id (`id.with(n)`), so each
//! node still draws its own text, and count it in
//! `FrameStats::duplicate_ids`.
//!
//! Widget calls return a [`Response`] computed before the build from the
//! events since the last frame, so `if ui.button(..).clicked()` works
//! without callbacks. Widgets that handle events themselves read
//! [`Ui::events`] and consume what they use.

use ev_draw::text::{Shaper, TextStyle};
use ev_host::TextInput;
use ev_host::{Cursor, Event, Time, WindowId};

use crate::core::{Core, Spec};
use crate::id::Id;
use crate::input::{DropState, Input, Response, UiEvent};
use crate::node::{Label, NONE, StateClaim, flag};
use crate::style::{Anchor, Edges, Role, Sizing, Style, Truncate};
use crate::theme::Theme;
use ev_draw::geom::Rect;

/// Who draws the focus indicator for a reserved region.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FocusIndicator {
    /// Follow the theme's focus ring policy.
    #[default]
    Theme,
    /// The application indicates focus, for example with a caret.
    Custom,
}

/// The declaration surface of one frame.
pub struct Ui<'f> {
    pub(crate) core: &'f mut Core,
    pub(crate) shaper: &'f dyn Shaper,
    pub(crate) draft_pool: Option<(
        &'f std::sync::Arc<crate::surface::Pool>,
        &'f crate::frame_wake::FrameWake,
    )>,
}

impl Ui<'_> {
    /// Whether this subtree intersects the application's presented viewport.
    /// This is a presentation hint, not input or lifecycle suppression.
    pub fn presentation_visible(&self) -> bool {
        self.core.presentation_visible
    }

    /// Declares a retained offscreen subtree without presentation-only work.
    /// Input, native text ownership and application frame requests remain live.
    /// A hidden enclosing scope stays hidden through nested visible scopes.
    pub fn with_presentation_visible(&mut self, visible: bool, children: impl FnOnce(&mut Ui)) {
        let saved = self.core.presentation_visible;
        self.core.presentation_visible &= visible;
        children(self);
        self.core.presentation_visible = saved;
    }

    /// Whether this declaration may issue programmatic focus requests.
    pub fn focus_requests_allowed(&self) -> bool {
        !self.core.focus_requests_suppressed
    }

    /// The last presented tree, including actual layout ancestry.
    pub fn geometry(&self) -> crate::geometry::Geometry<'_> {
        crate::geometry::Geometry::new(&self.core.prev)
    }

    /// Declares a background pane without accepting programmatic focus
    /// requests. Actual focus, queued input and earlier requests are preserved.
    pub fn without_focus_requests(&mut self, children: impl FnOnce(&mut Ui)) {
        let saved = std::mem::replace(&mut self.core.focus_requests_suppressed, true);
        children(self);
        self.core.focus_requests_suppressed = saved;
    }
    /// builds an underlay without input responses or queued input. The outer
    /// scope cancels presses and field drags, including fields declared later.
    /// Owned pointer, scroll, magnify, key and text events are permanently
    /// removed, so later declarations cannot act on them. Lifecycle delivery
    /// and actual/requested focus are preserved; nested scopes share ownership.
    pub fn without_input(&mut self, build: impl FnOnce(&mut Ui)) {
        self.without_input_preserving_press(&[], build);
    }

    /// Like [`Ui::without_input`], but keep a press already owned by one of
    /// the listed overlay controls, which will be declared outside this scope.
    pub fn without_input_preserving_press(
        &mut self,
        controls: &[Option<Id>],
        build: impl FnOnce(&mut Ui),
    ) {
        self.suppress_input(controls, false, build);
    }

    /// Suppresses underlay interaction on the frame that opens an overlay.
    /// Replay already accepted, targeted text-field keys and IME edits in
    /// arrival order even if the opening click moved focus. These events
    /// are private to the field, not app shortcuts. The caller must
    /// intercept new edits from the moment the overlay opens.
    pub fn without_input_replaying_edits(&mut self, build: impl FnOnce(&mut Ui)) {
        self.suppress_input(&[], true, build);
    }

    fn suppress_input(
        &mut self,
        controls: &[Option<Id>],
        replay_edits: bool,
        build: impl FnOnce(&mut Ui),
    ) {
        let mut events = std::mem::take(&mut self.core.events);
        let mut keys = std::mem::take(&mut self.core.input.keys);
        let suppressed = std::mem::replace(&mut self.core.input_suppressed, true);
        if !suppressed
            && !self
                .core
                .inter
                .pressed
                .is_some_and(|id| controls.contains(&Some(id)))
        {
            self.core.cancel_press();
        }
        // removing a shortcut or a claimed callback cannot remove the
        // boundary before the next replayed edit or the batch end.
        let mut claimed_mark = None;
        events.retain_mut(|event| {
            claimed_mark = event.claimed_mark.or(claimed_mark);
            if replay_edits
                && !suppressed
                && event.target.is_some_and(|id| {
                    event.forwarded
                        || self.core.prev.find(id).is_some_and(|at| {
                            matches!(
                                self.core.prev.decl[at].role,
                                Role::TextField | Role::SecureTextField
                            )
                        })
                })
            {
                let edit = match &event.event {
                    ev_host::Event::Key(key) => crate::text_field::is_replayable_edit(key),
                    ev_host::Event::Text(..) => true,
                    _ => false,
                };
                if edit && event.replay() {
                    event.claimed_mark = claimed_mark.take();
                    return true;
                }
            }
            if event.ime.is_some() {
                claimed_mark = Some(false);
                self.core.ime.needs_resync = true;
            }
            !matches!(
                event.event,
                ev_host::Event::Pointer(_)
                    | ev_host::Event::Scroll(_)
                    | ev_host::Event::Magnify(_)
                    | ev_host::Event::Key(_)
                    | ev_host::Event::Text(..)
            )
        });
        self.core.claimed_mark = self.core.claimed_mark.or(claimed_mark);
        // only these accepted edits reach the underlay, never the new overlay.
        if replay_edits && !suppressed {
            std::mem::swap(&mut self.core.events, &mut events);
        }
        build(self);
        if replay_edits && !suppressed {
            std::mem::swap(&mut self.core.events, &mut events);
            events.retain(|event| !event.forwarded);
        }
        self.core.input_suppressed = suppressed;
        self.core.events = events;
        keys.clear();
        self.core.input.keys = keys;
    }

    pub(crate) fn spec<'a>(
        id: Id,
        role: Role,
        flags: u16,
        style: &'a Style,
        label: &'a str,
    ) -> Spec<'a> {
        Spec {
            id,
            role,
            flags,
            style,
            label,
            anchor: None,
            modal: false,
            clip_to: None,
        }
    }

    /// A row or a column, by `style.direction`.
    pub fn container(&mut self, id: Id, style: &Style, children: impl FnOnce(&mut Ui)) {
        self.group(id, Role::None, "", style, children);
    }

    /// A container that is not interactive but has a role and a label, for
    /// menus, dialogs, lists and groups.
    pub fn group(
        &mut self,
        id: Id,
        role: Role,
        label: &str,
        style: &Style,
        children: impl FnOnce(&mut Ui),
    ) {
        self.core.open(&Self::spec(id, role, 0, style, label));
        children(self);
        self.core.close();
    }

    /// Reserves the bounds of a native browser page. When it can take
    /// input, Tab visits it in declaration order without claiming pointer
    /// events or drawing a second focus ring over the native control.
    pub fn native_browser_viewport(&mut self, id: Id, style: &Style, takes_focus: bool) {
        let flags = if takes_focus {
            flag::FOCUS | flag::NO_RING
        } else {
            0
        };
        self.core
            .open(&Self::spec(id, Role::Group, flags, style, "Browser page"));
        self.core.close();
    }

    /// Empty space of the given sizes.
    pub fn spacer(&mut self, width: Sizing, height: Sizing) {
        // ids of spacers come from their position, which is stable while
        // the declaration order is
        let id = self.core.spacers.with(self.core.table.len() as u64);
        let style = Style::default().size(width, height);
        self.core.open(&Self::spec(id, Role::None, 0, &style, ""));
        self.core.close();
    }

    /// Text. It is shaped when `text` or `style` differs from last frame's,
    /// and broken into lines (when `wrap`) only when its width changed.
    pub fn label(&mut self, id: Id, text: &str, style: &TextStyle, wrap: bool) {
        self.text_node(id, text, style, wrap, Truncate::None);
    }

    /// One line of text that ends with an ellipsis (`…`) when the width
    /// layout gives the node is less than the text's. The label's natural
    /// width is the whole text's, and it can shrink down to the ellipsis,
    /// so a container that is too narrow cuts it. The cut is measured from
    /// the glyph advances of the text's cached shaping, never falls inside
    /// a grapheme cluster, and is redone only when the text, the style's
    /// shape or the width changes: a steady frame shapes and cuts nothing.
    /// The full text stays the node's accessibility label. Text after a
    /// newline is not shown. This keeps the start of the text
    /// (`Truncate::End`); see [`Ui::label_truncating`] for the middle.
    pub fn label_truncated(&mut self, id: Id, text: &str, style: &TextStyle) {
        self.text_node(id, text, style, false, Truncate::End);
    }

    /// Like [`Ui::label_truncated`], with the cut chosen: `Truncate::End`
    /// keeps the start of the text, `Truncate::Middle` its start and its
    /// end with the ellipsis between (a path or a file name), and
    /// `Truncate::None` is a plain one-line label.
    pub fn label_truncating(&mut self, id: Id, text: &str, style: &TextStyle, truncate: Truncate) {
        self.text_node(id, text, style, false, truncate);
    }

    /// Like [`Ui::label_truncated`], with the byte `marks` of `text` in
    /// `mark`'s style (the matches of a query): one shaping, so the cut
    /// and its ellipsis come where the whole text runs out of room,
    /// whatever the style of the characters at the cut. `marks` are
    /// sorted, do not overlap and lie inside the first line of `text`.
    pub fn label_marked(
        &mut self,
        id: Id,
        text: &str,
        style: &TextStyle,
        marks: &[std::ops::Range<usize>],
        mark: &TextStyle,
    ) {
        let marked = crate::text_cache::Marked {
            ranges: marks,
            style: mark,
            styles: &[],
        };
        self.text_with(id, text, style, &marked, false, Truncate::End);
    }

    /// Text whose byte `ranges` are drawn in the parallel `styles`
    /// instead of `style` (the spans of inline Markdown: code, emphasis):
    /// one shaping of the whole text, which wraps as [`Ui::label`] does.
    /// It is shaped again only when the text, a range or a style changed,
    /// so a caller that keeps its ranges and styles between frames costs
    /// a steady frame nothing. `ranges` are sorted and do not overlap.
    pub fn label_styled(
        &mut self,
        id: Id,
        text: &str,
        style: &TextStyle,
        (ranges, styles): (&[std::ops::Range<usize>], &[TextStyle]),
        wrap: bool,
    ) {
        let marked = crate::text_cache::Marked {
            ranges,
            style,
            styles,
        };
        self.text_with(id, text, style, &marked, wrap, Truncate::None);
    }

    fn text_node(&mut self, id: Id, text: &str, style: &TextStyle, wrap: bool, truncate: Truncate) {
        let plain = crate::text_cache::Marked {
            ranges: &[],
            style,
            styles: &[],
        };
        self.text_with(id, text, style, &plain, wrap, truncate);
    }

    fn text_with(
        &mut self,
        id: Id,
        text: &str,
        style: &TextStyle,
        marked: &crate::text_cache::Marked<'_>,
        wrap: bool,
        truncate: Truncate,
    ) {
        let at = self
            .core
            .open(&Self::spec(id, Role::Label, 0, &Style::default(), text));
        let c = &mut *self.core;
        // the node's own id: a repaired duplicate has a derived one
        let full = c.table.decl[at].id;
        // the node at this index in the frame on screen, when it is the
        // same label, names the entry without a lookup
        let hint = c
            .prev
            .decl
            .get(at)
            .filter(|d| d.id == full && d.label != NONE)
            .map(|d| c.prev.labels[d.label as usize].slot);
        let sizes = if marked.ranges.is_empty() {
            c.texts
                .label_truncating(self.shaper, full, hint, text, style, wrap, truncate)
        } else {
            c.texts.label_marked(
                self.shaper,
                (full, hint),
                (text, style, wrap),
                truncate,
                marked,
            )
        };
        let t = &mut c.table;
        t.decl[at].label = u32::try_from(t.labels.len()).unwrap_or(NONE);
        t.hot[at].flags |= flag::TEXT;
        t.labels.push(Label {
            node: u32::try_from(at).unwrap_or(NONE),
            slot: sizes.slot,
            rev: sizes.rev,
            w: sizes.natural,
            min: if wrap {
                -sizes.min_content
            } else {
                sizes.min_content
            },
            h: sizes.height,
        });
        self.core.close();
    }

    /// A button: a clickable row with the theme's look and a label.
    pub fn button(&mut self, id: Id, label: &str) -> Response {
        let t = &self.core.theme;
        let (raised, radius, pad, body) = (t.raised, t.radius, t.padding, t.body);
        let style = Style {
            padding: Edges::xy(pad * 1.5, pad * 0.75),
            fill: Some(raised),
            radius,
            align_main: crate::style::Align::Center,
            align_cross: crate::style::Align::Center,
            ..Style::row()
        };
        self.clickable(id, Role::Button, label, &style, |ui, _| {
            ui.label(Id::new("label"), label, &body, false);
        })
    }

    /// The primitive under buttons, tabs and list items: a container that
    /// takes pointer and keyboard input and gets hover and press overlays.
    /// Its children live in a scope named by `id`.
    ///
    /// When a layout change moves the node under a still pointer, or away
    /// from it, the overlay follows in that frame and no other is drawn.
    /// The response that `children` gets is one frame older. Children that
    /// exist only while the node is hovered belong in [`Ui::control`],
    /// which is built again for the new hover.
    pub fn clickable(
        &mut self,
        id: Id,
        role: Role,
        label: &str,
        style: &Style,
        children: impl FnOnce(&mut Ui, &Response),
    ) -> Response {
        let mut flags = flag::HIT | flag::HIGHLIGHT;
        if role.focusable() {
            flags |= flag::FOCUS;
        }
        let at = self.core.open(&Self::spec(id, role, flags, style, label));
        let response = self.core.response(at);
        children(self, &response);
        self.core.close();
        response
    }

    /// Sets the fully scoped keyboard focus `target` for pointer presses on
    /// the declared `id`. Press, click and keyboard activation keep their owners.
    /// The target may be declared later. A missing, nonfocusable or modal-blocked
    /// target leaves ordinary pointer focus in effect. Returns whether `id` exists.
    pub fn pointer_focus(&mut self, id: Id, target: Id) -> bool {
        let full = self.core.scoped(id);
        let Some(at) = self.core.table.find(full) else {
            return false;
        };
        self.core.table.decl[at].pointer_focus = Some(target);
        true
    }

    /// A pointer handle that preserves keyboard focus and starts dragging on
    /// the first nonzero motion, including motion reported only on release.
    /// An unmoved press still clicks and can double click.
    pub fn drag_handle(&mut self, id: Id, style: &Style) -> Response {
        let at = self.core.open(&Self::spec(
            id,
            Role::None,
            flag::HIT | flag::DRAG_HANDLE,
            style,
            "",
        ));
        let response = self.core.response(at);
        self.core.close();
        response
    }

    /// A clipped container that scrolls along its main axis, for short
    /// content that is not virtual. The offset is retained by id; the
    /// wheel over it is consumed.
    pub fn scroll(&mut self, id: Id, style: &Style, children: impl FnOnce(&mut Ui)) {
        let offset = {
            let full = self.core.scoped(id);
            self.core.scroll_offset(full)
        };
        let style = style.clip();
        let at = self.core.open(&Self::spec(
            id,
            Role::None,
            flag::SCROLL | flag::NO_RING,
            &style,
            "",
        ));
        if let Some(s) = self.core.table.scroll_of_mut(at) {
            s.logical = offset;
        }
        children(self);
        self.core.close();
    }

    /// the retained offset of the scroll container `id` in logical pixels.
    /// layout clamps it to the content. only placement rounds to device pixels.
    #[allow(clippy::cast_possible_truncation)] // match the public layout coordinates
    pub fn scroll_offset_of(&mut self, id: Id) -> f32 {
        let full = self.core.scoped(id);
        self.core.scroll_offset(full) as f32
    }

    /// Sets the retained offset of the scroll container `id` (declared in
    /// the current scope), as the next layout applies it clamped to the
    /// content. For a container that must keep one child in view.
    pub fn set_scroll_offset(&mut self, id: Id, offset: f32) {
        let full = self.core.scoped(id);
        self.core.set_scroll_offset(full, offset);
    }

    /// A modal layer above the tree: like [`Ui::floating`], and input
    /// below it is blocked, Tab stays inside it, and Escape is reported
    /// to its owner as [`Ui::dismissed`]. The topmost modal float wins.
    pub fn modal(&mut self, id: Id, anchor: Anchor, style: &Style, children: impl FnOnce(&mut Ui)) {
        let mut spec = Self::spec(id, Role::Dialog, 0, style, "");
        spec.anchor = Some(anchor);
        spec.modal = true;
        self.core.open(&spec);
        children(self);
        self.core.close();
    }

    /// A layer above the tree, positioned by `anchor`. Later floats are
    /// above earlier ones; input goes to the topmost node under the
    /// pointer, and the float's root blocks what lies below it.
    pub fn floating(
        &mut self,
        id: Id,
        anchor: Anchor,
        style: &Style,
        children: impl FnOnce(&mut Ui),
    ) {
        let mut spec = Self::spec(id, Role::None, 0, style, "");
        spec.anchor = Some(anchor);
        self.core.open(&spec);
        children(self);
        self.core.close();
    }

    /// A visual overlay whose background lets clicks and scrolling reach
    /// the surface beneath it. Declared controls still take their own input.
    pub fn floating_decoration(
        &mut self,
        id: Id,
        anchor: Anchor,
        style: &Style,
        children: impl FnOnce(&mut Ui),
    ) {
        let mut spec = Self::spec(
            id,
            Role::None,
            flag::PASS_POINTER | flag::PASS_WHEEL,
            style,
            "",
        );
        spec.anchor = Some(anchor);
        self.core.open(&spec);
        children(self);
        self.core.close();
    }

    /// Like [`Ui::floating`], and clipped to the rectangle of `clip_to`
    /// (a node declared in the same scope, this frame or the one on
    /// screen): the float cannot draw outside it and takes no input
    /// outside it. For a button that floats over a feed and must not
    /// escape it. A `clip_to` that no frame knows hides the float.
    pub fn floating_clipped(
        &mut self,
        id: Id,
        anchor: Anchor,
        clip_to: Id,
        style: &Style,
        children: impl FnOnce(&mut Ui),
    ) {
        let mut spec = Self::spec(id, Role::None, 0, style, "");
        spec.anchor = Some(anchor);
        spec.clip_to = Some(clip_to);
        self.core.open(&spec);
        children(self);
        self.core.close();
    }

    /// A clipped floating control over scrollable content. Its buttons
    /// take pointer and keyboard input, and the surface below takes the wheel.
    pub fn floating_control(
        &mut self,
        id: Id,
        anchor: Anchor,
        clip_to: Id,
        style: &Style,
        children: impl FnOnce(&mut Ui),
    ) {
        let mut spec = Self::spec(id, Role::None, flag::PASS_WHEEL, style, "");
        spec.anchor = Some(anchor);
        spec.clip_to = Some(clip_to);
        self.core.open(&spec);
        children(self);
        self.core.close();
    }

    /// Adds keyboard access to an already painted pointer target. The
    /// button keeps its exact anchor and only accepts keys when fully visible.
    /// Pass no width when row wrapping is held independently of the clip.
    pub fn painted_button(
        &mut self,
        id: Id,
        label: &str,
        anchor: Anchor,
        surface: (Id, impl Into<Option<f32>>),
        style: &Style,
    ) -> Response {
        let flags = flag::FOCUS | flag::PAINTED_BUTTON | flag::PASS_POINTER | flag::PASS_WHEEL;
        let mut spec = Self::spec(id, Role::Button, flags, style, label);
        spec.anchor = Some(anchor);
        spec.clip_to = Some(surface.0);
        let at = self.core.open(&spec);
        self.core
            .table
            .floats
            .last_mut()
            .expect("button float")
            .painted_width = surface.1.into();
        let response = self.core.response(at);
        self.core.close();
        response
    }

    /// A button that draws its own states: a pointer target that Tab
    /// reaches, like [`Ui::clickable`], without the toolkit's hover and
    /// press overlay. Read [`Ui::hovered`] and [`Ui::pressed`] to choose
    /// the fill.
    pub fn control(
        &mut self,
        id: Id,
        role: Role,
        label: &str,
        style: &Style,
        children: impl FnOnce(&mut Ui, &Response),
    ) -> Response {
        let mut flags = flag::HIT;
        if role.focusable() {
            flags |= flag::FOCUS;
        }
        let at = self.core.open(&Self::spec(id, role, flags, style, label));
        let response = self.core.response(at);
        children(self, &response);
        self.core.close();
        response
    }

    /// An empty rectangle for the application to paint in `paint`: a
    /// surface or an editor. It is a pointer target and wants the wheel.
    pub fn reserve(&mut self, id: Id, role: Role, width: Sizing, height: Sizing) -> Response {
        self.reserve_with(id, role, width, height, FocusIndicator::Theme)
    }

    /// Like [`Ui::reserve`], with a choice of focus indicator.
    pub fn reserve_with(
        &mut self,
        id: Id,
        role: Role,
        width: Sizing,
        height: Sizing,
        focus: FocusIndicator,
    ) -> Response {
        self.reserve_labeled(id, role, width, height, focus, "")
    }

    /// Like [`Ui::reserve_with`], with a semantic label for the painted content.
    pub fn reserve_labeled(
        &mut self,
        id: Id,
        role: Role,
        width: Sizing,
        height: Sizing,
        focus: FocusIndicator,
        label: &str,
    ) -> Response {
        let mut flags = flag::HIT | flag::WHEEL;
        if focus == FocusIndicator::Custom {
            flags |= flag::NO_RING;
        }
        if role.focusable() {
            flags |= flag::FOCUS;
        }
        let style = Style::default().size(width, height);
        let at = self.core.open(&Self::spec(id, role, flags, &style, label));
        let response = self.core.response(at);
        self.core.close();
        response
    }

    /// Reuses the first nonempty range from the previous frame matching
    /// the scoped `id`, `key`, window size, scale, presentation visibility
    /// and whether the parent is in a float. Lookup takes expected constant
    /// time even if the ranges move. A hit skips `children` and copies its
    /// nodes into the current parent. Their ids, styles, texts, retained
    /// state, layout results and paint hashes carry over. The range `id`
    /// adds no node or scope.
    ///
    /// Only ranges visited this frame can be reused next frame. Copying
    /// an outer range skips its nested calls. A range containing a text
    /// field with unfinished wrapping rebuilds until the field catches up.
    /// Logical pages must declare their metadata each frame, so cache
    /// blocks inside the page.
    ///
    /// Contract: `key` must change whenever anything `children` reads
    /// changes (data, theme, anything of the application). The responses
    /// of widgets inside a skipped closure are not observed in that
    /// frame, so the owner folds [`Ui::interacted_within`] into the key
    /// to rebuild the subtree when the user touches it. A field with a
    /// pending text callback or composition change must run even if
    /// interception hid that input. A cached subtree should not depend
    /// on the window size except through layout.
    pub fn cached(&mut self, id: Id, key: u64, children: impl FnOnce(&mut Ui)) {
        let Some(key) = self.core.cache_key(id, key) else {
            children(self);
            return;
        };
        if self.core.copy_cached(key) {
            return;
        }
        let start = self.core.table.cache_position();
        self.core.claim_current_absolute_scope();
        // a copy keeps its ids when it moves. a spacer outside may then be
        // declared at the position that one in here had.
        let outer_spacers = std::mem::replace(&mut self.core.spacers, key.spacers());
        let outer_range = self.core.enter_range();
        children(self);
        self.core.leave_range(outer_range);
        self.core.spacers = outer_spacers;
        self.core.record_cached(key, start);
    }

    /// An id namespace, for repeated groups.
    pub fn scope(&mut self, id: Id, children: impl FnOnce(&mut Ui)) {
        let saved = self.core.push_scope(id);
        children(self);
        self.core.pop_scope(saved);
    }

    /// A window-wide identity namespace independent of the declaring parent.
    /// Moving this subtree between layout parents preserves its widget ids and
    /// state. Layout, clipping and input ancestry still follow those parents.
    /// Use a unique `id` per resource, and declare it at most once per frame.
    /// Hidden resources use [`Ui::retain_absolute_scope`] with the same id.
    pub fn absolute_scope(&mut self, id: Id, children: impl FnOnce(&mut Ui)) {
        let saved = self.core.push_absolute_scope(id);
        children(self);
        self.core.pop_absolute_scope(saved);
    }

    /// Retained state for `id` and type `T`, created with `T::default()`.
    /// It is dropped when no call touched it for two frames (see
    /// [`Ui::set_state_grace`]), unless a scope it lives in is retained
    /// with [`Ui::retain_scope`].
    pub fn state<T: Default + 'static>(&mut self, id: Id) -> &mut T {
        let full = self.core.scoped(id);
        let core = &mut *self.core;
        core.claim_state(StateClaim::Value(full, std::any::TypeId::of::<T>()));
        core.states.get::<T>(&core.chain[core.chain_start..], full)
    }

    /// Keeps all state that lives under the scope `id` (a container or
    /// `scope` of this frame's or an earlier frame's tree) alive for this
    /// frame, whether or not its nodes are declared. Call it every frame
    /// for each inactive tab: its scroll offsets and `state` values then
    /// outlive the tab being hidden for any number of frames. When the
    /// calls stop, the state is dropped after the usual grace period.
    pub fn retain_scope(&mut self, id: Id) {
        let full = self.core.scoped(id);
        self.core.claim_state(StateClaim::Scope(full));
        self.core.states.retain(full);
    }

    /// Keeps state under [`Ui::absolute_scope`] alive while its resource is
    /// hidden. The id is absolute even when called inside another scope.
    /// Stop calling this after close to release the state after its grace.
    pub fn retain_absolute_scope(&mut self, id: Id) {
        self.core.table.state_claims.push(StateClaim::Scope(id));
        self.core.states.retain(id);
    }

    /// Sets how many frames state may go untouched before it is dropped
    /// (default 2, at least 1).
    pub fn set_state_grace(&mut self, frames: u32) {
        self.core.states.set_grace(u64::from(frames));
    }

    /// The id that `id` names in the current scope, as `Response::id` and
    /// `PaintCx::rect` see it.
    pub fn scoped(&self, id: Id) -> Id {
        self.core.scoped(id)
    }

    /// read this frame's input before declaring a node, using its last
    /// presented rectangle. Creates no node and respects [`Ui::without_input`].
    /// Repeated reads return the same response; apply a drag only once per
    /// frame. Declare the node afterward to keep it interactive.
    pub fn response(&self, id: Id) -> Response {
        let full = self.core.scoped(id);
        self.response_full(full)
    }

    /// Reads a response by the full id previously returned by a widget.
    pub fn response_full(&self, full: Id) -> Response {
        self.core.response_for(full, self.core.prev.rect_of(full))
    }

    /// The rectangle of a node in the frame on screen (the last frame).
    pub fn rect(&self, id: Id) -> Option<Rect> {
        self.core.prev.rect_of(self.core.scoped(id))
    }

    /// The scoped node's natural width in the last frame, before it was
    /// fitted to its parent. Explicit sizing limits still apply. This
    /// reads the retained layout and does not shape or lay out text.
    pub fn intrinsic_width(&self, id: Id) -> Option<f32> {
        let at = self.core.prev.find(self.core.scoped(id))?;
        self.core.prev.intrinsic.get(at).map(|size| size[0])
    }

    /// Pointer, modifiers, keys pressed since the last frame, time.
    pub fn input(&self) -> &Input {
        &self.core.input
    }

    /// The theme.
    pub fn theme(&self) -> &Theme {
        &self.core.theme
    }

    /// Asks for another frame after this one: an animation runs. Call it
    /// in every frame that animates; the frames stop when the calls do.
    #[track_caller]
    pub fn request_frame(&mut self) {
        self.core.request = true;
        self.core
            .request_from
            .get_or_insert(std::panic::Location::caller());
    }

    /// Moves keyboard focus to a node. The request is resolved when the
    /// frame commits, so the node may be declared later in this frame or
    /// in the next one; a node that appears in neither is forgotten.
    pub fn focus(&mut self, id: Id) {
        if !self.core.focus_requests_suppressed {
            self.core.inter.pending_focus = Some((self.core.scoped(id), 1));
        }
    }

    /// Forwards keys and plain text commits to a field after a consumed
    /// key's index in [`Ui::events`]. When `through` names the last event to
    /// forward, focus stays with the current owner. Otherwise the field
    /// also takes focus. A commit for an existing mark stays with its
    /// owner or is discarded on focus loss. The caller checks for
    /// unrelated focus changes.
    pub fn route_field_input(&mut self, id: Id, trigger: usize, through: Option<usize>) {
        if self.core.focus_requests_suppressed || self.core.input_suppressed {
            return;
        }
        let to = self.core.scoped(id);
        let mut events = self
            .core
            .events
            .iter_mut()
            .filter(|event| event.is_public());
        let Some(from) = events
            .nth(trigger)
            .filter(|event| event.consumed() && matches!(event.event, Event::Key(_)))
            .and_then(|event| event.target)
        else {
            return;
        };
        if self.core.inter.focus != Some(from) {
            return;
        }
        let count = through.map_or(usize::MAX, |last| last.saturating_sub(trigger));
        for event in events.take(count) {
            if event.target == Some(from)
                && !event.consumed()
                && event.ime.is_none()
                && matches!(
                    event.event,
                    Event::Key(_) | Event::Text(ev_host::TextEvent::Commit(_), _)
                )
            {
                event.target = Some(to);
                event.forwarded = true;
            }
        }
        if through.is_none() {
            if to != from {
                // the mark still belongs to the old owner. its queued
                // updates cannot follow a focus change made during build.
                for event in &self.core.events {
                    if event.ime.is_some() && event.target == Some(from) {
                        event.consume();
                    }
                }
            }
            self.core.inter.focus = Some(to);
            self.core.inter.pending_focus = Some((to, 1));
        }
        self.request_frame();
    }

    /// Moves keyboard focus back to `node`, an id that [`Ui::focused`]
    /// returned (already scoped), when the frame on screen has that node.
    /// Returns whether it has: a node that is gone cannot take focus.
    pub fn focus_node(&mut self, node: Id) -> bool {
        if self.core.prev.rect_of(node).is_none() {
            return false;
        }
        if !self.core.focus_requests_suppressed {
            self.core.inter.pending_focus = Some((node, 1));
        }
        true
    }

    /// Returns focus to a control already declared in this build. A newer
    /// focus request wins, and focus-only stops such as native viewports
    /// cannot be restored through this path.
    pub fn restore_control(&mut self, node: Id, fallback: Option<Id>) -> bool {
        if self.core.focus_requests_suppressed || self.core.inter.pending_focus.is_some() {
            return true;
        }
        let table = &self.core.table;
        let Some(at) = table.find(node).filter(|&at| table.has(at, flag::FOCUS)) else {
            return false;
        };
        if table.has(at, flag::PAINTED_BUTTON) {
            let Some(fallback) = fallback else {
                return false;
            };
            self.restore_painted_button(node, fallback);
        } else if table.has(at, flag::HIT) {
            self.core.inter.pending_focus = Some((node, 0));
        } else {
            return false;
        }
        true
    }

    /// Restores a painted button after layout has resolved its visibility,
    /// or focuses the declared fallback if the button no longer fits.
    pub fn restore_painted_button(&mut self, node: Id, fallback: Id) {
        if !self.core.focus_requests_suppressed {
            self.core.inter.painted_return = Some((node, fallback));
        }
    }

    /// What the frame before did: counters for a status bar. They lag the
    /// frame being built by one.
    pub fn stats(&self) -> &crate::FrameStats {
        &self.core.stats
    }

    /// Input-to-present latency over the recent frames; see
    /// [`Driver::latency`](crate::Driver::latency).
    pub fn latency(&self) -> crate::Latency {
        self.core.latency.summary()
    }

    /// input submission counts through the last poll. see
    /// [`Driver::latency_counts`](crate::Driver::latency_counts).
    pub fn latency_counts(&self) -> crate::LatencyCounts {
        self.core.latency.counts
    }

    /// The timing of this frame: when it began, the refresh it aims for,
    /// the display's interval, and why it comes.
    pub fn frame_time(&self) -> &ev_host::FrameTime {
        &self.core.frame_time
    }

    /// Asks the host to set the window's content size, in logical pixels,
    /// after this frame; the window reports the size it took as a resize.
    /// For a resize sweep in a test or a demo.
    pub fn request_window_size(&mut self, width: f32, height: f32) {
        self.core.resize = Some((width, height));
    }

    /// Replaces the host's menus after this frame: for an application
    /// whose menu keys changed while it ran, since a key equivalent that
    /// the menu still holds runs before the application sees the key.
    pub fn set_menus(&mut self, menus: Vec<ev_host::Menu>) {
        self.core.menus = Some(menus);
    }

    /// Replaces the palette for this frame and the ones after: a theme
    /// switch. Paints are palette indices, so no chunk is rebuilt.
    pub fn set_palette(&mut self, palette: ev_draw::color::Palette) {
        self.core.theme.palette = palette;
    }

    /// Asks for the pixels of this frame, delivered to `App::captured`
    /// with `tag`. If drawing fails, atlas uploads defer it, or a covered
    /// capture cannot finish, the latest request follows the next ready
    /// scene. Capture alone never wakes a covered window. Linux refuses a
    /// frame over 64 MiB, and tells `App::capture_failed`.
    pub fn capture(&mut self, tag: u64) {
        self.core.capture = Some(tag);
    }

    /// Paints layout guides over this frame and the ones after, until
    /// set to `None`: for reading spacing off screenshots. With `None`
    /// the frame is untouched.
    pub fn set_guides(&mut self, guides: Option<crate::Guides>) {
        self.core.guides = guides;
    }

    /// Makes surfaces report the rows they paint, from this frame on, so
    /// that `layout_json` and the guides see inside virtual lists. Chunks
    /// prepared before this keep no shapes (see `ev_draw::chunk::set_trace`).
    pub fn set_trace(&mut self, on: bool) {
        self.core.trace.on = on;
    }

    /// The frame on screen as JSON (see `Driver::layout_json`); this is
    /// the one before the frame being declared, which is the one a
    /// settled screen repeats. Walks the whole table: for a screenshot,
    /// never for a steady frame.
    pub fn layout_json(&self) -> String {
        let mut out = String::new();
        crate::dump::write(
            &self.core.prev,
            &self.core.texts,
            &self.core.trace_prev,
            self.core.input.scale.0,
            &mut out,
        );
        out
    }

    /// The node the pointer is over, as of the events since the last frame.
    pub fn hovered(&self) -> Option<Id> {
        (!self.core.input_suppressed)
            .then_some(self.core.inter.hover)
            .flatten()
    }

    /// The node the primary button went down on and has not come up from.
    pub fn pressed(&self) -> Option<Id> {
        (!self.core.input_suppressed)
            .then_some(self.core.inter.pressed)
            .flatten()
    }

    /// The last activation's order for a full id, comparable to [`UiEvent::order`].
    pub fn last_click_order(&self, id: Id) -> Option<usize> {
        if self.core.input_suppressed {
            return None;
        }
        self.core.inter.last_click_order(id)
    }

    /// The current press cancellation epoch. Widgets with private capture
    /// reconcile queued pointer events first, then this epoch and `pressed`.
    pub fn press_epoch(&self) -> u64 {
        self.core.press_epoch
    }

    /// Focus last moved or acted by key, not by pointer.
    pub fn focus_visible(&self) -> bool {
        !self.core.input_suppressed && self.core.inter.focus_visible
    }

    /// Lets `node` (already scoped, as [`Response::id`] gives it) take a
    /// plain Tab instead of focus traversal until the next frame, while it
    /// has focus: a widget with stops of its own moves through them and
    /// hands focus on with [`crate::geometry::Geometry::focus_step`].
    pub fn keep_tabs(&mut self, node: Id) {
        if self.core.inter.focus == Some(node) {
            self.core.inter.tabs_in = Some(node);
        }
    }

    /// The node holding keyboard focus.
    pub fn focused(&self) -> Option<Id> {
        (!self.core.input_suppressed)
            .then_some(self.core.inter.focus)
            .flatten()
    }

    /// Sets the pointer's shape for this frame, over the one the hovered
    /// node's `Style::cursor` gives. It lasts one frame.
    pub fn set_cursor(&mut self, cursor: Cursor) {
        self.core.cursor = Some(cursor);
    }

    /// The events since the last frame (every pointer button down and up,
    /// moves that changed something, wheel, magnify, keys, text, files,
    /// appearance) in arrival order. A widget that handles one calls
    /// [`UiEvent::consume`]; the application gets the rest in
    /// `App::event` after the build, except pointer moves. Edits replayed
    /// while the underlay is suppressed are private to text fields.
    ///
    /// a built-in scroll container keeps the latest consumed sample in a
    /// run with no offset or interaction change and the same hit, phase,
    /// unit, modifiers and inversion. gesture boundaries stay separate.
    /// at 4,096 entries, stationary samples give way to other input before
    /// the oldest events are evicted. [`crate::App::pre_input`] sees every
    /// wheel sample before routing.
    pub fn events(&self) -> impl Iterator<Item = &UiEvent> {
        self.core
            .events
            .iter()
            .filter(|event| event.is_public() && !(self.core.input_suppressed && event.forwarded))
    }

    /// When the frame started, in the host's timebase.
    pub fn now(&self) -> Time {
        self.core.input.time
    }

    /// The window being built.
    pub fn window(&self) -> WindowId {
        self.core.window
    }

    /// Asks for a frame at `time` (tooltips, caret blink, delays). The
    /// driver keeps the earliest time asked and arms one host timer for
    /// it, so nothing spins frames meanwhile. A time in the past asks for
    /// a frame now. Later times are forgotten: ask again in the frame
    /// that wakes if the application still waits for one.
    #[track_caller]
    pub fn request_frame_at(&mut self, time: Time) {
        let at = &mut self.core.wake_at;
        if at.is_none_or(|(t, _)| time < t) {
            *at = Some((time, std::panic::Location::caller()));
        }
    }

    /// Tells the host's input method where the caret is and what text
    /// surrounds it, for the node `id`, which must hold focus to count.
    /// The driver forwards it after the frame, and sends `None` when no
    /// focused node published one.
    ///
    /// a mark started here owns its updates and terminal callback. the
    /// driver discards the queued transaction if a callback changes
    /// targets. the application maps ranges within its own description.
    pub fn set_text_input(&mut self, id: Id, input: TextInput) {
        self.core.text_input = Some((self.core.scoped(id), input, None));
    }

    /// stages a screen reader snapshot for this scene. `None` clears it.
    /// the latest request waits for a visible submission. a skipped frame
    /// keeps its announcement too. a terminal failure drops the announcement
    /// and waits for new demand without scheduling a retry. submission does
    /// not establish when the pixels reach the screen.
    ///
    /// call when meaning, geometry or focus changes. omitting the call keeps
    /// the previous request, including one awaiting retry. to report a change
    /// to the already submitted scene without drawing, use
    /// [`ev_host::Window::set_semantics`] directly.
    pub fn set_semantics(&mut self, semantics: Option<std::sync::Arc<ev_host::Semantics>>) {
        self.core.semantics = Some(semantics);
    }

    /// Whether a pointer button went down since the last frame outside
    /// node `id`'s subtree and outside the floats anchored to it, which
    /// is how a menu or a popover learns to close.
    pub fn pressed_outside(&self, id: Id) -> bool {
        let id = self.core.scoped(id);
        !self.core.input_suppressed && self.core.inter.pressed_outside(&self.core.prev, id)
    }

    /// What a drop target `id` sees while a drag that carries a payload
    /// runs, and in the frame it ends; `None` when there is no such drag.
    pub fn drop_target(&self, id: Id) -> Option<DropState> {
        if self.core.input_suppressed {
            None
        } else {
            self.core.inter.drop_state(self.core.scoped(id))
        }
    }

    /// Sets the payload of the drag in progress; call it from the
    /// dragging widget while its `Response::drag` is `Some`. Hover keeps
    /// resolving drop targets, and the drag survives its node going away,
    /// until the button goes up. A target that the pointer already reached,
    /// or was released on, learns of it by the next frame.
    pub fn set_drag_payload(&mut self, payload: u64) {
        let inside = self.core.input.pointer.is_some();
        if self.core.inter.set_payload(payload, inside) {
            self.request_frame();
        }
    }

    /// Whether something happened to the node `id` or inside its subtree,
    /// or inside the first range of `Ui::cached` under `id` (hover, press,
    /// focus, a click) according to the frame on screen. It is also true
    /// for an `id` that frame did not have, since nothing is known then.
    /// A cached subtree is not rebuilt, so its widgets' responses are not
    /// seen: fold this into the cache key to rebuild it when the user
    /// touches it.
    pub fn interacted_within(&self, id: Id) -> bool {
        if self.core.input_suppressed {
            return false;
        }
        let id = self.core.scoped(id);
        let t = &self.core.prev;
        let range = match t.cached.first(id) {
            Some(r) => Some(r.start.node as usize..r.end.node as usize),
            None => t.find(id).map(|i| i..t.end(i)),
        };
        // a subtree the frame on screen lacks cannot be told apart from a
        // touched one: assume the worst, so a key built from this rebuilds
        range.is_none_or(|r| self.core.inter.touches(t, r))
    }

    /// Whether Escape asked to close the modal float `id` since the last
    /// frame.
    pub fn dismissed(&self, id: Id) -> bool {
        !self.core.input_suppressed && self.core.inter.dismissed == Some(self.core.scoped(id))
    }
}
