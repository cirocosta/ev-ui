//! Selection algebra shared by the flame graph, the call tree and bottom-up.
//! Each record contributes once, to its leaf. Propagating those costs in
//! reverse insertion order needs one addition per distinct caller edge.

use super::{Kind, Profile, Record, StackId, SymbolId, Track};
use std::ops::Range;

impl Profile {
    /// All timed tracks share a clock, even if one starts late or ends
    /// early. An aggregate has its own axis in units of weight.
    pub fn domain(&self, track: &Track) -> Range<u64> {
        if track.kind == Kind::Aggregate {
            0..track.total
        } else {
            0..self.duration
        }
    }

    pub fn window(
        &self,
        track: &Track,
        requested: Option<Range<u64>>,
    ) -> Result<Range<u64>, String> {
        let full = self.domain(track);
        let Some(r) = requested else { return Ok(full) };
        if track.kind == Kind::Aggregate {
            return Err(
                "--range-ms requires timestamps. This track has only aggregate weights.".into(),
            );
        }
        let clipped = r.start..r.end.min(full.end);
        if clipped.is_empty() {
            return Err("--range-ms is outside the recording".into());
        }
        Ok(clipped)
    }
}

impl Track {
    /// Content extent on the common nanosecond clock, or in units of weight
    /// for a profile without a clock. Every observation has a selectable tick.
    pub fn extent(&self) -> Range<u64> {
        let first = self
            .records
            .first()
            .map_or(u64::MAX, |r| r.at)
            .min(self.marks.first().map_or(u64::MAX, |m| m.at));
        let last = self
            .records
            .last()
            .map_or(0, |r| {
                r.at + if self.kind == Kind::Points {
                    1
                } else {
                    r.weight
                }
            })
            .max(self.marks.last().map_or(0, |m| m.at + 1));
        first.min(last)..last
    }

    /// Exact overlap with the half-open selection. At a shared boundary the
    /// observation belongs only to the selection on its right.
    pub fn inside(&self, range: &Range<u64>) -> Range<usize> {
        let end = self.records.partition_point(|r| r.at < range.end);
        let before = |r: &Record| match self.kind {
            Kind::Points => r.at < range.start,
            Kind::Intervals | Kind::Aggregate => r.at + r.weight <= range.start,
        };
        self.records[..end].partition_point(before)..end
    }

    pub fn marks_inside(&self, range: &Range<u64>) -> Range<usize> {
        self.marks.partition_point(|m| m.at < range.start)
            ..self.marks.partition_point(|m| m.at < range.end)
    }

    pub fn weight(&self, r: Record, range: &Range<u64>) -> u64 {
        if self.kind == Kind::Points {
            if range.contains(&r.at) { r.weight } else { 0 }
        } else {
            (r.at + r.weight)
                .min(range.end)
                .saturating_sub(r.at.max(range.start))
        }
    }
}

impl StackId {
    fn index(self) -> usize {
        self.0 as usize
    }
}

#[derive(Debug, Default, Copy, Clone, PartialEq, Eq)]
pub struct Cost {
    pub total: u64,
    pub direct: u64,
}

/// A single allocation for all child lists. A node's list is ordered by
/// decreasing inclusive weight, with stable ties for keyboard navigation.
#[derive(Debug, Default)]
pub struct Analysis {
    pub records: Range<usize>,
    pub marks: Range<usize>,
    functions: Vec<SymbolId>,
    hot: usize,
    pub depth: usize,
    costs: Vec<Cost>,
    symbols: Vec<Cost>,
    start: Vec<usize>,
    paths: Vec<StackId>,
    // retained DFS scratch. every exit from a call pops its active count.
    active: Vec<u16>,
    stack: Vec<(StackId, usize)>,
}

impl Analysis {
    pub fn new(p: &Profile, t: &Track, range: &Range<u64>) -> Self {
        let mut analysis = Self::default();
        analysis.rebuild(p, t, range);
        analysis
    }

