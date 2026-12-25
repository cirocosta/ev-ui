//! An opt-in page whose virtual spans have exact document coordinates.
//!
//! Immediate blocks must have bounded node counts and local dimensions. A
//! logical flow does not virtualize their children or widen ordinary layout.

use ev_draw::geom::{Point, Rect, Size};
use ev_host::{Event, ScrollPhase, ScrollUnit, Time};
use std::panic::Location;
use std::time::{Duration, Instant};

use crate::layout::Env;
use crate::node::{NONE, Table, flag};
use crate::text_field::Caret;
use crate::{Id, Response, Role, Style, Ui};

#[derive(Clone, Copy)]
#[allow(clippy::struct_excessive_bools)] // independent properties of the text owner
pub(crate) struct TextClaim {
    pub owner: Id,
    pub viewport: Id,
    pub caret: Rect,
    pub secret: bool,
    pub collapsed: bool,
    pub epoch: Time,
    pub wants_tabs: bool,
    pub presentation_visible: bool,
}

impl TextClaim {
    pub fn blink(&self, now: Time) -> Option<(Caret, Time)> {
        if !self.collapsed || !self.presentation_visible {
            return None;
        }
        let n = now.since(self.epoch).as_nanos() / crate::text_field::BLINK.as_nanos();
        let next = self.epoch + crate::text_field::BLINK * u32::try_from(n + 1).unwrap_or(u32::MAX);
        let caret = Caret {
            rect: self.caret,
            visible: n.is_multiple_of(2),
        };
        Some((caret, next))
    }
}

pub(crate) fn check_style(style: &Style) {
    for size in [style.width, style.height] {
        if let crate::Sizing::Fixed(v) = size {
            assert!(
                v.is_finite() && (0.0..=1.0e7).contains(&v),
                "unsupported immediate flow dimension"
            );
        }
    }
}

pub(crate) fn text_geometry(
    table: &Table,
    claim: TextClaim,
    scale: f32,
    window: Size,
) -> Option<ev_host::Rect> {
    let at = table.find(claim.viewport)?;
    let unit = &table.units[table.decl[at].unit as usize];
    let mut origin = unit.origin;
    let Some(flow) = table.flows.containing(table, at) else {
        // an ordinary field's slot already includes its final scroll.
        let caret = crate::paint::snap_caret(claim.caret, origin, scale);
        return Some(ev_host::Rect {
            x: origin.x + caret.x,
            y: origin.y + caret.y,
            width: caret.w,
            height: caret.h,
        });
    };
    let root = flow.root as usize;
    let viewport = table
        .rect(root)
        .intersect(table.clip[root])
        .intersect(Rect::new(0.0, 0.0, window.w, window.h));
    if let Some(block) = flow
        .blocks
        .iter()
        .find(|b| b.node as usize <= at && at < table.end(b.node as usize))
        && table.clip[block.node as usize].is_empty()
    {
        // a clipped block keeps bounded local geometry, not its document y
        let local_y = origin.y - table.pos[block.node as usize][1] + claim.caret.y;
        let y = (block.top + f64::from(local_y))
            .max(f64::from(viewport.y))
            .min(f64::from(
                viewport.y + (viewport.h - claim.caret.h).max(0.0),
            ));
        #[allow(clippy::cast_possible_truncation)] // projected into the bounded current viewport
        {
            origin = Point::new(origin.x, y as f32 - claim.caret.y);
        }
    }
    let caret = crate::paint::snap_caret(claim.caret, origin, scale);
    // a partially visible field can still have its caret beyond the page;
    // project the whole snapped rectangle against actual ancestor clipping
    let width = caret.w.min(viewport.w.max(0.0));
    let height = caret.h.min(viewport.h.max(0.0));
    Some(ev_host::Rect {
        x: (origin.x + caret.x).clamp(viewport.x, viewport.x + (viewport.w - width).max(0.0)),
        y: (origin.y + caret.y).clamp(viewport.y, viewport.y + (viewport.h - height).max(0.0)),
        width,
        height,
    })
}

