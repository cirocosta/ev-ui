//! What a box needs: sizing rules, direction, padding, gap, alignment,
//! decoration, and the roles a node can play. All `Copy`, built with
//! struct-update syntax or the small builder methods.
//!
//! Units are logical pixels. Values that are NaN or negative are treated
//! as zero when a node is declared (`Style::sanitized`), so layout never
//! sees them; an infinite `max` means unbounded.

use ev_draw::color::Paint;
use ev_draw::geom::Point;
use ev_host::Cursor;

use crate::id::Id;

/// The largest finite length layout accepts; it keeps sums finite.
const LIMIT: f32 = 1.0e7;

/// NaN becomes zero; negative values become zero; huge ones are capped.
fn finite(v: f32) -> f32 {
    if v.is_nan() { 0.0 } else { v.clamp(0.0, LIMIT) }
}

/// How one axis of a box is sized.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum Sizing {
    /// Exactly this many pixels.
    Fixed(f32),
    /// As large as the content (children plus padding and gaps), clamped.
    Fit {
        /// Smallest size.
        min: f32,
        /// Largest size.
        max: f32,
    },
    /// A weighted share of the space the siblings leave on the parent's
    /// main axis; fills the parent on its cross axis. Clamped.
    Grow {
        /// Share of the free space, relative to the siblings' weights.
        weight: f32,
        /// Smallest size.
        min: f32,
        /// Largest size.
        max: f32,
    },
    /// This many percent (50.0 is half) of the parent's content box.
    Percent(f32),
}

impl Sizing {
    /// Fit the content, without limits.
    pub const FIT: Sizing = Sizing::Fit {
        min: 0.0,
        max: f32::INFINITY,
    };
    /// Grow with weight 1, without limits.
    pub const GROW: Sizing = Sizing::Grow {
        weight: 1.0,
        min: 0.0,
        max: f32::INFINITY,
    };

    /// Fit the content between `min` and `max`.
    pub const fn fit(min: f32, max: f32) -> Sizing {
        Sizing::Fit { min, max }
    }

    /// Grow with the given weight, without limits.
    pub const fn grow(weight: f32) -> Sizing {
        Sizing::Grow {
            weight,
            min: 0.0,
            max: f32::INFINITY,
        }
    }

    /// Grow with weight 1 between `min` and `max`.
    pub const fn grow_between(min: f32, max: f32) -> Sizing {
        Sizing::Grow {
            weight: 1.0,
            min,
            max,
        }
    }

    /// A copy without NaN, negative or inverted values.
    pub(crate) fn sanitized(self) -> Sizing {
        let size = finite;
        // a NaN maximum means unbounded; a maximum below the minimum
        // yields to the minimum
        let upper = |max: f32, lo: f32| {
            if max.is_nan() {
                f32::INFINITY
            } else {
                max.max(lo)
            }
        };
        match self {
            Sizing::Fixed(v) => Sizing::Fixed(size(v)),
            Sizing::Percent(v) => Sizing::Percent(size(v)),
            Sizing::Fit { min, max } => {
                let lo = size(min);
                Sizing::Fit {
                    min: lo,
                    max: upper(max, lo),
                }
            }
            Sizing::Grow { weight, min, max } => {
                let lo = size(min);
                Sizing::Grow {
                    weight: size(weight),
                    min: lo,
                    max: upper(max, lo),
                }
            }
        }
    }
}

/// The main axis of a container.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Direction {
    /// Children left to right.
    #[default]
    Row,
    /// Children top to bottom.
    Column,
}

impl Direction {
    /// 0 for x, 1 for y.
    pub(crate) const fn axis(self) -> usize {
        match self {
            Direction::Row => 0,
            Direction::Column => 1,
        }
    }
}

/// Where children sit along an axis when there is room to spare.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Align {
    /// Toward the origin edge.
    #[default]
    Start,
    /// In the middle.
    Center,
    /// Toward the far edge.
    End,
}

/// Padding on each side.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct Edges {
    /// Left.
    pub left: f32,
    /// Top.
    pub top: f32,
    /// Right.
    pub right: f32,
    /// Bottom.
    pub bottom: f32,
}

