//! The flat node array and the tables around it.
//!
//! A frame declares nodes in pre-order into a [`Table`]: a node's subtree
//! is the range `index..end`, so children are found by hopping from
//! `index + 1` to each child's `end`, and no pointers or boxes exist. The
//! table of the frame on screen stays alive until the next frame commits;
//! it is the geometry table that input is resolved against, and it is
//! swapped, not copied, at commit.
//!
//! The table is a set of parallel arrays, so that each pass reads only
//! what it needs: `hot` (subtree end, flags, style index) is what layout
//! walks; `decl` holds the cold declaration fields; layout results (sizes,
//! positions, clips) live in arrays of their own that layout sizes at its
//! start. Each distinct style is stored once per frame and nodes carry a
//! `u16` index. An id-to-index map is filled as nodes are declared, which
//! also finds duplicate ids.
//!
//! Limits: at most `u32::MAX - 1` nodes and 65,535 distinct styles per
//! frame (more styles share the last one).

use ev_draw::geom::{Point, Rect};
use rustc_hash::FxHashMap;

use crate::id::Id;
use crate::style::{Anchor, Role, Style};

/// No node, no unit, no text.
pub(crate) const NONE: u32 = u32::MAX;

/// Bits of `Hot::flags`.
pub(crate) mod flag {
    /// A pointer target: it gets hover, press and click.
    pub const HIT: u16 = 1;
    /// A scroll container: it consumes the wheel.
    pub const SCROLL: u16 = 1 << 1;
    /// Reached by Tab.
    pub const FOCUS: u16 = 1 << 2;
    /// Clips its children.
    pub const CLIP: u16 = 1 << 3;
    /// The root of a floating layer.
    pub const FLOAT: u16 = 1 << 4;
    /// Inside a floating layer (or its root).
    pub const IN_FLOAT: u16 = 1 << 5;
    /// Wants the wheel itself (a reserved surface).
    pub const WHEEL: u16 = 1 << 6;
    /// Gets hover and press overlays.
    pub const HIGHLIGHT: u16 = 1 << 7;
    /// A label: it has an entry in the table's `labels`.
    pub const TEXT: u16 = 1 << 8;
    /// Draws no focus ring: the node shows focus itself.
    pub const NO_RING: u16 = 1 << 9;
    /// An opt-in logical page; its children are positioned in f64.
    pub const FLOW: u16 = 1 << 10;
    /// Keeps keyboard focus and starts a drag on the first nonzero motion.
    pub const DRAG_HANDLE: u16 = 1 << 11;
    /// A floating control whose background passes wheel events through.
    pub const PASS_WHEEL: u16 = 1 << 12;
    /// Tracks pointer moves within the same hit node.
    pub const TRACK_POINTER: u16 = 1 << 13;
    /// A floating decoration passes pointer hits to the surface below.
    pub const PASS_POINTER: u16 = 1 << 14;
    /// Keyboard half of a painted pointer target; never shifted into view.
    pub const PAINTED_BUTTON: u16 = 1 << 15;

    /// Whether a node with these flags takes pointer input or blocks it.
    pub fn takes_pointer(bits: u16) -> bool {
        takes_input(bits, HIT, PASS_POINTER)
    }

    /// Explicit targets always win. A float also blocks input unless it opts out.
    pub fn takes_input(bits: u16, targets: u16, pass: u16) -> bool {
        bits & targets != 0 || (bits & FLOAT != 0 && bits & pass == 0)
    }
}

/// What layout walks: a subtree's end, its flags and its style.
#[derive(Copy, Clone, PartialEq)]
pub(crate) struct Hot {
    /// One past the last node of the subtree.
    pub end: u32,
    pub flags: u16,
    /// Index into the table's styles, or `u16::MAX` for a spilled node.
    pub style: u16,
}

impl Hot {
    // compare one word per node without relying on the struct layout.
    fn bits(self) -> u64 {
        let Self { end, flags, style } = self;
        u64::from(end) | (u64::from(flags) << 32) | (u64::from(style) << 48)
    }

    /// Whether layout treats two nodes alike. Layout takes the focus stop
    /// from a painted button that does not fit, so a laid out node can
    /// differ from its declaration there.
    fn same_layout(self, other: Self) -> bool {
        let changed = self.bits() ^ other.bits();
        changed == 0
            || changed == u64::from(flag::FOCUS) << 32 && self.flags & flag::PAINTED_BUTTON != 0
    }
}

/// A terminal grid and an editor share a text role but use different
/// clipboard shortcuts. Keep this with the node across cached builds.
#[derive(Copy, Clone, PartialEq)]
pub(crate) enum ClipboardKeys {
    App,
    Field,
    Grid,
}

/// The declaration fields only paint, input and the geometry table read.
#[derive(Copy, Clone, PartialEq)]
pub(crate) struct Decl {
    pub id: Id,
    pub role: Role,
    pub clipboard_keys: ClipboardKeys,
    /// Pointer presses keep their click owner but focus this full node id.
    pub pointer_focus: Option<Id>,
    /// The declaring parent, `NONE` for the root.
    pub parent: u32,
    /// The paint unit this node belongs to.
    pub unit: u32,
    /// The node's entry in `labels` when it is a label, else `NONE`.
    pub label: u32,
    /// The node's label bytes in the table's string buffer.
    pub text: (u32, u32),
}

/// A label's text entry and what layout needs from it.
#[derive(Copy, Clone, PartialEq)]
pub(crate) struct Label {
    pub node: u32,
    /// the text cache slot and revision of the current glyphs and lines
    pub slot: u32,
    pub rev: u64,
    /// Natural width, longest unbreakable segment, and height after
    /// wrapping. The segment is negative in text that breaks into lines at
    /// the width layout gives it: a field of its own would be copied for
    /// every cached label.
    pub w: f32,
    pub min: f32,
    pub h: f32,
}

/// A scroll container of the frame.
#[derive(Copy, Clone, Default)]
pub(crate) struct ScrollNode {
    pub node: u32,
    /// requested offset, clamped by layout without losing fractional input.
    pub logical: f64,
    /// displacement used by both child positions and the paint unit.
    pub offset: f32,
    /// scroll limit before the viewport edges are rounded.
    pub max: f32,
    /// The content extent along the main axis.
    pub content: f32,
}

impl ScrollNode {
    pub fn clamp(&self, logical: f64) -> f64 {
        logical.max(0.0).min(f64::from(self.max))
    }

    #[allow(clippy::cast_possible_truncation)] // placement uses f32 coordinates
    fn snapped(logical: f64, scale: f32) -> f32 {
        (logical as f32 * scale).round() / scale
    }

    pub fn same_pixel(&self, logical: f64, scale: f32) -> bool {
        self.logical.to_bits() == logical.to_bits()
            || Self::snapped(self.clamp(logical), scale).to_bits() == self.offset.to_bits()
    }

