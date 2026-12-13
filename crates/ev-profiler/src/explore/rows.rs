//! The function list groups identical symbols. The call tree keeps their
//! exact sites. The inverted tree groups sampled leaves by caller.
use super::{Analysis, Profile, Sort, StackId, SymbolId};
use crate::profile::relations::{Caller, Inverted, functions};

#[derive(Debug, Default, Copy, Clone, Eq, PartialEq)]
pub(super) enum Tab {
    #[default]
    Functions,
    Tree,
    Inverted,
    Events,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(super) enum Entry {
    Function(usize, SymbolId),
    Site(StackId),
    Node(StackId, bool),
    Inverted(usize, StackId, StackId),
}

#[derive(Default)]
pub(super) struct Rows {
    pub tab: Tab,
    pub scroll: f32,
    pub open: Option<usize>,
    sites: Vec<StackId>,
    pub sort: Sort,
    pub reversed: bool,
    sorted: Vec<SymbolId>,
    inverted: Inverted,
    // Only visible nodes. A child immediately after its parent indicates
    // expansion; closing a parent removes its full contiguous subtree.
    tree: Vec<StackId>,
}

impl Rows {
    pub fn select(&mut self, tab: Tab, p: &Profile, costs: &Analysis) {
        if self.tab == tab {
            return;
        }
        self.scroll = 0.;
        self.tab = tab;
        match tab {
            Tab::Tree if self.tree.is_empty() => {
                self.tree.extend_from_slice(costs.children(StackId::ROOT));
            }
            Tab::Inverted if self.inverted.rows().is_empty() => {
                self.inverted = Inverted::new(p, costs);
            }
            _ => {}
        }
    }

    pub fn order(&mut self, by: Sort, reversed: bool, p: &Profile, costs: &Analysis) {
        if by != self.sort {
            self.sorted = if by == Sort::Direct {
                Vec::new()
            } else {
                functions(p, costs, by)
            };
        }
        self.sort = by;
        self.reversed = reversed;
        self.scroll = 0.;
        self.open = None;
        self.sites.clear();
    }

    pub fn caller(&self, index: usize) -> Caller {
        self.inverted.rows()[index]
    }

    fn symbols<'a>(&'a self, costs: &'a Analysis) -> &'a [SymbolId] {
        if self.sort == Sort::Direct {
            costs.functions()
        } else {
            &self.sorted
        }
    }

    // Keep previously opened branches. The search cursor only visits rows
    // preceding the selected site, even for a deep stack.
    pub fn reveal(&mut self, p: &Profile, costs: &Analysis, stack: StackId, page: usize) {
        let mut id = stack;
        let mut chain = Vec::new();
        while let Some(n) = p.node(id) {
            chain.push(id);
            id = n.parent;
        }
        let mut at = 0;
        for &id in chain.iter().rev() {
            let Some(skip) = self.tree[at..].iter().position(|&next| next == id) else {
                return;
            };
            at += skip;
            if id == stack {
                self.scroll = at.saturating_sub(page / 2) as f32;
                return;
            }
            if !self.expanded(at, p) {
                self.expand(at, costs);
            }
            at += 1;
        }
    }

    fn expanded(&self, at: usize, p: &Profile) -> bool {
        self.tree
            .get(at + 1)
            .is_some_and(|&next| p.node(next).unwrap().parent == self.tree[at])
    }

    fn expand(&mut self, i: usize, costs: &Analysis) {
        let children = costs.children(self.tree[i]);
        let at = i + 1;
        self.tree.splice(at..at, children.iter().copied());
    }

    pub fn len(&self, costs: &Analysis) -> usize {
        match self.tab {
            Tab::Functions => costs.functions().len() + self.sites.len(),
            Tab::Inverted => self.inverted.rows().len(),
            Tab::Tree => self.tree.len(),
            Tab::Events => costs.records.len() + costs.marks.len(),
        }
    }

    pub fn get(&self, i: usize, p: &Profile, costs: &Analysis) -> Entry {
        match self.tab {
            Tab::Events => unreachable!("event pages have their own merge cursor"),
            Tab::Inverted => {
                let row = self.caller(i);
                Entry::Inverted(i, row.stack, row.leaf)
            }
            Tab::Functions => {
                let mut index = i;
                if let Some(open) = self.open
                    && i > open
                {
                    if let Some(&id) = self.sites.get(i - open - 1) {
                        return Entry::Site(id);
                    }
                    index -= self.sites.len();
                }
                let symbols = self.symbols(costs);
                let i = if self.reversed {
                    symbols.len() - index - 1
                } else {
                    index
                };
                Entry::Function(index, symbols[i])
            }
            Tab::Tree => Entry::Node(self.tree[i], self.expanded(i, p)),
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
            Entry::Node(_, false) => self.expand(i, costs),
            Entry::Inverted(..) => self.inverted.toggle(i, p, costs),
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
        assert_eq!(rows.len(&costs), 5);
        rows.order(Sort::Name, false, &p, &costs);
        assert_eq!(rows.get(0, &p, &costs), Entry::Function(0, a));
        rows.order(Sort::Total, true, &p, &costs);
        assert_eq!(rows.get(0, &p, &costs), Entry::Function(0, c));
        rows.select(Tab::Inverted, &p, &costs);
        let root = rows.get(0, &p, &costs);
        assert_eq!(root, Entry::Inverted(0, heavy, heavy));
        assert_eq!(rows.caller(0).weight, 20);
        rows.toggle(0, root, &p, &costs);
        let via_b = rows.caller(1);
        assert_eq!((via_b.depth, via_b.symbol, via_b.weight), (1, b1, 16));
        assert_eq!(rows.caller(2).weight, 4);
        rows.toggle(1, rows.get(1, &p, &costs), &p, &costs);
        assert_eq!(
            rows.caller(3).stack,
            p.node(p.node(light).unwrap().parent).unwrap().parent
        );
        assert_eq!(rows.caller(3).weight, 6);
        rows.select(Tab::Tree, &p, &costs);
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
