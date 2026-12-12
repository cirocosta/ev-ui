//! The bottom-up root is a function. Expanding it reveals the exact
//! stacks contributing self time. The top-down view instead follows
//! the active edges of the prefix tree in inclusive-weight order.
use super::{Analysis, Profile, StackId, SymbolId};

#[derive(Debug, Default, Copy, Clone, Eq, PartialEq)]
pub(super) enum Tab {
    #[default]
    Bottom,
    Tree,
    Events,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(super) enum Entry {
    Function(usize, SymbolId),
    Site(StackId),
    Node(StackId, bool),
}

#[derive(Default)]
pub(super) struct Rows {
    pub tab: Tab,
    pub scroll: f32,
    pub open: Option<usize>,
    sites: Vec<StackId>,
    // Only visible nodes. A child immediately after its parent indicates
    // expansion; closing a parent removes its full contiguous subtree.
    tree: Vec<StackId>,
}

impl Rows {
    pub fn select(&mut self, tab: Tab, costs: &Analysis) {
        if self.tab == tab {
            return;
        }
        self.scroll = 0.;
        self.tab = tab;
        if tab == Tab::Tree && self.tree.is_empty() {
            self.tree.extend_from_slice(costs.children(StackId::ROOT));
        }
    }

    pub fn len(&self, costs: &Analysis) -> usize {
        match self.tab {
            Tab::Bottom => costs.hot.len() + self.sites.len(),
            Tab::Tree => self.tree.len(),
            Tab::Events => costs.records.len() + costs.marks.len(),
        }
    }

    pub fn get(&self, i: usize, p: &Profile, costs: &Analysis) -> Entry {
        match self.tab {
            Tab::Events => unreachable!("event pages have their own merge cursor"),
            Tab::Bottom => {
                let mut index = i;
                if let Some(open) = self.open
                    && i > open
                {
                    if let Some(&id) = self.sites.get(i - open - 1) {
                        return Entry::Site(id);
                    }
                    index -= self.sites.len();
                }
                Entry::Function(index, costs.hot[index])
            }
            Tab::Tree => {
                let id = self.tree[i];
                let expanded = self
                    .tree
                    .get(i + 1)
                    .is_some_and(|&next| p.node(next).unwrap().parent == id);
                Entry::Node(id, expanded)
            }
        }
    }

    pub fn toggle(&mut self, i: usize, expected: Entry, p: &Profile, costs: &Analysis) {
        // Two clicks can arrive before the next paint. Never apply a row
        // index from the old projection to a different function.
        if self.tab == Tab::Events || i >= self.len(costs) || self.get(i, p, costs) != expected {
            return;
        }
        match expected {
            Entry::Function(index, symbol) => {
                self.sites.clear();
                if self.open.take() == Some(index) {
                    return;
                }
                self.open = Some(index);
                costs.contributors(p, symbol, &mut self.sites);
                self.scroll = (self.scroll - (i - index) as f32).max(0.);
            }
            Entry::Site(_) => {}
            Entry::Node(id, true) => {
                let depth = p.node(id).unwrap().depth;
                let children = self.tree[i + 1..]
                    .iter()
                    .take_while(|&&child| p.node(child).unwrap().depth > depth)
                    .count();
                self.tree.drain(i + 1..i + 1 + children);
            }
            Entry::Node(id, false) => {
                let at = i + 1;
                self.tree.splice(at..at, costs.children(id).iter().copied());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::{Builder, Kind, Unit};

    #[test]
    fn self_cost_includes_recursive_leaves_but_never_counts_callees_twice() {
        let mut b = Builder::new("mixed paths");
        let t = b.track("ui", Kind::Points, Unit::Time).unwrap();
        let a = b.symbol("A", "").unwrap();
        let b1 = b.symbol("B", "").unwrap();
        let c = b.symbol("C", "").unwrap();
        let f = b.symbol("F", "").unwrap();
        let g = b.symbol("G", "").unwrap();
        let heavy = b.stack(&[a, b1, f]).unwrap();
        let light = b.stack(&[c, b1, f]).unwrap();
        let recursive = b.stack(&[a, b1, f, f]).unwrap();
        let child = b.stack(&[a, b1, f, g]).unwrap();
        for (i, (stack, n)) in [(heavy, 10), (light, 6), (recursive, 4), (child, 11)]
            .into_iter()
            .enumerate()
        {
            b.point(t, i as u64, n, stack).unwrap();
        }
        let p = b.finish().unwrap();
        let costs = Analysis::new(&p, &p.tracks[0], &(0..4));
        let mut rows = Rows::default();
        assert_eq!(costs.symbol(f).direct, 20);
        assert_eq!(costs.symbol(f).total, 31);
        let first = rows.get(0, &p, &costs);
        assert_eq!(first, Entry::Function(0, f));
        rows.toggle(0, first, &p, &costs);
        assert_eq!(rows.sites, [heavy, light, recursive]);
        assert_eq!(rows.get(2, &p, &costs), Entry::Site(light));
        assert_eq!(rows.get(4, &p, &costs), Entry::Function(1, g));
        rows.toggle(0, first, &p, &costs);
        assert_eq!(rows.len(&costs), 2);
        rows.select(Tab::Tree, &costs);
        let a0 = rows.get(0, &p, &costs);
        let c0 = rows.get(1, &p, &costs);
        rows.toggle(0, a0, &p, &costs);
        rows.toggle(1, c0, &p, &costs);
        assert_eq!(rows.len(&costs), 3);
        for i in [1, 2] {
            rows.toggle(i, rows.get(i, &p, &costs), &p, &costs);
        }
        assert_eq!(rows.get(2, &p, &costs), Entry::Node(heavy, true));
        assert_eq!(rows.get(3, &p, &costs), Entry::Node(child, false));
        assert_eq!(rows.get(4, &p, &costs), Entry::Node(recursive, false));
        rows.toggle(0, rows.get(0, &p, &costs), &p, &costs);
        assert_eq!(rows.len(&costs), 2);
        assert_eq!(rows.get(1, &p, &costs), c0);
    }
}