    pub fn place(&mut self, max: f32, scale: f32) {
        self.max = max;
        self.logical = self.clamp(self.logical);
        self.offset = Self::snapped(self.logical, scale);
    }
}

#[derive(Clone, Copy, Default)]
struct IdSlot {
    key: u64,
    index: u32,
    generation: u32,
}

/// An open-addressing map from id to node index. Clearing increments the
/// generation, so only wraparound needs to sweep the slots.
pub(crate) struct IdMap {
    // a slot from an older generation is empty.
    slots: Vec<IdSlot>,
    generation: u32,
    swaps: u32,
    len: usize,
}

impl IdMap {
    fn new() -> Self {
        Self {
            slots: vec![IdSlot::default(); 64],
            generation: 1,
            swaps: 0,
            len: 0,
        }
    }

    fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.slots.fill(IdSlot::default());
            self.generation = 1;
        }
        self.len = 0;
    }

    fn begin_frame(&mut self, order: &mut Vec<u64>) {
        self.swaps = 0;
        // only unique orders can seed the next frame. cache variants
        // and unfinished duplicate repairs leave more keys than entries.
        if self.len != order.len() {
            self.clear();
            order.clear();
        }
    }

    #[allow(clippy::cast_possible_truncation)] // a hash folded to a slot number
    fn home(&self, key: u64) -> usize {
        ((key.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) as usize) & (self.slots.len() - 1)
    }

    pub fn get(&self, key: u64) -> Option<u32> {
        self.slot(key).map(|at| self.slots[at].index)
    }

    fn slot(&self, key: u64) -> Option<usize> {
        let mask = self.slots.len() - 1;
        let mut at = self.home(key);
        loop {
            let slot = self.slots[at];
            if slot.generation != self.generation {
                return None;
            }
            if slot.key == key {
                return Some(at);
            }
            at = (at + 1) & mask;
        }
    }

    /// Stores `key -> index`; returns the index already stored for `key`,
    /// which is kept.
    pub fn insert(&mut self, key: u64, index: u32) -> Option<u32> {
        if (self.len + 1) * 2 > self.slots.len() {
            self.grow();
        }
        self.insert_reserved(key, index)
    }

    fn insert_reserved(&mut self, key: u64, index: u32) -> Option<u32> {
        debug_assert!(self.len < self.slots.len() / 2);
        let mask = self.slots.len() - 1;
        let mut at = self.home(key);
        loop {
            let slot = self.slots[at];
            if slot.generation != self.generation {
                self.slots[at] = IdSlot {
                    key,
                    index,
                    generation: self.generation,
                };
                self.len += 1;
                return None;
            }
            if slot.key == key {
                return Some(slot.index);
            }
            at = (at + 1) & mask;
        }
    }

    // Reuse a matching prefix without hashing. every node of every frame
    // asks this, so the answer belongs at the caller: out of line, it
    // costs a steady frame 3% more instructions.
    #[inline(always)]
    #[allow(clippy::inline_always)] // measured by ui.frame.steady
    fn insert_ordered<const RESERVED: bool>(
        &mut self,
        order: &mut Vec<u64>,
        key: u64,
        index: u32,
    ) -> Option<u32> {
        if order.get(index as usize) == Some(&key) {
            return None;
        }
        self.insert_changed::<RESERVED>(order, key, index)
    }

    fn insert_changed<const RESERVED: bool>(
        &mut self,
        order: &mut Vec<u64>,
        key: u64,
        index: u32,
    ) -> Option<u32> {
        let at = index as usize;
        if at < order.len() {
            // a pair of lookups per change costs more than rebuilding on
            // a full shuffle. cap that work independently of list length.
            const MAX_SWAPS: u32 = 32;
            if self.swaps < MAX_SWAPS
                && let Some(incoming) = self.slot(key)
                && self.slots[incoming].index > index
            {
                // both keys are in the undeclared suffix. exchanging their
                // positions leaves every other cached range indexed.
                self.swaps += 1;
                let displaced = self.slot(order[at]).expect("indexed id");
                let old = self.slots[incoming].index;
                self.slots[incoming].index = index;
                self.slots[displaced].index = old;
                order.swap(at, old as usize);
                return None;
            }
            // new keys and duplicates need a map of the live prefix only.
            self.rebuild_prefix(order, at);
        }
        order.push(key);
        if RESERVED {
            self.insert_reserved(key, index)
        } else {
            self.insert(key, index)
        }
    }

    fn rebuild_prefix(&mut self, order: &mut Vec<u64>, len: usize) {
        order.truncate(len);
        self.clear();
        for (index, &key) in order.iter().enumerate() {
            self.insert_reserved(key, u32::try_from(index).expect("id index"));
        }
    }

    /// Grows the table once so that `more` inserts fit.
    fn reserve(&mut self, more: usize) {
        while (self.len + more) * 2 > self.slots.len() {
            self.grow();
        }
    }

    fn grow(&mut self) {
        let bigger = vec![IdSlot::default(); self.slots.len() * 2];
        let old = std::mem::replace(&mut self.slots, bigger);
        let generation = self.generation;
        self.len = 0;
        let mask = self.slots.len() - 1;
        for slot in old.into_iter().filter(|e| e.generation == generation) {
            let mut at = self.home(slot.key);
            while self.slots[at].generation == generation {
                at = (at + 1) & mask;
            }
            self.slots[at] = slot;
            self.len += 1;
        }
    }
}

/// The nodes of one frame as parallel arrays, the units and floats the
/// frame is painted and placed with, and the labels' text.
pub(crate) struct Table {
    #[cfg(feature = "probe")]
    pub position_calls: Vec<u32>,
    pub flows: crate::logical_flow::FrameFlows,
    pub text_claim: Option<crate::logical_flow::TextClaim>,
    pub flow_overlays: Vec<crate::text_field::FieldOverlay>,
    pub flow_overlay_rects: Vec<crate::text_field::FieldRects>,
    pub hot: Vec<Hot>,
    pub decl: Vec<Decl>,
    /// Packed styles in encounter order, with short-run deduplication.
    pub styles: Vec<Style>,
    /// Styles that do not fit a packed slot, ordered by declaring node.
    pub spilled_styles: Vec<(usize, Style)>,
    pub labels: Vec<Label>,
    pub scrolls: Vec<ScrollNode>,
    pub strings: String,
    pub units: Vec<Unit>,
    pub floats: Vec<Float>,
    /// The nodes that a float was placed by where the frame before had
    /// them, with the rectangle and clip it used.
    pub late: Vec<(Id, Option<(Rect, Rect)>)>,
    pub cached: CachedRanges,
    /// State that a copied range keeps although no node of the range leads
    /// to it.
    pub state_claims: Vec<StateClaim>,
    pub spans: Vec<Span>,
    /// Layout results, indexed by node and sized by layout. Axis arrays
    /// are indexed 0 for x and 1 for y.
    pub intrinsic: Vec<[f32; 2]>,
    pub min: Vec<[f32; 2]>,
    pub size: Vec<[f32; 2]>,
    /// The sizes before they were rounded to device pixels: what a copied
    /// subtree needs from the frame it came from.
    pub xsize: Vec<[f32; 2]>,
    /// Window position of the top-left corner.
    pub pos: Vec<[f32; 2]>,
    /// The window region each node can show in: ancestors' clips, and its
    /// own rectangle when it clips.
    pub clip: Vec<Rect>,
    // The map can outlive the current declaration prefix. Keep its keys
    // in order so unchanged nodes need no hash lookup or random write.
    order: Vec<u64>,
    map: IdMap,
}