/// A stable position inside one block, at a viewport-relative y coordinate.
#[derive(Clone, Copy, Debug)]
pub struct FlowAnchor {
    pub block: Id,
    pub within: f64,
    pub viewport_y: f32,
}

/// Final geometry of a virtual span. All rectangles are window-local.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpanViewport {
    pub origin_x: f32,
    pub full_width: f32,
    /// an on-page span shorter than a pixel can keep its horizontal
    /// intersection with zero height. it has no paint or hit area.
    pub clip: Rect,
    /// Exact content position at the top of the clip. a span snapped
    /// to a horizontal line keeps its offset before snapping. a fully
    /// hidden span has no meaningful content position.
    pub content_offset: f64,
}

struct Block {
    id: Id,
    prefix: f64,
    extent: f64,
    active: bool,
}

/// One page offset and a bounded table of stable block prefixes.
pub struct LogicalFlow {
    blocks: Vec<Block>,
    offset: f64,
    extent: f64,
    navigation: Option<FlowAnchor>,
}

impl LogicalFlow {
    /// Preallocates the page's fixed block set. IDs are local to the flow.
    ///
    /// # Panics
    /// Panics for duplicate block IDs.
    pub fn new(ids: &[Id]) -> Self {
        let mut blocks = Vec::with_capacity(ids.len());
        for &id in ids {
            assert!(
                !blocks.iter().any(|b: &Block| b.id == id),
                "duplicate flow block"
            );
            blocks.push(Block {
                id,
                prefix: 0.0,
                extent: 0.0,
                active: false,
            });
        }
        Self {
            blocks,
            offset: 0.0,
            extent: 0.0,
            navigation: None,
        }
    }

    /// The exact document offset; ordinary scrollbar floats are not involved.
    pub fn offset(&self) -> f64 {
        self.offset
    }
    /// The current exact sum of active block extents.
    pub fn extent(&self) -> f64 {
        self.extent
    }

    /// Requests a document position, clamped to the current viewport at resolve.
    pub fn set_offset(&mut self, offset: f64) {
        self.offset = if offset.is_nan() {
            0.0
        } else {
            offset.clamp(0.0, f64::MAX)
        };
        self.navigation = None;
    }

    /// The current document-space top of an active block.
    pub fn block_top(&self, id: Id) -> Option<f64> {
        self.blocks
            .iter()
            .find(|b| b.id == id && b.active)
            .map(|b| b.prefix)
    }

    /// Takes wheel navigation in the old, presented block coordinates.
    pub fn take_navigation(&mut self) -> Option<FlowAnchor> {
        self.navigation.take()
    }

