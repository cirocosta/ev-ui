//! Layout: three passes over the node array.
//!
//! 1. **Widths.** Bottom-up, every node gets an *intrinsic* width (what
//!    its content asks for, clamped by its own limits) and a *minimum*
//!    width (how far it can shrink). Top-down, each parent hands widths to
//!    its children.
//! 2. **Wrapping.** Each text is broken at its resolved width, which gives
//!    its height.
//! 3. **Heights and positions.** The same two sweeps on the vertical axis,
//!    then positions with alignment, gaps and padding, rounded to device
//!    pixels so text never lands on a fractional pixel.
//!
//! Sizing rules, per child, along a parent's content box:
//!
//! - `Fixed(v)`: `v`.
//! - `Fit { min, max }`: the sum (main axis) or maximum (cross axis) of the
//!   children's contributions, plus padding and gaps, clamped to
//!   `min..=max`. A `Fixed` child contributes its size, a `Fit` or `Grow`
//!   child its intrinsic size (the content, clamped by its limits), a
//!   `Percent` child nothing. A `Grow` child's `min` is only how far it
//!   can shrink.
//! - `Percent(p)`: `p` percent of the parent's content box.
//! - `Grow { weight, min, max }`: on the main axis, a share of what the
//!   other children leave, by weight. A share outside `min..=max` is
//!   clamped and frozen, and the space it frees or takes is shared again
//!   until none changes. On the cross axis it fills the content box,
//!   clamped.
//!
//! Shrinking: when the fixed, fit and percent children and the minimums of
//! the grow children together exceed the content box, `Fit` children give
//! up size toward their minimum, in proportion to how much each can give.
//! A minimum is the node's own `min`, or for text the longest unbreakable
//! segment when it wraps (the whole text when it does not), or the sum
//! (main) or maximum (cross) of the children's minimums. A node that
//! clips or scrolls has minimum zero. Heights never shrink: a text's
//! height follows from its wrapped width.
//!
//! Text that wraps and stands directly in a column has no minimum width
//! there: with less room than its longest word the word breaks, as no
//! sibling can give way. A `Fit` container around it keeps the word whole,
//! and so does a column with no room at all, where every glyph would get a
//! line.
//!
//! Overflow: a child that still does not fit overflows its parent, from
//! the start edge whatever the alignment, and is clipped when a clipping
//! ancestor says so. Sizes are never negative and never NaN: styles are
//! sanitized when declared and every clamp tolerates inverted bounds.
//!
//! Scrolling: along its main axis a scroll container lays its children out
//! unbounded (a `Grow` child takes its intrinsic size, a `Percent` child
//! its share of the viewport) and shifts them by the retained offset,
//! clamped to the content and rounded to device pixels.
//!
//! Floating layers are separate trees: sized against the window, then
//! placed by their anchor after the main tree. A float whose anchor node
//! neither this frame nor the one on screen has is not shown that frame,
//! and neither is one whose `clip_to` node no frame has. A float is
//! clamped to keep its top-left corner inside the window, then to keep its
//! far edges inside when it fits; its clip is the window, or the
//! `clip_to` node's rectangle intersected with its inherited clip within it.

// `i` (node), `a` (axis), `m` and `c` (main and cross axes) are the notation
// of every pass; longer names would hide the symmetry between them.
#![allow(clippy::many_single_char_names)]

use ev_draw::geom::{Point, Rect, Size};

use crate::id::Id;
use crate::node::{Label, NONE, Span, Table, flag};
use crate::style::{Align, Anchor, Direction, Side, Sizing, Style};
use crate::text_cache::TextCache;

/// Differences below this are noise, not violations.
const EPS: f32 = 1e-4;

/// `v` limited to `lo..=hi`; inverted bounds give `hi`, NaN gives `lo`.
fn clamp(v: f32, lo: f32, hi: f32) -> f32 {
    v.max(lo).min(hi)
}

/// Walks the non-floating children of a node without borrowing the table
/// between steps, so the caller can write to the children it visits.
struct Kids {
    next: usize,
    end: usize,
}

impl Kids {
    fn of(t: &Table, parent: usize) -> Kids {
        Kids {
            next: parent + 1,
            end: t.hot[parent].end as usize,
        }
    }

    fn advance(&mut self, t: &Table) -> Option<usize> {
        while self.next < self.end {
            let c = self.next;
            self.next = t.hot[c].end as usize;
            if t.hot[c].flags & flag::FLOAT == 0 {
                return Some(c);
            }
        }
        None
    }
}

/// What a child adds to a fit parent along axis `a`: its size and its
/// minimum.
fn contribution(t: &Table, c: usize, a: usize) -> (f32, f32) {
    match t.style(c).sizing(a) {
        Sizing::Fixed(v) => (v, v),
        Sizing::Fit { .. } | Sizing::Grow { .. } => (t.intrinsic[c][a], t.min[c][a]),
        Sizing::Percent(_) => (0.0, 0.0),
    }
}

