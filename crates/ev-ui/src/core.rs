//! The frame state behind `Ui`: the two node tables (the one being built
//! and the one on screen), the text cache, retained state, interaction
//! state, and the stack of open nodes.
//!
//! All buffers are reused from frame to frame: starting a frame clears
//! them and keeps their capacity, so a steady frame allocates nothing.

use std::collections::VecDeque;

use ev_draw::geom::{Point, Rect, Scale, Size};
use ev_host::{ClipboardImage, Cursor, Event, FrameTime, KeyState, TextInput, Time, WindowId};

use crate::driver::FrameStats;
use crate::id::{Id, ROOT};
use crate::input::{Input, KeyPress, Response, UiEvent};
use crate::interact::Interaction;
use crate::latency::LatencyRing;
use crate::node::{
    CacheKey, CachePosition, CachedRec, Decl, Float, Hot, Label, NONE, SPACER, ScrollNode,
    StateClaim, Table, Unit, UnitKind, flag,
};
use crate::state::{ScrollState, StateStore};
use crate::style::{Anchor, Direction, Role, Sizing, Style};
use crate::text_cache::TextCache;
use crate::theme::Theme;

/// The id of the implicit root node.
const ROOT_NODE: Id = Id::new("ev-ui.root");

/// the identity and accepted mark of a field's published text window.
#[derive(Clone, Copy)]
pub(crate) struct TextSnapshot {
    pub generation: u64,
    pub mark: Option<(usize, usize)>,
}

/// a forwarded mark can precede both focus resolution and the field's
/// first layout. keep its description separate from the current owner's.
pub(crate) struct PendingInput {
    pub claim: crate::logical_flow::TextClaim,
    pub input: TextInput,
    pub snapshot: TextSnapshot,
}

/// What `Core::open` needs to know about a node.
pub(crate) struct Spec<'a> {
    pub id: Id,
    pub role: Role,
    pub flags: u16,
    pub style: &'a Style,
    pub label: &'a str,
    pub anchor: Option<Anchor>,
    pub modal: bool,
    /// For a float: the node that clips it, by the id it was declared
    /// with in the scope of the call.
    pub clip_to: Option<Id>,
}

/// An open node, its paint unit and the scope to restore when it closes.
struct Open {
    index: u32,
    unit: u32,
    scope: Id,
}

const MAX_PASTED_IMAGES: usize = 16;
const MAX_PASTED_BYTES: usize = 128 << 20;

pub(crate) struct ImagePaste {
    pub order: usize,
    pub owner: Id,
    pub image: ClipboardImage,
    /// the text field itself consumed this key as an image paste.
    pub handled_by_field: bool,
    bytes: usize,
}

/// The host's clipboard as the build can see it. The host is not
/// reachable while a frame is built: the driver samples paste shortcuts
/// on arrival and commits the winning copy after the frame.
#[derive(Default)]
pub(crate) struct Clipboard {
    /// Advanced when the user starts a copy, including a deferred one.
    pub generation: u64,
    /// Order of the newest accepted clipboard event in this frame.
    pub order: Option<usize>,
    /// The last host text retained after a frame.
    pub text: Option<String>,
    /// This frame's paste samples are ordered by the input that read them.
    pub pastes: VecDeque<(usize, Option<String>)>,
    /// Text staged for a host write after the frame.
    pub pending: Option<String>,
    /// only image pastes need this storage. keep their original event order
    /// even when stationary wheel samples leave gaps in the queue.
    pub images: Vec<ImagePaste>,
    /// The widgets that take a pasted image, as the last frame declared
    /// them: the driver reads the clipboard's image only while one of
    /// them has the keyboard.
    pub accepted: Vec<crate::Id>,
    /// The widgets declared so far in this frame; they become `accepted`
    /// when it ends, so a widget no longer declared stops taking images.
    pub accepting: Vec<crate::Id>,
}

impl Clipboard {
    pub(crate) fn read_image(
        &mut self,
        order: usize,
        owner: Id,
        read: impl FnOnce() -> Option<ClipboardImage>,
    ) {
        if self.images.len() == MAX_PASTED_IMAGES || !self.accepted.contains(&owner) {
            return;
        }
        // sum the small bounded list so taking or evicting a receipt also
        // returns its budget, without querying the host for its size again.
        let used = self.images.iter().map(|paste| paste.bytes).sum::<usize>();
        if used == MAX_PASTED_BYTES {
            return;
        }
        let Some(image) = read() else {
            return;
        };
        let bytes = image.len();
        if bytes <= MAX_PASTED_BYTES - used {
            self.images.push(ImagePaste {
                order,
                owner,
                image,
                handled_by_field: false,
                bytes,
            });
        }
    }

    pub(crate) fn evict_paste(&mut self, order: usize) {
        if self
            .pastes
            .pop_front_if(|(sample, _)| *sample == order)
            .is_some()
            && self
                .images
                .first()
                .is_some_and(|paste| paste.order == order)
        {
            self.images.remove(0);
        }
    }

    /// Marks the image paste handled and reports whether it was targeted
    /// at this field and it registered for images in this build. An
    /// unregistered or missing receipt does not make the field nonempty.
    pub(crate) fn field_pasted_image(&mut self, order: usize, field: Id) -> bool {
        let Ok(index) = self
            .images
            .binary_search_by_key(&order, |paste| paste.order)
        else {
            return false;
        };
        let paste = &mut self.images[index];
        paste.handled_by_field = true;
        paste.owner == field && self.accepting.contains(&field)
    }

    pub(crate) fn sample_at(&self, order: usize) -> Option<&str> {
        let end = self.pastes.partition_point(|(sample, _)| *sample <= order);
        end.checked_sub(1)
            .map_or(self.text.as_deref(), |i| self.pastes[i].1.as_deref())
    }

    pub(crate) fn forget_paste(&mut self, order: usize) {
        if let Ok(index) = self
            .pastes
            .binary_search_by_key(&order, |(sample, _)| *sample)
        {
            self.pastes[index].1 = None;
        }
        self.text = None;
    }
}

/// latest screen reader update awaiting submission. `Some(None)`
/// clears the host's snapshot. a retry can leave this untouched.
#[allow(
    clippy::option_option,
    reason = "unset, cleared and replaced are three different requests"
)]
pub(crate) type PendingSemantics = Option<Option<std::sync::Arc<ev_host::Semantics>>>;

