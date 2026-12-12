//! Reduce a timed track to one honest stack per logical column.
//! Points occupy one column only. Intervals are sampled at pixel centers.
//! A bucket represents a range of record indices, so coincident observations
//! can be stepped through individually. Aggregates never enter this view.
use super::{Kind, Profile, StackId, Track};
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tile {
    pub stack: StackId,
    pub start: usize,
    pub end: usize,
}

#[derive(Clone, Copy, Debug, Default)]
struct Column {
    first: usize,
    count: usize,
    record: usize,
}

#[derive(PartialEq, Eq)]
pub struct Viewport {
    pub range: Range<u64>,
    pub width: usize,
    pub top: usize,
    pub depth: usize,
    pub selected: Option<usize>,
}

#[derive(Default)]
pub struct Timeline {
    view: Option<Viewport>,
    columns: Vec<Column>,
    rows: Vec<Vec<Tile>>,
    pub grouped: usize,
    // One mark per visible flag. The event list retains coincident marks.
    pub flags: Vec<(usize, usize)>,
}

impl Timeline {
    /// Cache only the visible rectangle. The owner discards this cache when
    /// the recording or active track changes.
    pub fn update(&mut self, profile: &Profile, track: &Track, view: Viewport) {
        if self.view.as_ref() == Some(&view) {
            return;
        }
        assert!(track.kind != Kind::Aggregate && !view.range.is_empty());
        self.columns.clear();
        self.columns.resize(view.width, Column::default());
        self.grouped = 0;
        self.flags.clear();
        let marks = track.marks_inside(&view.range);
        let scale = view.range.end - view.range.start;
        let mut i = marks.start;
        while i < marks.end && view.width != 0 {
            let x = project(track.marks[i].at - view.range.start, scale, view.width);
            self.flags.push((x, i));
            // Keep flags legible, even for millions of coincident marks.
            let edge = u128::from(scale) * (x + 8).min(view.width) as u128;
            let next = view.range.start + u64::try_from(edge.div_ceil(view.width as u128)).unwrap();
            i += track.marks[i..marks.end].partition_point(|m| m.at < next);
        }
        for row in &mut self.rows {
            row.clear();
        }
        if view.depth > self.rows.len() {
            self.rows.resize_with(view.depth, Vec::new);
        }
        match track.kind {
            Kind::Points => self.points(track, &view),
            Kind::Intervals => self.intervals(track, &view),
            Kind::Aggregate => unreachable!(),
        }
        // Only walk the ancestors of each rendered stack once. Merge
        // adjacent children with the same caller without spanning gaps.
        let mut x = 0;
        while x < view.width {
            let c = self.columns[x];
            if c.count == 0 {
                x += 1;
                continue;
            }
            let mut stack = track.records[c.record].stack;
            let mut end = x + 1;
            while end < view.width {
                let other = self.columns[end];
                if other.count == 0 || track.records[other.record].stack != stack {
                    break;
                }
                end += 1;
            }
            while let Some(node) = profile.node(stack) {
                let Some(y) = (usize::from(node.depth) - 1).checked_sub(view.top) else {
                    break;
                };
                if y < view.depth {
                    let row = &mut self.rows[y];
                    if let Some(last) = row.last_mut()
                        && last.end == x
                        && last.stack == stack
                    {
                        last.end = end;
                    } else {
                        row.push(Tile {
                            stack,
                            start: x,
                            end,
                        });
                    }
                }
                stack = node.parent;
            }
            x = end;
        }
        self.view = Some(view);
    }

    fn points(&mut self, track: &Track, view: &Viewport) {
        let range = track.inside(&view.range);
        let visible = &track.records[..range.end];
        let mut pos = range.start;
        // Jump across a dense run by binary search. Avoid searching in the
        // much more common case of a single observation per column.
        let scale = view.range.end - view.range.start;
        while pos < range.end && view.width != 0 {
            let x = project(visible[pos].at - view.range.start, scale, view.width);
            let mut next = pos + 1;
            if next < range.end
                && project(visible[next].at - view.range.start, scale, view.width) == x
            {
                let edge = u128::from(scale) * (x + 1) as u128;
                let end =
                    view.range.start + u64::try_from(edge.div_ceil(view.width as u128)).unwrap();
                next += visible[next..].partition_point(|r| r.at < end);
            }
            let count = next - pos;
            let record = view
                .selected
                .filter(|i| (pos..next).contains(i))
                .unwrap_or(pos + count / 2);
            self.columns[x] = Column {
                first: pos,
                count,
                record,
            };
            self.grouped += count - 1;
            pos = next;
        }
    }

    fn intervals(&mut self, track: &Track, view: &Viewport) {
        let range = track.inside(&view.range);
        let mut pos = range.start;
        let records = &track.records[..range.end];
        let span = u128::from(view.range.end - view.range.start);
        for (x, column) in self.columns.iter_mut().enumerate() {
            if pos == range.end {
                break;
            }
            let mid = span * (2 * x as u128 + 1) / (2 * view.width as u128);
            let at = view.range.start + u64::try_from(mid).unwrap();
            if records[pos].at + records[pos].weight <= at {
                pos += 1;
                if pos < records.len() && records[pos].at + records[pos].weight <= at {
                    pos += records[pos..].partition_point(|r| r.at + r.weight <= at);
                }
            }
            if pos < records.len() && records[pos].at <= at {
                *column = Column {
                    first: pos,
                    count: 1,
                    record: pos,
                };
            }
        }
    }

