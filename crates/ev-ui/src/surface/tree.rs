//! A complete binary tree of aggregates over the index's chunks.
//!
//! Each node sums the visible height, counts visible rows and all rows,
//! and keeps the shallowest depth below it. Every query walks one root to
//! leaf path or one leaf to root path: O(log m) for m chunks. Sums are
//! recomputed from the children, never adjusted by deltas, so they do not
//! drift. `steps` counts the nodes the queries visit, so tests can state
//! bounds.

#[cfg(feature = "probe")]
use std::cell::Cell;

/// What a subtree knows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Node {
    pub sum: f64,
    pub tallest: f32,
    /// smallest exponent field of a positive visible height
    pub min_exponent: u8,
    pub failed: bool,
    pub vis: u32,
    pub cnt: u32,
    pub mind: u8,
    /// width and scale shared by all unhidden measurements, or zero
    /// for a mixture of widths, scales or unmeasured estimates.
    pub measured: (u32, u32),
}

pub(super) const EMPTY: Node = Node {
    sum: 0.0,
    tallest: 0.0,
    min_exponent: u8::MAX,
    failed: false,
    vis: 0,
    cnt: 0,
    mind: u8::MAX,
    measured: (0, 0),
};

fn combine(a: Node, b: Node) -> Node {
    Node {
        sum: a.sum + b.sum,
        tallest: a.tallest.max(b.tallest),
        min_exponent: a.min_exponent.min(b.min_exponent),
        failed: a.failed || b.failed,
        vis: a.vis + b.vis,
        cnt: a.cnt + b.cnt,
        mind: a.mind.min(b.mind),
        measured: if a.vis == 0 {
            b.measured
        } else if b.vis == 0 || a.measured == b.measured {
            a.measured
        } else {
            (0, 0)
        },
    }
}

pub(super) struct Tree {
    size: usize,
    nodes: Vec<Node>,
    /// Nodes visited by queries: a complexity test reads it.
    #[cfg(feature = "probe")]
    steps: Cell<u64>,
}

impl Default for Tree {
    fn default() -> Self {
        Self {
            size: 1,
            nodes: vec![EMPTY; 2],
            #[cfg(feature = "probe")]
            steps: Cell::new(0),
        }
    }
}

impl Tree {
    /// Rebuilds over `leaves`, in order.
    pub fn build(&mut self, leaves: impl ExactSizeIterator<Item = Node>) {
        self.size = leaves.len().next_power_of_two().max(1);
        self.nodes.clear();
        self.nodes.resize(2 * self.size, EMPTY);
        for (i, leaf) in leaves.enumerate() {
            self.nodes[self.size + i] = leaf;
        }
        for i in (1..self.size).rev() {
            self.nodes[i] = combine(self.nodes[2 * i], self.nodes[2 * i + 1]);
        }
    }

    pub fn root(&self) -> Node {
        self.nodes[1]
    }

    #[cfg(feature = "probe")]
    pub fn steps(&self) -> u64 {
        self.steps.get()
    }

    #[cfg(feature = "probe")]
    pub fn reset_steps(&self) {
        self.steps.set(0);
    }

    #[cfg(feature = "probe")]
    fn step(&self) {
        self.steps.set(self.steps.get() + 1);
    }

    #[cfg(not(feature = "probe"))]
    #[expect(clippy::unused_self, reason = "the counted build keeps the call")]
    fn step(&self) {}

    /// Replaces one leaf and recomputes its ancestors.
    pub fn set_leaf(&mut self, leaf: usize, node: Node) {
        let mut i = self.size + leaf;
        self.nodes[i] = node;
        while i > 1 {
            i >>= 1;
            self.nodes[i] = combine(self.nodes[2 * i], self.nodes[2 * i + 1]);
        }
    }

    /// Replaces leaves `lo..=hi` and recomputes their ancestors level by
    /// level: O((hi - lo) + log m).
    pub fn set_leaves(&mut self, lo: usize, hi: usize, mut leaf: impl FnMut(usize) -> Node) {
        for c in lo..=hi {
            self.nodes[self.size + c] = leaf(c);
        }
        let (mut lo, mut hi) = (self.size + lo, self.size + hi);
        while lo > 1 {
            lo >>= 1;
            hi >>= 1;
            for i in lo..=hi {
                self.nodes[i] = combine(self.nodes[2 * i], self.nodes[2 * i + 1]);
            }
        }
    }

    /// The height and row count of every leaf before `leaf`.
    pub fn prefix(&self, leaf: usize) -> (f64, usize) {
        let mut sum = 0.0;
        let count = self.visit_prefix(leaf, |h| sum += h);
        (sum, count)
    }

    /// visit left siblings from leaf to root. adding the partial leaf
    /// first keeps row tops monotone across chunk boundaries.
    pub fn visit_prefix(&self, leaf: usize, mut visit: impl FnMut(f64)) -> usize {
        let mut cnt = 0usize;
        let mut i = self.size + leaf;
        while i > 1 {
            self.step();
            if i & 1 == 1 {
                visit(self.nodes[i - 1].sum);
                cnt += self.nodes[i - 1].cnt as usize;
            }
            i >>= 1;
        }
        cnt
    }

    /// The leaf holding row `row` and the rows before that leaf. `row` must
    /// be below the total count.
    pub fn leaf_at_count(&self, row: usize) -> (usize, usize) {
        let (mut i, mut rest) = (1, row);
        while i < self.size {
            self.step();
            let left = self.nodes[2 * i].cnt as usize;
            if rest < left {
                i *= 2;
            } else {
                rest -= left;
                i = 2 * i + 1;
            }
        }
        (i - self.size, row - rest)
    }