#[allow(clippy::struct_excessive_bools)] // independent frame and input flags
pub(crate) struct Core {
    /// The frame being built.
    pub table: Table,
    /// The frame on screen: the geometry table input resolves against.
    pub prev: Table,
    pub texts: TextCache,
    pub states: StateStore,
    pub inter: Interaction,
    pub input: Input,
    pub input_suppressed: bool,
    pub focus_requests_suppressed: bool,
    /// host visibility persists across frames, independent of subtree hints.
    pub window_visible: bool,
    pub presentation_visible: bool,
    pub press_epoch: u64,
    pub theme: Theme,
    open: Vec<Open>,
    scope: Id,
    /// The ids of the open nodes and explicit scopes, outermost first.
    pub chain: Vec<Id>,
    /// The first retained ancestor inside the current absolute identity scope.
    pub chain_start: usize,
    /// How many nodes were open where the innermost cached range began, and
    /// how many claims there were.
    range: Option<(usize, usize)>,
    /// Scratch: style indices of the frame on screen to this frame's.
    style_map: Vec<u16>,
    /// The events since the last frame, in arrival order.
    pub events: VecDeque<UiEvent>,
    /// An animation or a state change needs another frame.
    pub request: bool,
    /// The first call that set `request`, when it said.
    pub request_from: Option<&'static std::panic::Location<'static>>,
    /// The earliest time a frame was asked for this frame, and the call
    /// that asked.
    pub wake_at: Option<(Time, &'static std::panic::Location<'static>)>,
    /// The cursor the application set for this frame, over the one the
    /// hovered node's style gives.
    pub cursor: Option<Cursor>,
    /// the description published this frame and, for a field, its generation.
    pub text_input: Option<(Id, TextInput, Option<TextSnapshot>)>,
    /// the field description that owns all ranges queued since the last
    /// frame. the driver drains the queue before accepting more input.
    pub text_snapshot: Option<(Id, TextSnapshot)>,
    pub ime: crate::text_field::ImeBatch,
    pub pending_input: Option<PendingInput>,
    /// when the queue lost field input, whether the evicted prefix left
    /// a mark awaiting its terminal callback.
    pub evicted_mark: Option<bool>,
    /// the mark left by a callback taken by the host or `pre_input` since
    /// the last queued edit. consumed by the next edit or at batch end.
    pub claimed_mark: Option<bool>,
    // the previous declaration that must observe a pending text edit
    // even when its cache key has no visible input to track.
    text_edit_node: Option<usize>,
    pub semantics: PendingSemantics,
    /// A node says its published input method description is the same as
    /// the one before.
    pub text_input_keep: Option<Id>,
    /// The field that ended marked text while keeping the input method.
    pub text_input_end: Option<Id>,
    /// A secret field has the keyboard in this frame: the host is asked
    /// for secure event input while this holds.
    pub secret_focus: bool,
    /// The clipboard, as far as `Ui` can reach it (see `text_field`).
    pub clipboard: Clipboard,
    pub window: WindowId,
    /// What the frame before did, for an application that shows counters.
    pub stats: FrameStats,
    /// Input-to-present samples.
    pub latency: LatencyRing,
    /// A frame capture the application asked for this frame, by tag.
    pub capture: Option<u64>,
    /// Layout guides to paint over the frame, when asked for.
    pub guides: Option<crate::guides::Guides>,
    /// Surfaces report their rows here when on, for the dump and guides.
    pub trace: crate::trace::Trace,
    /// What the frame on screen traced.
    pub trace_prev: Vec<crate::trace::TraceSurface>,
    /// A window size the application asked for this frame.
    pub resize: Option<(f32, f32)>,
    /// The menus the application asked for this frame.
    pub menus: Option<Vec<ev_host::Menu>>,
    /// The timing of the frame being built.
    pub frame_time: FrameTime,
    /// Ids that were declared twice under one parent this frame.
    pub duplicate_ids: u32,
    /// what the ids of spacers declared now derive from
    pub spacers: Id,
    /// Nodes this frame copied from the one before.
    pub nodes_cached: u32,
}

impl Core {
    pub fn new(theme: Theme) -> Self {
        Self {
            table: Table::new(),
            prev: Table::new(),
            texts: TextCache::new(),
            states: StateStore::new(),
            inter: Interaction::new(),
            input: Input::default(),
            input_suppressed: false,
            focus_requests_suppressed: false,
            window_visible: true,
            presentation_visible: true,
            press_epoch: 0,
            theme,
            open: Vec::new(),
            scope: ROOT,
            chain: Vec::new(),
            chain_start: 0,
            range: None,
            style_map: Vec::new(),
            events: VecDeque::new(),
            request: false,
            request_from: None,
            wake_at: None,
            cursor: None,
            text_input: None,
            text_snapshot: None,
            ime: crate::text_field::ImeBatch::default(),
            pending_input: None,
            evicted_mark: None,
            claimed_mark: None,
            text_edit_node: None,
            semantics: None,
            text_input_keep: None,
            text_input_end: None,
            secret_focus: false,
            clipboard: Clipboard::default(),
            window: WindowId(0),
            stats: FrameStats::default(),
            latency: LatencyRing::new(),
            capture: None,
            guides: None,
            trace: crate::trace::Trace::default(),
            trace_prev: Vec::new(),
            resize: None,
            menus: None,
            frame_time: FrameTime::new(Time::default(), Time::default(), 0),
            duplicate_ids: 0,
            spacers: SPACER,
            nodes_cached: 0,
        }
    }

    /// Starts a frame and declares the root, a column as large as the
    /// window.
    pub fn begin(&mut self, size: Size, scale: Scale, now: Time, window: WindowId) {
        self.table.clear();
        self.style_map.clear();
        self.open.clear();
        self.chain.clear();
        self.chain_start = 0;
        self.range = None;
        self.focus_requests_suppressed = false;
        self.presentation_visible = true;
        self.scope = ROOT;
        self.texts.begin();
        self.states.begin();
        self.input.time = now;
        self.input.size = size;
        self.input.scale = scale;
        self.request = false;
        self.request_from = None;
        self.wake_at = None;
        self.cursor = None;
        self.text_input = None;
        self.text_input_keep = None;
        self.text_input_end = None;
        self.secret_focus = false;
        self.clipboard.order = None;
        self.inter.overlays.clear();
        self.inter.overlay_rects.clear();
        self.inter.tabs_in = None;
        self.window = window;
        self.duplicate_ids = 0;
        self.nodes_cached = 0;
        // the keys of the frame are the key presses nobody consumed yet
        self.input.keys.clear();
        let mut text_edit = self.claimed_mark.is_some() || self.ime.needs_resync;
        for e in &self.events {
            text_edit |= e.claimed_mark.is_some()
                || matches!(e.event, Event::Text(..))
                    && self
                        .text_snapshot
                        .is_some_and(|(owner, _)| e.target == Some(owner));
            if let Event::Key(k) = &e.event
                && k.state == KeyState::Down
                && !e.consumed()
            {
                self.input.keys.push(KeyPress {
                    key: k.key,
                    modifiers: k.modifiers,
                    repeat: k.repeat,
                });
            }
        }
        self.text_edit_node = self
            .text_snapshot
            .filter(|_| text_edit)
            .and_then(|(owner, _)| self.prev.find(owner));
        let style = Style {
            direction: Direction::Column,
            width: Sizing::Fixed(size.w),
            height: Sizing::Fixed(size.h),
            ..Style::default()
        };
        self.open(&Spec {
            id: ROOT_NODE,
            role: Role::None,
            flags: 0,
            style: &style,
            label: "",
            anchor: None,
            modal: false,
            clip_to: None,
        });
        // top-level ids stay as the application wrote them
        self.scope = ROOT;
    }