    /// Converts a document offset through the last presented block prefixes.
    /// An offset above the page is its top.
    pub fn anchor_at(&self, offset: f64) -> Option<FlowAnchor> {
        let offset = offset.max(0.0);
        let block = self
            .blocks
            .iter()
            .filter(|b| b.active)
            .find(|b| offset >= b.prefix && offset < b.prefix + b.extent)
            .or_else(|| {
                self.blocks
                    .iter()
                    .filter(|b| b.active)
                    .max_by(|a, b| a.prefix.total_cmp(&b.prefix))
            })?;
        Some(FlowAnchor {
            block: block.id,
            within: (offset - block.prefix).max(0.0),
            viewport_y: 0.0,
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct FrameBlock {
    pub id: Id,
    pub node: u32,
    pub virtual_extent: Option<f64>,
    pub top: f64,
}

#[derive(Default)]
pub(crate) struct FrameFlows {
    pages: Vec<FrameFlow>,
    count: usize,
    pub local_pos: Vec<[f32; 2]>,
    pub local_clip: Vec<Rect>,
    /// The floats that were placed for a page to resolve in. Their pages
    /// keep that place, so the floats are not placed again.
    pub early: Vec<bool>,
}

impl FrameFlows {
    pub fn clear(&mut self) {
        self.count = 0;
        self.early.clear();
    }

    pub fn open(&mut self, root: u32, offset: f64) {
        if self.count == self.pages.len() {
            self.pages.push(FrameFlow {
                root,
                offset,
                blocks: Vec::new(),
                resolved: false,
                discarded: false,
            });
        } else {
            let flow = &mut self.pages[self.count];
            flow.root = root;
            flow.offset = offset;
            flow.blocks.clear();
            flow.resolved = false;
            flow.discarded = false;
        }
        self.count += 1;
    }

    pub fn active(&self) -> &[FrameFlow] {
        &self.pages[..self.count]
    }

    pub fn active_mut(&mut self) -> &mut [FrameFlow] {
        &mut self.pages[..self.count]
    }

    // Flows are declared in node order and cannot nest.
    pub fn containing(&self, table: &Table, node: usize) -> Option<&FrameFlow> {
        let pages = self.active();
        let at = pages
            .partition_point(|flow| (flow.root as usize) <= node)
            .checked_sub(1)?;
        let flow = &pages[at];
        (node < table.end(flow.root as usize)).then_some(flow)
    }
}

pub(crate) struct FrameFlow {
    pub root: u32,
    pub blocks: Vec<FrameBlock>,
    pub offset: f64,
    pub resolved: bool,
    pub discarded: bool,
}

/// Measured bounded chrome, before final paint or host input publication.
pub struct LogicalLayoutCx<'a> {
    pub(crate) table: &'a mut Table,
    pub(crate) index: usize,
    pub(crate) env: Env,
    pub(crate) now: Time,
    pub(crate) target: Time,
    pub(crate) started: Instant,
    pub(crate) request: &'a mut bool,
    pub(crate) request_from: &'a mut Option<&'static Location<'static>>,
}

impl LogicalLayoutCx<'_> {
    /// Fully scoped ID of the measured flow root.
    pub fn id(&self) -> Id {
        self.table.decl[self.flow().root as usize].id
    }

    /// Bounded height of the measured viewport before logical placement.
    pub fn viewport_height(&self) -> f32 {
        self.table.size[self.flow().root as usize][1]
    }

    fn flow(&self) -> &FrameFlow {
        &self.table.flows.active()[self.index]
    }

    fn flow_mut(&mut self) -> &mut FrameFlow {
        &mut self.table.flows.active_mut()[self.index]
    }

    /// Replaces only a virtual extent, before the single final resolution.
    ///
    /// # Panics
    /// Panics after resolution, for a missing/nonvirtual block, or invalid extent.
    pub fn set_span_extent(&mut self, id: Id, extent: f64) {
        assert!(!self.flow().resolved, "extent changed after resolution");
        assert!(
            extent.is_finite() && extent >= 0.0,
            "invalid virtual extent"
        );
        let block = self
            .flow_mut()
            .blocks
            .iter_mut()
            .find(|b| b.id == id && b.virtual_extent.is_some())
            .expect("virtual flow block");
        block.virtual_extent = Some(extent);
    }

    /// A measured node's block and local top. A span starts at zero; floats are excluded.
    pub fn local_top(&self, node: Id) -> Option<(Id, f32)> {
        let at = self.table.find(node)?;
        if self.table.has(at, flag::FLOAT | flag::IN_FLOAT) {
            return None;
        }
        let block = self
            .flow()
            .blocks
            .iter()
            .find(|b| b.node as usize <= at && at < self.table.end(b.node as usize))?;
        let top = if block.virtual_extent.is_some() {
            0.0
        } else {
            self.table.flows.local_pos.get(at)?[1]
        };
        Some((block.id, top))
    }

    /// Chooses work, not presentation, using exact current declared extents.
    /// Returns None after resolution or for a nonvirtual/unplaced floating root.
    pub fn work_area(
        &self,
        flow: &LogicalFlow,
        id: Id,
        anchor: Option<FlowAnchor>,
    ) -> Option<crate::surface::SurfaceWorkArea> {
        if self.flow().resolved
            || self
                .table
                .has(self.flow().root as usize, flag::IN_FLOAT | flag::FLOAT)
        {
            return None;
        }
        let mut total = 0.0;
        let mut top = None;
        let mut target = None;
        let mut extent = 0.0;
        for b in &self.flow().blocks {
            let height = self.block_extent(b.id)?;
            if b.id == id && b.virtual_extent.is_some() {
                top = Some(total);
                extent = height;
            }
            if anchor.is_some_and(|a| a.block == b.id) {
                target = Some(total);
            }
            total += height;
            assert!(total.is_finite(), "flow extent overflow");
        }
        let top = top?;
        let root = self.flow().root as usize;
        let root_rect = self.table.rect(root);
        let offset = match (anchor, target) {
            (Some(a), Some(prefix)) => prefix + a.within - f64::from(a.viewport_y),
            _ => flow.offset(),
        }
        .max(0.0)
        .min((total - f64::from(root_rect.h)).max(0.0));
        let top = f64::from(root_rect.y) + top - offset;
        let clip = self.table.clip[root].intersect(root_rect);
        let rect = crate::layout::flow_span_rect(root_rect, clip, top, extent);
        let (clip, offset) = self.span_clip(rect.intersect(clip), top, extent);
        Some(crate::surface::SurfaceWorkArea {
            width: crate::layout::snap_rect(root_rect, self.env.scale).w,
            scale: ev_draw::geom::Scale(self.env.scale),
            y: clip.y,
            height: clip.h,
            offset,
            visible: clip.w > 0.0,
        })
    }

    /// a subpixel intersection can be the tail of a long span. preserve
    /// its document position through both work and final resolution.
    fn span_clip(&self, rect: Rect, top: f64, extent: f64) -> (Rect, f64) {
        let clip = crate::layout::snap_rect(rect, self.env.scale);
        if !clip.is_empty() {
            return (clip, (f64::from(clip.y) - top).max(0.0));
        }
        let root = self.flow().root as usize;
        let page = self.table.clip[root].intersect(self.table.rect(root));
        let start = top.max(f64::from(page.y));
        if page.is_empty()
            || start >= f64::from(page.y + page.h)
            || (top < start && top + extent <= start)
        {
            return (Rect::default(), 0.0);
        }
        #[allow(clippy::cast_possible_truncation)] // the origin is within the page
        let line = Rect::new(page.x, start as f32, page.w, 0.0);
        let line = crate::layout::snap_rect(line, self.env.scale);
        let page = crate::layout::snap_rect(page, self.env.scale);
        if line.y < page.y + page.h {
            (line, start - top)
        } else {
            (Rect::default(), 0.0)
        }
    }

    /// Time left before this frame's target, with elapsed work subtracted.
    pub fn remaining(&self) -> Duration {
        self.target
            .since(self.now)
            .saturating_sub(self.started.elapsed())
    }
    /// Measured local extent; no provisional span rectangle is published.
    pub fn block_extent(&self, id: Id) -> Option<f64> {
        let b = self.flow().blocks.iter().find(|b| b.id == id)?;
        Some(
            b.virtual_extent
                .unwrap_or_else(|| f64::from(self.table.size[b.node as usize][1])),
        )
    }

    /// Resolves the page once. A supplied anchor overrides pending navigation.
    ///
    /// # Panics
    /// Panics for duplicate resolution, undeclared blocks, invalid extents or
    /// unsupported immediate blocks. Immediate content must remain bounded.
    pub fn resolve(&mut self, flow: &mut LogicalFlow, anchor: Option<FlowAnchor>) {
        assert!(!self.flow().resolved, "flow resolved twice");
        for b in &mut flow.blocks {
            b.active = false;
        }
        let mut extent = 0.0;
        for b in &self.flow().blocks {
            let height = self.block_extent(b.id).expect("declared block");
            assert!(height.is_finite() && height >= 0.0, "invalid flow extent");
            let entry = flow
                .blocks
                .iter_mut()
                .find(|entry| entry.id == b.id)
                .expect("unknown flow block");
            assert!(!entry.active, "duplicate flow block");
            entry.active = true;
            entry.prefix = extent;
            entry.extent = height;
            extent += height;
            assert!(extent.is_finite(), "flow extent overflow");
        }
        flow.extent = extent;
        if let Some(anchor) = anchor.or(flow.navigation.take())
            && let Some(top) = flow.block_top(anchor.block)
        {
            flow.offset = top + anchor.within - f64::from(anchor.viewport_y);
        }
        let height = f64::from(self.table.size[self.flow().root as usize][1]);
        flow.offset = flow.offset.max(0.0).min((extent - height).max(0.0));
        let origin = f64::from(self.table.pos[self.flow().root as usize][1]);
        let frame = self.flow_mut();
        frame.offset = flow.offset;
        frame.resolved = true;
        for b in &mut frame.blocks {
            b.top = origin + flow.block_top(b.id).expect("active block") - flow.offset;
        }
        crate::layout::place_flow(self.table, self.index);
    }

    /// Finishes a page whose owner was removed after it was declared.
    /// Its measured nodes stay in the tree for this frame with empty clips.
    /// Cached ranges inside the page rebuild if declared next frame.
    ///
    /// # Panics
    /// Panics if the page has already been resolved or discarded.
    pub fn discard(&mut self) {
        assert!(!self.flow().resolved, "flow resolved twice");
        let root = self.flow().root as usize;
        let retired = root..self.table.end(root);
        self.table.clip[retired.clone()].fill(Rect::default());
        for node in &mut self.table.hot[retired.clone()] {
            node.flags &= !(flag::HIT | flag::FOCUS);
        }
        self.table
            .floats
            .retain(|float| !retired.contains(&(float.node as usize)));
        let frame = self.flow_mut();
        frame.blocks.clear();
        frame.resolved = true;
        frame.discarded = true;
    }

    /// Final snapped span intersection. None before resolution or for a block.
    pub fn span(&self, id: Id) -> Option<SpanViewport> {
        if !self.flow().resolved {
            return None;
        }
        let b = self
            .flow()
            .blocks
            .iter()
            .find(|b| b.id == id && b.virtual_extent.is_some())?;
        let at = b.node as usize;
        // Match the final scene's edge snapping without finishing sibling flows.
        let root =
            crate::layout::snap_rect(self.table.rect(self.flow().root as usize), self.env.scale);
        let (clip, content_offset) = self.span_clip(
            self.table.rect(at).intersect(self.table.clip[at]),
            b.top,
            b.virtual_extent?,
        );
        Some(SpanViewport {
            origin_x: root.x,
            full_width: root.w,
            clip,
            content_offset,
        })
    }
}

impl crate::FrameRequest for LogicalLayoutCx<'_> {
    #[track_caller]
    fn request_frame(&mut self) {
        *self.request = true;
        self.request_from.get_or_insert_with(Location::caller);
    }
}

impl Ui<'_> {
    /// Declares a nonnested logical page. Only bounded viewport styles are
    /// supported; put padding and gaps inside immediate blocks.
    /// Resolve it once in `App::logical_layout` before reading final spans.
    ///
    /// # Panics
    /// Panics for nested flows or unsupported root decoration/layout.
    pub fn logical_flow(
        &mut self,
        id: Id,
        flow: &mut LogicalFlow,
        style: &Style,
        body: impl FnOnce(&mut Ui),
    ) -> Response {
        self.logical_flow_with_state(id, flow, style, |ui, _| body(ui))
    }