/// Bottom-up: intrinsic and minimum size along axis `a` for every node.
fn fit(t: &mut Table, spans: &[Span], a: usize) {
    let (mut i, mut k) = (t.len(), spans.len());
    while i > 0 {
        i -= 1;
        // a copied range already has its results, when they still hold
        while k > 0 && spans[k - 1].start as usize > i {
            k -= 1;
        }
        if k > 0 && i < spans[k - 1].end as usize && (a == 0 || spans[k - 1].w_same) {
            i = spans[k - 1].start as usize;
            continue;
        }
        let sizing = t.style(i).sizing(a);
        // a fixed or percent node does not look at its content
        let (intrinsic, min) = match sizing {
            Sizing::Fixed(v) => (v, v),
            Sizing::Percent(_) => (0.0, 0.0),
            Sizing::Fit { min, max } | Sizing::Grow { min, max, .. } => {
                let (mut ci, mut cm) = content(t, i, a);
                if t.hot[i].flags & (flag::CLIP | flag::SCROLL) != 0 {
                    cm = 0.0;
                }
                let (ps, pe) = t.style(i).padding.axis(a);
                ci += ps + pe;
                cm += ps + pe;
                if matches!(sizing, Sizing::Fit { .. }) {
                    (clamp(ci, min, max), clamp(cm, min, max))
                } else {
                    (clamp(ci, min, max), min)
                }
            }
        };
        t.intrinsic[i][a] = intrinsic;
        t.min[i][a] = min;
    }
}

/// What the content of node `i` asks for along axis `a`, without padding.
fn content(t: &Table, i: usize, a: usize) -> (f32, f32) {
    if t.hot[i].flags & flag::TEXT != 0 {
        let l = &t.labels[t.decl[i].label as usize];
        return if a == 0 {
            (l.w, l.min.abs())
        } else {
            (l.h, l.h)
        };
    }
    let style = t.style(i);
    let main = style.direction.axis() == a;
    let gap = style.gap;
    let (mut sum, mut sum_min, mut most, mut most_min, mut count) =
        (0.0f32, 0.0f32, 0.0f32, 0.0f32, 0u32);
    let mut kids = Kids::of(t, i);
    while let Some(c) = kids.advance(t) {
        let (extent, shrunk) = contribution(t, c, a);
        sum += extent;
        sum_min += shrunk;
        most = most.max(extent);
        most_min = most_min.max(shrunk);
        count += 1;
    }
    if main {
        #[allow(clippy::cast_precision_loss)] // child counts are small
        let gaps = gap * count.saturating_sub(1) as f32;
        (sum + gaps, sum_min + gaps)
    } else {
        (most, most_min)
    }
}

/// Top-down: the size of a tree's root against the window.
fn root_size(t: &Table, i: usize, a: usize, window: f32) -> f32 {
    match t.style(i).sizing(a) {
        Sizing::Fixed(v) => v,
        Sizing::Fit { .. } => t.intrinsic[i][a],
        Sizing::Grow { min, max, .. } => clamp(window, min, max),
        Sizing::Percent(p) => p / 100.0 * window,
    }
}

/// Top-down: sizes along axis `a` for every node.
fn size(
    t: &mut Table,
    spans: &mut [Span],
    prev: &Table,
    frozen: &mut [bool],
    a: usize,
    window: [f32; 2],
) {
    let (mut i, mut k) = (0, 0);
    while i < t.len() {
        if k < spans.len() && spans[k].start as usize == i {
            k += 1;
            if skip_span(t, prev, &mut spans[k - 1], a, window) {
                i = spans[k - 1].end as usize;
                continue;
            }
        }
        if t.decl[i].parent == NONE || t.hot[i].flags & flag::FLOAT != 0 {
            t.size[i][a] = root_size(t, i, a, window[a]);
        }
        if t.hot[i].flags & flag::TEXT == 0 && t.hot[i].end as usize > i + 1 {
            place(t, frozen, i, a);
        }
        i += 1;
    }
}

/// Takes the sizes of a copied range along axis `a` from the frame it
/// came from when its roots got the same size as there: everything inside
/// follows from that and from the content. Along y this also needs the
/// widths to be the same, since texts wrap by width.
fn skip_span(t: &mut Table, prev: &Table, s: &mut Span, a: usize, window: [f32; 2]) -> bool {
    if a == 1 && !s.w_same {
        return false;
    }
    let (start, end, from) = (s.start as usize, s.end as usize, s.from as usize);
    let mut r = start;
    while r < end {
        if t.hot[r].flags & flag::FLOAT != 0 {
            t.size[r][a] = root_size(t, r, a, window[a]);
        }
        if t.size[r][a].to_bits() != prev.xsize[from + (r - start)][a].to_bits() {
            return false;
        }
        r = t.hot[r].end as usize;
    }
    for j in 0..end - start {
        t.size[start + j][a] = prev.xsize[from + j][a];
    }
    if a == 0 {
        s.w_same = true;
        for j in 0..end - start {
            t.intrinsic[start + j][1] = prev.intrinsic[from + j][1];
            t.min[start + j][1] = prev.min[from + j][1];
        }
    } else {
        s.same = true;
    }
    true
}

fn available(size: f32, start: f32, end: f32) -> f32 {
    (size - start - end).max(0.0)
}