    /// The id `id` names in the current scope.
    pub fn scoped(&self, id: Id) -> Id {
        Id::within(self.scope, id)
    }

    pub fn parent(&self) -> u32 {
        self.open.last().map_or(NONE, |o| o.index)
    }

    /// width available to a full-width child of this new column.
    pub fn column_width(&self, column: &Style) -> Option<f32> {
        crate::layout::column_width(
            &self.table,
            self.open.iter().map(|o| o.index as usize),
            column.sanitized(),
            self.input.scale.0,
        )
    }

    pub fn in_flow(&self) -> bool {
        self.table
            .flows
            .active()
            .last()
            .is_some_and(|flow| self.open.iter().any(|open| open.index == flow.root))
    }

    pub fn push_scope(&mut self, id: Id) -> Id {
        let saved = self.scope;
        self.scope = Id::within(self.scope, id);
        self.chain.push(self.scope);
        saved
    }

    pub fn pop_scope(&mut self, saved: Id) {
        self.chain.pop();
        self.scope = saved;
    }

    pub fn push_absolute_scope(&mut self, id: Id) -> (Id, usize) {
        let saved = (self.scope, self.chain_start);
        self.scope = id;
        self.chain_start = self.chain.len();
        self.chain.push(id);
        self.table.state_claims.push(StateClaim::Scope(id));
        saved
    }

    pub fn claim_current_absolute_scope(&mut self) {
        if self.chain_start > 0 {
            let scope = self.chain[self.chain_start];
            self.table.state_claims.push(StateClaim::Scope(scope));
        }
    }

    /// Marks where a cached range begins; returns the range around it.
    pub fn enter_range(&mut self) -> Option<(usize, usize)> {
        self.range
            .replace((self.open.len(), self.table.state_claims.len()))
    }

    pub fn leave_range(&mut self, outer: Option<(usize, usize)>) {
        self.range = outer;
    }

    /// Records state that a copy of the innermost cached range has to keep.
    /// under a node of the range, that node's id already leads to it. a
    /// value that is read again and again needs one claim, but each range
    /// needs its own.
    pub fn claim_state(&mut self, claim: StateClaim) {
        let claims = &mut self.table.state_claims;
        if let Some((open, start)) = self.range
            && open == self.open.len()
            && claims[start..].last() != Some(&claim)
        {
            claims.push(claim);
        }
    }

    pub fn pop_absolute_scope(&mut self, saved: (Id, usize)) {
        self.pop_scope(saved.0);
        self.chain_start = saved.1;
    }

    /// Opens a node under the innermost open one; returns its index. The
    /// scope is applied to `spec.id`, and the node's id becomes the scope
    /// of its children until it closes.
    pub fn open(&mut self, spec: &Spec) -> usize {
        self.push_node(spec, true)
    }

    /// Declare a node without entering its scope. A leaf's subtree already
    /// ends at the next node, so it needs no matching `close`.
    pub fn leaf(&mut self, spec: &Spec) -> usize {
        self.push_node(spec, false)
    }

    fn push_node(&mut self, spec: &Spec, enter: bool) -> usize {
        if self.in_flow() {
            crate::logical_flow::check_style(spec.style);
        }
        let (parent, inherited) = self.open.last().map_or((NONE, 0), |o| (o.index, o.unit));
        let id = self.scoped(spec.id);
        let mut flags = spec.flags;
        let style = self.table.intern(self.table.len(), spec.style);
        let clip = spec.style.clip;
        let layer = spec.style.layer;
        if spec.anchor.is_some() {
            flags |= flag::FLOAT | flag::IN_FLOAT;
        } else if parent != NONE && self.table.has(parent as usize, flag::IN_FLOAT) {
            flags |= flag::IN_FLOAT;
        }
        if clip {
            flags |= flag::CLIP;
        }
        let start = u32::try_from(self.table.strings.len()).unwrap_or(0);
        self.table.strings.push_str(spec.label);
        let end = u32::try_from(self.table.strings.len()).unwrap_or(0);
        let (at, first) = self.table.push(
            Hot {
                end: u32::try_from(self.table.len() + 1).unwrap_or(u32::MAX),
                flags,
                style,
            },
            Decl {
                id,
                role: spec.role,
                pointer_focus: None,
                clipboard_keys: crate::node::ClipboardKeys::App,
                parent,
                unit: inherited,
                label: NONE,
                text: (start, end),
            },
        );
        let id = match first {
            Some(first) => Self::duplicate(&mut self.table, &mut self.duplicate_ids, at, first),
            None => id,
        };
        let index = u32::try_from(at).unwrap_or(u32::MAX - 1);
        // a float is its own layer; a clip is one too (see the paint module)
        let kind = if parent == NONE {
            Some(UnitKind::Root)
        } else if spec.anchor.is_some() {
            Some(UnitKind::Float)
        } else if clip {
            Some(UnitKind::Clip)
        } else if layer {
            Some(UnitKind::Layer)
        } else {
            None
        };
        let unit = if let Some(kind) = kind {
            self.table.units.push(Unit {
                root: index,
                id,
                kind,
                in_float: flags & flag::IN_FLOAT != 0,
                origin: Point::new(0.0, 0.0),
                clip: Rect::default(),
                reuse: NONE,
            });
            let unit = u32::try_from(self.table.units.len() - 1).unwrap_or(0);
            self.table.decl[at].unit = unit;
            unit
        } else {
            inherited
        };
        if let Some(anchor) = spec.anchor {
            self.add_float(index, anchor, spec.modal, spec.clip_to);
        }
        if flags & flag::SCROLL != 0 {
            self.table.scrolls.push(ScrollNode {
                node: index,
                ..ScrollNode::default()
            });
        }
        if enter {
            self.open.push(Open {
                index,
                unit,
                scope: self.scope,
            });
            self.scope = id;
            self.chain.push(id);
        }
        at
    }