    /// Declares a logical page with access to its last resolved block geometry.
    pub fn logical_flow_with_state(
        &mut self,
        id: Id,
        flow: &mut LogicalFlow,
        style: &Style,
        body: impl FnOnce(&mut Ui, &mut LogicalFlow),
    ) -> Response {
        assert!(!self.core.in_flow(), "logical pages cannot nest");
        assert_eq!(
            style.padding,
            crate::Edges::default(),
            "pad immediate blocks instead"
        );
        assert_eq!(style.gap, 0.0, "gap immediate blocks instead");
        assert_eq!(
            style.align_main,
            crate::Align::Start,
            "align inside immediate blocks instead"
        );
        assert_eq!(
            style.align_cross,
            crate::Align::Start,
            "align inside immediate blocks instead"
        );
        check_style(style);
        assert_eq!(
            style.direction,
            crate::Direction::Column,
            "logical flow is vertical"
        );
        assert!(
            !matches!(style.height, crate::Sizing::Fit { .. }),
            "flow root needs a bounded viewport"
        );
        let style = (*style).clip();
        let root = self.core.open(&Self::spec(
            id,
            Role::None,
            flag::HIT | flag::WHEEL | flag::FLOW,
            &style,
            "",
        ));
        self.core
            .table
            .flows
            .open(u32::try_from(root).expect("node index"), flow.offset);
        let response = self.core.response(root);
        let height = self.core.prev.rect_of(response.id).map_or(0.0, |r| r.h);
        let mut at = flow.offset;
        let mut moved = false;
        for e in &self.core.events {
            if !e.consumed()
                && e.target == Some(response.id)
                && let Event::Scroll(s) = &e.event
            {
                let unit = if s.unit == ScrollUnit::Lines {
                    self.core.theme.scroll_line
                } else {
                    1.0
                };
                let delta = s.delta.1 * unit;
                // a sideways swipe, a gesture's empty last event, or one that
                // did not begin or was cancelled is not the user moving
                // through the page
                let idle = matches!(s.phase, ScrollPhase::MayBegin | ScrollPhase::Cancelled);
                if delta.is_finite() && delta != 0.0 && !idle {
                    at = (at - f64::from(delta))
                        .max(0.0)
                        .min((flow.extent - f64::from(height)).max(0.0));
                    moved = true;
                }
                e.consume();
            }
        }
        if moved {
            flow.navigation = flow.anchor_at(at);
        }
        body(self, flow);
        self.core.close();
        response
    }