impl Table {
    pub fn new() -> Self {
        Self {
            #[cfg(feature = "probe")]
            position_calls: Vec::new(),
            flows: crate::logical_flow::FrameFlows::default(),
            text_claim: None,
            flow_overlays: Vec::new(),
            flow_overlay_rects: Vec::new(),
            hot: Vec::new(),
            decl: Vec::new(),
            styles: Vec::new(),
            spilled_styles: Vec::new(),
            labels: Vec::new(),
            scrolls: Vec::new(),
            strings: String::new(),
            units: Vec::new(),
            floats: Vec::new(),
            late: Vec::new(),
            cached: CachedRanges::new(),
            state_claims: Vec::new(),
            spans: Vec::new(),
            intrinsic: Vec::new(),
            min: Vec::new(),
            size: Vec::new(),
            xsize: Vec::new(),
            pos: Vec::new(),
            clip: Vec::new(),
            order: Vec::new(),
            map: IdMap::new(),
        }
    }

    pub fn clear(&mut self) {
        #[cfg(feature = "probe")]
        self.position_calls.clear();
        self.flows.clear();
        self.text_claim = None;
        self.flow_overlays.clear();
        self.flow_overlay_rects.clear();
        self.hot.clear();
        self.decl.clear();
        self.styles.clear();
        self.spilled_styles.clear();
        self.labels.clear();
        self.scrolls.clear();
        self.strings.clear();
        self.units.clear();
        self.floats.clear();
        self.late.clear();
        self.cached.clear();
        self.state_claims.clear();
        self.spans.clear();
        self.map.begin_frame(&mut self.order);
    }

    pub fn len(&self) -> usize {
        self.hot.len()
    }

    #[inline]
    pub fn cache_position(&self) -> CachePosition {
        let lengths = [
            self.len(),
            self.labels.len(),
            self.units.len(),
            self.floats.len(),
            self.scrolls.len(),
            self.flow_overlays.len(),
            self.state_claims.len(),
        ];
        // check all seven lengths together. any high bit survives the OR.
        let combined = lengths.into_iter().fold(0, |a, b| a | b);
        assert!(u32::try_from(combined).is_ok(), "cached range index");
        #[allow(clippy::cast_possible_truncation)] // checked above
        let [node, label, unit, float, scroll, overlay, claim] = lengths.map(|len| len as u32);
        CachePosition {
            label,
            node,
            unit,
            float,
            scroll,
            overlay,
            claim,
        }
    }

    /// the same tree has the same scrollers in declaration order. a new
    /// fraction can reuse placement while it stays on the same pixel.
    pub fn same_offsets(&self, other: &Table, scale: f32) -> bool {
        self.scrolls
            .iter()
            .zip(&other.scrolls)
            .all(|(a, b)| b.same_pixel(a.logical, scale))
    }

    /// the tree, styles and anchors must match before comparing individual
    /// labels and scroll offsets
    pub fn same_tree(&self, other: &Table) -> bool {
        let (left, right) = (self.flows.active(), other.flows.active());
        self.hot.len() == other.hot.len()
            && self.hot.iter().zip(&other.hot).all(|(a, b)| a.same_layout(*b))
            && left.len() == right.len()
            && left.iter().zip(right).all(|(a, b)| {
                a.root == b.root
                    && a.blocks.len() == b.blocks.len()
                    && a.blocks.iter().zip(&b.blocks).all(|(l, r)| {
                        (l.node, l.id, l.virtual_extent.is_some()) == (r.node, r.id, r.virtual_extent.is_some())
                    })
            })
            // ids matter (anchors, unit ids); the rest of a declaration
            // follows from the structure or does not reach layout or paint
            && self.order[..self.len()] == other.order[..other.len()]
            && self.styles == other.styles
            && self.spilled_styles == other.spilled_styles
            && self.labels.len() == other.labels.len()
            && self.floats == other.floats
            && self.scrolls.len() == other.scrolls.len()
            && self
                .scrolls
                .iter()
                .zip(&other.scrolls)
                .all(|(a, b)| a.node == b.node)
    }

    /// take the exact sizes for positioning. keep the previous snapped
    /// geometry available for anchors and the paint hash comparison.
    pub fn take_measurements(&mut self, other: &mut Table) {
        std::mem::swap(&mut self.intrinsic, &mut other.intrinsic);
        std::mem::swap(&mut self.min, &mut other.min);
        std::mem::swap(&mut self.size, &mut other.xsize);
        self.resize_geometry();
    }

    pub fn resize_geometry(&mut self) {
        let n = self.len();
        self.xsize.resize(n, [0.0; 2]);
        self.pos.resize(n, [0.0; 2]);
        self.clip.resize(n, Rect::default());
    }

    /// take all layout results when the offsets also match
    pub fn take_layout(&mut self, other: &mut Table) {
        std::mem::swap(&mut self.intrinsic, &mut other.intrinsic);
        std::mem::swap(&mut self.min, &mut other.min);
        std::mem::swap(&mut self.size, &mut other.size);
        std::mem::swap(&mut self.xsize, &mut other.xsize);
        std::mem::swap(&mut self.pos, &mut other.pos);
        std::mem::swap(&mut self.clip, &mut other.clip);
        // the focus stops of painted buttons are a result as well
        for f in &self.floats {
            self.hot[f.node as usize] = other.hot[f.node as usize];
        }
        for (a, b) in self.scrolls.iter_mut().zip(&other.scrolls) {
            *a = ScrollNode {
                logical: b.clamp(a.logical),
                ..*b
            };
        }
    }

    /// An identical range in this table's index needs no insertions.
    #[inline]
    pub fn indexed(&self, prev: &Self, range: std::ops::Range<usize>) -> bool {
        self.order.get(range.clone()) == Some(&prev.order[range])
    }