/// only a Fit child needs the bottom-up measurements on the cross axis.
fn cross_size(sizing: Sizing, avail: f32) -> Option<f32> {
    match sizing {
        Sizing::Fixed(v) => Some(v),
        Sizing::Fit { .. } => None,
        Sizing::Grow { min, max, .. } => Some(clamp(avail, min, max)),
        Sizing::Percent(p) => Some(p / 100.0 * avail),
    }
}

fn cross_position(at: f32, pad: f32, alignment: Align, avail: f32, size: f32) -> f32 {
    at + pad + align(alignment, avail - size)
}

/// resolve a column's inner width while declaring it. rows may still
/// gain siblings, Fit depends on content, and floats and logical flows
/// get their final origins later. all of those need the normal layout.
pub(crate) fn column_width(
    t: &Table,
    parents: impl Iterator<Item = usize>,
    column: Style,
    scale: f32,
) -> Option<f32> {
    let mut x = 0.0;
    let mut avail = 0.0;
    let mut alignment = Align::Start;
    for style in parents
        .map(|i| (!t.has(i, flag::FLOAT | flag::FLOW)).then(|| t.style(i)))
        .chain([Some(&column)])
    {
        let style = style?;
        if style.direction != Direction::Column {
            return None;
        }
        // the implicit root has a fixed width. keep exact edges down to
        // the viewport, just as position_children does before snap.
        let width = cross_size(style.width, avail)?;
        x = cross_position(x, 0.0, alignment, avail, width) + style.padding.left;
        avail = available(width, style.padding.left, style.padding.right);
        alignment = style.align_cross;
    }
    let snapped = snap_rect(Rect::new(x, 0.0, avail, 0.0), scale).w;
    snapped.is_finite().then_some(snapped)
}

/// Whether the node is text that breaks into lines at its width.
fn wraps(t: &Table, i: usize) -> bool {
    t.hot[i].flags & flag::TEXT != 0 && t.labels[t.decl[i].label as usize].min.is_sign_negative()
}

/// Sizes the children of `i` along axis `a`.
fn place(t: &mut Table, frozen: &mut [bool], i: usize, a: usize) {
    let style = t.style(i);
    let main = style.direction.axis() == a;
    let (ps, pe) = style.padding.axis(a);
    let gap = style.gap;
    let avail = available(t.size[i][a], ps, pe);
    let scrolls = t.hot[i].flags & (flag::SCROLL | flag::FLOW) != 0;
    let mut kids = Kids::of(t, i);
    if !main {
        // When padding fills the column, input rounding and the two
        // subtractions can leave a tiny positive residue. Bound that
        // noise by the operand size as well as layout's usual EPS.
        let break_words = a == 0 && avail > EPS.max(t.size[i][a] * (2.0 * f32::EPSILON));
        while let Some(c) = kids.advance(t) {
            t.size[c][a] = cross_size(t.style(c).sizing(a), avail).unwrap_or_else(|| {
                let least = if break_words && wraps(t, c) {
                    0.0
                } else {
                    t.min[c][a]
                };
                t.intrinsic[c][a].min(avail.max(least))
            });
        }
        return;
    }

    let (mut used, mut grow_min, mut weight, mut count, mut grows) =
        (0.0f32, 0.0f32, 0.0f32, 0u32, 0u32);
    while let Some(c) = kids.advance(t) {
        count += 1;
        let sizing = t.style(c).sizing(a);
        let v = match sizing {
            Sizing::Fixed(v) => v,
            Sizing::Fit { .. } => t.intrinsic[c][a],
            Sizing::Percent(p) => p / 100.0 * avail,
            Sizing::Grow { weight: w, min, .. } => {
                grow_min += min;
                weight += w;
                grows += 1;
                // provisional; the grow loop settles it
                min
            }
        };
        t.size[c][a] = v;
        frozen[c] = false;
        if !matches!(sizing, Sizing::Grow { .. }) {
            used += v;
        }
    }
    #[allow(clippy::cast_precision_loss)] // child counts are small
    let gaps = gap * count.saturating_sub(1) as f32;
    if scrolls {
        // unbounded: nothing is left to share, grow children take their content
        let mut kids = Kids::of(t, i);
        while let Some(c) = kids.advance(t) {
            if let Sizing::Grow { min, max, .. } = t.style(c).sizing(a) {
                t.size[c][a] = clamp(t.intrinsic[c][a], min, max);
            }
        }
        return;
    }
    let excess = used + gaps + grow_min - avail;
    if excess > EPS {
        used -= shrink(t, i, a, excess);
    }
    if grows > 0 {
        grow(t, frozen, i, a, (avail - used - gaps).max(0.0), weight);
    }
}

/// Takes `excess` out of the `Fit` children of `i`, each in proportion to
/// how far it is above its minimum. Returns how much it took.
fn shrink(t: &mut Table, i: usize, a: usize, excess: f32) -> f32 {
    let room = |t: &Table, c: usize| {
        if matches!(t.style(c).sizing(a), Sizing::Fit { .. }) {
            (t.size[c][a] - t.min[c][a]).max(0.0)
        } else {
            0.0
        }
    };
    let mut total = 0.0;
    let mut kids = Kids::of(t, i);
    while let Some(c) = kids.advance(t) {
        total += room(t, c);
    }
    if total <= 0.0 {
        return 0.0;
    }
    let share = (excess / total).min(1.0);
    let mut kids = Kids::of(t, i);
    while let Some(c) = kids.advance(t) {
        let r = room(t, c);
        t.size[c][a] -= r * share;
    }
    total * share
}