    /// Declares a bounded immediate subtree as one logical block.
    ///
    /// # Panics
    /// Panics outside the direct children of the flow root.
    pub fn flow_block(&mut self, id: Id, style: &Style, body: impl FnOnce(&mut Ui)) {
        assert_eq!(
            self.core.parent(),
            self.core
                .table
                .flows
                .active()
                .last()
                .map_or(NONE, |flow| flow.root),
            "flow block must be a direct child"
        );
        let style = (*style).clip();
        let at = self
            .core
            .open(&Self::spec(id, Role::None, flag::CLIP, &style, ""));
        self.core
            .table
            .flows
            .active_mut()
            .last_mut()
            .expect("flow root")
            .blocks
            .push(FrameBlock {
                id,
                node: u32::try_from(at).expect("node index"),
                virtual_extent: None,
                top: 0.0,
            });
        body(self);
        self.core.close();
    }

    /// Declares an exact virtual extent without a huge intrinsic size or Rect.
    /// It accepts pointer input but leaves wheel ownership with the page.
    /// Its response describes presented input; validate any action against the
    /// final current intersection after resolving the page.
    ///
    /// # Panics
    /// Panics outside the flow or for negative/nonfinite extents.
    pub fn virtual_span(&mut self, id: Id, extent: f64, role: Role) -> Response {
        self.virtual_span_with(id, extent, role, 0)
    }

    pub(crate) fn virtual_span_with(
        &mut self,
        id: Id,
        extent: f64,
        role: Role,
        extra_flags: u16,
    ) -> Response {
        assert_eq!(
            self.core.parent(),
            self.core
                .table
                .flows
                .active()
                .last()
                .map_or(NONE, |flow| flow.root),
            "span must be a direct child"
        );
        assert!(
            extent.is_finite() && extent >= 0.0,
            "invalid virtual extent"
        );
        let mut flags = flag::HIT | flag::CLIP | extra_flags;
        if role.focusable() {
            flags |= flag::FOCUS;
        }
        let style = Style::column()
            .size(crate::Sizing::GROW, crate::Sizing::Fixed(0.0))
            .clip();
        let at = self.core.open(&Self::spec(id, role, flags, &style, ""));
        self.core
            .table
            .flows
            .active_mut()
            .last_mut()
            .expect("flow root")
            .blocks
            .push(FrameBlock {
                id,
                node: u32::try_from(at).expect("node index"),
                virtual_extent: Some(extent),
                top: 0.0,
            });
        let response = self.core.response(at);
        self.core.close();
        response
    }
}