    pub fn cache_key(&self, id: Id, key: u64) -> Option<CacheKey> {
        let parent = self.open.last()?.index as usize;
        Some(CacheKey {
            id: self.scoped(id),
            key,
            in_float: self.table.has(parent, flag::IN_FLOAT),
            presentation_visible: self.presentation_visible,
            window: [self.input.size.w, self.input.size.h].map(f32::to_bits),
            scale: self.input.scale.0.to_bits(),
        })
    }

    /// A logical page must redeclare its own frame metadata. Its blocks
    /// can be copied only directly under a page. Pages never nest and both
    /// pages and blocks are appended in node order, including on copies.
    fn copy_flow_blocks(&mut self, start: u32, end: u32, base: u32) -> bool {
        let pages = self.prev.flows.active();
        let next = pages.partition_point(|page| page.root < start);
        if pages.get(next).is_some_and(|page| page.root < end) {
            return false;
        }
        let Some(page) = pages[..next].last() else {
            return true;
        };
        // discard removes blocks and floats and strips input flags even
        // inside nested caches. a later sibling can still reuse its nodes.
        if page.discarded && (start as usize) < self.prev.end(page.root as usize) {
            return false;
        }
        let first = page.blocks.partition_point(|block| block.node < start);
        let last = page.blocks.partition_point(|block| block.node < end);
        if first == last {
            return true;
        }
        let parent = self.parent();
        let Some(flow) = self
            .table
            .flows
            .active_mut()
            .last_mut()
            .filter(|flow| flow.root == parent)
        else {
            return false;
        };
        for block in &page.blocks[first..last] {
            flow.blocks.push(crate::logical_flow::FrameBlock {
                node: block.node - start + base,
                top: 0.0,
                ..*block
            });
        }
        true
    }

    /// Copies a matching range into the current parent, if possible.
    pub fn copy_cached(&mut self, key: CacheKey) -> bool {
        let Some(&rec) = self.prev.cached.find(key, self.table.cached.records.len()) else {
            return false;
        };
        // keep the record for interaction queries, but let the field
        // advance its wrap or process pending input in an enclosing range.
        let (ps, pe) = (rec.start.node as usize, rec.end.node as usize);
        if rec.pending || self.text_edit_node.is_some_and(|at| (ps..pe).contains(&at)) {
            return false;
        }
        let base = self.table.cache_position();
        if !self.copy_flow_blocks(rec.start.node, rec.end.node, base.node) {
            return false;
        }
        let parent_index = self.parent();
        let shift = |i: u32| i - rec.start.node + base.node;
        let prev = &self.prev;
        let (u0, u1) = (rec.start.unit as usize, rec.end.unit as usize);
        let outer = self.open.last().map_or(0, |o| o.unit);
        for (k, u) in prev.units[u0..u1].iter().enumerate() {
            self.table.units.push(Unit {
                root: shift(u.root),
                reuse: u32::try_from(u0 + k).unwrap_or(NONE),
                ..*u
            });
        }
        // the same two style tables serve every copied range in this frame
        self.style_map.resize(prev.styles.len(), u16::MAX);
        let strings_from = prev.decl[ps].text.0;
        let strings_to = prev.decl[pe - 1].text.1;
        let strings_base = u32::try_from(self.table.strings.len()).unwrap_or(0);
        if strings_from != strings_to {
            self.table
                .strings
                .push_str(&prev.strings[strings_from as usize..strings_to as usize]);
        }
        if base.node == rec.start.node
            && base.unit == rec.start.unit
            && base.label == rec.start.label
            && strings_base == strings_from
            && prev.decl[ps].parent == parent_index
            && prev.decl[parent_index as usize].unit == outer
            && self.table.indexed(prev, ps..pe)
        {
            self.copy_aligned(&rec);
        } else {
            self.copy_relocated(&rec, base, parent_index, outer, strings_base);
        }
        self.finish_copy(rec, base);
        true
    }

    fn copy_relocated(
        &mut self,
        rec: &CachedRec,
        base: CachePosition,
        parent_index: u32,
        outer: u32,
        strings_base: u32,
    ) {
        let prev = &self.prev;
        let (ps, pe) = (rec.start.node as usize, rec.end.node as usize);
        let shift = |i: u32| i - rec.start.node + base.node;
        let (u0, u1) = (rec.start.unit as usize, rec.end.unit as usize);
        let new_u0 = base.unit as usize;
        let strings_from = prev.decl[ps].text.0;
        let mut dups = Vec::new();
        self.table.reserve(pe - ps);
        for (offset, (&h, &decl)) in prev.hot[ps..pe].iter().zip(&prev.decl[ps..pe]).enumerate() {
            let mut dd = decl;
            let at = self.table.len();
            let style = Self::copy_style(
                &mut self.table,
                prev,
                &mut self.style_map,
                h.style,
                ps + offset,
                at,
            );
            dd.parent = if (dd.parent as usize) < ps || (dd.parent as usize) >= pe {
                parent_index
            } else {
                shift(dd.parent)
            };
            let pu = dd.unit as usize;
            dd.unit = if (u0..u1).contains(&pu) {
                u32::try_from(new_u0 + pu - u0).unwrap_or(0)
            } else {
                outer
            };
            dd.text = (
                dd.text.0 + strings_base - strings_from,
                dd.text.1 + strings_base - strings_from,
            );
            if dd.label != NONE {
                let l = prev.labels[dd.label as usize];
                self.texts.touch(l.slot);
                dd.label = u32::try_from(self.table.labels.len()).unwrap_or(NONE);
                self.table.labels.push(Label {
                    node: shift(l.node),
                    ..l
                });
            }
            let hot = Hot {
                end: shift(h.end),
                flags: h.flags,
                style,
            };
            let (at, first) = self.table.push_reserved(hot, dd);
            if let Some(first) = first {
                dups.push((at, first));
            }
        }
        for (at, first) in dups {
            Self::duplicate(&mut self.table, &mut self.duplicate_ids, at, first);
        }
    }

    // Every declaration offset is still valid. Only style indices are
    // frame-local. Keep the same encounter order as the relocating copy.
    #[inline]
    fn copy_aligned(&mut self, rec: &CachedRec) {
        let nodes = rec.start.node as usize..rec.end.node as usize;
        let labels = rec.start.label as usize..rec.end.label as usize;
        let prev = &self.prev;
        if !labels.is_empty() {
            let labels = &prev.labels[labels];
            self.table.labels.extend_from_slice(labels);
            for label in labels {
                self.texts.touch(label.slot);
            }
        }
        let hot = &prev.hot[nodes.clone()];
        let decl = &prev.decl[nodes.clone()];
        // one node per range is common in lists. skip two variable-length copies.
        if let ([h], [d]) = (hot, decl) {
            self.table.decl.push(*d);
            self.table.hot.push(*h);
        } else {
            self.table.decl.extend_from_slice(decl);
            self.table.hot.extend_from_slice(hot);
        }
        for (i, &h) in nodes.zip(hot) {
            let style = Self::copy_style(&mut self.table, prev, &mut self.style_map, h.style, i, i);
            if style != h.style {
                self.table.hot[i].style = style;
            }
        }
    }