/// Shares `space` among the grow children of `i` by weight, as CSS
/// flexbox resolves flexible lengths. Each round gives every unfrozen
/// child its share and clamps it; when the clamps add space (positive
/// violation) only the children that hit their minimum freeze, when they
/// take space only those that hit their maximum. The space of frozen
/// children leaves the pool and the rest share what remains. When the
/// violations cancel, the current sizes are final.
fn grow(t: &mut Table, frozen: &mut [bool], i: usize, a: usize, mut space: f32, mut weight: f32) {
    loop {
        let mut violation = 0.0f32;
        let mut kids = Kids::of(t, i);
        while let Some(c) = kids.advance(t) {
            let Sizing::Grow {
                weight: w,
                min,
                max,
            } = t.style(c).sizing(a)
            else {
                continue;
            };
            if frozen[c] {
                continue;
            }
            let share = if weight > 0.0 {
                space * w / weight
            } else {
                0.0
            };
            let v = clamp(share, min, max);
            t.size[c][a] = v;
            violation += v - share;
        }
        let freeze_min = violation > EPS;
        let freeze_max = violation < -EPS;
        if !freeze_min && !freeze_max {
            return;
        }
        let (mut taken, mut gone) = (0.0f32, 0.0f32);
        let mut kids = Kids::of(t, i);
        while let Some(c) = kids.advance(t) {
            let Sizing::Grow {
                weight: w,
                min,
                max,
            } = t.style(c).sizing(a)
            else {
                continue;
            };
            if frozen[c] {
                continue;
            }
            let v = t.size[c][a];
            let share = if weight > 0.0 {
                space * w / weight
            } else {
                0.0
            };
            let freeze = if freeze_min {
                v > share && (v - min).abs() <= EPS
            } else {
                v < share && (v - max).abs() <= EPS
            };
            if freeze {
                frozen[c] = true;
                taken += v;
                gone += w;
            }
        }
        space = (space - taken).max(0.0);
        weight -= gone;
    }
}

/// Breaks every text at its resolved width and records its height.
fn wrap(t: &mut Table, spans: &[Span], texts: &mut TextCache) {
    let mut k = 0;
    for l in &mut t.labels {
        while k < spans.len() && spans[k].end <= l.node {
            k += 1;
        }
        // a copied range at the same widths has the heights it had
        if k < spans.len() && spans[k].start <= l.node && spans[k].w_same {
            continue;
        }
        wrap_label(l, t.size[l.node as usize][0], texts);
    }
}

fn wrap_label(label: &mut Label, width: f32, texts: &mut TextCache) {
    label.h = texts.wrap_to(label.slot, width);
    // the next declaration sees the revision after wrapping or cutting
    label.rev = texts.rev(label.slot);
}

/// check every width before breaking any lines. a later sibling can change
/// an earlier label's available width. once widths match, only the changed
/// labels need wrapping, at the exact widths from the previous frame.
fn reuse_labels(table: &mut Table, prev: &Table, first: usize, texts: &mut TextCache) -> bool {
    let labels = &mut table.labels[first..];
    let old = &prev.labels[first..];
    if !labels.iter().zip(old).all(|(a, b)| {
        a.node == b.node
            && a.slot == b.slot
            && a.w.to_bits() == b.w.to_bits()
            && a.min.to_bits() == b.min.to_bits()
    }) {
        return false;
    }
    for (label, previous) in labels.iter_mut().zip(old) {
        if label != previous {
            wrap_label(label, prev.xsize[label.node as usize][0], texts);
            if label.h.to_bits() != previous.h.to_bits() {
                return false;
            }
        }
    }

    // the geometry is unchanged. only the owners of new glyphs or lines
    // need a fresh paint hash.
    for (index, unit) in table.units.iter_mut().enumerate() {
        unit.reuse = u32::try_from(index).unwrap_or(NONE);
    }
    for (label, previous) in labels.iter().zip(old) {
        if label.rev != previous.rev {
            let owner = table.decl[label.node as usize].unit;
            table.units[owner as usize].reuse = NONE;
        }
    }
    true
}

/// Where along an edge of `extent` a box of `size` sits.
fn align(align: Align, free: f32) -> f32 {
    match align {
        Align::Start => 0.0,
        Align::Center => free.max(0.0) / 2.0,
        Align::End => free.max(0.0),
    }
}

