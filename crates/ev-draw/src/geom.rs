//! Geometry in logical pixels: points, sizes, rectangles, and the device
//! scale factor. Values are plain `f32`; nothing here rounds to device
//! pixels, that is the chunk builder's job.

/// A position in logical pixels.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
#[repr(C)]
#[must_use]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

/// An extent in logical pixels.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
#[repr(C)]
#[must_use]
pub struct Size {
    pub w: f32,
    pub h: f32,
}

impl Size {
    pub const fn new(w: f32, h: f32) -> Self {
        Self { w, h }
    }
}

/// A rectangle: origin and extent, in logical pixels. The origin edge is
/// inside, the far edge is outside.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
#[repr(C)]
#[must_use]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    /// The top-left corner.
    pub const fn min(&self) -> Point {
        Point::new(self.x, self.y)
    }

    /// The bottom-right corner, outside the rectangle.
    pub fn max(&self) -> Point {
        Point::new(self.x + self.w, self.y + self.h)
    }

    /// True when `p` lies inside; the far edges are outside, so adjacent
    /// rectangles never both contain a point.
    pub fn contains(&self, p: Point) -> bool {
        p.x >= self.x && p.y >= self.y && p.x < self.x + self.w && p.y < self.y + self.h
    }

    /// The overlap of two rectangles; empty (zero size) when disjoint.
    pub fn intersect(&self, other: Rect) -> Rect {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = (self.x + self.w).min(other.x + other.w);
        let y1 = (self.y + self.h).min(other.y + other.h);
        if x1 <= x0 || y1 <= y0 {
            Rect::new(x0, y0, 0.0, 0.0)
        } else {
            Rect::new(x0, y0, x1 - x0, y1 - y0)
        }
    }

    pub fn translate(&self, dx: f32, dy: f32) -> Rect {
        Rect::new(self.x + dx, self.y + dy, self.w, self.h)
    }

    /// Shrinks every side by `d` (grows when negative); the size never
    /// goes below zero.
    pub fn inset(&self, d: f32) -> Rect {
        Rect::new(
            self.x + d,
            self.y + d,
            (self.w - 2.0 * d).max(0.0),
            (self.h - 2.0 * d).max(0.0),
        )
    }

    /// True when the rectangle covers no area.
    #[inline]
    pub fn is_empty(&self) -> bool {
        // negated so a NaN extent counts as empty
        !(self.w > 0.0 && self.h > 0.0)
    }
}

/// The device scale factor: device pixels per logical pixel.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Scale(pub f32);

impl Default for Scale {
    fn default() -> Self {
        Scale(1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contains_is_half_open() {
        let r = Rect::new(1.0, 2.0, 3.0, 4.0);
        assert!(r.contains(Point::new(1.0, 2.0)));
        assert!(!r.contains(Point::new(4.0, 3.0)));
        assert!(!r.contains(Point::new(2.0, 6.0)));
    }

    #[test]
    fn intersect_and_disjoint() {
        let a = Rect::new(0.0, 0.0, 10.0, 10.0);
        assert_eq!(
            a.intersect(Rect::new(5.0, 5.0, 10.0, 10.0)),
            Rect::new(5.0, 5.0, 5.0, 5.0)
        );
        assert!(a.intersect(Rect::new(20.0, 0.0, 5.0, 5.0)).is_empty());
        assert!(a.intersect(Rect::new(10.0, 0.0, 5.0, 5.0)).is_empty());
    }

    #[test]
    fn inset_clamps_and_translate_moves() {
        assert_eq!(
            Rect::new(0.0, 0.0, 10.0, 4.0).inset(3.0),
            Rect::new(3.0, 3.0, 4.0, 0.0)
        );
        assert_eq!(
            Rect::new(1.0, 1.0, 2.0, 2.0).translate(1.0, -1.0),
            Rect::new(2.0, 0.0, 2.0, 2.0)
        );
        assert_eq!(Rect::new(1.0, 1.0, 2.0, 2.0).max(), Point::new(3.0, 3.0));
    }
}
