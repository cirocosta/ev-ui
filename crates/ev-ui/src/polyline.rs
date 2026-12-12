//! A small chart's line, retained: its quads ([`ev_draw::stroke`]) are
//! laid down again only when its points, box, stroke width or device
//! scale change. A frame that draws an unchanged line allocates nothing and
//! costs one instance per quad. For a few short lines (a sparkline of at
//! most 40 points in a box a few hundred device pixels wide), drawn in
//! the application's paint over the node that holds the box.

use ev_draw::color::Paint;
use ev_draw::frame::{Frame, SlotId};
use ev_draw::geom::{Rect, Size};
use ev_draw::instance::Instance;

/// One line and the quads of its last shape.
#[derive(Default)]
pub struct Polyline {
    shape: Option<Shape>,
    quads: Vec<Rect>,
}

#[derive(PartialEq, Eq)]
struct Shape {
    revision: u64,
    size: [u32; 2],
    width: u32,
    scale: u32,
}

impl Polyline {
    /// Lays the line through `points` (see [`ev_draw::stroke::polyline`])
    /// in a box of `size`, `width` thick, at device `scale`, unless the
    /// cached quads have the same revision, box, width and scale.
    /// Returns whether the quads were rebuilt.
    pub fn update(
        &mut self,
        (rev, points): (u64, &[[f32; 2]]),
        size: Size,
        width: f32,
        scale: f32,
    ) -> bool {
        let shape = Shape {
            revision: rev,
            size: [size.w.to_bits(), size.h.to_bits()],
            width: width.to_bits(),
            scale: scale.to_bits(),
        };
        if self.shape.as_ref() == Some(&shape) {
            return false;
        }
        self.shape = Some(shape);
        ev_draw::stroke::polyline(points, size, width, 1.0 / scale.max(1.0), &mut self.quads);
        true
    }

    /// How many quads the line is drawn with.
    pub fn quads(&self) -> usize {
        self.quads.len()
    }

    /// Draws the line with its box's top left corner at `(x, y)`, in
    /// `paint`, in the frame's slot `slot`, over the layer's backgrounds.
    pub fn paint(&self, frame: &mut Frame, slot: SlotId, (x, y): (f32, f32), paint: Paint) {
        for q in &self.quads {
            frame.mid(
                Instance::quad(Rect::new(x + q.x, y + q.y, q.w, q.h), paint),
                slot,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_reuses_its_geometry_until_the_samples_or_scale_change() {
        let mut line = Polyline::default();
        let points = [[0.0, 0.0], [0.5, 1.0], [1.0, 0.25]];
        let size = Size::new(120.0, 28.0);
        assert!(line.update((1, &points), size, 1.5, 2.0));
        let quads = line.quads();
        assert!(quads > 0);
        assert!(!line.update((1, &points), size, 1.5, 2.0), "the same line");
        assert!(line.update((2, &points), size, 1.5, 2.0), "a new sample");
        assert!(line.update((2, &points), size, 1.5, 1.0), "another scale");
        assert!(line.quads() < quads, "fewer device pixels, fewer columns");
    }

    #[test]
    fn a_width_change_rebuilds_the_same_quads_as_a_fresh_line_once() {
        let mut retained = Polyline::default();
        let mut fresh = Polyline::default();
        let points = [[0.0, 0.5], [1.0, 0.5]];
        let size = Size::new(100.0, 20.0);
        assert!(retained.update((42, &points), size, 1.0, 2.0));
        assert!(fresh.update((42, &points), size, 4.0, 2.0));
        assert_ne!(retained.quads, fresh.quads);
        assert!(retained.update((42, &points), size, 4.0, 2.0));
        assert_eq!(retained.quads, fresh.quads);
        assert!(!retained.update((42, &points), size, 4.0, 2.0));
    }
}