    #[inline]
    fn copy_style(
        table: &mut Table,
        prev: &Table,
        map: &mut [u16],
        old: u16,
        from: usize,
        to: usize,
    ) -> u16 {
        let Some(style) = map.get_mut(usize::from(old)) else {
            return table.intern(to, prev.style(from));
        };
        if *style == u16::MAX {
            // A spilled destination stays unmapped: each copied node needs
            // its own spill entry, even when they shared one packed style.
            *style = table.intern(to, &prev.styles[usize::from(old)]);
        }
        *style
    }

    /// Copies the range's side tables and records their new positions.
    fn finish_copy(&mut self, rec: CachedRec, base: CachePosition) {
        let prev = &self.prev;
        if rec.start.float != rec.end.float
            || rec.start.scroll != rec.end.scroll
            || rec.start.overlay != rec.end.overlay
            || prev.cached.duplicate_nodes
            || prev.text_claim.is_some()
            || !prev.flows.active().is_empty()
        {
            self.copy_placement(&rec, base);
        }
        if rec.start.claim != rec.end.claim {
            self.copy_state_claims(&rec);
        }
        self.nodes_cached += rec.end.node - rec.start.node;
        self.table.cached.push(CachedRec {
            start: base,
            end: self.table.cache_position(),
            pending: false,
            copied: true,
            from: rec.start.node,
            key: rec.key,
        });
    }

    #[inline(never)]
    fn copy_placement(&mut self, rec: &CachedRec, base: CachePosition) {
        let prev = &self.prev;
        let (ps, pe) = (rec.start.node as usize, rec.end.node as usize);
        let shift = |i: u32| i - rec.start.node + base.node;
        let floats = if prev.flows.active().is_empty() {
            rec.start.float as usize..rec.end.float as usize
        } else {
            // discarding a page after declaration can remove floats. the
            // survivors stay in node order, even across sibling pages.
            let first = prev.floats.partition_point(|f| f.node < rec.start.node);
            let last = prev.floats.partition_point(|f| f.node < rec.end.node);
            first..last
        };
        for f in &prev.floats[floats] {
            self.table.floats.push(Float {
                node: shift(f.node),
                ..*f
            });
            // layout takes the focus stop away while the button does not
            // fit. start from the declared one, as a rebuild does.
            let hot = &mut self.table.hot[shift(f.node) as usize];
            if hot.flags & flag::PAINTED_BUTTON != 0 {
                hot.flags |= flag::FOCUS;
            }
        }
        for s in &prev.scrolls[rec.start.scroll as usize..rec.end.scroll as usize] {
            let id = prev.decl[s.node as usize].id;
            self.table.scrolls.push(ScrollNode {
                node: shift(s.node),
                logical: self.states.get::<ScrollState>(&[], id).offset,
                ..*s
            });
        }
        // all marks and the caret follow their viewport declaration. in
        // release builds, duplicate node ids can redirect a later field's
        // overlays to the first viewport, outside the declaring range.
        let overlays = if prev.cached.duplicate_nodes {
            &prev.flow_overlays[..]
        } else {
            &prev.flow_overlays[rec.start.overlay as usize..rec.end.overlay as usize]
        };
        for overlay in overlays {
            if prev.cached.duplicate_nodes
                && !prev
                    .find(overlay.viewport)
                    .is_some_and(|at| (ps..pe).contains(&at))
            {
                continue;
            }
            let rects =
                &prev.flow_overlay_rects[overlay.rects.start as usize..overlay.rects.end as usize];
            let mut copied = overlay.clone();
            if !overlay.marks
                && let Some(claim) = prev.text_claim.filter(|c| c.viewport == overlay.viewport)
            {
                copied.caret = if !self.input_suppressed
                    && self.presentation_visible
                    && Some(claim.owner) == self.inter.focus
                {
                    claim.blink(self.input.time).map(|(caret, _)| caret)
                } else {
                    None
                };
            }
            let from = u32::try_from(self.inter.overlay_rects.len()).expect("overlay index");
            self.inter.overlay_rects.extend_from_slice(rects);
            copied.rects =
                from..u32::try_from(self.inter.overlay_rects.len()).expect("overlay index");
            self.inter.overlays.push(copied.clone());
            let from = u32::try_from(self.table.flow_overlay_rects.len()).expect("overlay index");
            self.table.flow_overlay_rects.extend_from_slice(rects);
            copied.rects =
                from..u32::try_from(self.table.flow_overlay_rects.len()).expect("overlay index");
            self.table.flow_overlays.push(copied);
        }
        self.copy_text_claim(ps..pe);
    }

    // only logical flows retain field overlays across cached builds.
    fn copy_text_claim(&mut self, range: std::ops::Range<usize>) {
        let prev = &self.prev;
        if let Some(claim) = prev.text_claim
            && Some(claim.owner) == self.inter.focus
            && prev
                .find(claim.viewport)
                .is_some_and(|at| range.contains(&at) && prev.flows.containing(prev, at).is_some())
            && self.table.text_claim.is_none()
        {
            self.table.text_claim = Some(claim);
            self.text_input_keep = Some(claim.owner);
            self.secret_focus |= claim.secret;
            if claim.wants_tabs {
                self.inter.tabs_in = Some(claim.owner);
            }
            if !self.input_suppressed
                && self.presentation_visible
                && let Some((_, next)) = claim.blink(self.input.time)
                && self.wake_at.is_none_or(|(at, _)| next < at)
            {
                self.wake_at = Some((next, std::panic::Location::caller()));
            }
        }
    }

    fn copy_state_claims(&mut self, rec: &CachedRec) {
        let prev = &self.prev;
        let claims = &prev.state_claims[rec.start.claim as usize..rec.end.claim as usize];
        // even when all state is current, the next copy still needs the claims.
        if !self.states.has_unseen() {
            self.table.state_claims.extend_from_slice(claims);
            return;
        }
        for &claim in claims {
            match claim {
                StateClaim::Value(id, kind) => self.states.touch(id, kind),
                StateClaim::Scope(id) => self.states.retain(id),
            }
            self.table.state_claims.push(claim);
        }
    }

    // by commit, explicit claims and scroll offsets may have accounted for
    // all old values. only unseen values can still need a root scope.
    fn retain_copied_roots(&mut self) {
        for rec in self.table.cached.records.iter().filter(|r| r.copied) {
            // duplicate repair can change the new ids. keep the original roots.
            let mut at = rec.from as usize;
            let end = at + (rec.end.node - rec.start.node) as usize;
            while at < end {
                self.states.retain(self.prev.decl[at].id);
                at = self.prev.end(at);
            }
        }
    }