    /// Makes room for `more` nodes in the arrays and in the id map.
    pub fn reserve(&mut self, more: usize) {
        self.hot.reserve(more);
        self.decl.reserve(more);
        let end = self.len() + more;
        self.order.reserve(end.saturating_sub(self.order.len()));
        self.map.reserve(end.saturating_sub(self.map.len));
    }

    /// Stores a node's declaration; returns its index and the index of an
    /// earlier node with the same id, which keeps the id.
    #[inline]
    pub fn push(&mut self, hot: Hot, decl: Decl) -> (usize, Option<usize>) {
        self.push_node::<false>(hot, decl)
    }

    /// Stores a node in a range for which `reserve` already made room.
    #[inline]
    pub fn push_reserved(&mut self, hot: Hot, decl: Decl) -> (usize, Option<usize>) {
        self.push_node::<true>(hot, decl)
    }

    #[inline]
    fn push_node<const RESERVED: bool>(&mut self, hot: Hot, decl: Decl) -> (usize, Option<usize>) {
        let at = self.hot.len();
        let index = u32::try_from(at).unwrap_or(u32::MAX - 1);
        let first = self
            .map
            .insert_ordered::<RESERVED>(&mut self.order, decl.id.raw(), index);
        self.hot.push(hot);
        self.decl.push(decl);
        (at, first.map(|f| f as usize))
    }

    pub fn repair_duplicate(&mut self, id: Id, index: u32) -> bool {
        if self.map.insert(id.raw(), index).is_some() {
            return false;
        }
        self.order[index as usize] = id.raw();
        self.decl[index as usize].id = id;
        true
    }

    /// The index of `id`.
    pub fn find(&self, id: Id) -> Option<usize> {
        self.map
            .get(id.raw())
            .map(|i| i as usize)
            .filter(|&i| i < self.len())
    }

    /// The index of `id`, trying `hint` first.
    pub fn find_hint(&self, id: Id, hint: usize) -> Option<usize> {
        match self.decl.get(hint) {
            Some(d) if d.id == id => Some(hint),
            _ => self.find(id),
        }
    }

    pub fn rect_of(&self, id: Id) -> Option<Rect> {
        self.find(id).map(|i| self.rect(i))
    }

    pub fn rect(&self, i: usize) -> Rect {
        Rect::new(
            self.pos[i][0],
            self.pos[i][1],
            self.size[i][0],
            self.size[i][1],
        )
    }

    pub fn id(&self, i: usize) -> Id {
        self.decl[i].id
    }

    pub fn has(&self, i: usize, bits: u16) -> bool {
        self.hot[i].flags & bits != 0
    }

    pub fn style(&self, i: usize) -> &Style {
        self.styles
            .get(usize::from(self.hot[i].style))
            .unwrap_or_else(|| self.spilled_style(i))
    }

    #[cold]
    fn spilled_style(&self, node: usize) -> &Style {
        let at = self
            .spilled_styles
            .binary_search_by_key(&node, |(i, _)| *i)
            .expect("missing spilled style");
        &self.spilled_styles[at].1
    }

    pub fn end(&self, i: usize) -> usize {
        self.hot[i].end as usize
    }

    /// The index of `style` in this frame's styles, stored on first use.
    /// Runs of siblings share styles, so the latest few are tried first.
    pub fn intern(&mut self, node: usize, style: &Style) -> u16 {
        let n = self.styles.len();
        for i in (n.saturating_sub(4)..n).rev() {
            if self.styles[i] == *style {
                return u16::try_from(i).unwrap_or(u16::MAX);
            }
        }
        if n >= usize::from(u16::MAX) {
            return self.spill(node, style);
        }
        self.styles.push(style.sanitized());
        u16::try_from(n).unwrap_or(u16::MAX)
    }

    #[cold]
    fn spill(&mut self, node: usize, style: &Style) -> u16 {
        debug_assert!(self.spilled_styles.last().is_none_or(|(i, _)| *i < node));
        self.spilled_styles.push((node, style.sanitized()));
        u16::MAX
    }

    pub fn label(&self, i: usize) -> &str {
        let (start, end) = (self.decl[i].text.0 as usize, self.decl[i].text.1 as usize);
        self.strings.get(start..end).unwrap_or("")
    }

    /// The scroll container record of node `i`.
    pub fn scroll_of(&self, i: usize) -> Option<&ScrollNode> {
        let at = u32::try_from(i).ok()?;
        let k = self.scrolls.binary_search_by_key(&at, |s| s.node).ok()?;
        Some(&self.scrolls[k])
    }

    pub fn scroll_of_mut(&mut self, i: usize) -> Option<&mut ScrollNode> {
        let at = u32::try_from(i).ok()?;
        let k = self.scrolls.binary_search_by_key(&at, |s| s.node).ok()?;
        Some(&mut self.scrolls[k])
    }

    #[inline(always)]
    #[allow(clippy::inline_always)] // a call per candidate dominates ui.frame.rows_pointer
    fn target_at(&self, i: usize, p: Point, targets: u16, pass: u16) -> bool {
        // reject rows below the pointer before loading size or clip.
        let bits = self.hot[i].flags;
        bits & (targets | flag::FLOAT) != 0
            && p.y >= self.pos[i][1]
            && self.rect(i).contains(p)
            && self.clip[i].contains(p)
            && flag::takes_input(bits, targets, pass)
    }

    /// The topmost matching node under `p`, in the order
    /// the frame paints: floating units over the tree's, later units over
    /// earlier ones, later nodes over earlier ones within a unit. A node
    /// only counts where it is visible.
    fn topmost(&self, p: Point, targets: u16, pass: u16) -> Option<usize> {
        // below a modal float nothing takes input
        let floor = self
            .modal_root()
            .map_or(0, |root| self.decl[root].unit as usize);
        for in_float in [true, false] {
            if in_float && self.floats.is_empty() {
                continue;
            }
            for u in (floor..self.units.len()).rev() {
                let unit = &self.units[u];
                if unit.in_float != in_float {
                    continue;
                }
                let root = unit.root as usize;
                let end = self.end(root);
                if end == root + 1 {
                    if self.target_at(root, p, targets, pass) {
                        return Some(root);
                    }
                    continue;
                }
                // the unit clip bounds every member. the root rect
                // can be smaller than an overflowing child.
                if !unit.clip.contains(p) {
                    continue;
                }

                // units follow declaration order. before the first child
                // unit, every node belongs to us. skip that child's whole
                // subtree. only the suffix can mix owners, so check it
                // first and read the declaration only on a geometric hit.
                let stop = self
                    .units
                    .get(u + 1)
                    .map_or(end, |next| end.min(next.root as usize));
                if stop < end {
                    let after = self.end(stop);
                    for i in (after..end).rev() {
                        if self.target_at(i, p, targets, pass) && self.decl[i].unit as usize == u {
                            return Some(i);
                        }
                    }
                }
                if let Some(i) = (root..stop).rfind(|&i| self.target_at(i, p, targets, pass)) {
                    return Some(i);
                }
            }
        }
        None
    }

