//! Manipulate the preview in integer ticks. Only release rebuilds aggregates.
use super::{Rect, fraction, ratio, tick};
use std::ops::Range;

#[derive(PartialEq, Debug)]
enum Grab {
    Start,
    End,
    Move,
    New,
}

pub(super) struct Brush {
    full: Range<u64>,
    initial: Range<u64>,
    area: Rect,
    grab: Grab,
    anchor: u64,
    current: u64,
}

impl Brush {
    pub(super) fn new(full: Range<u64>, initial: Range<u64>, area: Rect, x: f32) -> Self {
        let at = |t| area.x + area.w * fraction(&full, t) as f32;
        let (left, right) = (at(initial.start), at(initial.end));
        let center = left.midpoint(right);
        // leave a grip even when the handles overlap at this scale.
        let grab = if initial != full && (x - center).abs() <= 3. {
            Grab::Move
        } else if x <= center && (x - left).abs() <= 8. {
            Grab::Start
        } else if x > center && (x - right).abs() <= 8. {
            Grab::End
        } else if initial != full && (left..right).contains(&x) {
            Grab::Move
        } else {
            Grab::New
        };
        let anchor = tick(&full, ratio(x, area));
        Self {
            full,
            initial,
            area,
            grab,
            anchor,
            current: anchor,
        }
    }

    pub(super) fn update(&mut self, x: f32) {
        self.current = tick(&self.full, ratio(x, self.area));
    }

    pub(super) fn range(&self) -> Range<u64> {
        let shifted = |t: u64| {
            t.saturating_add(self.current.saturating_sub(self.anchor))
                .saturating_sub(self.anchor.saturating_sub(self.current))
        };
        let r = &self.initial;
        match self.grab {
            Grab::Start => shifted(r.start).clamp(self.full.start, r.end - 1)..r.end,
            Grab::End => r.start..shifted(r.end).clamp(r.start + 1, self.full.end),
            Grab::Move => {
                let width = r.end - r.start;
                let start = shifted(r.start).clamp(self.full.start, self.full.end - width);
                start..start + width
            }
            Grab::New => self.current.min(self.anchor)..self.current.max(self.anchor),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keep_the_opposite_handle_and_the_pointer_offset() {
        let area = Rect::new(20., 0., 1000., 50.);
        let mut left = Brush::new(0..1000, 100..500, area, 123.);
        assert_eq!(left.range(), 100..500);
        left.update(300.);
        assert_eq!(left.range(), 277..500);
        left.update(700.);
        assert_eq!(left.range(), 499..500);
        let mut right = Brush::new(0..1000, 100..500, area, 517.);
        right.update(230.);
        assert_eq!(right.range(), 100..213);
        right.update(-25.);
        assert_eq!(right.range(), 100..101);
    }

    #[test]
    fn movement_clamps_the_whole_range_and_recovers_from_either_edge() {
        let origin = u64::MAX - 1000;
        let area = Rect::new(0., 0., 1000., 50.);
        let mut b = Brush::new(origin..u64::MAX, origin + 100..origin + 900, area, 500.);
        b.update(3333.);
        assert_eq!(b.range(), origin + 200..u64::MAX);
        b.update(0.);
        assert_eq!(b.range(), origin..origin + 800);
        b.update(501.);
        assert_eq!(b.range(), origin + 101..origin + 901);
    }

    #[test]
    fn thin_ranges_still_offer_all_three_handles() {
        let area = Rect::new(0., 0., 1000., 50.);
        let mode = |x| Brush::new(0..10_000, 600..601, area, x).grab;
        assert_eq!(mode(55.), Grab::Start);
        assert_eq!(mode(60.), Grab::Move);
        assert_eq!(mode(65.), Grab::End);
        assert_eq!(mode(70.), Grab::New);
    }
}