/// Positions the children of `i` (absolute, exact), their clips, and the
/// scroll offset of `i` if it scrolls. `snap` rounds the results later.
fn position_children(t: &mut Table, i: usize, scale: f32) {
    #[cfg(feature = "probe")]
    {
        t.position_calls.resize(t.len(), 0);
        t.position_calls[i] += 1;
    }
    let style = t.style(i);
    let m = style.direction.axis();
    let c = 1 - m;
    let (pms, pme) = style.padding.axis(m);
    let (pcs, pce) = style.padding.axis(c);
    let (gap, align_m, align_c) = (style.gap, style.align_main, style.align_cross);
    let avail_m = available(t.size[i][m], pms, pme);
    let avail_c = available(t.size[i][c], pcs, pce);
    let (at, clip) = (t.pos[i], t.clip[i]);
    let scrolls = t.hot[i].flags & flag::SCROLL != 0;

    let total = if scrolls || align_m != Align::Start {
        let (mut total, mut count) = (0.0f32, 0u32);
        let mut kids = Kids::of(t, i);
        while let Some(k) = kids.advance(t) {
            total += t.size[k][m];
            count += 1;
        }
        #[allow(clippy::cast_precision_loss)] // child counts are small
        let gaps = gap * count.saturating_sub(1) as f32;
        total + gaps
    } else {
        0.0
    };
    let start = if scrolls {
        let s = t.scroll_of_mut(i).expect("scroll container");
        s.place((total - avail_m).max(0.0), scale);
        s.content = total + pms + pme;
        pms - s.offset
    } else {
        pms + align(align_m, avail_m - total)
    };

    // each child starts where the one before ends, computed the way the
    // rounding computes that end, so that without a gap two siblings
    // round to the same device pixel line
    let mut edge = at[m] + start;
    let mut kids = Kids::of(t, i);
    while let Some(k) = kids.advance(t) {
        t.pos[k][m] = edge;
        t.pos[k][c] = cross_position(at[c], pcs, align_c, avail_c, t.size[k][c]);
        t.clip[k] = if t.hot[k].flags & flag::CLIP != 0 {
            clip.intersect(t.rect(k))
        } else {
            clip
        };
        edge = (edge + t.size[k][m]) + gap;
    }
}

/// Positions the tree under `root`, leaving other floats' trees alone.
fn position_tree(t: &mut Table, root: usize, scale: f32) {
    let end = t.hot[root].end as usize;
    let mut i = root;
    while i < end {
        if t.hot[i].flags & flag::FLOW != 0 {
            i = t.hot[i].end as usize;
            continue;
        }
        if i != root && t.hot[i].flags & flag::FLOAT != 0 {
            i = t.hot[i].end as usize;
            continue;
        }
        // a node without children has nothing to place, unless it scrolls
        // (its offset and content size are still set)
        if t.hot[i].end as usize > i + 1 || t.hot[i].flags & flag::SCROLL != 0 {
            position_children(t, i, scale);
        }
        i += 1;
    }
}

/// Rounds both edges of every node (and of its clip) to device pixels and
/// takes the size from them, so siblings tile without gaps or overlaps
/// and no node reaches past its parent: rounding is monotonic, and the
/// exact edges were already nested.
fn snap(t: &mut Table, scale: f32) {
    for i in 0..t.len() {
        t.xsize[i] = t.size[i];
        let rect = snap_rect(t.rect(i), scale);
        t.pos[i] = [rect.x, rect.y];
        t.size[i] = [rect.w, rect.h];
        // a node that neither clips nor roots a tree shows what its
        // parent shows, which is already rounded
        let parent = t.decl[i].parent as usize;
        if t.hot[i].flags & (flag::CLIP | flag::FLOAT) == 0 && parent < i {
            t.clip[i] = t.clip[parent];
        } else {
            t.clip[i] = snap_rect(t.clip[i], scale);
        }
    }
}

/// Shared edge arithmetic for predicted work width and final chrome.
pub(crate) fn snap_rect(rect: Rect, scale: f32) -> Rect {
    let inverse = 1.0 / scale;
    let edges = |at: f32, extent: f32| {
        let lo = (at * scale).round() * inverse;
        let hi = ((at + extent) * scale).round() * inverse;
        (lo, hi - lo)
    };
    let (x, w) = edges(rect.x, rect.w);
    let (y, h) = edges(rect.y, rect.h);
    Rect::new(x, y, w, h)
}

pub(crate) fn flow_span_rect(root: Rect, clip: Rect, top: f64, extent: f64) -> Rect {
    let lo = top.max(f64::from(clip.y));
    let hi = (top + extent).min(f64::from(clip.y + clip.h));
    #[allow(clippy::cast_possible_truncation)] // intersection is window-local
    if hi > lo {
        Rect::new(root.x, lo as f32, root.w, (hi - lo) as f32)
    } else {
        Rect::default()
    }
}

/// Lists the ranges `Ui::cached` copied, with the axis-0 results they
/// carry (content only, so they hold whatever the constraints).
fn copied_ranges(t: &mut Table, prev: &Table, spans: &mut Vec<Span>) {
    spans.clear();
    for r in t.cached.records.iter().filter(|r| r.copied) {
        let (start, end, from) = (r.start.node as usize, r.end.node as usize, r.from as usize);
        for j in 0..end - start {
            t.intrinsic[start + j][0] = prev.intrinsic[from + j][0];
            t.min[start + j][0] = prev.min[from + j][0];
        }
        spans.push(Span {
            start: r.start.node,
            end: r.end.node,
            from: r.from,
            w_same: false,
            same: false,
        });
    }
}