impl Edges {
    /// The same on every side.
    pub const fn all(v: f32) -> Edges {
        Edges {
            left: v,
            top: v,
            right: v,
            bottom: v,
        }
    }

    /// `x` left and right, `y` top and bottom.
    pub const fn xy(x: f32, y: f32) -> Edges {
        Edges {
            left: x,
            top: y,
            right: x,
            bottom: y,
        }
    }

    /// Start and end padding on axis `a` (0 for x, 1 for y).
    pub(crate) fn axis(&self, a: usize) -> (f32, f32) {
        if a == 0 {
            (self.left, self.right)
        } else {
            (self.top, self.bottom)
        }
    }

    fn sanitized(self) -> Edges {
        let s = finite;
        Edges {
            left: s(self.left),
            top: s(self.top),
            right: s(self.right),
            bottom: s(self.bottom),
        }
    }
}

/// A soft shadow under a box: the box's shape moved down by `y`, in
/// `paint`, its edge fading out over `blur`.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Shadow {
    /// The shadow's color, usually the text color at a low alpha.
    pub paint: Paint,
    /// How far its edge fades, in logical pixels.
    pub blur: f32,
    /// How far below the box it sits.
    pub y: f32,
}

/// Everything a box needs.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Style {
    /// Horizontal sizing.
    pub width: Sizing,
    /// Vertical sizing.
    pub height: Sizing,
    /// The main axis for children.
    pub direction: Direction,
    /// Space between the box's edge and its children.
    pub padding: Edges,
    /// Space between children on the main axis.
    pub gap: f32,
    /// Placement of children along the main axis.
    pub align_main: Align,
    /// Placement of each child along the cross axis.
    pub align_cross: Align,
    /// Background.
    pub fill: Option<Paint>,
    /// Corner radius of the background and border.
    pub radius: f32,
    /// Border width and paint, drawn inside the edge.
    pub border: Option<(f32, Paint)>,
    /// A soft shadow under the box: a floating surface's lift.
    pub shadow: Option<Shadow>,
    /// Clip children (and make this subtree its own paint unit).
    pub clip: bool,
    /// Paint this subtree into its own retained chunk, so it rebuilds
    /// only when it changes. Use it for parts that change at different
    /// rates, such as a tab bar versus a status line.
    pub layer: bool,
    /// The pointer's shape while this node is hovered (inherited by its
    /// children that set none). Clickable nodes without one show the
    /// pointing hand.
    pub cursor: Option<Cursor>,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            width: Sizing::FIT,
            height: Sizing::FIT,
            direction: Direction::Row,
            padding: Edges::default(),
            gap: 0.0,
            align_main: Align::Start,
            align_cross: Align::Start,
            fill: None,
            radius: 0.0,
            border: None,
            shadow: None,
            clip: false,
            layer: false,
            cursor: None,
        }
    }
}

impl Style {
    /// A row.
    pub fn row() -> Style {
        Style::default()
    }

    /// A column.
    pub fn column() -> Style {
        Style {
            direction: Direction::Column,
            ..Style::default()
        }
    }

    /// Sets the width.
    #[must_use]
    pub fn width(mut self, width: Sizing) -> Style {
        self.width = width;
        self
    }

    /// Sets the height.
    #[must_use]
    pub fn height(mut self, height: Sizing) -> Style {
        self.height = height;
        self
    }

    /// Sets both sizes.
    #[must_use]
    pub fn size(self, width: Sizing, height: Sizing) -> Style {
        Style {
            width,
            height,
            ..self
        }
    }

    /// Fills the parent on both axes.
    #[must_use]
    pub fn grow(self) -> Style {
        self.size(Sizing::GROW, Sizing::GROW)
    }

    /// The same padding on every side.
    #[must_use]
    pub fn pad(mut self, v: f32) -> Style {
        self.padding = Edges::all(v);
        self
    }

    /// Sets the padding.
    #[must_use]
    pub fn padding(mut self, padding: Edges) -> Style {
        self.padding = padding;
        self
    }

    /// Sets the gap between children.
    #[must_use]
    pub fn gap(mut self, gap: f32) -> Style {
        self.gap = gap;
        self
    }

