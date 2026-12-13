//! Integer ticks on both sample and weight axes. Only convert differences
//! to floating point, so small movements near the end of a long trace are
//! just as precise as those near the start.

#![allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]

use std::ops::Range;

#[derive(Clone, Debug)]
pub struct Axis {
    pub full: Range<u64>,
    pub shown: Range<u64>,
    // Preserve trackpad deltas smaller than a tick.
    residual: f64,
    span: f64,
}

impl Axis {
    pub fn new(full: Range<u64>) -> Self {
        assert!(!full.is_empty());
        let span = (full.end - full.start) as f64;
        Self {
            shown: full.clone(),
            full,
            residual: 0.,
            span,
        }
    }

    pub fn show(&mut self, range: Range<u64>) {
        let start = range.start.max(self.full.start);
        let end = range.end.min(self.full.end);
        if start < end {
            self.shown = start..end;
            self.span = (end - start) as f64;
            self.residual = 0.;
        }
    }

    /// Pin the tick under the pointer as the window shrinks. Pan is in
    /// fractions of a viewport. Clamp to the exact integer edges last.
    pub fn move_by(&mut self, anchor: f64, zoom: f64, pan: f64) {
        if !zoom.is_finite() || zoom <= 0. || !pan.is_finite() || !anchor.is_finite() {
            return;
        }
        let full = self.full.end - self.full.start;
        let old = self.shown.end - self.shown.start;
        self.span = (self.span * zoom).clamp(1., full as f64);
        let new = (self.span.round() as u64).min(full);
        let delta =
            anchor.clamp(0., 1.) * (old as f64 - new as f64) + pan * old as f64 + self.residual;
        let origin = (i128::from(self.shown.start)).saturating_add(delta.round() as i128);
        let start = origin.clamp(i128::from(self.full.start), i128::from(self.full.end - new));
        self.residual = if origin == start {
            delta - delta.round()
        } else {
            0.
        };
        self.shown = start as u64..start as u64 + new;
    }
}

pub fn fraction(range: &Range<u64>, tick: u64) -> f64 {
    (tick.clamp(range.start, range.end) - range.start) as f64
        / (range.end - range.start).max(1) as f64
}

pub fn tick(range: &Range<u64>, pos: f64) -> u64 {
    let width = range.end - range.start;
    range.start + ((pos.clamp(0., 1.) * width as f64).round() as u64).min(width)
}

/// Bin times on the full track once. Point samples contribute only to the
/// bin containing their timestamp. Spans show the deepest stack in a bin.
pub struct Overview {
    pub bins: Vec<u64>,
    pub peak: u64,
}

impl Overview {
    pub fn new(profile: &super::Profile, track: &super::Track, columns: usize) -> Self {
        assert!(columns > 0);
        let mut view = Self {
            bins: vec![0; columns],
            peak: 0,
        };
        view.rebuild(profile, track);
        view
    }

    pub fn rebuild(&mut self, profile: &super::Profile, track: &super::Track) {
        let bins = &mut self.bins;
        bins.fill(0);
        let columns = bins.len();
        let range = profile.domain(track);
        let duration = u128::from(range.end - range.start);
        let scaled = |at| u128::from(at - range.start) * columns as u128;
        if track.records.is_empty() {
            // marker-only lanes have no stack weights to plot.
            for mark in &track.marks {
                bins[(scaled(mark.at) / duration) as usize] += 1;
            }
        }
        for r in &track.records {
            let left = (scaled(r.at) / duration) as usize;
            if track.kind == super::Kind::Points {
                bins[left] += r.weight;
            } else {
                // an exclusive end may lie inside a bin, even for a single
                // unit of weight spanning many pixels in a short recording.
                let right = scaled(r.at + r.weight).div_ceil(duration) as usize;
                let depth = u64::from(profile.node(r.stack).unwrap().depth);
                for b in &mut bins[left..right] {
                    *b = (*b).max(depth);
                }
            }
        }
        self.peak = bins.iter().copied().max().unwrap_or(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::{Builder, Kind, Unit};

    #[test]
    fn zoom_anchors_and_small_pans_survive_large_clock_origins() {
        let start = u64::MAX - 1000;
        let mut axis = Axis::new(start..u64::MAX);
        axis.move_by(0.25, 0.4, 0.);
        assert_eq!(axis.shown, start + 150..start + 550);
        assert_eq!(tick(&axis.shown, 0.25), start + 250);
        for _ in 0..10 {
            axis.move_by(0.5, 1., -0.0005);
        }
        assert_eq!(axis.shown, start + 148..start + 548);
        axis.move_by(0., 0.0001, 99.);
        assert_eq!(axis.shown, u64::MAX - 1..u64::MAX);
        axis.move_by(0.5, 1e20, 0.);
        assert_eq!(axis.shown, axis.full);
        let mut whole = Axis::new(0..u64::MAX);
        whole.move_by(1., 1., 1.);
        assert_eq!(whole.shown, whole.full);
        assert_eq!(tick(&whole.full, 1.), u64::MAX);
    }

    #[test]
    fn overview_fills_the_full_width_of_short_intervals_and_weights() {
        let mut b = Builder::new("test");
        let symbol = b.symbol("work", "").unwrap();
        let one = b.stack(&[symbol]).unwrap();
        let two = b.stack(&[symbol, symbol]).unwrap();
        let spans = b.track("spans", Kind::Intervals, Unit::Time).unwrap();
        let folded = b.track("folded", Kind::Aggregate, Unit::Count).unwrap();
        b.span(spans, 0..1, one).unwrap();
        b.span(spans, 1..2, two).unwrap();
        b.add(folded, 1, one).unwrap();
        b.add(folded, 1, two).unwrap();
        let p = b.finish().unwrap();
        for t in &p.tracks {
            assert_eq!(Overview::new(&p, t, 6).bins, [1, 1, 1, 2, 2, 2]);
            assert_eq!(Overview::new(&p, t, 5).bins, [1, 1, 2, 2, 2]);
        }
    }

    #[test]
    fn overview_preserves_gaps_and_discrete_observations() {
        let mut b = Builder::new("test");
        let id = b.symbol("tick", "").unwrap();
        let stack = b.stack(&[id, id]).unwrap();
        let points = b.track("points", Kind::Points, Unit::Time).unwrap();
        let spans = b.track("spans", Kind::Intervals, Unit::Time).unwrap();
        b.point(points, 0, 501, stack).unwrap();
        b.point(points, 0, 3, stack).unwrap();
        b.point(points, 9, 20, stack).unwrap();
        b.span(spans, 0..4, stack).unwrap();
        b.span(spans, 9..10, stack).unwrap();
        let p = b.finish().unwrap();
        assert_eq!(Overview::new(&p, &p.tracks[0], 5).bins, [504, 0, 0, 0, 20]);
        assert_eq!(Overview::new(&p, &p.tracks[1], 5).bins, [2, 2, 0, 0, 2]);
    }
}