/// Where a float of `size` goes for its anchor.
fn anchor_position(
    anchor: &Anchor,
    size: Size,
    window: Size,
    node: impl Fn(Id) -> Option<Rect>,
) -> Option<Point> {
    let along = |a: Align, start: f32, extent: f32, own: f32| start + align(a, extent - own);
    Some(match *anchor {
        Anchor::Window { x, y, offset } => Point::new(
            along(x, 0.0, window.w, size.w) + offset.x,
            along(y, 0.0, window.h, size.h) + offset.y,
        ),
        Anchor::Point(p) => p,
        Anchor::Inside { id, x, y, offset } => {
            let r = node(id)?;
            Point::new(
                along(x, r.x, r.w, size.w) + offset.x,
                along(y, r.y, r.h, size.h) + offset.y,
            )
        }
        Anchor::Node {
            id,
            side,
            align: a,
            offset,
        } => {
            // an anchor that no frame knows leaves nothing to place
            let r = node(id)?;
            let (x, y) = match side {
                Side::Below => (along(a, r.x, r.w, size.w), r.y + r.h),
                Side::Above => (along(a, r.x, r.w, size.w), r.y - size.h),
                Side::Right => (r.x + r.w, along(a, r.y, r.h, size.h)),
                Side::Left => (r.x - size.w, along(a, r.y, r.h, size.h)),
            };
            Point::new(x + offset.x, y + offset.y)
        }
    })
}

/// The window and scale a layout runs for.
#[derive(Copy, Clone)]
pub(crate) struct Env {
    pub window: Size,
    pub scale: f32,
}

/// What the last layout was computed for, to tell when a frame can take
/// its results unchanged.
#[derive(Default)]
pub(crate) struct Laid {
    env: Option<([f32; 2], f32)>,
    /// The results do not depend on the frame before (no anchor was
    /// placed from it).
    reusable: bool,
}

/// reuse measurements across declared scrolls and layout across same-size
/// label changes. return true when the painter can keep every hash.
pub(crate) fn layout(
    table: &mut Table,
    prev: &mut Table,
    frozen: &mut Vec<bool>,
    texts: &mut TextCache,
    env: Env,
    laid: &mut Laid,
) -> bool {
    let key = Some(([env.window.w, env.window.h], env.scale));
    if laid.reusable && laid.env == key && table.same_tree(prev) {
        let changed = table
            .labels
            .iter()
            .zip(&prev.labels)
            .position(|(a, b)| a != b);
        if table.same_offsets(prev, env.scale) {
            if changed.is_none_or(|first| reuse_labels(table, prev, first, texts)) {
                table.take_layout(prev);
                place_units(table);
                return changed.is_none();
            }
        } else if changed.is_none() {
            table.take_measurements(prev);
            laid.reusable = !position(table, prev, env);
            place_units(table);
            return crate::paint::keep_scroll_hashes(table, prev);
        }
    }
    laid.reusable = !run(table, frozen, texts, env, prev);
    laid.env = key;
    place_units(table);
    crate::paint::keep_cached_hashes(table, prev);
    false
}

/// Runs the three passes and positions every tree. `prev` is the frame on
/// screen, consulted for anchors whose node this frame has not placed yet.
/// `frozen` is scratch for the grow pass. Returns whether an anchor used
/// `prev`.
pub(crate) fn run(
    table: &mut Table,
    frozen: &mut Vec<bool>,
    texts: &mut TextCache,
    env: Env,
    prev: &Table,
) -> bool {
    measure(table, frozen, texts, env, prev);
    position(table, prev, env)
}

fn position(table: &mut Table, prev: &Table, env: Env) -> bool {
    table.pos[0] = [0.0, 0.0];
    table.clip[0] = Rect::new(0.0, 0.0, env.window.w, env.window.h);
    position_tree(table, 0, env.scale);
    finish(table, prev, env)
}

fn measure(
    table: &mut Table,
    frozen: &mut Vec<bool>,
    texts: &mut TextCache,
    env: Env,
    prev: &Table,
) {
    let window = [env.window.w, env.window.h];
    let n = table.len();
    table.intrinsic.resize(n, [0.0; 2]);
    table.min.resize(n, [0.0; 2]);
    table.size.resize(n, [0.0; 2]);
    table.resize_geometry();
    frozen.resize(n, false);
    let mut spans = std::mem::take(&mut table.spans);
    copied_ranges(table, prev, &mut spans);
    fit(table, &spans, 0);
    size(table, &mut spans, prev, frozen, 0, window);
    wrap(table, &spans, texts);
    fit(table, &spans, 1);
    size(table, &mut spans, prev, frozen, 1, window);
    table.spans = spans;
}

/// Reuses bounded measurements independently of the final logical offset.
pub(crate) fn measure_flow(
    table: &mut Table,
    prev: &Table,
    frozen: &mut Vec<bool>,
    texts: &mut TextCache,
    env: Env,
    laid: &mut Laid,
) {
    let key = Some(([env.window.w, env.window.h], env.scale));
    if laid.env == key
        && !prev.flows.active().is_empty()
        && table.same_tree(prev)
        && table.labels == prev.labels
        && table.same_offsets(prev, env.scale)
    {
        table.intrinsic.clone_from(&prev.intrinsic);
        table.min.clone_from(&prev.min);
        table.size.clone_from(&prev.xsize);
        table.resize_geometry();
        for (a, b) in table.labels.iter_mut().zip(&prev.labels) {
            a.h = b.h;
        }
        let mut spans = std::mem::take(&mut table.spans);
        copied_ranges(table, prev, &mut spans);
        for span in &mut spans {
            span.same = true;
            span.w_same = true;
        }
        table.spans = spans;
    } else {
        measure(table, frozen, texts, env, prev);
    }
    laid.env = key;
    // measurement reuse is not a promise about paint hashes or final clips
    laid.reusable = false;
    for flow in table.flows.active() {
        for b in &flow.blocks {
            if b.virtual_extent.is_some() {
                table.size[b.node as usize][1] = 0.0;
            }
        }
    }
    table.pos[0] = [0.0, 0.0];
    table.clip[0] = Rect::new(0.0, 0.0, env.window.w, env.window.h);
    position_tree(table, 0, env.scale);
    measure_local_blocks(table, env.scale);
}