    /// Sets the main and cross alignment.
    #[must_use]
    pub fn align(mut self, main: Align, cross: Align) -> Style {
        self.align_main = main;
        self.align_cross = cross;
        self
    }

    /// Sets the background.
    #[must_use]
    pub fn fill(mut self, paint: impl Into<Paint>) -> Style {
        self.fill = Some(paint.into());
        self
    }

    /// Sets the corner radius.
    #[must_use]
    pub fn radius(mut self, radius: f32) -> Style {
        self.radius = radius;
        self
    }

    /// Sets the border.
    #[must_use]
    pub fn border(mut self, width: f32, paint: impl Into<Paint>) -> Style {
        self.border = Some((width, paint.into()));
        self
    }

    /// Sets the shadow under the box.
    #[must_use]
    pub fn shadow(mut self, shadow: Shadow) -> Style {
        self.shadow = Some(shadow);
        self
    }

    /// Clips children to the box.
    #[must_use]
    pub fn clip(mut self) -> Style {
        self.clip = true;
        self
    }

    /// Paints the subtree into its own retained chunk.
    #[must_use]
    pub fn layer(mut self) -> Style {
        self.layer = true;
        self
    }

    /// Sets the pointer's shape over the node.
    #[must_use]
    pub fn cursor(mut self, cursor: Cursor) -> Style {
        self.cursor = Some(cursor);
        self
    }

    /// The sizing along axis `a` (0 for x, 1 for y).
    pub(crate) fn sizing(&self, a: usize) -> Sizing {
        if a == 0 { self.width } else { self.height }
    }

    /// A copy without NaN, negative or inverted values.
    pub(crate) fn sanitized(mut self) -> Style {
        self.width = self.width.sanitized();
        self.height = self.height.sanitized();
        self.padding = self.padding.sanitized();
        let s = finite;
        self.gap = s(self.gap);
        self.radius = s(self.radius);
        self.border = self.border.map(|(w, p)| (s(w), p));
        self
    }

    /// A hash of every field. Equal styles have the same one, except that
    /// 0.0 and -0.0 are told apart. A sum of products needs no step to wait
    /// for the one before it, which matters when every style is new.
    pub(crate) fn hash(&self) -> u64 {
        let Style {
            width,
            height,
            direction,
            padding:
                Edges {
                    left,
                    top,
                    right,
                    bottom,
                },
            gap,
            align_main,
            align_cross,
            fill,
            radius,
            border,
            shadow,
            clip,
            layer,
            cursor,
        } = *self;
        let pair = |a: f32, b: f32| u64::from(a.to_bits()) << 32 | u64::from(b.to_bits());
        let side = |s: Sizing| match s {
            Sizing::Fixed(v) => (0, v, pair(0.0, 0.0)),
            Sizing::Percent(v) => (1, v, pair(0.0, 0.0)),
            Sizing::Fit { min, max } => (2, 0.0, pair(min, max)),
            Sizing::Grow { weight, min, max } => (3, weight, pair(min, max)),
        };
        let paint = |p: Option<Paint>| match p {
            None => 0,
            Some(Paint::Indexed { index, alpha }) => {
                1 << 32 | u64::from(index.0) << 8 | u64::from(alpha)
            }
            Some(Paint::Literal(c)) => 2 << 32 | u64::from(c.pack()),
        };
        let ((wide, w, w_range), (high, h, h_range)) = (side(width), side(height));
        let kinds = [
            wide,
            high,
            direction as u64,
            align_main as u64,
            align_cross as u64,
            u64::from(clip),
            u64::from(layer),
            cursor.map_or(0, |c| c as u64 + 1),
        ];
        let words = [
            kinds.into_iter().fold(0, |all, kind| all << 8 | kind),
            pair(w, h),
            w_range,
            h_range,
            pair(left, top),
            pair(right, bottom),
            pair(gap, radius),
            paint(fill),
            border.map_or(0, |(w, _)| 1 << 32 | u64::from(w.to_bits())),
            paint(border.map(|(_, p)| p)),
            shadow.map_or(0, |s| pair(s.blur, s.y)),
            paint(shadow.map(|s| s.paint)),
        ];
        let mut key = 0x9E37_79B9_7F4A_7C15u64;
        let sum = words.into_iter().fold(0u64, |sum, word| {
            key = key.wrapping_mul(0xD134_2543_DE82_EF95).wrapping_add(2);
            sum.wrapping_add((word ^ word >> 32).wrapping_mul(key))
        });
        sum ^ sum >> 32
    }
}

