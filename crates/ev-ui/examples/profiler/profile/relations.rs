//! Function costs and inverted call paths for a single selection.

use super::{Profile, StackId, SymbolId, analysis::Analysis};
use std::cmp::Reverse;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Sort {
    #[default]
    Direct,
    Total,
    Name,
}

/// Include callers without self weight. The graph's heaviest site is a
/// concrete destination for every function in this list.
pub fn functions(p: &Profile, costs: &Analysis, by: Sort) -> Vec<SymbolId> {
    let mut functions: Vec<_> = (0..p.symbols.len())
        .map(|i| SymbolId(u32::try_from(i).unwrap()))
        .filter(|&id| costs.symbol(id).total != 0)
        .collect();
    match by {
        Sort::Direct => functions.sort_unstable_by_key(|&id| {
            let cost = costs.symbol(id);
            (Reverse(cost.direct), Reverse(cost.total), id)
        }),
        Sort::Total => functions.sort_unstable_by_key(|&id| {
            let cost = costs.symbol(id);
            (Reverse(cost.total), Reverse(cost.direct), id)
        }),
        Sort::Name => functions.sort_unstable_by_key(|&id| {
            let symbol = p.symbol(id);
            (&symbol.name, &symbol.detail, id)
        }),
    }
    functions
}

/// A row in the inverted tree. Weight is the sum of self costs of the
/// contributing leaves, even when the caller is a recursive invocation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Caller {
    pub symbol: SymbolId,
    pub weight: u64,
    /// Concrete caller and its sampled descendant for navigation.
    pub stack: StackId,
    pub leaf: StackId,
    /// Zero at a sampled function, one at its immediate caller.
    pub depth: usize,
    pub expandable: bool,
    pub expanded: bool,
    first: usize,
    end: usize,
}

struct Site {
    leaf: StackId,
    stack: StackId,
}

/// Store one cursor per sampled site. Siblings occupy disjoint ranges, so
/// expanding a row partitions just its sites and leaves other branches alone.
#[derive(Default)]
pub struct Inverted {
    sites: Vec<Site>,
    rows: Vec<Caller>,
}

impl Site {
    fn move_to(&mut self, p: &Profile, depth: usize) {
        let height = |id| p.node(id).map_or(0, |node| usize::from(node.depth));
        let target = height(self.leaf) - depth;
        // a collapse can leave a cursor above its new caller. replay only
        // that site's path. expanding further takes a single parent step.
        if height(self.stack) < target {
            self.stack = self.leaf;
        }
        for _ in target..height(self.stack) {
            self.stack = p.node(self.stack).unwrap().parent;
        }
    }
}

impl Inverted {
    pub fn new(p: &Profile, costs: &Analysis) -> Self {
        let mut sites: Vec<_> = costs
            .self_sites()
            .map(|leaf| Site { leaf, stack: leaf })
            .collect();
        let rows = groups(p, costs, &mut sites, 0, 0);
        Self { sites, rows }
    }

    pub fn rows(&self) -> &[Caller] {
        &self.rows
    }

    pub fn toggle(&mut self, index: usize, p: &Profile, costs: &Analysis) {
        let Some(&row) = self.rows.get(index) else {
            return;
        };
        if !row.expandable {
            return;
        }
        let at = index + 1;
        if row.expanded {
            let count = self.rows[at..]
                .iter()
                .take_while(|r| r.depth > row.depth)
                .count();
            self.rows.drain(at..at + count);
        } else {
            let sites = &mut self.sites[row.first..row.end];
            for site in &mut *sites {
                site.move_to(p, row.depth + 1);
            }
            let children = groups(p, costs, sites, row.first, row.depth + 1);
            self.rows.splice(at..at, children);
        }
        self.rows[index].expanded = !row.expanded;
    }
}

