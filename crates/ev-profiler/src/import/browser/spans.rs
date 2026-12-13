//! Convert complete durations into exclusive intervals while preserving
//! inclusive call paths. Equal starts open the outermost duration first.
use crate::profile::{Builder, Kind, StackId, SymbolId, TrackId, Unit};
use std::{cmp::Reverse, collections::BTreeSet};

struct Span {
    start: u64,
    end: u64,
    order: usize,
    symbol: SymbolId,
}

#[derive(Default)]
pub(super) struct Thread {
    boundaries: Vec<(u64, usize, Option<SymbolId>)>,
    spans: Vec<Span>,
    marks: Vec<(u64, SymbolId)>,
}

impl Thread {
    pub(super) fn boundary(&mut self, at: u64, order: usize, symbol: Option<SymbolId>) {
        self.boundaries.push((at, order, symbol));
    }

    pub(super) fn interval(&mut self, start: u64, end: u64, order: usize, symbol: SymbolId) {
        if start == end {
            self.marks.push((start, symbol));
        } else {
            self.spans.push(Span {
                start,
                end,
                order,
                symbol,
            });
        }
    }

    fn pair(&mut self) -> usize {
        let mut begins = Vec::new();
        let mut unmatched = 0;
        self.boundaries
            .sort_unstable_by_key(|&(at, order, _)| (at, order));
        for (at, order, symbol) in std::mem::take(&mut self.boundaries) {
            if let Some(symbol) = symbol {
                begins.push((at, order, symbol));
            } else if let Some((start, order, symbol)) = begins.pop() {
                self.interval(start, at, order, symbol);
            } else {
                unmatched += 1;
            }
        }
        unmatched + begins.len()
    }

    pub(super) fn emit(
        mut self,
        builder: &mut Builder,
        label: &str,
    ) -> Result<(usize, usize), String> {
        let unmatched = self.pair();
        if self.spans.is_empty() && self.marks.is_empty() {
            return Ok((unmatched, 0));
        }
        self.spans
            .sort_unstable_by_key(|s| (s.start, Reverse(s.end), s.order));
        let mut lanes = vec![Lane::new(builder, label)?];
        for (at, symbol) in self.marks {
            builder.mark(lanes[0].track, at, symbol)?;
        }
        // index by each lane's innermost end, or MAX for a free lane.
        // crossing spans cannot nest. finding a lane that contains the
        // next interval costs logarithmic time even if every span crosses.
        let mut ends = BTreeSet::from([(u64::MAX, 0_usize)]);
        for span in &self.spans {
            while let Some(&(end, i)) = ends.first()
                && end <= span.start
            {
                ends.pop_first();
                let next = lanes[i].close(builder, span.start)?;
                ends.insert((next, i));
            }
            let i = if let Some(&key) = ends.range((span.end, 0)..).next() {
                ends.remove(&key);
                key.1
            } else {
                let index = lanes.len();
                let label = format!("{label} · overlap {index}");
                lanes.push(Lane::new(builder, &label)?);
                index
            };
            ends.insert((span.end, i));
            lanes[i].open(builder, span)?;
        }
        for lane in &mut lanes {
            lane.close(builder, u64::MAX)?;
        }
        Ok((unmatched, lanes.len() - 1))
    }
}

struct Lane {
    track: TrackId,
    open: Vec<(u64, StackId)>,
    cursor: u64,
}

impl Lane {
    fn new(builder: &mut Builder, label: &str) -> Result<Self, String> {
        Ok(Self {
            track: builder.track(label, Kind::Intervals, Unit::Time)?,
            open: Vec::new(),
            cursor: 0,
        })
    }

    fn open(&mut self, builder: &mut Builder, span: &Span) -> Result<(), String> {
        let parent = if let Some(&(_, parent)) = self.open.last() {
            if self.cursor < span.start {
                builder.span(self.track, self.cursor..span.start, parent)?;
            }
            parent
        } else {
            StackId::ROOT
        };
        self.cursor = span.start;
        self.open
            .push((span.end, builder.push(parent, span.symbol)?));
        Ok(())
    }

    fn close(&mut self, builder: &mut Builder, at: u64) -> Result<u64, String> {
        while let Some(&(end, stack)) = self.open.last() {
            if end > at {
                return Ok(end);
            }
            self.open.pop();
            if self.cursor < end {
                builder.span(self.track, self.cursor..end, stack)?;
                self.cursor = end;
            }
        }
        Ok(u64::MAX)
    }
}