    /// Records a newly declared range for the next frame to copy.
    pub fn record_cached(&mut self, key: CacheKey, start: CachePosition) {
        let end = self.table.cache_position();
        if end.node == start.node {
            return;
        }
        self.table.cached.push(CachedRec {
            key,
            start,
            end,
            pending: false,
            copied: false,
            from: NONE,
        });
    }

    /// Registers the float rooted at node `index`.
    fn add_float(&mut self, index: u32, anchor: Anchor, modal: bool, clip_to: Option<Id>) {
        let anchor = match anchor {
            // the anchor names a node in the scope of the call
            Anchor::Node {
                id,
                side,
                align,
                offset,
            } => Anchor::Node {
                id: self.scoped(id),
                side,
                align,
                offset,
            },
            Anchor::Inside { id, x, y, offset } => Anchor::Inside {
                id: self.scoped(id),
                x,
                y,
                offset,
            },
            other => other,
        };
        let clip_to = clip_to.map(|id| self.scoped(id));
        self.table.floats.push(Float {
            node: index,
            anchor,
            clip_to,
            painted_width: None,
            modal,
        });
    }

    /// Words that find node `i` in the application: its role and label,
    /// the first labeled node declared in it, and the labels of the nodes
    /// around it, innermost first. For the duplicate-id message: a float
    /// or a container has no label of its own.
    fn describe(table: &Table, i: usize) -> String {
        use std::fmt::Write as _;
        let decl = &table.decl[i];
        let mut out = format!("{:?} {:?}", decl.role, table.label(i));
        let inner = (i + 1..table.decl.len())
            .take_while(|&j| {
                let mut up = table.decl[j].parent;
                while up != NONE && up as usize > i {
                    up = table.decl[up as usize].parent;
                }
                up as usize == i
            })
            .map(|j| table.label(j))
            .find(|label| !label.is_empty());
        if let Some(inner) = inner {
            let _ = write!(out, " holding {inner:?}");
        }
        let mut up = decl.parent;
        let mut shown = 0;
        while up != NONE && shown < 4 {
            let label = table.label(up as usize);
            if !label.is_empty() {
                let _ = write!(out, " in {label:?}");
                shown += 1;
            }
            up = table.decl[up as usize].parent;
        }
        out
    }

    /// The node at `at` shares its id with the earlier node `first`: a
    /// bug of the application. Debug builds stop with both labels;
    /// release builds give this node a derived id, so each node still
    /// has its own text, state and unit. Returns the final id.
    fn duplicate(table: &mut Table, count: &mut u32, at: usize, first: usize) -> Id {
        let id = table.decl[at].id;
        debug_assert!(
            false,
            "duplicate id {id:?}: node {first} ({}) and node {at} ({}) are declared \
             with the same id under the same parent",
            Self::describe(table, first),
            Self::describe(table, at),
        );
        *count += 1;
        table.cached.duplicate_nodes = true;
        let mut occurrence = 1u64;
        loop {
            let derived = id.with(occurrence);
            let index = u32::try_from(at).unwrap_or(u32::MAX - 1);
            if table.repair_duplicate(derived, index) {
                return derived;
            }
            occurrence += 1;
        }
    }

    /// Closes the innermost open node.
    pub fn close(&mut self) {
        let Some(open) = self.open.pop() else {
            debug_assert!(false, "close without open");
            return;
        };
        self.table.hot[open.index as usize].end =
            u32::try_from(self.table.len()).unwrap_or(u32::MAX);
        self.scope = open.scope;
        self.chain.pop();
    }

    /// Finishes the build: closes the root (and anything a panic-free
    /// caller left open, which is a bug).
    pub fn finish_build(&mut self) {
        debug_assert_eq!(self.open.len(), 1, "unbalanced container calls");
        while !self.open.is_empty() {
            self.close();
        }
    }

    /// The response for the node at `at`, from the last frame's
    /// rectangle and this frame's interaction state.
    pub fn response(&self, at: usize) -> Response {
        let id = self.table.id(at);
        let rect = self.prev.find_hint(id, at).map(|j| self.prev.rect(j));
        self.response_for(id, rect)
    }

    /// read interaction state with the same suppression for early and declared nodes.
    pub fn response_for(&self, id: Id, rect: Option<Rect>) -> Response {
        if self.input_suppressed {
            Response {
                id,
                rect,
                hovered: false,
                pressed: false,
                clicks: 0,
                clicked: false,
                double_clicked: false,
                secondary_clicked: false,
                middle_clicked: false,
                focused: false,
                drag: None,
            }
        } else {
            self.inter.response(id, rect)
        }
    }

    // fields can be absent when ownership changes; let each invalidate its own
    // drag on its next declaration, even if the global press already ended.
    pub fn cancel_press(&mut self) -> bool {
        self.press_epoch = self.press_epoch.wrapping_add(1);
        self.inter.cancel_press()
    }

    /// The retained scroll offset of a scroll container.
    pub fn scroll_offset(&mut self, id: Id) -> f64 {
        self.states
            .get::<ScrollState>(&self.chain[self.chain_start..], id)
            .offset
    }

    /// Sets the retained scroll offset of a scroll container.
    pub fn set_scroll_offset(&mut self, id: Id, offset: f32) {
        self.states
            .get::<ScrollState>(&self.chain[self.chain_start..], id)
            .offset = f64::from(offset.max(0.0));
    }

    /// only the owner selected by the completed layout can publish a mark.
    fn resolve_pending_input(&mut self) {
        if let Some(owner) = self.ime.active.filter(|id| Some(*id) != self.inter.focus) {
            // the target lost focus or was never declared. a field that
            // staged a mark needs one build to observe the rejected owner.
            self.request |= self.pending_input.take().is_some();
            self.ime.needs_resync = true;
            self.ime.active = None;
            for event in &self.events {
                if event.forwarded && event.ime.is_some() && event.target == Some(owner) {
                    event.consume();
                }
            }
            return;
        }
        let Some(pending) = self.pending_input.take() else {
            return;
        };
        let claim = pending.claim;
        if self.inter.focus != Some(claim.owner) || self.table.find(claim.viewport).is_none() {
            self.ime.needs_resync = true;
            self.ime.active = None;
            return;
        }
        self.table.text_claim = Some(claim);
        self.text_input_keep = None;
        self.text_input = Some((claim.owner, pending.input, Some(pending.snapshot)));
        self.secret_focus = claim.secret;
        self.inter.tabs_in = claim.wants_tabs.then_some(claim.owner);
    }