/// How a one-line label that has less room than its text ends: the whole
/// text when it fits, else a cut ending with an ellipsis. The cut never
/// falls inside a grapheme cluster.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum Truncate {
    /// No cut: the label keeps its size (and wraps if it asked to).
    #[default]
    None,
    /// The start of the text, then an ellipsis.
    End,
    /// The start and the end of the text, with an ellipsis between.
    Middle,
}

/// What a node is, for input and accessibility.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum Role {
    /// Plain structure.
    #[default]
    None,
    /// A push button.
    Button,
    /// Static text.
    Label,
    /// A tab.
    Tab,
    /// A single or multi-line text field.
    TextField,
    /// A text field that holds a secret (see `TextFieldState::set_secret`):
    /// a screen reader is to be told it is secure text and given no value.
    /// The role reaches a screen reader only once the host has an
    /// accessibility bridge; the macOS host exposes one group with no
    /// children today.
    SecureTextField,
    /// A list or a surface of rows.
    List,
    /// A row of a list.
    ListItem,
    /// A menu.
    Menu,
    /// An item of a menu.
    MenuItem,
    /// A dialog.
    Dialog,
    /// A picture.
    Image,
    /// A named group of other nodes.
    Group,
}

impl Role {
    /// Whether `Tab` reaches nodes of this role.
    pub const fn focusable(self) -> bool {
        matches!(
            self,
            Role::Button
                | Role::Tab
                | Role::TextField
                | Role::SecureTextField
                | Role::List
                | Role::ListItem
                | Role::MenuItem
        )
    }
}

/// Which side of the anchor node a floating layer opens on.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Side {
    /// Under the node.
    Below,
    /// Over the node.
    Above,
    /// To the right of the node.
    Right,
    /// To the left of the node.
    Left,
}

/// Where a floating layer sits.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum Anchor {
    /// In the window: `x` and `y` pick the corner, edge or center it
    /// sits at, and `offset` is added to its position.
    Window {
        /// Horizontal placement.
        x: Align,
        /// Vertical placement.
        y: Align,
        /// Extra shift in pixels.
        offset: Point,
    },
    /// Next to a node. The node's rectangle comes from this frame's
    /// layout when the node is laid out before the float, else from the
    /// frame on screen. The float is not shown while no frame knows the
    /// node, or while the node is on a logical page in a float declared
    /// after this one.
    Node {
        /// The node, as declared in the scope of the `floating` call.
        id: Id,
        /// The side of the node.
        side: Side,
        /// Alignment along the node's edge.
        align: Align,
        /// Extra shift in pixels.
        offset: Point,
    },
    /// Inside a node's rectangle, for a control that floats over a feed:
    /// `x` and `y` pick the corner, edge or center it sits at. The node is
    /// found like [`Anchor::Node`]'s.
    Inside {
        /// The node, as declared in the scope of the `floating` call.
        id: Id,
        /// Horizontal placement inside the node.
        x: Align,
        /// Vertical placement inside the node.
        y: Align,
        /// Extra shift in pixels.
        offset: Point,
    },
    /// At a point, such as the pointer for a context menu.
    Point(Point),
}

impl Anchor {
    /// The node the anchor refers to, if any.
    pub const fn node(&self) -> Option<Id> {
        match *self {
            Anchor::Node { id, .. } | Anchor::Inside { id, .. } => Some(id),
            _ => None,
        }
    }

    /// Top-left corner of the window, shifted by `offset`.
    pub const fn window(x: Align, y: Align, offset: Point) -> Anchor {
        Anchor::Window { x, y, offset }
    }

    /// Below `id`, left edges aligned, no shift.
    pub const fn below(id: Id) -> Anchor {
        Anchor::Node {
            id,
            side: Side::Below,
            align: Align::Start,
            offset: Point::new(0.0, 0.0),
        }
    }
}