    /// The leaf whose visible span contains `y` and the height left of `y`
    /// inside it. `y` must be in `0..total`.
    pub fn leaf_at_offset(&self, y: f64) -> (usize, f64) {
        let (mut i, mut rest) = (1, y);
        while i < self.size {
            self.step();
            let left = self.nodes[2 * i].sum;
            if rest < left {
                i *= 2;
            } else {
                i = 2 * i + 1;
                // subtraction can round the residual to the right
                // child's full sum and let a later descent enter padding.
                let right = self.nodes[i].sum;
                debug_assert!(right > 0.0);
                rest = (rest - left).min(right.next_down());
            }
        }
        (i - self.size, rest)
    }

    /// last positive leaf meeting a monotone cutoff and its prefix.
    /// keep the left siblings of right turns on the search path. each
    /// split must add them bottom up, exactly as `prefix` does. a one-bit
    /// difference can change which row contains a projected pixel center.
    pub fn last_start(&self, includes: impl Fn(f64) -> bool) -> Option<(usize, f64, usize)> {
        if self.root().sum <= 0.0 || !includes(0.0) {
            return None;
        }
        let mut siblings = [0.0; usize::BITS as usize];
        let (mut i, mut depth, mut top, mut count) = (1, 0, 0.0, 0);
        while i < self.size {
            self.step();
            i *= 2;
            if self.nodes[i + 1].sum <= 0.0 {
                continue;
            }
            let left = &self.nodes[i];
            let split = siblings[..depth]
                .iter()
                .rev()
                .fold(left.sum, |sum, h| sum + h);
            if includes(split) {
                i += 1;
                top = split;
                count += left.cnt as usize;
                if left.sum > 0.0 {
                    siblings[depth] = left.sum;
                    depth += 1;
                }
            }
        }
        Some((i - self.size, top, count))
    }

    /// The first leaf at or after `from` whose aggregate satisfies `pred`.
    /// `pred` must hold for a subtree when it holds for any leaf below.
    pub fn first_leaf(&self, from: usize, pred: impl Fn(&Node) -> bool) -> Option<usize> {
        if from >= self.size {
            return None;
        }
        let mut i = self.size + from;
        loop {
            self.step();
            if pred(&self.nodes[i]) {
                while i < self.size {
                    self.step();
                    i *= 2;
                    if !pred(&self.nodes[i]) {
                        i += 1;
                    }
                }
                return Some(i - self.size);
            }
            while i & 1 == 1 {
                i >>= 1;
            }
            if i == 0 {
                return None;
            }
            i += 1;
        }
    }

    /// The last leaf at or before `upto` whose aggregate satisfies `pred`.
    pub fn last_leaf(&self, upto: usize, pred: impl Fn(&Node) -> bool) -> Option<usize> {
        let mut i = self.size + upto.min(self.size - 1);
        loop {
            self.step();
            if pred(&self.nodes[i]) {
                while i < self.size {
                    self.step();
                    i = 2 * i + 1;
                    if !pred(&self.nodes[i]) {
                        i -= 1;
                    }
                }
                return Some(i - self.size);
            }
            while i & 1 == 0 {
                i >>= 1;
            }
            if i == 1 {
                return None;
            }
            i -= 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaf(sum: f64, cnt: u32, mind: u8) -> Node {
        Node {
            sum,
            tallest: f32::from(sum > 0.0),
            min_exponent: u8::MAX,
            failed: false,
            vis: cnt,
            cnt,
            mind,
            measured: (0, 0),
        }
    }

    fn tree(sums: &[f64]) -> Tree {
        let mut t = Tree::default();
        t.build(sums.iter().map(|&s| leaf(s, 2, 3)));
        t
    }

    #[test]
    fn prefix_and_descents_agree() {
        let t = tree(&[1.0, 0.0, 4.0, 2.0, 8.0]);
        assert_eq!(t.prefix(3), (5.0, 6));
        assert_eq!(t.leaf_at_count(5), (2, 4));
        assert_eq!(t.leaf_at_offset(0.5), (0, 0.5));
        // the zero-height leaf is skipped
        assert_eq!(t.leaf_at_offset(1.0), (2, 0.0));
        assert_eq!(t.leaf_at_offset(6.5), (3, 1.5));
        assert_eq!(t.root().sum, 15.0);
        // zero-height subtrees do not add height but still count rows.
        for i in [0, 2, 3, 4] {
            let (top, count) = t.prefix(i);
            assert_eq!(t.last_start(|y| y <= top), Some((i, top, count)));
        }
    }

    #[test]
    fn first_and_last_leaf_skip_empty_leaves() {
        let mut t = Tree::default();
        let mut leaves = vec![EMPTY; 9];
        leaves[2] = leaf(1.0, 1, 0);
        leaves[7] = leaf(1.0, 1, 5);
        t.build(leaves.into_iter());
        assert_eq!(t.first_leaf(0, |n| n.vis > 0), Some(2));
        assert_eq!(t.first_leaf(3, |n| n.vis > 0), Some(7));
        assert_eq!(t.first_leaf(8, |n| n.vis > 0), None);
        assert_eq!(t.last_leaf(8, |n| n.vis > 0), Some(7));
        assert_eq!(t.last_leaf(6, |n| n.vis > 0), Some(2));
        assert_eq!(t.last_leaf(1, |n| n.vis > 0), None);
        assert_eq!(t.last_leaf(8, |n| n.mind < 3), Some(2));
    }

    #[test]
    fn point_updates_keep_sums_exact() {
        let mut t = tree(&[1.0; 8]);
        t.set_leaf(5, leaf(3.0, 2, 3));
        assert_eq!(t.root().sum, 10.0);
        t.set_leaves(0, 3, |_| leaf(0.0, 2, 3));
        assert_eq!(t.root().sum, 6.0);
    }
}