    /// The topmost node under `p` that takes pointer input or blocks it.
    pub fn hit(&self, p: Point) -> Option<usize> {
        self.topmost(p, flag::HIT, flag::PASS_POINTER)
    }

    /// The first node under `p` that consumes the wheel, searching from
    /// the top: a scroll container, a reserved surface that wants the
    /// wheel, or a floating layer's root, which blocks what lies below.
    pub fn wheel_target(&self, p: Point) -> Option<usize> {
        self.topmost(p, flag::SCROLL | flag::WHEEL, flag::PASS_WHEEL)
    }

    /// The root of the topmost modal float, if the frame has one.
    pub fn modal_root(&self) -> Option<usize> {
        self.floats
            .iter()
            .rev()
            .find(|f| f.modal)
            .map(|f| f.node as usize)
    }

    /// The next focusable node after `from` in declaration order, wrapping
    /// around; `None` when no node is focusable. A modal float confines
    /// the walk to its own nodes.
    pub fn focus_step(&self, from: Option<Id>, forward: bool) -> Option<Id> {
        let (lo, hi) = self
            .modal_root()
            .map_or((0, self.len()), |root| (root, self.end(root)));
        let n = hi - lo;
        let at = from
            .and_then(|id| self.find(id))
            .filter(|i| (lo..hi).contains(i))
            .map(|i| i - lo);
        for step in 1..=n {
            let i = match (forward, at) {
                (true, Some(a)) => (a + step) % n,
                (true, None) => step - 1,
                (false, Some(a)) => (a + n - step % n) % n,
                (false, None) => n - step,
            } + lo;
            if self.has(i, flag::FOCUS) {
                return Some(self.decl[i].id);
            }
        }
        None
    }
}

/// How a paint unit relates to its parent.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum UnitKind {
    /// The window's own layer.
    Root,
    /// A subtree marked `Style::layer`.
    Layer,
    /// A floating layer.
    Float,
    /// A clipping subtree: its own decoration is painted by the parent
    /// unit, its children into a chunk that a slot clips and offsets.
    Clip,
    /// a clipping field viewport with independently retained text blocks.
    Field,
    /// a field of short paragraphs that can share a chunk when they fit.
    FieldIfClipped,
}

impl UnitKind {
    pub fn clips(self) -> bool {
        matches!(self, Self::Clip | Self::Field | Self::FieldIfClipped)
    }
}

/// a subtree sharing a paint origin and a clip.
pub(crate) struct Unit {
    pub root: u32,
    pub id: Id,
    pub kind: UnitKind,
    pub in_float: bool,
    /// Where chunk-local (0, 0) sits in the window.
    pub origin: Point,
    pub clip: Rect,
    /// The unit of the frame on screen whose hash this unit may take
    /// when its subtree came from there unchanged, else `NONE`.
    pub reuse: u32,
}

/// What the ids of spacers outside cached ranges derive from.
pub(crate) const SPACER: Id = Id::new("ev-ui.spacer");

/// All inputs that distinguish two ranges, including the exact bits of
/// the window dimensions and scale.
#[derive(Copy, Clone, PartialEq, Eq, Hash)]
pub(crate) struct CacheKey {
    pub id: Id,
    pub key: u64,
    pub window: [u32; 2],
    pub scale: u32,
    pub in_float: bool,
    pub presentation_visible: bool,
}

impl CacheKey {
    /// What the ids of spacers in this range derive from. Ranges that can
    /// be in one frame together differ in it; the window and its scale are
    /// the same for all of them.
    pub fn spacers(&self) -> Id {
        SPACER
            .with(self.id.raw())
            .with(self.key)
            .with(u64::from(self.in_float))
            .with(u64::from(self.presentation_visible))
    }
}

/// The first record per id answers interaction queries. Most ids have
/// only one range, so only duplicates need a second index by full key.
pub(crate) struct CachedRanges {
    pub records: Vec<CachedRec>,
    pub duplicate_nodes: bool,
    /// node indices of fields still wrapping or waiting for a measured
    /// width. sorted after layout, before the next frame can copy a range.
    pub pending_fields: Vec<usize>,
    first: IdMap,
    order: Vec<u64>,
    variants: FxHashMap<CacheKey, u32>,
}

impl CachedRanges {
    fn new() -> Self {
        Self {
            records: Vec::new(),
            duplicate_nodes: false,
            pending_fields: Vec::new(),
            first: IdMap::new(),
            order: Vec::new(),
            variants: FxHashMap::default(),
        }
    }

    pub fn clear(&mut self) {
        self.records.clear();
        self.duplicate_nodes = false;
        self.pending_fields.clear();
        self.first.begin_frame(&mut self.order);
        self.variants.clear();
    }

    pub fn push(&mut self, rec: CachedRec) {
        let at = u32::try_from(self.records.len()).expect("cached range index");
        if self
            .first
            .insert_ordered::<false>(&mut self.order, rec.key.id.raw(), at)
            .is_some()
        {
            self.variants.entry(rec.key).or_insert(at);
        }
        self.records.push(rec);
    }

    pub fn first(&self, id: Id) -> Option<&CachedRec> {
        self.records.get(self.first.get(id.raw())? as usize)
    }

    pub fn finish_fields(&mut self) {
        if self.pending_fields.is_empty() || self.records.is_empty() {
            return;
        }
        // ranges are recorded as they close, in order of increasing end.
        // only the last pending field before each end can matter.
        self.pending_fields.sort_unstable();
        let mut fields = self.pending_fields.iter().copied().peekable();
        let mut last = None;
        for rec in &mut self.records {
            while let Some(i) = fields.next_if(|&i| i < rec.end.node as usize) {
                last = Some(i);
            }
            rec.pending = last.is_some_and(|i| i >= rec.start.node as usize);
        }
    }

    pub fn find(&self, key: CacheKey, hint: usize) -> Option<&CachedRec> {
        if self.variants.is_empty()
            && let Some(rec) = self.records.get(hint)
            && rec.key == key
        {
            return Some(rec);
        }
        let first = self.first(key.id)?;
        if first.key == key {
            Some(first)
        } else {
            Some(&self.records[*self.variants.get(&key)? as usize])
        }
    }
}

/// These tables advance together during a declaration or copy.
/// State that the closure of a cached range used outside the range's nodes.
#[derive(Copy, Clone, PartialEq)]
pub(crate) enum StateClaim {
    /// A value that it read. Others of the same id are not its business.
    Value(Id, std::any::TypeId),
    /// A namespace that it declared or retained, with all that is in it.
    Scope(Id),
}