fn measure_local_blocks(table: &mut Table, scale: f32) {
    let len = table.len();
    table.flows.local_pos.resize(len, [0.0; 2]);
    table.flows.local_clip.resize(len, Rect::default());
    for index in 0..table.flows.active().len() {
        for k in 0..table.flows.active()[index].blocks.len() {
            let block = table.flows.active()[index].blocks[k];
            if block.virtual_extent.is_some() {
                continue;
            }
            let at = block.node as usize;
            let [width, height] = table.size[at];
            assert!(
                width.is_finite() && height.is_finite() && width <= 1.0e7 && height <= 1.0e7,
                "unbounded immediate flow block"
            );
            table.pos[at] = [0.0; 2];
            // the page may later expose any part of this bounded local subtree
            table.clip[at] = Rect::new(0.0, 0.0, width, height);
            position_tree(table, at, scale);
            let end = table.end(at);
            table.flows.local_pos[at..end].copy_from_slice(&table.pos[at..end]);
            table.flows.local_clip[at..end].copy_from_slice(&table.clip[at..end]);
        }
    }
}

fn translated_clip(local: Rect, origin_x: f32, top: f64, page: Rect) -> Rect {
    let x = (f64::from(local.x) + f64::from(origin_x)).max(f64::from(page.x));
    let y = (f64::from(local.y) + top).max(f64::from(page.y));
    let right = (f64::from(local.x) + f64::from(local.w) + f64::from(origin_x))
        .min(f64::from(page.x + page.w));
    let bottom = (f64::from(local.y) + f64::from(local.h) + top).min(f64::from(page.y + page.h));
    #[allow(clippy::cast_possible_truncation)]
    // intersected window coordinates, never document prefixes
    if !local.is_empty() && right > x && bottom > y {
        Rect::new(x as f32, y as f32, (right - x) as f32, (bottom - y) as f32)
    } else {
        Rect::default()
    }
}

/// Translates retained local geometry; never positions children a second time.
pub(crate) fn place_flow(table: &mut Table, index: usize) {
    let root = table.flows.active()[index].root as usize;
    let clip = table.clip[root].intersect(table.rect(root));
    for k in 0..table.flows.active()[index].blocks.len() {
        let b = table.flows.active()[index].blocks[k];
        let at = b.node as usize;
        if let Some(extent) = b.virtual_extent {
            let rect = flow_span_rect(table.rect(root), clip, b.top, extent);
            table.pos[at] = [rect.x, rect.y];
            table.size[at] = [rect.w, rect.h];
            table.clip[at] = clip.intersect(rect);
        } else {
            let height = table.size[at][1];
            let visible =
                b.top < f64::from(clip.y + clip.h) && b.top + f64::from(height) > f64::from(clip.y);
            let mut node = at;
            let end = table.end(at);
            while node < end {
                if table.has(node, flag::FLOAT) {
                    node = table.end(node);
                    continue;
                }
                let local = table.flows.local_pos[node];
                #[allow(clippy::cast_possible_truncation)]
                // subtract document offset before casting bounded local positions
                let y = if visible {
                    (b.top + f64::from(local[1])) as f32
                } else {
                    local[1]
                };
                table.pos[node] = [table.pos[root][0] + local[0], y];
                table.clip[node] = if visible {
                    translated_clip(
                        table.flows.local_clip[node],
                        table.pos[root][0],
                        b.top,
                        clip,
                    )
                } else {
                    Rect::default()
                };
                node += 1;
            }
        }
    }
}

/// Places the float a logical page is in before the page resolves: its
/// blocks go where its root is.
pub(crate) fn place_flow_float(table: &mut Table, prev: &Table, env: Env, index: usize) {
    let root = table.flows.active()[index].root as usize;
    if let Some(k) = float_around(table, root) {
        place_early(table, prev, env, k);
    }
}

/// The innermost float a node is in.
fn float_around(table: &Table, node: usize) -> Option<usize> {
    if !table.has(node, flag::IN_FLOAT) {
        return None;
    }
    let last = table.floats.partition_point(|f| f.node as usize <= node);
    (0..last)
        .rev()
        .find(|&k| node < table.end(table.floats[k].node as usize))
}

