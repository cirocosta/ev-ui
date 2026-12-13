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

#[derive(Default)]
pub struct Graph {
    // One breadth-first array. Slot zero is the synthetic root, so a
    // zero index in heaviest means the symbol is absent in this range.
    bars: Vec<Bar>,
    rows: Vec<usize>,
    heaviest: Vec<u32>,
}

impl Graph {
    pub fn new(profile: &Profile, costs: &Analysis) -> Self {
        let mut graph = Self::default();
        graph.rebuild(profile, costs);
        graph
    }

    pub fn rebuild(&mut self, profile: &Profile, costs: &Analysis) {
        self.bars.clear();
        self.bars.reserve(costs.paths() + 1);
        self.rows.clear();
        self.rows.reserve(costs.depth + 1);
        self.heaviest.clear();
        self.heaviest.resize(profile.symbols.len(), 0);
        self.bars.push(Bar {
            at: 0,
            stack: StackId::ROOT,
        });
        let mut parents = 0..1;
        self.rows.push(parents.end);
        for _ in 0..costs.depth {
            let start = parents.end;
            for index in parents {
                let parent = self.bars[index];
                let mut at = parent.at;
                for &stack in costs.children(parent.stack) {
                    let symbol = profile.node(stack).unwrap().symbol;
                    let best = &mut self.heaviest[symbol.0 as usize];
                    let rank = |id| {
                        let cost = costs.cost(id);
                        (cost.direct, cost.total, std::cmp::Reverse(id))
                    };
                    if *best == 0 || rank(stack) > rank(self.bars[*best as usize].stack) {
                        // the builder caps the number of stacks well below u32::MAX.
                        *best = u32::try_from(self.bars.len()).unwrap();
                    }
                    self.bars.push(Bar { at, stack });
                    at += costs.cost(stack).total;
                }
                debug_assert_eq!(
                    at - parent.at + costs.cost(parent.stack).direct,
                    costs.cost(parent.stack).total
                );
            }
            parents = start..self.bars.len();
            self.rows.push(parents.end);
        }
    }

    pub fn heaviest(&self, symbol: SymbolId) -> Option<Bar> {
        let index = self.heaviest[symbol.0 as usize];
        (index != 0).then(|| self.bars[index as usize])
    }

    pub fn row(&self, index: usize) -> &[Bar] {
        if index < self.rows.len().saturating_sub(1) {
            &self.bars[self.rows[index]..self.rows[index + 1]]
        } else {
            &[]
        }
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
    fn reusing_the_graph_keeps_tie_order_and_clears_unselected_sites() {
        let mut b = Builder::new("test");
        let t = b.track("samples", Kind::Points, Unit::Samples).unwrap();
        let caller = b.symbol("parent", "").unwrap();
        let x = b.symbol("x", "").unwrap();
        let y = b.symbol("y", "").unwrap();
        let parent = b.stack(&[caller]).unwrap();
        let left = b.stack(&[caller, x]).unwrap();
        let right = b.stack(&[caller, y]).unwrap();
        b.point(t, 0, 4, right).unwrap();
        b.point(t, 2, 4, left).unwrap();
        b.point(t, 3, 3, parent).unwrap();
        let profile = b.finish().unwrap();
        let t = &profile.tracks[0];
        let mut costs = Analysis::new(&profile, t, &(0..4));
        let mut graph = Graph::new(&profile, &costs);
        for _ in 0..2 {
            assert_eq!(costs.cost(parent).direct, 3);
            assert_eq!(costs.total(), 11);
            assert_eq!(
                graph.row(1),
                [
                    Bar { at: 0, stack: left },
                    Bar {
                        at: 4,
                        stack: right
                    }
                ]
            );
            for (end, expected) in [
                (
                    2,
                    Some(Bar {
                        at: 0,
                        stack: right,
                    }),
                ),
                (0, None),
            ] {
                costs.rebuild(&profile, t, &(0..end));
                graph.rebuild(&profile, &costs);
                assert_eq!(graph.heaviest(x), None);
                assert_eq!(costs.symbol(x).total, 0);
                assert_eq!(costs.cost(parent).direct, 0);
                assert_eq!(costs.cost(left).total, 0);
                assert_eq!(costs.total(), if expected.is_some() { 4 } else { 0 });
                assert_eq!(graph.row(1), expected.as_slice());
                assert_eq!(graph.heaviest(y), expected);
            }
            costs.rebuild(&profile, t, &(0..4));
            graph.rebuild(&profile, &costs);
        }
    }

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
        for depth in 0..costs.depth {
            for &bar in graph.row(depth) {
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