/// A nested range records its own pair of positions inside its parent's.
#[derive(Copy, Clone)]
pub(crate) struct CachePosition {
    pub label: u32,
    pub node: u32,
    pub unit: u32,
    pub float: u32,
    pub scroll: u32,
    pub overlay: u32,
    pub claim: u32,
}

/// A subtree range of `Ui::cached`, declared or copied.
#[derive(Copy, Clone)]
pub(crate) struct CachedRec {
    pub key: CacheKey,
    pub start: CachePosition,
    pub end: CachePosition,
    /// A field inside the range needs another declaration.
    pub pending: bool,
    /// Copied from the frame on screen rather than declared.
    pub copied: bool,
    /// Where the range started in that frame.
    pub from: u32,
}

/// A copied range during layout: what is known to be the same as in the
/// frame it came from.
#[derive(Copy, Clone)]
pub(crate) struct Span {
    pub start: u32,
    pub end: u32,
    pub from: u32,
    /// The widths of the range's roots are as before, so every width in
    /// the range is, and so is every wrapped text.
    pub w_same: bool,
    /// The sizes of the range are as before on both axes.
    pub same: bool,
}

/// A floating layer's root and where it asked to be.
#[derive(Copy, Clone, PartialEq)]
pub(crate) struct Float {
    pub node: u32,
    pub anchor: Anchor,
    /// The node whose rectangle clips the float, in full scoped form.
    pub clip_to: Option<Id>,
    /// A painted button only fits the surface width it was prepared for.
    pub painted_width: Option<f32>,
    /// Input below the float is blocked and Tab stays inside it.
    pub modal: bool,
}

#[cfg(test)]
mod tests {
    use ev_draw::geom::Rect;

    use super::*;

    /// Nodes of 10 x 10 at the origin, each its own unit when it is a
    /// float; `flags` says what they are.
    fn table(ids: &[(&str, u16)]) -> Table {
        let mut t = Table::new();
        let style = t.intern(0, &Style::default());
        for (i, &(key, flags)) in ids.iter().enumerate() {
            let hot = Hot {
                end: u32::try_from(i + 1).unwrap_or(0),
                flags,
                style,
            };
            let decl = Decl {
                id: Id::new(key),
                role: Role::None,
                parent: NONE,
                unit: 0,
                label: NONE,
                text: (0, 0),
                pointer_focus: None,
                clipboard_keys: crate::node::ClipboardKeys::App,
            };
            t.push(hot, decl);
            t.size.push([10.0, 10.0]);
            t.pos.push([0.0, 0.0]);
            t.clip.push(Rect::new(0.0, 0.0, 100.0, 100.0));
        }
        t.units.push(Unit {
            root: 0,
            id: Id::new("u"),
            kind: UnitKind::Root,
            in_float: false,
            origin: Point::new(0.0, 0.0),
            clip: Rect::new(0.0, 0.0, 100.0, 100.0),
            reuse: NONE,
        });
        if let Some(root) = t.hot.first_mut() {
            root.end = u32::try_from(ids.len()).unwrap_or(0);
        }
        t
    }

    #[test]
    fn tree_reuse_compares_every_bit_of_each_hot_node() {
        for declared in [0, flag::PAINTED_BUTTON] {
            let ids = [("first", 0), ("last", declared)];
            let original = table(&ids);
            let mut next = table(&ids);
            assert!(original.same_tree(&next));
            for bit in 0..64 {
                let mut hot = original.hot[1];
                match bit {
                    0..32 => hot.end ^= 1 << bit,
                    32..48 => hot.flags ^= 1 << (bit - 32),
                    _ => hot.style ^= 1 << (bit - 48),
                }
                next.hot[1] = hot;
                // layout decides the focus stop of a painted button
                let same = declared != 0 && hot.flags == declared | flag::FOCUS;
                assert_eq!(original.same_tree(&next), same, "bit {bit}");
                assert_eq!(next.same_tree(&original), same, "bit {bit}");
            }
            next.hot.pop();
            assert!(!original.same_tree(&next));
        }
    }

    #[test]
    fn find_uses_the_map_and_the_hint() {
        let t = table(&[("a", 0), ("b", 0), ("c", 0), ("d", 0)]);
        assert_eq!(t.find(Id::new("c")), Some(2));
        assert_eq!(t.find_hint(Id::new("c"), 2), Some(2));
        assert_eq!(
            t.find_hint(Id::new("c"), 0),
            Some(2),
            "a wrong hint is fine"
        );
        assert_eq!(t.find(Id::new("zz")), None);
    }

    #[test]
    fn clearing_at_generation_wrap_drops_old_slots_and_accepts_new_ids() {
        let mut map = IdMap::new();
        assert_eq!(map.insert(1, 0), None);
        map.generation = u32::MAX;
        map.clear();
        assert_eq!(map.get(1), None);
        assert_eq!(map.insert(2, 1), None);
        assert_eq!(map.get(2), Some(1));
    }

    #[test]
    #[allow(clippy::cast_possible_truncation)] // small counts
    fn the_map_survives_growth_and_clearing() {
        let mut t = table(&[]);
        let style = t.intern(0, &Style::default());
        for round in 0..3u64 {
            t.clear();
            for i in 0..1000u64 {
                let decl = Decl {
                    id: Id::new("n").with(i + round),
                    role: Role::None,
                    parent: NONE,
                    unit: 0,
                    label: NONE,
                    text: (0, 0),
                    pointer_focus: None,
                    clipboard_keys: crate::node::ClipboardKeys::App,
                };
                let hot = Hot {
                    end: 0,
                    flags: 0,
                    style,
                };
                assert_eq!(t.push(hot, decl).1, None);
            }
            for i in 0..1000u64 {
                assert_eq!(t.find(Id::new("n").with(i + round)), Some(i as usize));
            }
            assert_eq!(t.find(Id::new("n").with(5000)), None);
        }
    }

    fn records() -> impl Fn(Id, u64, u32) -> CachedRec {
        let position = Table::new().cache_position();
        move |id, key, from| CachedRec {
            key: CacheKey {
                id,
                key,
                window: [0; 2],
                scale: 0,
                in_float: false,
                presentation_visible: true,
            },
            start: position,
            end: position,
            pending: false,
            copied: true,
            from,
        }
    }

