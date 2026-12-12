//! The graph folds identical call paths together. Its x axis is **weight**.
//! Keep one integer origin per active path and one sorted row per depth so
//! panning at high zoom does not walk all descendants of a wide call tree.

use super::{Profile, StackId, SymbolId, analysis::Analysis};
use std::ops::Range;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Bar {
    pub at: u64,
    pub stack: StackId,
}

impl Bar {
    pub fn bounds(self, costs: &Analysis) -> Range<u64> {
        self.at..self.at + costs.cost(self.stack).total
    }
}

pub struct Graph {
    rows: Vec<Vec<Bar>>,
    // Use the same tie break as the function list and inverted tree.
    heaviest: Vec<Option<Bar>>,
}

impl Graph {
    pub fn new(profile: &Profile, costs: &Analysis) -> Self {
        let mut graph = Self {
            rows: Vec::with_capacity(costs.depth),
            heaviest: vec![None; profile.symbols.len()],
        };
        let root = [Bar {
            at: 0,
            stack: StackId::ROOT,
        }];
        for _ in 0..costs.depth {
            let mut row = Vec::new();
            let parents = graph.rows.last().map_or(&root[..], Vec::as_slice);
            for parent in parents {
                let mut at = parent.at;
                for &stack in costs.children(parent.stack) {
                    let bar = Bar { at, stack };
                    row.push(bar);
                    let symbol = profile.node(stack).unwrap().symbol;
                    let best = &mut graph.heaviest[symbol.0 as usize];
                    let rank = |bar: Bar| {
                        let cost = costs.cost(bar.stack);
                        (cost.direct, cost.total, std::cmp::Reverse(bar.stack))
                    };
                    if best.is_none_or(|prev| rank(bar) > rank(prev)) {
                        *best = Some(bar);
                    }
                    at += costs.cost(stack).total;
                }
                debug_assert_eq!(
                    at - parent.at + costs.cost(parent.stack).direct,
                    costs.cost(parent.stack).total
                );
            }
            graph.rows.push(row);
        }
        graph
    }

    pub fn heaviest(&self, symbol: SymbolId) -> Option<Bar> {
        self.heaviest[symbol.0 as usize]
    }

    pub fn row(&self, index: usize) -> &[Bar] {
        self.rows.get(index).map_or(&[], Vec::as_slice)
    }

    pub fn visible(&self, costs: &Analysis, index: usize, range: &Range<u64>) -> &[Bar] {
        let row = self.row(index);
        let end = row.partition_point(|bar| bar.at < range.end);
        let first = row[..end].partition_point(|bar| bar.bounds(costs).end <= range.start);
        &row[first..end]
    }

    /// Locate a path selected in another view without a per-node reverse
    /// index. Siblings occur in the exact order of the call tree.
    pub fn locate(&self, profile: &Profile, costs: &Analysis, stack: StackId) -> Option<Bar> {
        if stack == StackId::ROOT || costs.cost(stack).total == 0 {
            return None;
        }
        if let Some(bar) = self.heaviest(profile.node(stack)?.symbol)
            && bar.stack == stack
        {
            return Some(bar);
        }
        let mut at = 0;
        let mut id = stack;
        while let Some(node) = profile.node(id) {
            for &sibling in costs.children(node.parent) {
                if sibling == id {
                    break;
                }
                at += costs.cost(sibling).total;
            }
            id = node.parent;
        }
        Some(Bar { at, stack })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::{Builder, Kind, Unit};

    #[test]
    fn parent_self_cost_leaves_a_gap_on_child_rows() {
        let mut b = Builder::new("test");
        let t = b.track("t", Kind::Aggregate, Unit::Samples).unwrap();
        let a = b.symbol("a", "").unwrap();
        let b0 = b.symbol("b", "").unwrap();
        let c = b.symbol("c", "").unwrap();
        let root = b.stack(&[a]).unwrap();
        let nested = b.stack(&[a, a, c]).unwrap();
        let other = b.stack(&[b0, c]).unwrap();
        b.add(t, 12, root).unwrap();
        b.add(t, 2, nested).unwrap();
        b.add(t, 8, other).unwrap();
        let profile = b.finish().unwrap();
        let t = &profile.tracks[0];
        let costs = Analysis::new(&profile, t, &t.extent());
        let graph = Graph::new(&profile, &costs);
        assert_eq!(
            graph.heaviest(c),
            Some(Bar {
                at: 14,
                stack: other
            })
        );
        assert!(graph.visible(&costs, 1, &(2..14)).is_empty());
        assert_eq!(graph.visible(&costs, 1, &(1..15)).len(), 2);
        assert_eq!(graph.visible(&costs, 2, &(0..1))[0].stack, nested);
        for row in &graph.rows {
            for &bar in row {
                assert_eq!(graph.locate(&profile, &costs, bar.stack), Some(bar));
            }
        }
        let cut = Analysis::new(&profile, t, &(12..15));
        assert!(
            Graph::new(&profile, &cut)
                .locate(&profile, &cut, root)
                .is_some()
        );
        assert_eq!(
            Graph::new(&profile, &cut).heaviest(c).unwrap().stack,
            nested
        );
        let empty = Analysis::new(&profile, t, &(12..12));
        assert!(Graph::new(&profile, &empty).row(0).is_empty());
        assert!(
            Graph::new(&profile, &empty)
                .locate(&profile, &empty, root)
                .is_none()
        );
    }
}
