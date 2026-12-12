//! The geometry table: what was on screen, node by node, for input,
//! drag and drop, the text input client and accessibility. It is a view of
//! the last committed frame's node array; nothing is copied.
//!
//! Every node of the frame is in it, whatever its role: id, role, label,
//! rectangle (window coordinates, logical pixels), declaring parent,
//! whether Tab reaches it, and the paint layer it was drawn in.

use ev_draw::geom::Rect;

use crate::id::Id;
use crate::node::{NONE, Table, flag};
use crate::style::Role;

/// One node of the geometry table.
#[derive(Copy, Clone)]
pub struct GeoNode<'a> {
    table: &'a Table,
    index: usize,
}

impl<'a> GeoNode<'a> {
    /// The node's id, scope included.
    pub fn id(&self) -> Id {
        self.table.id(self.index)
    }

    /// What the node is.
    pub fn role(&self) -> Role {
        self.table.decl[self.index].role
    }

    /// The node's label: a label's text, a button's caption, or what the
    /// widget was given for accessibility.
    pub fn label(&self) -> &'a str {
        self.table.label(self.index)
    }

    /// The node's rectangle in the window.
    pub fn rect(&self) -> Rect {
        self.table.rect(self.index)
    }

    /// The effective inherited clip in window coordinates.
    pub fn clip(&self) -> Rect {
        self.table.clip[self.index]
    }

    /// Whether this node is a floating root or belongs to a floating subtree.
    pub fn in_float(&self) -> bool {
        self.table.has(self.index, flag::FLOAT | flag::IN_FLOAT)
    }

    /// Position in declaration order.
    pub fn index(&self) -> usize {
        self.index
    }

    /// The declaring parent's index; `None` for the root.
    pub fn parent(&self) -> Option<usize> {
        let parent = self.table.decl[self.index].parent;
        (parent != NONE).then_some(parent as usize)
    }

    /// Whether Tab reaches the node.
    pub fn focusable(&self) -> bool {
        self.table.has(self.index, flag::FOCUS)
    }

    /// Whether the node is a pointer target.
    pub fn interactive(&self) -> bool {
        self.table.has(self.index, flag::HIT)
    }

    /// The paint layer (unit) the node belongs to, in declaration order.
    pub fn layer(&self) -> usize {
        self.table.decl[self.index].unit as usize
    }
}

/// The nodes of the frame on screen, in declaration order.
#[derive(Copy, Clone)]
pub struct Geometry<'a> {
    table: &'a Table,
}

impl<'a> Geometry<'a> {
    pub(crate) fn new(table: &'a Table) -> Self {
        Self { table }
    }

    /// How many nodes the frame had, the implicit root included.
    pub fn len(&self) -> usize {
        self.table.len()
    }

    /// Whether no frame has been committed yet.
    pub fn is_empty(&self) -> bool {
        self.table.len() == 0
    }

    /// The node at `index` in declaration order.
    pub fn node(&self, index: usize) -> Option<GeoNode<'a>> {
        (index < self.table.len()).then_some(GeoNode {
            table: self.table,
            index,
        })
    }

    /// The node with this id (as returned in `Response::id`).
    pub fn get(&self, id: Id) -> Option<GeoNode<'a>> {
        self.node(self.table.find(id)?)
    }

    /// The rectangle of the node with this id.
    pub fn rect(&self, id: Id) -> Option<Rect> {
        self.table.rect_of(id)
    }

    /// Finds the adjacent keyboard stop after a native browser hands
    /// focus back to its chrome.
    pub fn focus_step(&self, from: Id, forward: bool) -> Option<Id> {
        self.table.focus_step(Some(from), forward)
    }

    /// Visible rectangle for a native sibling under the canvas's floating UI.
    /// Vertical edge strips reserve space for pane resize handles. A menu
    /// intersecting the page or a window modal takes precedence over it.
    pub fn native_browser_clip(&self, mut area: Rect) -> Option<Rect> {
        for float in &self.table.floats {
            if float.modal {
                return None;
            }
            let index = float.node as usize;
            let cover = self.table.rect(index).intersect(self.table.clip[index]);
            if cover.intersect(area).is_empty() {
                continue;
            }
            let end = area.max();
            let cover_end = cover.max();
            if cover.y > area.y || cover_end.y < end.y {
                return None;
            }
            if cover.x <= area.x {
                area.x = cover_end.x;
                area.w = end.x - area.x;
            } else if cover_end.x >= end.x {
                area.w = cover.x - area.x;
            } else {
                return None;
            }
        }
        (!area.is_empty()).then_some(area)
    }

    /// Every node, in declaration order.
    pub fn iter(&self) -> impl Iterator<Item = GeoNode<'a>> + '_ {
        (0..self.len()).filter_map(|i| self.node(i))
    }

    /// The presented wheel owner: a scroll, reserved surface or blocking float.
    pub fn wheel_target(&self, p: ev_draw::geom::Point) -> Option<GeoNode<'a>> {
        self.node(self.table.wheel_target(p)?)
    }

    /// The topmost pointer target at `p`.
    pub fn hit(&self, p: ev_draw::geom::Point) -> Option<GeoNode<'a>> {
        self.node(self.table.hit(p)?)
    }
}