    #[test]
    fn cached_ranges_retain_only_live_ids_and_the_first_variant() {
        let record = records();
        let mut ranges = CachedRanges::new();
        let (a, b) = (Id::new("a"), Id::new("b"));
        ranges.push(record(a, 1, 0));
        ranges.push(record(b, 1, 1));
        ranges.clear();
        assert!(ranges.first(a).is_none());
        ranges.push(record(a, 2, 0));
        assert!(ranges.first(b).is_none());
        assert!(ranges.find(record(a, 1, 0).key, 0).is_none());
        ranges.push(record(a, 3, 1));
        ranges.push(record(a, 3, 2));
        assert_eq!(ranges.first(a).unwrap().from, 0);
        assert_eq!(ranges.find(record(a, 3, 0).key, 2).unwrap().from, 1);

        ranges.clear();
        ranges.push(record(a, 1, 0));
        ranges.push(record(b, 1, 1));
        assert!(ranges.find(record(a, 3, 0).key, 2).is_none());
        ranges.clear();
        ranges.push(record(b, 1, 0));
        ranges.push(record(a, 1, 1));
        assert_eq!(ranges.first(a).unwrap().from, 1);
        assert_eq!(ranges.first(b).unwrap().from, 0);
    }

    #[test]
    fn both_indexes_match_a_fresh_map_at_every_frame_prefix() {
        let sample = table(&[("row", 0)]);
        let record = records();
        let mut tables = [Table::new(), Table::new()];
        let mut ids: Vec<_> = (0..160).map(|i| Id::new("row").with(i)).collect();
        for frame in 0..14 {
            let t = &mut tables[frame % 2];
            t.clear();
            let mut order = ids[..80].to_vec();
            match frame {
                0 | 1 => {} // seed both buffers and grow both indexes
                2..=5 => order.swap(frame * 2, frame * 2 + 1),
                6 => {
                    order.swap(0, 79);
                    order.truncate(1);
                }
                7 => order[..3].fill(ids[20]), // moved duplicate, two variants
                8 => {
                    // collide with a key still hidden after the short frame.
                    let slot = t.map.home(ids[78].raw());
                    let new = (0..10_000)
                        .map(|i| Id::new("new").with(i))
                        .find(|id| t.map.home(id.raw()) == slot)
                        .unwrap();
                    assert_eq!(
                        t.cached.first.home(new.raw()),
                        t.cached.first.home(ids[78].raw())
                    );
                    ids.push(new);
                    order[0] = new;
                }
                9 | 10 => order.reverse(),
                11 => order.rotate_left(1),
                _ => order.copy_from_slice(&ids[80..160]),
            }

            let mut first = FxHashMap::default();
            let mut variants = FxHashMap::default();
            t.reserve(order.len());
            for &id in &ids {
                assert_eq!(t.find(id), None);
                assert!(t.cached.first(id).is_none());
            }
            for (i, &id) in order.iter().enumerate() {
                let decl = Decl {
                    id,
                    ..sample.decl[0]
                };
                let (_, duplicate) = t.push_reserved(sample.hot[0], decl);
                assert_eq!(duplicate, first.get(&id).copied());
                first.entry(id).or_insert(i);
                let at = u32::try_from(i).unwrap();
                let rec = record(id, u64::from(i > 0), at);
                t.cached.push(rec);
                variants.entry(rec.key).or_insert(at);

                for &query in &ids {
                    let expected = first.get(&query).copied();
                    assert_eq!(t.find(query), expected, "frame {frame} at {i}");
                    assert_eq!(t.cached.first(query).map(|r| r.from as usize), expected);
                    for variant in [0, 1] {
                        let key = record(query, variant, 0).key;
                        let found = t.cached.find(key, i).map(|r| r.from);
                        assert_eq!(found, variants.get(&key).copied(), "frame {frame} at {i}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_swap_keeps_the_unchanged_suffix_indexed_but_hidden() {
        let ids = [("a", 0), ("b", 0), ("c", 0), ("d", 0)];
        let prev = table(&ids);
        let mut next = table(&ids);
        next.clear();
        next.reserve(4);
        for i in [1, 0] {
            assert_eq!(next.push_reserved(prev.hot[i], prev.decl[i]).1, None);
            assert_eq!(next.find(prev.decl[0].id), (i == 0).then_some(1));
            assert_eq!(next.find(prev.decl[1].id), Some(0));
            assert_eq!(next.find(prev.decl[2].id), None);
        }
        assert!(next.indexed(&prev, 2..4));
        assert!(!next.indexed(&prev, 0..4));
        for i in [2, 3] {
            assert_eq!(next.push(prev.hot[i], prev.decl[i]).1, None);
            assert_eq!(next.find(prev.decl[i].id), Some(i));
        }
    }

    #[test]
    fn a_duplicate_after_a_swap_only_conflicts_with_live_ids() {
        let mut t = table(&[("a", 0), ("b", 0)]);
        let (hot, a, b) = (t.hot[0], t.decl[0], t.decl[1]);
        let derived = Decl {
            id: b.id.with(1),
            ..b
        };
        t.push(hot, derived);
        t.clear();
        t.push(hot, b);
        assert_eq!(t.push(hot, b).1, Some(0));
        assert!(t.repair_duplicate(derived.id, 1));
        t.push(hot, a);

        // a relocated range repairs duplicates after pushing all nodes.
        t.clear();
        t.reserve(3);
        t.push_reserved(hot, b);
        assert_eq!(t.push_reserved(hot, b).1, Some(0));
        assert_eq!(t.push_reserved(hot, derived).1, None);
        assert!(!t.repair_duplicate(derived.id, 1));
        assert!(t.repair_duplicate(b.id.with(2), 1));
        assert_eq!(t.find(b.id), Some(0));
        assert_eq!(t.find(derived.id), Some(2));
        assert_eq!(t.find(b.id.with(2)), Some(1));
    }

    #[test]
    fn retained_ids_follow_the_live_prefix_and_duplicate_repair() {
        let mut t = table(&[("a", 0), ("b", 0), ("c", 0)]);
        let hot = t.hot[0];
        let (a, b, c) = (t.decl[0], t.decl[1], t.decl[2]);
        t.clear();
        assert_eq!(t.find(a.id), None);
        t.push(hot, a);
        assert_eq!(t.find(b.id), None);
        t.clear();
        for decl in [a, c, b] {
            assert_eq!(t.push(hot, decl).1, None);
        }
        assert_eq!(t.find(c.id), Some(1));
        t.clear();
        t.push(hot, a);
        assert_eq!(t.push(hot, a).1, Some(0));
        assert!(t.repair_duplicate(b.id, 1));
        t.clear();
        assert_eq!(t.push(hot, a).1, None);
        assert_eq!(t.push(hot, b).1, None);
        assert_eq!(t.find(b.id), Some(1));
    }

    #[test]
    fn a_duplicate_id_reports_the_first_node() {
        let mut t = table(&[("a", 0)]);
        let decl = Decl {
            id: Id::new("a"),
            role: Role::None,
            parent: NONE,
            unit: 0,
            label: NONE,
            text: (0, 0),
            pointer_focus: None,
            clipboard_keys: crate::node::ClipboardKeys::App,
        };
        let hot = t.hot[0];
        assert_eq!(t.push(hot, decl).1, Some(0));
    }

    #[test]
    fn styles_are_stored_once_per_run() {
        let mut t = Table::new();
        let a = Style::default();
        let b = Style::default().pad(3.0);
        let ids = [
            t.intern(0, &a),
            t.intern(0, &a),
            t.intern(0, &b),
            t.intern(0, &a),
        ];
        assert_eq!(ids, [0, 0, 1, 0]);
        assert_eq!(t.styles.len(), 2);
    }

    #[test]
    fn focus_steps_wrap_in_both_directions() {
        let t = table(&[("a", flag::FOCUS), ("b", 0), ("c", flag::FOCUS)]);
        let (a, c) = (Id::new("a"), Id::new("c"));
        assert_eq!(t.focus_step(None, true), Some(a));
        assert_eq!(t.focus_step(None, false), Some(c));
        assert_eq!(t.focus_step(Some(a), true), Some(c));
        assert_eq!(t.focus_step(Some(c), true), Some(a));
        assert_eq!(t.focus_step(Some(a), false), Some(c));
        assert_eq!(table(&[("a", 0)]).focus_step(None, true), None);
        assert_eq!(t.focus_step(Some(Id::new("gone")), true), Some(a));
    }

    #[test]
    fn hit_prefers_later_nodes_and_respects_the_clip() {
        let mut t = table(&[
            ("under", flag::HIT),
            ("over", flag::HIT),
            ("late", flag::HIT),
        ]);
        let p = Point::new(5.0, 5.0);
        assert_eq!(t.hit(p), Some(2), "later nodes are above earlier ones");
        t.clip[2] = Rect::new(50.0, 50.0, 10.0, 10.0);
        assert_eq!(t.hit(p), Some(1));
        assert_eq!(t.hit(Point::new(500.0, 5.0)), None);
    }

    // score every node independently of the unit walk. a later node
    // wins a tie within its unit. a float wins over any tree layer.
    fn check_targets(t: &Table, p: Point) {
        let floor = t.modal_root().map_or(0, |i| t.decl[i].unit);
        let top = |accept: fn(u16) -> bool| {
            (0..t.len())
                .filter(|&i| {
                    t.decl[i].unit >= floor
                        && accept(t.hot[i].flags)
                        && t.rect(i).contains(p)
                        && t.clip[i].contains(p)
                })
                .max_by_key(|&i| {
                    let unit = t.decl[i].unit;
                    (t.units[unit as usize].in_float, unit, i)
                })
        };
        let pointer = top(|flags| {
            flags & flag::HIT != 0 || flags & (flag::FLOAT | flag::PASS_POINTER) == flag::FLOAT
        });
        let wheel = top(|flags| {
            flags & (flag::SCROLL | flag::WHEEL) != 0
                || flags & (flag::FLOAT | flag::PASS_WHEEL) == flag::FLOAT
        });
        assert_eq!(t.hit(p), pointer, "pointer at {p:?}");
        assert_eq!(t.wheel_target(p), wheel, "wheel at {p:?}");
    }

    #[test]
    fn targets_follow_paint_order_across_relocated_layers_and_modals() {
        use crate::core::Core;
        use crate::layout::{self, Env, Laid};
        use crate::{Sizing, Theme, Ui};
        use ev_draw::geom::{Scale, Size};
        use ev_draw::text::FixedShaper;
        use ev_host::{Time, WindowId};

        let mut core = Core::new(Theme::dark(&FixedShaper));
        let mut laid = Laid::default();
        let env = Env {
            window: Size::new(144.0, 88.0),
            scale: 1.5,
        };
        let row = Style::row().size(Sizing::Fixed(56.0), Sizing::Fixed(12.0));
        let list = Id::new("list");
        let popup = Anchor::Point(Point::new(72.0, 40.0));
        for pass in 0..5 {
            core.begin(env.window, Scale(env.scale), Time::default(), WindowId(1));
            let mut ui = Ui {
                core: &mut core,
                shaper: &FixedShaper,
                draft_pool: None,
            };
            let panel = Style::column().size(Sizing::Fixed(64.0), Sizing::Fixed(36.0));
            ui.set_scroll_offset(list, [0.0, 5.5, 0.0, 12.0, 0.0][pass]);
            let mut overflow = None;
            ui.scroll(list, &panel, |ui| {
                if pass % 2 == 1 {
                    ui.container(Id::new("prefix"), &row.layer(), |_| {});
                }
                ui.cached(Id::new("group"), 0, |ui| {
                    let button = |ui: &mut Ui, id, style: &Style| {
                        ui.clickable(Id::new(id), Role::Button, "", style, |_, _| {});
                    };
                    button(ui, "before", &row);
                    // this layer does not clip its wider button.
                    let narrow = row.width(Sizing::Fixed(16.0)).layer();
                    ui.container(Id::new("nested"), &narrow, |ui| {
                        overflow = Some(ui.scoped(Id::new("wide")));
                        button(ui, "wide", &row);
                    });
                    // the float escapes the scroll clip and overlaps a later layer.
                    ui.floating(Id::new("menu"), popup, &row, |ui| {
                        button(ui, "item", &row.layer());
                    });
                    button(ui, "after", &row);
                });
            });
            ui.clickable(
                Id::new("under"),
                Role::Button,
                "",
                &Style::row().grow().layer(),
                |ui, _| {
                    ui.reserve(Id::new("surface"), Role::List, Sizing::GROW, Sizing::GROW);
                },
            );
            let top = Anchor::Point(Point::new(4.0, 4.0));
            ui.floating_control(Id::new("control"), top, list, &row, |_| {});
            ui.floating_decoration(Id::new("tint"), top, &row, |_| {});
            if pass >= 3 {
                ui.modal(Id::new("modal"), popup, &row, |_| {});
            }
            core.finish_build();
            assert_eq!(core.nodes_cached, if pass == 0 { 0 } else { 6 });
            layout::layout(
                &mut core.table,
                &mut core.prev,
                &mut Vec::new(),
                &mut core.texts,
                env,
                &mut laid,
            );
            core.commit();

            let t = &core.prev;
            if let Some(id) = overflow {
                let wide = t.find(id).unwrap();
                let p = Point::new(40.0, 20.0);
                assert!(!t.rect(t.decl[wide].parent as usize).contains(p));
                assert_eq!(t.hit(p), Some(wide));
            }
            check_targets(t, Point::new(-1.0, 6.0));
            for i in 0..t.len() {
                for r in [t.rect(i), t.clip[i]] {
                    let far = r.max();
                    for x in [r.x, r.x + r.w / 2.0, far.x] {
                        for y in [r.y, r.y + r.h / 2.0, far.y] {
                            check_targets(t, Point::new(x, y));
                        }
                    }
                }
            }
        }
    }
}