    pub fn row(&self, index: usize) -> &[Tile] {
        self.rows.get(index).map_or(&[], Vec::as_slice)
    }

    pub fn observation(&self, x: usize) -> Option<(usize, Range<usize>)> {
        let c = self.columns.get(x)?;
        (c.count != 0).then(|| (c.record, c.first..c.first + c.count))
    }

    pub fn at(&self, x: usize, y: usize) -> Option<StackId> {
        let row = self.row(y);
        let tile = row.get(row.partition_point(|t| t.end <= x))?;
        (tile.start <= x).then_some(tile.stack)
    }
}

fn project(delta: u64, extent: u64, width: usize) -> usize {
    let x = u128::from(delta) * width as u128 / u128::from(extent);
    usize::try_from(x).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::{Builder, Unit};

    fn view(range: Range<u64>, width: usize, selected: Option<usize>) -> Viewport {
        Viewport {
            range,
            width,
            top: 0,
            depth: 4,
            selected,
        }
    }

    #[test]
    fn simultaneous_points_always_draw_and_hit_one_actual_call_path() {
        let mut b = Builder::new("events");
        let t = b.track("cpu", Kind::Points, Unit::Time).unwrap();
        let f = b.symbol("f", "").unwrap();
        let g = b.symbol("g", "").unwrap();
        let parent = b.stack(&[f]).unwrap();
        let child = b.push(parent, g).unwrap();
        let other = b.stack(&[g]).unwrap();
        b.point(t, 0, 100, child).unwrap();
        b.point(t, 0, 80, other).unwrap();
        b.point(t, 8, 10, child).unwrap();
        let p = b.finish().unwrap();
        let t = &p.tracks[0];
        let mut timeline = Timeline::default();
        timeline.update(&p, t, view(0..10, 10, None));
        assert_eq!(timeline.grouped, 1);
        assert_eq!(timeline.observation(0), Some((1, 0..2)));
        assert_eq!(timeline.at(0, 0), Some(other));
        assert_eq!(timeline.at(0, 1), None);
        assert_eq!(timeline.at(1, 0), None);
        assert_eq!(timeline.at(8, 1), Some(child));
        timeline.update(&p, t, view(0..10, 10, Some(0)));
        assert_eq!(timeline.observation(0), Some((0, 0..2)));
        assert_eq!(timeline.at(0, 0), Some(parent));
        assert_eq!(timeline.at(0, 1), Some(child));
        assert_eq!(timeline.row(0).len(), 2);
        timeline.update(&p, t, view(1..8, 1000, None));
        assert!(timeline.row(0).is_empty());
    }

    #[test]
    fn nested_intervals_share_the_caller_without_painting_gaps() {
        let mut b = Builder::new("trace");
        let t = b.track("main", Kind::Intervals, Unit::Time).unwrap();
        let f = b.symbol("f", "").unwrap();
        let g = b.symbol("g", "").unwrap();
        let first = b.stack(&[f]).unwrap();
        let next = b.push(first, g).unwrap();
        b.span(t, 0..4, first).unwrap();
        b.span(t, 4..7, next).unwrap();
        b.span(t, 7..9, first).unwrap();
        b.span(t, 11..12, next).unwrap();
        let p = b.finish().unwrap();
        let t = &p.tracks[0];
        let mut timeline = Timeline::default();
        timeline.update(&p, t, view(2..12, 20, None));
        assert_eq!(
            timeline.row(0),
            [
                Tile {
                    stack: first,
                    start: 0,
                    end: 14
                },
                Tile {
                    stack: first,
                    start: 18,
                    end: 20
                }
            ]
        );
        for x in 0..20 {
            let tick = 2 + (x / 2) as u64;
            let index = t
                .records
                .iter()
                .position(|r| (r.at..r.at + r.weight).contains(&tick));
            assert_eq!(timeline.observation(x).map(|c| c.0), index);
            assert_eq!(timeline.at(x, 1), matches!(tick, 4..7 | 11).then_some(next));
        }
    }

    #[test]
    fn extreme_origin_and_dense_reduction_retain_all_record_indices() {
        let mut b = Builder::new("wide");
        let t = b.track("clock", Kind::Points, Unit::Samples).unwrap();
        let f = b.symbol("f", "").unwrap();
        let call = b.stack(&[f]).unwrap();
        b.mark(t, 0, f).unwrap();
        for at in u64::MAX - 5000..u64::MAX {
            b.point(t, at, 1, call).unwrap();
        }
        let p = b.finish().unwrap();
        let mut timeline = Timeline::default();
        let t = &p.tracks[0];
        for window in [0..u64::MAX, u64::MAX - 5000..u64::MAX] {
            for width in [1, 7, 64, 101, 6000] {
                timeline.update(&p, t, view(window.clone(), width, None));
                let all = (0..width).filter_map(|x| timeline.observation(x));
                assert!(all.flat_map(|(_, r)| r).eq(0..5000));
            }
        }
    }
}