/// Places a float for good, after the earlier ones it goes by.
fn place_early(table: &mut Table, prev: &Table, env: Env, k: usize) {
    if table.flows.early.len() <= k {
        table.flows.early.resize(k + 1, false);
    }
    if std::mem::replace(&mut table.flows.early[k], true) {
        return;
    }
    let float = table.floats[k];
    for id in [float.anchor.node(), float.clip_to].into_iter().flatten() {
        let node = table.find(id);
        let other = node.and_then(|node| float_around(table, node));
        if let Some(other) = other.filter(|&other| other < k) {
            place_early(table, prev, env, other);
        }
    }
    place_float(table, prev, env, k);
}

/// Whether another frame would move a float: it was placed from where the
/// frame before had a node, and that node is elsewhere now. Call it once
/// the layout is final.
pub(crate) fn late_anchors(table: &Table) -> bool {
    table.late.iter().any(|&(id, was)| {
        let now = table.find(id).map(|j| (table.rect(j), table.clip[j]));
        now != was
    })
}

/// Finishes floats and retained units once after all logical pages are placed.
pub(crate) fn finish_flows(table: &mut Table, prev: &Table, env: Env) {
    finish(table, prev, env);
    place_units(table);
    crate::paint::keep_cached_hashes(table, prev);
}

fn finish(table: &mut Table, prev: &Table, env: Env) -> bool {
    for k in 0..table.floats.len() {
        if table.flows.early.get(k) != Some(&true) {
            place_float(table, prev, env, k);
        }
    }
    snap(table, env.scale);
    !table.late.is_empty()
}

/// Positions the tree of a float.
fn place_float(table: &mut Table, prev: &Table, env: Env, k: usize) {
    let late = std::cell::RefCell::new(std::mem::take(&mut table.late));
    let full = Rect::new(0.0, 0.0, env.window.w, env.window.h);
    let (at, anchor) = (table.floats[k].node as usize, table.floats[k].anchor);
    let own = Size::new(table.size[at][0], table.size[at][1]);
    // a node in a later float has no position yet
    let placed = |t: &Table, j: usize| {
        !t.floats[k + 1..]
            .iter()
            .any(|g| (g.node as usize..t.end(g.node as usize)).contains(&j))
    };
    // a node of this frame is where this layout put it; one inside a
    // later float is not placed yet, and the frame on screen knows
    // where it was; a node of no frame there is nothing to anchor to
    let lookup = |id: Id| {
        let j = table.find(id)?;
        let flow = table.flows.containing(table, j);
        if flow.is_some() && (!placed(table, j) || table.clip[j].is_empty()) {
            return None;
        }
        // a page that is not resolved yet has only local positions
        if placed(table, j) && flow.is_none_or(|flow| flow.resolved) {
            let rect = table.rect(j);
            let rect = if table.has(at, flag::PAINTED_BUTTON) {
                snap_rect(rect, env.scale)
            } else {
                rect
            };
            return Some((rect, table.clip[j]));
        }
        let was = prev.find(id).map(|j| (prev.rect(j), prev.clip[j]));
        late.borrow_mut().push((id, was));
        was
    };
    // the clip and rect belong to the same presentation, including fallback.
    let clip = match table.floats[k].clip_to {
        Some(id) => lookup(id)
            .filter(|(rect, _)| {
                table.floats[k]
                    .painted_width
                    .is_none_or(|width| (width - rect.w).abs() < 0.01)
            })
            .map(|(rect, clip)| rect.intersect(clip).intersect(full))
            .filter(|clip| !clip.is_empty()),
        None => Some(full),
    };
    let place = anchor_position(&anchor, own, env.window, |id| {
        lookup(id).map(|(rect, _)| rect)
    });
    table.late = late.into_inner();
    let (Some(p), Some(clip)) = (place, clip) else {
        // the anchor's node is gone: the float is not shown this frame
        table.pos[at] = [0.0, 0.0];
        table.clip[at] = Rect::default();
        if table.has(at, flag::PAINTED_BUTTON) {
            table.hot[at].flags &= !flag::FOCUS;
        }
        position_tree(table, at, env.scale);
        return;
    };
    // keep the far edges in the window when the float fits, then the
    // near edges in regardless
    if table.has(at, flag::PAINTED_BUTTON) {
        table.pos[at] = [p.x, p.y];
        let button = snap_rect(table.rect(at), env.scale);
        let clip = snap_rect(clip, env.scale);
        if button.is_empty() || button.intersect(clip) != button {
            table.hot[at].flags &= !flag::FOCUS;
        }
    } else {
        let x = p.x.min(env.window.w - own.w).max(0.0);
        let y = p.y.min(env.window.h - own.h).max(0.0);
        table.pos[at] = [x, y];
    }
    table.clip[at] = if table.hot[at].flags & flag::CLIP != 0 {
        clip.intersect(table.rect(at))
    } else {
        clip
    };
    position_tree(table, at, env.scale);
}

/// Fills in each unit's origin and clip from the laid out nodes: a
/// scroll container's chunk origin moves with its offset, so scrolling
/// changes a slot and rebuilds nothing.
fn place_units(t: &mut Table) {
    for u in 0..t.units.len() {
        let root = t.units[u].root as usize;
        let mut origin = t.pos[root];
        if let Some(s) = t.scroll_of(root) {
            origin[t.style(root).direction.axis()] -= s.offset;
        }
        t.units[u].origin = Point::new(origin[0], origin[1]);
        t.units[u].clip = t.clip[root];
    }
}