fn groups(
    p: &Profile,
    costs: &Analysis,
    sites: &mut [Site],
    mut offset: usize,
    depth: usize,
) -> Vec<Caller> {
    let symbol = |site: &Site| p.node(site.stack).map(|node| node.symbol);
    sites.sort_unstable_by_key(symbol);
    let mut rows = Vec::new();
    for group in sites.chunk_by(|a, b| symbol(a) == symbol(b)) {
        let first = offset;
        offset += group.len();
        // a stack ending here has no caller. keep its weight on the
        // parent row without adding a synthetic root to the table.
        let Some(symbol) = symbol(&group[0]) else {
            continue;
        };
        let best = group
            .iter()
            .max_by_key(|site| {
                let cost = costs.cost(site.leaf);
                (cost.direct, cost.total, Reverse(site.leaf))
            })
            .unwrap();
        rows.push(Caller {
            symbol,
            weight: group.iter().map(|site| costs.cost(site.leaf).direct).sum(),
            stack: best.stack,
            leaf: best.leaf,
            depth,
            expandable: group
                .iter()
                .any(|site| p.node(site.stack).unwrap().parent != StackId::ROOT),
            expanded: false,
            first,
            end: offset,
        });
    }
    rows.sort_unstable_by_key(|row| (Reverse(row.weight), row.symbol));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::{Builder, Kind, MAX_DEPTH, Unit, graph::Graph};

    fn mixed() -> (Profile, [SymbolId; 5], [StackId; 6]) {
        let mut builder = Builder::new("mixed paths");
        let t = builder.track("ui", Kind::Points, Unit::Time).unwrap();
        let symbols = ["A", "B", "C", "F", "G"].map(|s| builder.symbol(s, "").unwrap());
        let [a, b, c, f, g] = symbols;
        let sites = [
            builder.stack(&[a, b, f]).unwrap(),
            builder.stack(&[c, b, f]).unwrap(),
            builder.stack(&[a, b, f, f]).unwrap(),
            builder.stack(&[a, b, f, g]).unwrap(),
            builder.stack(&[c, f]).unwrap(),
            builder.stack(&[f]).unwrap(),
        ];
        for (i, (site, n)) in sites.into_iter().zip([10, 6, 4, 11, 9, 2]).enumerate() {
            builder.point(t, i as u64, n, site).unwrap();
        }
        (builder.finish().unwrap(), symbols, sites)
    }

    #[test]
    fn functions_include_non_leaves_and_keep_a_navigable_site() {
        let (p, [a, b, c, f, g], [heavy, ..]) = mixed();
        let costs = Analysis::new(&p, &p.tracks[0], &(0..6));
        let graph = Graph::new(&p, &costs);
        assert_eq!(graph.heaviest(f).unwrap().stack, heavy);
        assert_eq!(
            graph.heaviest(b).unwrap().stack,
            p.node(heavy).unwrap().parent
        );
        assert_eq!(functions(&p, &costs, Sort::Direct), [f, g, b, a, c]);
        assert_eq!(functions(&p, &costs, Sort::Total), [f, b, a, c, g]);
        assert_eq!(functions(&p, &costs, Sort::Name), [a, b, c, f, g]);
        let cut = Analysis::new(&p, &p.tracks[0], &(1..2));
        assert_eq!(functions(&p, &cut, Sort::Name), [b, c, f]);
        assert_eq!(callers(&p, &cut, f), [(b, 6)]);
        let empty = Analysis::new(&p, &p.tracks[0], &(2..2));
        assert!(functions(&p, &empty, Sort::Direct).is_empty());
        assert!(Inverted::new(&p, &empty).rows().is_empty());
    }

    fn callers(p: &Profile, costs: &Analysis, f: SymbolId) -> Vec<(SymbolId, u64)> {
        let mut tree = Inverted::new(p, costs);
        assert_eq!(tree.rows()[0].symbol, f);
        tree.toggle(0, p, costs);
        tree.rows()[1..]
            .iter()
            .take_while(|r| r.depth == 1)
            .map(|r| (r.symbol, r.weight))
            .collect()
    }

    #[test]
    fn recursive_callers_contribute_only_the_selected_leaf_weight() {
        let (p, [_, b, c, f, _], _) = mixed();
        let costs = Analysis::new(&p, &p.tracks[0], &(0..6));
        assert_eq!(costs.symbol(f).direct, 31);
        assert_eq!(costs.symbol(f).total, 42);
        assert_eq!(callers(&p, &costs, f), [(b, 16), (c, 9), (f, 4)]);
    }

    #[test]
    fn a_terminal_representative_can_have_callers_at_other_sites() {
        let mut builder = Builder::new("clipped weights");
        let t = builder.track("t", Kind::Aggregate, Unit::Count).unwrap();
        let f = builder.symbol("work", "").unwrap();
        let a = builder.symbol("entry", "").unwrap();
        let terminal = builder.stack(&[f]).unwrap();
        let nested = builder.stack(&[a, f]).unwrap();
        builder.add(t, 100, terminal).unwrap();
        builder.add(t, 20, nested).unwrap();
        builder.add(t, 10, nested).unwrap();
        let p = builder.finish().unwrap();
        let costs = Analysis::new(&p, &p.tracks[0], &(50..125));
        let mut tree = Inverted::new(&p, &costs);
        assert_eq!(tree.rows()[0].stack, terminal);
        assert_eq!(tree.rows()[0].weight, 75);
        tree.toggle(0, &p, &costs);
        assert_eq!(tree.rows().len(), 2);
        let caller = tree.rows()[1];
        assert_eq!((caller.symbol, caller.leaf, caller.weight), (a, nested, 25));
    }

    #[test]
    fn reopening_a_branch_restores_its_sites_without_disturbing_siblings() {
        let (p, [a, b, c, f, g], [heavy, light, recursive, child, ..]) = mixed();
        let costs = Analysis::new(&p, &p.tracks[0], &(0..6));
        let mut tree = Inverted::new(&p, &costs);
        tree.toggle(1, &p, &costs);
        let other_open = tree.rows().to_vec();
        for index in [0, 3, 4, 1] {
            tree.toggle(index, &p, &costs);
        }
        let both = tree.rows().to_vec();
        assert_eq!(
            both.iter()
                .map(|r| (r.depth, r.symbol, r.weight))
                .collect::<Vec<_>>(),
            [
                (0, f, 31),
                (1, b, 16),
                (2, a, 10),
                (2, c, 6),
                (1, c, 9),
                (1, f, 4),
                (2, b, 4),
                (3, a, 4),
                (0, g, 11),
                (1, f, 11),
            ]
        );
        let parent = p.node(heavy).unwrap().parent;
        assert_eq!((both[1].stack, both[1].leaf), (parent, heavy));
        assert_eq!(both[3].leaf, light);
        assert_eq!((both[5].stack, both[5].leaf), (heavy, recursive));
        assert_eq!((both[6].stack, both[6].leaf), (parent, recursive));
        assert_eq!((both[9].stack, both[9].leaf), (heavy, child));
        for index in [5, 5, 6] {
            tree.toggle(index, &p, &costs);
        }
        assert_eq!(tree.rows(), both);
        tree.toggle(0, &p, &costs);
        assert_eq!(tree.rows(), other_open);
        for index in [0, 3, 4, 1] {
            tree.toggle(index, &p, &costs);
        }
        assert_eq!(tree.rows(), both);
    }

    #[test]
    fn a_deep_recursive_selection_adds_just_one_row_per_expansion() {
        let mut builder = Builder::new("deep");
        let t = builder.track("t", Kind::Aggregate, Unit::Samples).unwrap();
        let f = builder.symbol("visit", "").unwrap();
        let mut site = StackId::ROOT;
        for _ in 0..MAX_DEPTH {
            site = builder.push(site, f).unwrap();
            builder.add(t, 1, site).unwrap();
        }
        let p = builder.finish().unwrap();
        let costs = Analysis::new(&p, &p.tracks[0], &p.tracks[0].extent());
        let mut tree = Inverted::new(&p, &costs);
        for depth in 0..MAX_DEPTH {
            assert_eq!(tree.rows().len(), depth + 1);
            let row = tree.rows()[depth];
            assert_eq!((row.depth, row.symbol), (depth, f));
            assert_eq!(row.weight, (MAX_DEPTH - depth) as u64);
            assert_eq!(row.expandable, depth + 1 < MAX_DEPTH);
            tree.toggle(depth, &p, &costs);
        }
        assert_eq!(tree.sites.len(), MAX_DEPTH);
        assert_eq!(tree.rows().len(), MAX_DEPTH);
        tree.toggle(0, &p, &costs);
        assert_eq!(tree.rows().len(), 1);
    }

    #[test]
    fn a_wide_tree_groups_by_identity_and_expands_one_level_at_a_time() {
        const WIDTH: usize = 4096;
        let mut builder = Builder::new("wide");
        let t = builder.track("t", Kind::Aggregate, Unit::Count).unwrap();
        let root = builder.symbol("entry", "").unwrap();
        let leaf = builder.symbol("work", "").unwrap();
        for i in (0..WIDTH).rev() {
            let caller = builder.symbol("caller", &format!("{i:04}")).unwrap();
            let site = builder.stack(&[root, caller, leaf]).unwrap();
            builder.add(t, i as u64 + 1, site).unwrap();
        }
        let p = builder.finish().unwrap();
        let costs = Analysis::new(&p, &p.tracks[0], &p.tracks[0].extent());
        let names = functions(&p, &costs, Sort::Name);
        assert_eq!(names.len(), WIDTH + 2);
        assert_eq!(p.symbol(names[0]).detail, "0000");
        let mut tree = Inverted::new(&p, &costs);
        assert_eq!(tree.rows().len(), 1);
        tree.toggle(0, &p, &costs);
        assert_eq!(tree.rows().len(), WIDTH + 1);
        for (i, row) in tree.rows()[1..].iter().enumerate() {
            assert_eq!(row.symbol, names[WIDTH - 1 - i]);
            assert_eq!(row.weight, (WIDTH - i) as u64);
        }
        tree.toggle(1, &p, &costs);
        assert_eq!(tree.rows().len(), WIDTH + 2);
        assert_eq!(tree.rows()[2].symbol, root);
        assert_eq!(tree.sites.len(), WIDTH);
    }
}