    /// Ends the frame's bookkeeping after layout and paint: writes back
    /// logical scroll offsets, drops what nothing used, and swaps the
    /// tables, so the frame just built is the one input resolves against.
    pub fn commit(&mut self) {
        self.resolve_pending_input();
        self.claimed_mark = None;
        for s in &self.table.scrolls {
            let id = self.table.decl[s.node as usize].id;
            self.states.get::<ScrollState>(&[], id).offset = s.logical;
        }
        self.texts.sweep();
        if self.nodes_cached != 0 && self.states.has_unseen() {
            self.retain_copied_roots();
        }
        self.states.sweep();
        std::mem::swap(&mut self.table, &mut self.prev);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_style_capacity_preserves_exact_leaf_styles() {
        use ev_draw::text::FixedShaper;
        let mut core = Core::new(Theme::dark(&FixedShaper));
        core.begin(
            Size::new(320., 240.),
            Scale(1.),
            Time::default(),
            WindowId(1),
        );
        for index in 0..70_000u64 {
            let style = Style::row().pad([0., 1., 2., 3., 4.][usize::try_from(index % 5).unwrap()]);
            let at = core.leaf(&crate::Ui::spec(
                Id::new("overflow").with(index),
                Role::None,
                0,
                &style,
                "",
            ));
            assert_eq!(*core.table.style(at), style, "node {index}");
        }
        assert_eq!(std::mem::size_of::<Hot>(), 8);
    }

    #[test]
    fn distinct_styles_at_packed_capacity_keep_sanitized_bits() {
        use ev_draw::{color::Paint, text::FixedShaper};

        let mut core = Core::new(Theme::dark(&FixedShaper));
        core.begin(
            Size::new(320., 240.),
            Scale(1.),
            Time::default(),
            WindowId(1),
        );
        let emit = |core: &mut Core, index: u16, style: &Style| {
            core.leaf(&crate::Ui::spec(
                Id::new("distinct").with(u64::from(index)),
                Role::None,
                0,
                style,
                "",
            ))
        };
        // The implicit root owns slot 0. All other packed styles are
        // genuinely distinct and exactly representable before sanitization.
        for index in 0..u16::MAX - 1 {
            let style = Style::row().pad(f32::from(index));
            let at = emit(&mut core, index, &style);
            assert_eq!(core.table.hot[at].style, index + 1);
            assert_eq!(*core.table.style(at), style);
        }
        assert_eq!(core.table.styles.len(), usize::from(u16::MAX));
        assert_eq!(core.table.spilled_styles.len(), 0);

        let style = Style::row().pad(f32::from(u16::MAX - 1)).radius(-0.);
        let at = emit(&mut core, u16::MAX - 1, &style);
        assert_eq!(core.table.hot[at].style, u16::MAX);
        assert_eq!(*core.table.style(at), style.sanitized());
        assert_eq!(
            core.table.style(at).radius.to_bits(),
            style.sanitized().radius.to_bits()
        );
        assert_eq!(core.table.spilled_styles.len(), 1);

        let nan = f32::from_bits(0x7fc0_0042);
        let style = Style::row().pad(f32::from(u16::MAX)).shadow(crate::Shadow {
            paint: Paint::indexed(3),
            blur: nan,
            y: -0.,
        });
        let at = emit(&mut core, u16::MAX, &style);
        assert_eq!(core.table.hot[at].style, u16::MAX);
        let mut actual = *core.table.style(at);
        let shadow = actual.shadow.take().expect("the spilled shadow");
        assert_eq!(shadow.blur.to_bits(), nan.to_bits());
        assert_eq!(shadow.y.to_bits(), (-0.0f32).to_bits());
        assert_eq!(shadow.paint, Paint::indexed(3));
        let mut expected = style.sanitized();
        expected.shadow = None;
        assert_eq!(actual, expected);
        assert_eq!(core.table.spilled_styles.len(), 2);
    }

    #[test]
    fn same_tree_requires_exact_spilled_styles() {
        use ev_draw::text::FixedShaper;
        fn frame(core: &mut Core, last: f32) {
            core.begin(
                Size::new(320., 240.),
                Scale(1.),
                Time::default(),
                WindowId(1),
            );
            for index in 0..u16::MAX - 1 {
                let style = Style::row().pad(f32::from(index));
                core.leaf(&crate::Ui::spec(
                    Id::new("prefix").with(u64::from(index)),
                    Role::None,
                    0,
                    &style,
                    "",
                ));
            }
            core.leaf(&crate::Ui::spec(
                Id::new("last"),
                Role::None,
                0,
                &Style::row().pad(last),
                "",
            ));
            core.finish_build();
        }
        let mut a = Core::new(Theme::dark(&FixedShaper));
        let mut b = Core::new(Theme::dark(&FixedShaper));
        frame(&mut a, 70_000.);
        frame(&mut b, 70_000.);
        assert!(a.table.same_tree(&b.table));
        frame(&mut b, 70_001.);
        assert!(a.table.hot == b.table.hot);
        assert!(!a.table.same_tree(&b.table));
    }

    #[test]
    fn spilled_cached_styles_survive_alignment_and_relocation() {
        use ev_draw::text::FixedShaper;
        fn frame(core: &mut Core, prefix: u64, dense: bool, revision: u64) {
            core.begin(
                Size::new(320., 240.),
                Scale(1.),
                Time::default(),
                WindowId(1),
            );
            let mut ui = crate::Ui {
                core,
                shaper: &FixedShaper,
                draft_pool: None,
            };
            for index in 0..prefix {
                let pad = if dense {
                    [0., 1., 2., 3., 4.][usize::try_from(index % 5).unwrap()]
                } else {
                    0.
                };
                let style = Style::row().pad(pad);
                ui.core.leaf(&crate::Ui::spec(
                    Id::new("prefix").with(index),
                    Role::None,
                    0,
                    &style,
                    "",
                ));
            }
            ui.cached(Id::new("range"), revision, |ui| {
                ui.container(Id::new("a"), &Style::row().pad(21.).clip(), |_| {});
                ui.container(Id::new("b"), &Style::row().pad(22.).layer(), |_| {});
                ui.container(Id::new("c"), &Style::row().pad(21.).clip(), |_| {});
            });
            core.finish_build();
            core.table.resize_geometry();
            core.table.size.resize(core.table.len(), [0.; 2]);
            core.commit();
        }
        let mut fast = Core::new(Theme::dark(&FixedShaper));
        let mut reference = Core::new(Theme::dark(&FixedShaper));
        // Keep node offsets aligned while changing packed capacity, relocate
        // a range with only spilled styles, and cross the cap within it.
        for (pass, (prefix, dense)) in [
            (65_534, true),
            (65_534, true),
            (65_534, false),
            (65_534, true),
            (65_535, true),
            (65_533, true),
            (65_530, true),
            (0, false),
            (0, false),
        ]
        .into_iter()
        .enumerate()
        {
            frame(&mut fast, prefix, dense, 0);
            frame(&mut reference, prefix, dense, pass as u64);
            let (a, b) = (&fast.prev, &reference.prev);
            assert_eq!(a.cached.records[0].copied, pass != 0);
            assert_eq!(a.len(), b.len());
            for i in 0..a.len() {
                assert_eq!(a.style(i), b.style(i), "pass {pass}, node {i}");
                assert_eq!(a.hot[i].flags, b.hot[i].flags);
                assert_eq!(a.decl[i].unit, b.decl[i].unit);
            }
            assert_eq!(a.spilled_styles.len(), b.spilled_styles.len());
        }
    }

    #[test]
    fn leaf_and_cached_declarations_match_open_and_close() {
        use crate::{LogicalFlow, Ui};
        use ev_draw::text::FixedShaper;

        fn frame(core: &mut Core, pass: u64, rebuild: bool) {
            let size = Size::new(320., 240.);
            core.begin(size, Scale(1.), Time::default(), WindowId(1));
            let mut ui = Ui {
                core,
                shaper: &FixedShaper,
                draft_pool: None,
            };
            let state = |c: &Core| {
                let open = c.open.last().unwrap();
                let parent = (open.index, open.unit);
                (c.scope, c.chain.clone(), c.chain_start, parent)
            };
            let emit = |ui: &mut Ui, spec: Spec| {
                let saved = state(ui.core);
                if rebuild {
                    ui.core.open(&spec);
                    ui.core.close();
                } else {
                    ui.core.leaf(&spec);
                }
                assert_eq!(state(ui.core), saved);
            };
            let plain = Style::row();
            let leaf = |ui: &mut Ui, name, style: &Style| {
                emit(ui, Ui::spec(Id::new(name), Role::None, 0, style, ""));
            };

            let target = Id::new("target");
            let row = |ui: &mut Ui| {
                leaf(ui, "item", &plain);
                leaf(ui, "target", &plain.clip());
                let mut button = Ui::spec(Id::new("button"), Role::Button, flag::HIT, &plain, "");
                button.anchor = Some(Anchor::below(target));
                button.clip_to = Some(target);
                emit(ui, button);
            };
            let menu = |ui: &mut Ui| {
                ui.absolute_scope(Id::new("resource"), |ui| {
                    if pass == 3 {
                        leaf(ui, "prefix", &plain.layer());
                    }
                    ui.cached(Id::new("row"), if rebuild { pass } else { 0 }, row);
                    leaf(ui, "after", &plain);
                });
            };
            ui.container(Id::new("panel"), &plain.layer(), |ui| {
                ui.container(Id::new("clip"), &plain.clip(), |ui| {
                    ui.scope(Id::new("local"), |ui| {
                        leaf(ui, "target", &plain);
                        let anchor = Anchor::below(target);
                        ui.floating_clipped(Id::new("menu"), anchor, target, &plain, menu);
                    });
                });
            });

            let ids = [Id::new("gap"), Id::new("block")];
            let mut flow = LogicalFlow::new(&ids);
            ui.logical_flow(Id::new("page"), &mut flow, &Style::column().grow(), |ui| {
                let saved = state(ui.core);
                ui.virtual_span(ids[0], 1024., Role::None);
                assert_eq!(state(ui.core), saved);
                ui.flow_block(ids[1], &plain, |ui| leaf(ui, "content", &plain));
            });
            core.finish_build();
            // the next declaration reads the previous response rectangles.
            core.table.resize_geometry();
            core.table.size.resize(core.table.len(), [0.; 2]);
            core.commit();
        }

        let mut fast = Core::new(Theme::dark(&FixedShaper));
        let mut reference = Core::new(Theme::dark(&FixedShaper));
        // warm both index buffers, copy in place, then shift nodes and units.
        for pass in 0..4 {
            frame(&mut fast, pass, false);
            frame(&mut reference, pass, true);
            let (a, b) = (&fast.prev, &reference.prev);
            let range = &a.cached.records[0];
            assert_eq!(range.copied, pass != 0);
            if range.copied {
                assert_eq!(range.start.node != range.from, pass == 3);
            }
            let after = &a.decl[range.end.node as usize];
            assert_eq!(after.unit, a.decl[after.parent as usize].unit);
            assert_eq!(a.units[after.unit as usize].kind, UnitKind::Float);
            assert!(a.same_tree(b));
            assert!(a.hot == b.hot);
            assert!(a.decl == b.decl);
            assert_eq!(a.units.len(), b.units.len());
            for (left, right) in a.units.iter().zip(&b.units) {
                assert_eq!(
                    (left.root, left.kind, left.id),
                    (right.root, right.kind, right.id)
                );
            }
        }
    }

    struct Encoded(usize);

    impl ev_host::ImageSource for Encoded {
        fn size(&self) -> usize {
            self.0
        }

        fn to_vec(&self) -> Vec<u8> {
            panic!("image admission must not copy the bytes")
        }
    }

    #[test]
    fn a_range_claims_a_value_once_however_often_it_is_read() {
        let mut core = Core::new(Theme::dark(&ev_draw::text::FixedShaper));
        let value = |id| StateClaim::Value(Id::new(id), std::any::TypeId::of::<u32>());
        let outer = core.enter_range();
        for _ in 0..100 {
            core.claim_state(value("a"));
        }
        // a range inside has claims of its own
        let inner = core.enter_range();
        for _ in 0..100 {
            core.claim_state(value("a"));
        }
        core.leave_range(inner);
        core.claim_state(value("b"));
        core.leave_range(outer);
        assert!(core.table.state_claims == [value("a"), value("a"), value("b")]);
    }

    #[test]
    fn image_budget_rejects_only_the_excess_and_returns_bytes_on_eviction() {
        let mut clipboard = Clipboard::default();
        let field = Id::new("field");
        clipboard.accepted.push(field);
        let sizes = [1, usize::MAX, MAX_PASTED_BYTES, MAX_PASTED_BYTES - 1];
        for (order, size) in sizes.into_iter().enumerate() {
            clipboard.pastes.push_back((order, None));
            clipboard.read_image(order, field, || Some(ClipboardImage::new(Encoded(size))));
        }
        clipboard.read_image(4, field, || panic!("no budget to read another image"));
        assert_eq!(clipboard.images.len(), 2);
        assert_eq!(clipboard.images[0].order, 0);
        assert_eq!(clipboard.images[1].order, 3);
        clipboard.evict_paste(0);
        clipboard.read_image(5, field, || Some(ClipboardImage::new(Encoded(1))));
        assert_eq!(clipboard.images.len(), 2);
        assert_eq!(clipboard.images[1].order, 5);
    }
}