    pub fn rebuild(&mut self, p: &Profile, t: &Track, range: &Range<u64>) {
        self.records = t.inside(range);
        self.marks = t.marks_inside(range);
        let n = p.nodes.len() + 1;
        let costs = &mut self.costs;
        costs.clear();
        costs.resize(n, Cost::default());
        for &record in &t.records[self.records.clone()] {
            costs[record.stack.index()].direct += t.weight(record, range);
        }
        // Count children by parent. Each child comes after its parent.
        let start = &mut self.start;
        start.clear();
        start.resize(n + 1, 0);
        let mut depth = 0;
        for (i, node) in p.nodes.iter().enumerate().rev() {
            let cost = &mut costs[i + 1];
            cost.total += cost.direct;
            let total = cost.total;
            if total != 0 {
                let parent = node.parent.index();
                costs[parent].total += total;
                start[parent] += 1;
                depth = depth.max(usize::from(node.depth));
            }
        }
        for i in 1..=n {
            start[i] += start[i - 1];
        }
        let paths = &mut self.paths;
        paths.resize(start[n], StackId::ROOT);
        for (i, node) in p.nodes.iter().enumerate() {
            if costs[i + 1].total > 0 {
                let cursor = &mut start[node.parent.index()];
                *cursor -= 1;
                paths[*cursor] = StackId(u32::try_from(i + 1).unwrap());
            }
        }
        for edges in start.windows(2) {
            paths[edges[0]..edges[1]].sort_unstable_by(|a, b| {
                costs[b.index()]
                    .total
                    .cmp(&costs[a.index()].total)
                    .then(a.cmp(b))
            });
        }
        self.depth = depth;
        self.symbols.clear();
        self.symbols.resize(p.symbols.len(), Cost::default());
        self.functions.clear();
        self.hot = 0;
        self.fold_symbols(p);
    }

    pub(super) fn paths(&self) -> usize {
        self.paths.len()
    }

    pub fn total(&self) -> u64 {
        self.cost(StackId::ROOT).total
    }

    pub fn cost(&self, id: StackId) -> Cost {
        self.costs[id.index()]
    }

    pub fn children(&self, id: StackId) -> &[StackId] {
        &self.paths[self.start[id.index()]..self.start[id.index() + 1]]
    }

    pub(super) fn self_sites(&self) -> impl Iterator<Item = StackId> + '_ {
        self.paths
            .iter()
            .copied()
            .filter(|&id| self.cost(id).direct > 0)
    }

    /// Collect exact leaf sites only when an inspector row is expanded.
    pub fn contributors(&self, p: &Profile, symbol: SymbolId, out: &mut Vec<StackId>) {
        use std::cmp::Reverse;
        out.clear();
        out.extend(
            self.self_sites()
                .filter(|&id| p.node(id).unwrap().symbol == symbol),
        );
        out.sort_unstable_by_key(|&id| {
            let cost = self.cost(id);
            (Reverse(cost.direct), Reverse(cost.total), id)
        });
    }

    /// All active functions in self-cost order, including non-leaf callers.
    pub fn functions(&self) -> &[SymbolId] {
        &self.functions
    }

    /// The prefix with direct cost. The reports and default table share one sort.
    pub fn hot(&self) -> &[SymbolId] {
        &self.functions[..self.hot]
    }

    pub fn symbol(&self, id: SymbolId) -> Cost {
        self.symbols[id.0 as usize]
    }

    /// The inclusive cost of a recursive function counts a sample only at
    /// the outermost invocation. Direct cost always belongs to the leaf.
    fn fold_symbols(&mut self, p: &Profile) {
        self.active.resize(p.symbols.len(), 0);
        self.stack.reserve(self.depth + 1);
        self.stack.push((StackId::ROOT, 0));
        while let Some((id, i)) = self.stack.pop() {
            if let Some(&child) = self.children(id).get(i) {
                self.stack.push((id, i + 1));
                let symbol = p.node(child).unwrap().symbol;
                let index = symbol.0 as usize;
                let cost = self.cost(child);
                let aggregate = &mut self.symbols[index];
                if aggregate.total == 0 {
                    self.functions.push(symbol);
                }
                if self.active[index] == 0 {
                    aggregate.total += cost.total;
                }
                if cost.direct > 0 && aggregate.direct == 0 {
                    self.hot += 1;
                }
                aggregate.direct += cost.direct;
                self.active[index] += 1;
                self.stack.push((child, 0));
            } else if let Some(node) = p.node(id) {
                self.active[node.symbol.0 as usize] -= 1;
            }
        }
        self.functions.sort_unstable_by_key(|&id| {
            use std::cmp::Reverse;
            let cost = self.symbols[id.0 as usize];
            (Reverse(cost.direct), Reverse(cost.total), id)
        });
    }
}
