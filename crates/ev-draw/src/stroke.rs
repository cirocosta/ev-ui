//! A polyline as rectangles: the renderer draws axis-aligned quads and
//! glyphs only, so a small chart's line is laid down column by column,
//! one device pixel wide, each column spanning what the line crosses in
//! it plus the stroke's width. Columns of one height that touch merge
//! into one quad, so a flat run costs one.
//!
//! ```text
//!   points in the unit box        columns, one device pixel each
//!   1 .        .                   |   _
//!     |  .   .   .                 |  | |_   _
//!     | .  .       .               | _|   |_| |_
//!   0 '------------> 1             |_|          |_
//! ```
//!
//! The cost is one pass over the columns, at most the chart's width in
//! device pixels, plus the points; nothing is allocated but the quads
//! pushed into the caller's list.

use crate::geom::{Rect, Size};

/// Lays the polyline through `points` (x from 0 at the left to 1 at the
/// right, ascending; y from 0 at the bottom to 1 at the top) inside a
/// box of `size`, with a stroke `width` wide, as quads in `out` (cleared
/// first), in the box's coordinates. `pixel` is one device pixel in
/// points, the width of a column. The stroke stays inside the box.
pub fn polyline(points: &[[f32; 2]], size: Size, width: f32, pixel: f32, out: &mut Vec<Rect>) {
    out.clear();
    if points.is_empty() || pixel.is_nan() || pixel <= 0.0 || size.w <= width || size.h <= width {
        return;
    }
    let half = width / 2.0;
    let (inner_w, inner_h) = (size.w - width, size.h - width);
    let at = |p: [f32; 2]| {
        (
            half + p[0].clamp(0.0, 1.0) * inner_w,
            half + (1.0 - p[1].clamp(0.0, 1.0)) * inner_h,
        )
    };
    let first = at(points[0]);
    if points.len() == 1 {
        out.push(Rect::new(first.0 - half, first.1 - half, width, width));
        return;
    }
    let last = at(points[points.len() - 1]);
    // the line's height at `x`, between the vertices around it
    let mut seg = 0;
    let mut y_at = |x: f32| {
        while seg + 2 < points.len() && at(points[seg + 1]).0 < x {
            seg += 1;
        }
        let (a, b) = (at(points[seg]), at(points[seg + 1]));
        if b.0 - a.0 <= f32::EPSILON {
            return (a.1.min(b.1), a.1.max(b.1));
        }
        let t = ((x - a.0) / (b.0 - a.0)).clamp(0.0, 1.0);
        let y = a.1 + (b.1 - a.1) * t;
        (y, y)
    };
    let mut x = first.0 - half;
    let end = last.0 + half;
    let mut vertex = 0;
    while x < end {
        let right = (x + pixel).min(end);
        let (lo, hi) = (x.max(first.0), right.min(last.0));
        let (mut top, mut bottom) = {
            let (a0, a1) = y_at(lo);
            let (b0, b1) = y_at(hi.max(lo));
            (a0.min(b0).min(a1.min(b1)), a1.max(b1).max(a0.max(b0)))
        };
        // the vertices inside the column: a peak between its edges
        while vertex < points.len() && at(points[vertex]).0 < lo {
            vertex += 1;
        }
        let mut v = vertex;
        while v < points.len() && at(points[v]).0 <= hi {
            let y = at(points[v]).1;
            top = top.min(y);
            bottom = bottom.max(y);
            v += 1;
        }
        let rect = Rect::new(x, top - half, right - x, bottom - top + width);
        match out.last_mut() {
            // a column of the same span as the last one widens it
            Some(prev)
                if (prev.y - rect.y).abs() < 0.01
                    && (prev.h - rect.h).abs() < 0.01
                    && (prev.x + prev.w - rect.x).abs() < 0.001 =>
            {
                prev.w += rect.w;
            }
            _ => out.push(rect),
        }
        x = right;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lay(points: &[[f32; 2]]) -> Vec<Rect> {
        let mut out = Vec::new();
        polyline(points, Size::new(120.0, 28.0), 1.5, 0.5, &mut out);
        out
    }

    #[test]
    fn a_flat_line_is_one_quad_across_the_box() {
        let quads = lay(&[[0.0, 0.5], [0.5, 0.5], [1.0, 0.5]]);
        assert_eq!(quads.len(), 1, "{quads:?}");
        let q = quads[0];
        assert!((q.x).abs() < 1e-3 && (q.x + q.w - 120.0).abs() < 1e-3);
        assert!((q.h - 1.5).abs() < 1e-3);
        // centered on the middle of the box
        assert!((q.y + q.h / 2.0 - 14.0).abs() < 1e-3);
    }

    #[test]
    fn a_rising_line_covers_its_path_and_stays_in_the_box() {
        let quads = lay(&[[0.0, 0.0], [1.0, 1.0]]);
        assert!(quads.len() > 100, "a slope is a column per pixel");
        for q in &quads {
            assert!(q.x >= -1e-3 && q.x + q.w <= 120.0 + 1e-3, "{q:?}");
            assert!(q.y >= -1e-3 && q.y + q.h <= 28.0 + 1e-3, "{q:?}");
        }
        // the left end is at the bottom, the right end at the top
        assert!(quads[0].y + quads[0].h > 27.0);
        assert!(quads[quads.len() - 1].y < 1.0);
    }

    #[test]
    fn a_peak_between_two_columns_edges_is_kept() {
        // a spike narrower than a column
        let quads = lay(&[[0.0, 0.0], [0.5, 1.0], [0.502, 0.0], [1.0, 0.0]]);
        let top = quads.iter().map(|q| q.y).fold(f32::MAX, f32::min);
        assert!(top < 1.0, "the spike reaches the top: {top}");
    }

    #[test]
    fn nothing_or_a_point() {
        assert_eq!(lay(&[]).len(), 0);
        assert_eq!(lay(&[[1.0, 0.0]]).len(), 1);
    }
}
