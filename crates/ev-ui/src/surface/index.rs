//! The height index: per-row height, depth, hidden state, and a payload,
//! in a two-level structure. Rows live in chunks of at most `MAX` rows
//! (built at `TARGET`); a complete binary tree of aggregates over the
//! chunks (see `tree.rs`) answers position queries.
//!
//! Bounds, with n rows and m = n / TARGET chunks (m is about 16,000 for a
//! million rows, so log m is 14):
//!
//! | operation | cost |
//! | --- | --- |
//! | `top`, `row_at`, `find`, `cursor`, `parent`, `next_shallow` | O(log m + MAX) |
//! | `above` (the row shown above a row) | O(log m + MAX), and again for each closed fold that ends at the row |
//! | `skip` (next visible row), however many hidden rows lie between | O(log m + MAX) |
//! | `edit` (height, payload) | O(log m + MAX) |
//! | `splice` inside one chunk | O(log m + MAX + rows moved) |
//! | `splice` that splits, merges or removes chunks | O(m) once per about TARGET rows changed |
//! | `add_cover` over k rows | O(MAX + chunks covered + log m) |
//!
//! Why this shape: a flat array makes every splice move the rows after it
//! and every prefix sum scan them; a balanced tree of single rows costs a
//! pointer chase per level and an allocation per row. A chunk keeps the
//! scan in cache and the tree small. Measured with the `perf_surface` cases
//! on 300,000 rows (Apple M4 Pro), TARGET/MAX of 32/64, 64/128 and 128/256
//! differ by less than the noise (a mixed query 375 to 420 ns at 1,000,000
//! rows, a 1,000-change snapshot 25 to 31 us); at 512/1024 queries cost
//! 750 ns and a cold scroll frame twice as much, because the in-chunk scan
//! dominates. 64/128 is the smallest chunk with a stable fold toggle.
//!
//! Positions are `f64`: a 300,000-row feed is tens of millions of pixels
//! tall, and `f32` loses whole pixels there. Heights are `f32`.
//!
//! Hidden rows: every row has a cover count, the number of folds that
//! hide it. A row is hidden when its count (its own plus its chunk's tag)
//! is above zero. A fold over a range adds one to the rows in the partial
//! chunks at both ends and one to the tag of every chunk in between, so
//! hiding 100,000 rows touches rows only at the edges. A hidden row keeps
//! its height and counts as zero in every sum.
//!
//! Limits: ids must be unique within the list; depth is a `u8`; a cover
//! count is a `u16`.

use std::ops::Range;

use rustc_hash::FxHashMap;

use super::tree::{Node, Tree};

/// Rows per chunk when chunks are built or split.
const TARGET: usize = 64;
/// A chunk that grows past this splits.
pub(super) const MAX: usize = 128;
/// A chunk that shrinks below this merges with a neighbor when both fit.
const MIN: usize = 16;

/// Per-row facts the index itself needs.
#[derive(Clone, Copy, Debug)]
struct Core {
    id: u64,
    h: f32,
    cover: u16,
    depth: u8,
    held: bool,
    measured: (u32, u32),
}

// a scheduled width is positive. its unused sign bit distinguishes an
// attempted measurement from a success without enlarging every row.
const FAILED: u32 = 1 << 31;

impl Core {
    fn failed(self) -> bool {
        self.measured.0 & FAILED != 0
    }

    fn measurement(self) -> (u32, u32) {
        (self.measured.0 & !FAILED, self.measured.1)
    }

    fn retry(&mut self) {
        if self.failed() {
            self.measured = (0, 0);
        }
    }
}

struct Chunk<T> {
    core: Vec<Core>,
    data: Vec<T>,
    /// Folds that cover the whole chunk; added to every row's cover.
    tag: u16,
    /// Height of the rows whose own cover is zero.
    sum0: f64,
    tallest: f32,
    min_exponent: u8,
    failed: bool,
    // a whole-chunk fold can expire failed marks without touching rows.
    retry: bool,
    vis0: u32,
    mind: u8,
    held: u32,
    measured: (u32, u32),
    uid: u32,
}

impl<T> Chunk<T> {
    fn expire_failures(&mut self) {
        if self.retry {
            self.core.iter_mut().for_each(Core::retry);
            self.retry = false;
        }
    }

    fn refresh(&mut self) {
        self.expire_failures();
        let (mut sum, mut vis, mut mind, mut held) = (0.0, 0, u8::MAX, 0);
        // every adopted row comes here: the fields are written once, after
        // the loop, so that it stays in registers.
        let (mut tallest, mut least, mut tried) = (0.0_f32, f32::INFINITY, 0);
        let (mut measured, mut mixed) = ((0, 0), false);
        for r in &self.core {
            mind = mind.min(r.depth);
            held += u32::from(r.held);
            if r.cover == 0 {
                sum += f64::from(r.h);
                tallest = tallest.max(r.h);
                least = least.min(if r.h > 0.0 { r.h } else { f32::INFINITY });
                tried |= r.measured.0;
                if vis == 0 {
                    measured = r.measurement();
                }
                mixed |= r.measurement() != measured;
                vis += 1;
            }
        }
        self.tallest = tallest;
        // the smallest height has the smallest exponent.
        self.min_exponent = if least < f32::INFINITY {
            #[allow(clippy::cast_possible_truncation)]
            // positive heights have a zero sign bit
            {
                (least.to_bits() >> 23) as u8
            }
        } else {
            u8::MAX
        };
        self.failed = tried & FAILED != 0;
        self.measured = if mixed { (0, 0) } else { measured };
        (self.sum0, self.vis0, self.mind, self.held) = (sum, vis, mind, held);
    }

    #[allow(clippy::cast_possible_truncation)] // a chunk holds at most MAX rows
    fn leaf(&self) -> Node {
        let hidden = self.tag > 0;
        Node {
            sum: if hidden { 0.0 } else { self.sum0 },
            tallest: if hidden { 0.0 } else { self.tallest },
            min_exponent: if hidden { u8::MAX } else { self.min_exponent },
            failed: !hidden && self.failed,
            vis: if hidden { 0 } else { self.vis0 },
            cnt: self.core.len() as u32,
            mind: self.mind,
            measured: if self.retry { (0, 0) } else { self.measured },
        }
    }

    /// Moves the tag into the rows, so rows can be edited or moved.
    fn push_down(&mut self) {
        if self.tag > 0 || self.retry {
            for r in &mut self.core {
                r.cover += self.tag;
            }
            self.tag = 0;
            self.refresh();
        }
    }

    fn visible(&self, at: usize) -> bool {
        self.tag == 0 && self.core[at].cover == 0
    }
}

/// public navigation includes zero-height rows. layout walks positive
/// spans and the scheduler separately seeks estimates that still need
/// measurement. both walks use the same chunk and subtree predicates.
#[derive(Clone, Copy)]
enum Walk {
    Visible,
    Positive,
    Reaches { start: f32, y: f32 },
    Failed,
    Unmeasured((u32, u32)),
}

impl Walk {
    fn accepts(self, row: &Core, retry: bool) -> bool {
        row.cover == 0
            && match self {
                Self::Visible => true,
                Self::Positive => row.h > 0.0,
                Self::Reaches { start, y } => start + row.h > y,
                Self::Failed => row.failed(),
                Self::Unmeasured(key) => row.measurement() != key || (retry && row.failed()),
            }
    }

    fn contains(self, node: &Node) -> bool {
        match self {
            Self::Visible => node.vis > 0,
            Self::Positive => node.sum > 0.0,
            Self::Reaches { start, y } => start + node.tallest > y,
            Self::Failed => node.failed,
            Self::Unmeasured(key) => node.vis > 0 && node.measured != key,
        }
    }
}

/// A new row for [`HeightIndex::splice`].
pub struct NewRow<T> {
    pub id: u64,
    pub height: f32,
    pub depth: u8,
    pub data: T,
}

/// A row that left the index.
pub struct Removed<T> {
    pub id: u64,
    pub height: f32,
    pub depth: u8,
    pub data: T,
}

/// A position in the index, valid until the index changes shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    index: usize,
    chunk: usize,
    at: usize,
    /// Rows before this chunk.
    start: usize,
}

impl Cursor {
    /// The row's index in the list.
    pub fn index(&self) -> usize {
        self.index
    }

    /// The index chunk the row is in.
    pub fn chunk(&self) -> usize {
        self.chunk
    }

    /// The rows before that chunk.
    pub fn chunk_start(&self) -> usize {
        self.start
    }
}

/// A read-only view of one row.
pub struct RowRef<'a, T> {
    pub id: u64,
    pub height: f32,
    pub depth: u8,
    pub hidden: bool,
    pub data: &'a T,
}

/// See the module documentation.
pub struct HeightIndex<T> {
    chunks: Vec<Chunk<T>>,
    tree: Tree,
    ids: FxHashMap<u64, u32>,
    uid_pos: Vec<u32>,
    free_uids: Vec<u32>,
    len: usize,
    scratch_core: Vec<Core>,
    scratch_data: Vec<T>,
}

impl<T> Default for HeightIndex<T> {
    fn default() -> Self {
        Self {
            chunks: Vec::new(),
            tree: Tree::default(),
            ids: FxHashMap::default(),
            uid_pos: Vec::new(),
            free_uids: Vec::new(),
            len: 0,
            scratch_core: Vec::new(),
            scratch_data: Vec::new(),
        }
    }
}

impl<T> HeightIndex<T> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The height of every visible row.
    pub fn total(&self) -> f64 {
        self.tree.root().sum
    }

    /// The number of visible rows.
    pub fn visible_len(&self) -> usize {
        self.tree.root().vis as usize
    }

    /// Tree nodes visited by queries since the last reset.
    #[cfg(feature = "probe")]
    pub fn steps(&self) -> u64 {
        self.tree.steps()
    }

    #[cfg(feature = "probe")]
    pub fn reset_steps(&self) {
        self.tree.reset_steps();
    }

    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    // ---- positions ----

    /// A cursor at row `index`, which must be below `len`.
    pub fn cursor(&self, index: usize) -> Cursor {
        debug_assert!(index < self.len);
        let (chunk, start) = self.tree.leaf_at_count(index);
        Cursor {
            index,
            chunk,
            at: index - start,
            start,
        }
    }

    /// Reuses a cursor from the same index shape for nearby forward
    /// lookups. A sparse jump or backwards lookup takes the ordinary tree
    /// path, after at most seven chunk lengths.
    #[inline]
    pub(super) fn cursor_near(&self, index: usize, hint: Option<Cursor>) -> Cursor {
        debug_assert!(index < self.len);
        if let Some(hint) = hint.filter(|hint| index >= hint.index && index - hint.index <= 7 * MAX)
        {
            let mut start = hint.start;
            for (chunk, rows) in self.chunks.iter().enumerate().skip(hint.chunk).take(7) {
                let end = start + rows.core.len();
                if index < end {
                    return Cursor {
                        index,
                        chunk,
                        at: index - start,
                        start,
                    };
                }
                start = end;
            }
        }
        self.cursor(index)
    }

    /// The top of the row at `cursor`: the height of the visible rows
    /// before it.
    pub fn top_of(&self, cursor: &Cursor) -> f64 {
        let mut top = self.within(cursor);
        self.tree.visit_prefix(cursor.chunk, |h| top += h);
        top
    }

    fn within(&self, cursor: &Cursor) -> f64 {
        let chunk = &self.chunks[cursor.chunk];
        if chunk.tag > 0 {
            0.0
        } else {
            chunk.core[..cursor.at]
                .iter()
                .filter(|r| r.cover == 0)
                .map(|r| f64::from(r.h))
                .sum()
        }
    }

    pub(super) fn top_parts(&self, cursor: &Cursor) -> (f64, f64) {
        (self.tree.prefix(cursor.chunk).0, self.within(cursor))
    }

    /// an f64 has 29 more significant bits than an f32. if even the
    /// smallest positive height fits exactly at the total height, all
    /// partial sums are exact in either direction.
    pub(super) fn exact_heights(&self) -> bool {
        let root = self.tree.root();
        let unit = f32::from_bits(u32::from(root.min_exponent) << 23);
        root.sum <= f64::from(unit) * f64::from(1_u32 << 29)
    }

    pub(super) fn row_tops(&self) -> impl FnMut(&Cursor, f64, f64) -> f64 {
        let exact = self.exact_heights();
        // at a wider range of heights reuse the left siblings instead.
        let (mut chunk, mut len) = (usize::MAX, 0);
        let mut path = [0.0; usize::BITS as usize];
        move |cursor, prefix, within| {
            // each set bit is one left sibling on the path.
            if exact || cursor.chunk.count_ones() <= 1 {
                return prefix + within;
            }
            if chunk != cursor.chunk {
                chunk = cursor.chunk;
                len = 0;
                self.tree.visit_prefix(chunk, |h| {
                    path[len] = h;
                    len += 1;
                });
            }
            path[..len].iter().fold(within, |sum, h| sum + h)
        }
    }

    /// The top of row `index`; `len` gives the total.
    pub fn top(&self, index: usize) -> f64 {
        if index >= self.len {
            return self.total();
        }
        self.top_of(&self.cursor(index))
    }

    /// The visible row whose span contains `y`, skipping zero-height rows.
    /// Negative and NaN offsets mean zero. At or beyond the end, returns
    /// the last visible row, if any.
    pub fn row_at(&self, y: f64) -> Option<usize> {
        self.cursor_at(y).map(|cursor| cursor.index())
    }

    /// The offset lookup with the leaf and row it already found.
    pub(super) fn cursor_at(&self, y: f64) -> Option<Cursor> {
        let root = self.tree.root();
        if root.vis == 0 {
            return None;
        }
        let y = y.max(0.0);
        let (chunk, at) = if y >= root.sum {
            let leaf = self.tree.last_leaf(self.chunks.len() - 1, |n| n.vis > 0)?;
            let chunk = &self.chunks[leaf];
            let at = (0..chunk.core.len()).rev().find(|&k| chunk.visible(k))?;
            (leaf, at)
        } else {
            let (leaf, mut rest) = self.tree.leaf_at_offset(y);
            let chunk = &self.chunks[leaf];
            let mut last = None;
            for (k, r) in chunk.core.iter().enumerate() {
                if !chunk.visible(k) || r.h <= 0.0 {
                    continue;
                }
                // subtracting the prefix can round to the end of the
                // last positive row. trailing zeroes contain no offset.
                last = Some(k);
                if rest < f64::from(r.h) {
                    break;
                }
                rest -= f64::from(r.h);
            }
            (leaf, last?)
        };
        let start = self.tree.prefix(chunk).1;
        Some(Cursor {
            index: start + at,
            chunk,
            at,
            start,
        })
    }

    /// last positive row starting at or before a projected boundary.
    /// use the same prefix and local sum as `top_of` for the returned top.
    pub(super) fn last_start(&self, includes: impl Fn(f64) -> bool) -> Option<(Cursor, f64)> {
        let (chunk, prefix, start) = self.tree.last_start(&includes)?;
        let mut row_top = self.row_tops();
        let mut before = 0.0;
        let mut last = None;
        for (at, row) in self.chunks[chunk].core.iter().enumerate() {
            if Walk::Positive.accepts(row, false) {
                let cursor = Cursor {
                    index: start + at,
                    chunk,
                    at,
                    start,
                };
                let top = row_top(&cursor, prefix, before);
                if !includes(top) {
                    break;
                }
                last = Some((cursor, top));
                before += f64::from(row.h);
            }
        }
        last
    }

    /// The index of the row with `id`.
    pub fn find(&self, id: u64) -> Option<usize> {
        self.find_cursor(id).map(|cursor| cursor.index())
    }

    /// The position of a row with `id`, keeping the chunk already found.
    pub(super) fn find_cursor(&self, id: u64) -> Option<Cursor> {
        let chunk = *self.uid_pos.get(*self.ids.get(&id)? as usize)? as usize;
        let at = self.chunks[chunk].core.iter().position(|r| r.id == id)?;
        let start = self.tree.prefix(chunk).1;
        Some(Cursor {
            index: start + at,
            chunk,
            at,
            start,
        })
    }

    /// Points the ids of the rows in `range` at their chunks again. A
    /// splice that removes a row forgets its id, even while a row that a
    /// splice before it inserted holds the same id (a row that moves up
    /// is inserted at its new place before its old place goes): after a
    /// series of splices, the rows they inserted claim their ids back.
    /// O(rows in `range`).
    pub fn claim_ids(&mut self, range: Range<usize>) {
        let range = range.start..range.end.min(self.len);
        if range.is_empty() {
            return;
        }
        let mut cursor = self.cursor(range.start);
        for _ in range {
            let chunk = &self.chunks[cursor.chunk];
            self.ids.insert(chunk.core[cursor.at].id, chunk.uid);
            self.step(&mut cursor);
        }
    }

    /// The row at `cursor`.
    pub fn row(&self, cursor: &Cursor) -> RowRef<'_, T> {
        let chunk = &self.chunks[cursor.chunk];
        let core = &chunk.core[cursor.at];
        RowRef {
            id: core.id,
            height: core.h,
            depth: core.depth,
            hidden: !chunk.visible(cursor.at),
            data: &chunk.data[cursor.at],
        }
    }

    /// Whether the height came from a prepare at this width and scale.
    pub(super) fn is_measured(&self, cursor: &Cursor, key: (u32, u32)) -> bool {
        self.chunks[cursor.chunk].core[cursor.at].measured == key
    }

    /// The row at `index`.
    pub fn get(&self, index: usize) -> Option<RowRef<'_, T>> {
        (index < self.len).then(|| self.row(&self.cursor(index)))
    }

    /// The next row, hidden or not.
    pub fn step(&self, cursor: &mut Cursor) -> bool {
        let chunk = &self.chunks[cursor.chunk];
        if cursor.at + 1 < chunk.core.len() {
            cursor.at += 1;
        } else if cursor.chunk + 1 < self.chunks.len() {
            cursor.start += chunk.core.len();
            cursor.chunk += 1;
            cursor.at = 0;
        } else {
            return false;
        }
        cursor.index += 1;
        true
    }

    /// The previous row, hidden or not.
    pub fn step_back(&self, cursor: &mut Cursor) -> bool {
        if cursor.at > 0 {
            cursor.at -= 1;
        } else if cursor.chunk > 0 {
            cursor.chunk -= 1;
            let len = self.chunks[cursor.chunk].core.len();
            cursor.start -= len;
            cursor.at = len - 1;
        } else {
            return false;
        }
        cursor.index -= 1;
        true
    }

    /// walk a run of positive, unfolded rows up to `to` or until the
    /// leading edge reaches the cutoff. start at the top of `at` going
    /// up or the bottom going down. only substitute a whole chunk when
    /// its sum gives the same f64 as stepping through every row.
    pub(super) fn walk_dense(&self, at: &mut Cursor, to: usize, edge: &mut f64, cutoff: f64) {
        debug_assert!(to < self.len);
        let exact = self.exact_heights();
        if to < at.index {
            while at.index > to && *edge > cutoff {
                self.step_back(at);
                let chunk = &self.chunks[at.chunk];
                let start = at.start.max(to) - at.start;
                let rows = &chunk.core[start..=at.at];
                if exact && rows.len() == chunk.core.len() && *edge - chunk.sum0 >= cutoff {
                    *edge -= chunk.sum0;
                    at.at = 0;
                } else {
                    for (i, row) in rows.iter().enumerate().rev() {
                        at.at = start + i;
                        *edge -= f64::from(row.h);
                        if *edge <= cutoff {
                            break;
                        }
                    }
                }
                at.index = at.start + at.at;
            }
        } else {
            while at.index < to && *edge < cutoff {
                self.step(at);
                let chunk = &self.chunks[at.chunk];
                let end = (to - at.start).min(chunk.core.len() - 1);
                let rows = &chunk.core[at.at..=end];
                if exact && rows.len() == chunk.core.len() && *edge + chunk.sum0 <= cutoff {
                    *edge += chunk.sum0;
                    at.at = end;
                } else {
                    let start = at.at;
                    for (i, row) in rows.iter().enumerate() {
                        at.at = start + i;
                        *edge += f64::from(row.h);
                        if *edge >= cutoff {
                            break;
                        }
                    }
                }
                at.index = at.start + at.at;
            }
        }
    }

    /// The next visible row. Hidden rows between are skipped whole chunks
    /// at a time, so a folded region of any size costs O(log m + MAX).
    pub fn skip(&self, cursor: &mut Cursor) -> bool {
        self.next(cursor, Walk::Visible)
    }

    pub(super) fn next_positive(&self, cursor: &mut Cursor) -> bool {
        self.next(cursor, Walk::Positive)
    }

    /// match `top_of` even when adding tiny heights to a large prefix
    /// would round them away. a chunk skip already computed the new prefix.
    pub(super) fn next_positive_top(
        &self,
        cursor: &mut Cursor,
        prefix: &mut f64,
        within: &mut f64,
    ) -> bool {
        *within += f64::from(self.row(cursor).height);
        self.next_with_prefix(cursor, Walk::Positive, |base| {
            *prefix = base;
            *within = 0.0;
        })
    }

    /// seek the first unmeasured, unfolded row at or after `from`.
    /// a settled run costs one leaf search even if none of it has height.
    pub(super) fn unmeasured(&self, from: usize, key: (u32, u32)) -> Option<Cursor> {
        if from >= self.len {
            return None;
        }
        let mut cursor = self.cursor(from);
        let chunk = &self.chunks[cursor.chunk];
        let walk = Walk::Unmeasured(key);
        (chunk.tag == 0 && walk.accepts(&chunk.core[cursor.at], chunk.retry)
            || self.next(&mut cursor, walk))
        .then_some(cursor)
    }

    pub(super) fn next_unmeasured(&self, cursor: &mut Cursor, key: (u32, u32)) -> bool {
        self.next(cursor, Walk::Unmeasured(key))
    }

    pub(super) fn has_failed_measurements(&self) -> bool {
        self.tree.root().failed
    }

    /// a failed measurement can outlive its turn in the bounded job map.
    /// leaving the window or folding a chunk expires the attempt.
    pub(super) fn failed_in(
        &self,
        at: &Cursor,
        active: &Range<usize>,
        (width, scale): (u32, u32),
    ) -> bool {
        if !active.contains(&at.index) {
            return false;
        }
        let chunk = &self.chunks[at.chunk];
        !chunk.retry && chunk.core[at.at].measured == (width | FAILED, scale)
    }

    /// expand the overlap across newly eligible rows, skipping subtrees
    /// without failures. only expire old attempts. a row can have just
    /// failed inline or moved here from the bounded overscan walk.
    pub(super) fn enter_measurements(
        &mut self,
        active: &mut Range<usize>,
        span: &Range<usize>,
        mut budget: usize,
        current: impl Fn(RowRef<'_, T>) -> bool,
    ) -> bool {
        if !self.has_failed_measurements() || span.is_empty() {
            *active = span.clone();
            return false;
        }
        active.start = active.start.clamp(span.start, span.end);
        active.end = active.end.clamp(span.start, span.end);
        while *active != *span {
            let before = active.start > span.start;
            let edge = if before { active.start - 1 } else { active.end };
            let mut at = self.cursor(edge);
            let chunk = &self.chunks[at.chunk];
            let found = chunk.visible(at.at) && chunk.core[at.at].failed()
                || if before {
                    self.previous(&mut at, Walk::Failed)
                } else {
                    self.next(&mut at, Walk::Failed)
                };
            if !found || !span.contains(&at.index) {
                if before {
                    active.start = span.start;
                } else {
                    active.end = span.end;
                }
                continue;
            }
            if !current(self.row(&at)) {
                if budget == 0 {
                    return true;
                }
                budget -= 1;
                self.edit(&at, None, None);
            }
            if before {
                active.start = at.index;
            } else {
                active.end = at.index + 1;
            }
        }
        false
    }

    #[inline]
    fn next(&self, cursor: &mut Cursor, walk: Walk) -> bool {
        self.next_with_prefix(cursor, walk, |_| {})
    }

    // a frame walks every row in view and past it, and the adjacent row
    // is nearly always the one it wants: ask that before the search.
    // specialize the adjacent check for each walk, keeping the search
    // out of line in next_apart.
    #[inline(always)]
    #[allow(clippy::inline_always)] // 4% fewer instructions in surface.warm_budget on M4
    fn next_with_prefix(&self, cursor: &mut Cursor, walk: Walk, enter: impl FnOnce(f64)) -> bool {
        let chunk = &self.chunks[cursor.chunk];
        if chunk.tag == 0
            && let Some(row) = chunk.core.get(cursor.at + 1)
            && walk.accepts(row, chunk.retry)
        {
            cursor.index += 1;
            cursor.at += 1;
            return true;
        }
        self.next_apart(cursor, walk, enter)
    }

    #[inline(never)]
    fn next_apart(&self, cursor: &mut Cursor, walk: Walk, enter: impl FnOnce(f64)) -> bool {
        let chunk = &self.chunks[cursor.chunk];
        if chunk.tag == 0
            && let Some(k) = (cursor.at + 1..chunk.core.len())
                .find(|&k| walk.accepts(&chunk.core[k], chunk.retry))
        {
            cursor.index += k - cursor.at;
            cursor.at = k;
            return true;
        }
        let Some(next) = self.tree.first_leaf(cursor.chunk + 1, |n| walk.contains(n)) else {
            return false;
        };
        let (prefix, start) = self.tree.prefix(next);
        enter(prefix);
        let target = &self.chunks[next];
        let k = target
            .core
            .iter()
            .position(|r| walk.accepts(r, target.retry))
            .expect("matching leaf");
        *cursor = Cursor {
            index: start + k,
            chunk: next,
            at: k,
            start,
        };
        true
    }

    /// The previous visible row.
    pub fn skip_back(&self, cursor: &mut Cursor) -> bool {
        self.previous(cursor, Walk::Visible)
    }

    pub(super) fn previous_positive(&self, cursor: &mut Cursor) -> bool {
        self.previous(cursor, Walk::Positive)
    }

    /// skip rows that cannot cover `y` even at the latest possible start.
    pub(super) fn previous_reaching(&self, cursor: &mut Cursor, start: f32, y: f32) -> bool {
        self.previous(cursor, Walk::Reaches { start, y })
    }

    #[inline]
    fn previous(&self, cursor: &mut Cursor, walk: Walk) -> bool {
        let chunk = &self.chunks[cursor.chunk];
        if chunk.tag == 0
            && let Some(at) = cursor.at.checked_sub(1)
            && walk.accepts(&chunk.core[at], chunk.retry)
        {
            cursor.index -= 1;
            cursor.at = at;
            return true;
        }
        self.previous_apart(cursor, walk)
    }

    #[inline(never)]
    fn previous_apart(&self, cursor: &mut Cursor, walk: Walk) -> bool {
        let chunk = &self.chunks[cursor.chunk];
        if chunk.tag == 0
            && let Some(k) = (0..cursor.at)
                .rev()
                .find(|&k| walk.accepts(&chunk.core[k], chunk.retry))
        {
            cursor.index -= cursor.at - k;
            cursor.at = k;
            return true;
        }
        let Some(prev) = cursor
            .chunk
            .checked_sub(1)
            .and_then(|c| self.tree.last_leaf(c, |n| walk.contains(n)))
        else {
            return false;
        };
        let start = self.tree.prefix(prev).1;
        let target = &self.chunks[prev];
        let k = target
            .core
            .iter()
            .rposition(|r| walk.accepts(r, target.retry))
            .expect("matching leaf");
        *cursor = Cursor {
            index: start + k,
            chunk: prev,
            at: k,
            start,
        };
        true
    }

    /// The nearest row before `index` that is shallower than it: its
    /// parent in the nesting.
    pub fn parent(&self, index: usize) -> Option<usize> {
        let cursor = self.cursor(index);
        let depth = self.chunks[cursor.chunk].core[cursor.at].depth;
        if depth == 0 {
            return None;
        }
        let chunk = &self.chunks[cursor.chunk];
        if let Some(k) = (0..cursor.at).rev().find(|&k| chunk.core[k].depth < depth) {
            return Some(cursor.start + k);
        }
        let leaf = self
            .tree
            .last_leaf(cursor.chunk.checked_sub(1)?, |n| n.mind < depth)?;
        let target = &self.chunks[leaf];
        let k = (0..target.core.len())
            .rev()
            .find(|&k| target.core[k].depth < depth)?;
        Some(self.tree.prefix(leaf).1 + k)
    }

    /// The row shown directly above `index`: the row before it, unless
    /// that one sits in a closed fold that ends at `index`, and then the
    /// outermost such fold's row, which is what shows of the fold.
    /// This does not depend on the folds that hide `index` itself, so a
    /// row keeps its answer while an outer fold opens and closes. Gives
    /// `None` for the first row and past the end. The cost is that of a
    /// few queries for a row that follows a row at least as deep, and one
    /// more per level between the two when a closed fold ends here.
    pub fn above(&self, index: usize) -> Option<usize> {
        (index < self.len).then(|| self.above_of(&self.cursor(index)))?
    }

    /// [`above`](Self::above) for the row at `cursor`, which spares the
    /// descent to find it: a row that follows a row at least as deep reads
    /// two neighbors and no more.
    pub fn above_of(&self, cursor: &Cursor) -> Option<usize> {
        let prev = cursor.index().checked_sub(1)?;
        let (depth, cover) = (self.row(cursor).depth, self.cover_of(cursor));
        let mut before = *cursor;
        self.step_back(&mut before);
        let mut shown = prev;
        // a fold that ends here hides the row before and does not hide
        // this one: it adds to the row before's count and not to this
        // row's, and only a row at least as deep can be where one ends
        if self.row(&before).depth >= depth && self.cover_of(&before) > cover {
            let mut at = prev;
            while let Some(parent) = self.parent(at) {
                if self.get(parent)?.depth < depth {
                    break;
                }
                // the parent has a row after it, `at` or one before it, and
                // that row is hidden by the parent's own fold, if it has one
                if self.cover(parent + 1) > self.cover(parent) {
                    shown = parent;
                }
                at = parent;
            }
        }
        Some(shown)
    }

    /// The effective cover count of the row at `cursor`, in constant time.
    pub(super) fn cover_of(&self, cursor: &Cursor) -> u16 {
        let chunk = &self.chunks[cursor.chunk];
        chunk.tag + chunk.core[cursor.at].cover
    }

    /// The first row after `index` whose depth is at most `depth`: where a
    /// row's subtree ends. Gives `len` when none follows.
    pub fn next_shallow(&self, index: usize, depth: u8) -> usize {
        if index + 1 >= self.len {
            return self.len;
        }
        let cursor = self.cursor(index);
        let chunk = &self.chunks[cursor.chunk];
        if let Some(k) = (cursor.at + 1..chunk.core.len()).find(|&k| chunk.core[k].depth <= depth) {
            return cursor.start + k;
        }
        let Some(leaf) = self.tree.first_leaf(cursor.chunk + 1, |n| n.mind <= depth) else {
            return self.len;
        };
        let target = &self.chunks[leaf];
        let k = target
            .core
            .iter()
            .position(|r| r.depth <= depth)
            .unwrap_or(0);
        self.tree.prefix(leaf).1 + k
    }

    // ---- edits ----

    /// Sets the height and the held flag of the row at `cursor` (when
    /// given) and returns its payload.
    pub fn edit(&mut self, cursor: &Cursor, height: Option<f32>, held: Option<bool>) -> &mut T {
        self.edit_measured(cursor, height, held, (0, 0))
    }

    pub(super) fn mark_failed(&mut self, at: &Cursor, (width, scale): (u32, u32)) {
        assert!(f32::from_bits(width) > 0.0);
        // a result that arrived under a fold has already left the window.
        if self.cover_of(at) == 0 {
            self.edit_measured(at, None, None, (width | FAILED, scale));
        }
    }

    /// plain edits (including revision changes) invalidate the measurement.
    /// a measured zero keeps its key even after its empty chunk is freed.
    pub(super) fn edit_measured(
        &mut self,
        cursor: &Cursor,
        height: Option<f32>,
        held: Option<bool>,
        measured: (u32, u32),
    ) -> &mut T {
        let chunk = &mut self.chunks[cursor.chunk];
        let retry = chunk.retry;
        chunk.expire_failures();
        let core = &mut chunk.core[cursor.at];
        let changed = retry
            || height.is_some_and(|h| h.to_bits() != core.h.to_bits())
            || held.is_some_and(|h| h != core.held)
            || core.measured != measured;
        core.measured = measured;
        if let Some(h) = height {
            core.h = h;
        }
        if let Some(h) = held {
            core.held = h;
        }
        if changed {
            chunk.refresh();
            self.tree.set_leaf(cursor.chunk, chunk.leaf());
        }
        &mut self.chunks[cursor.chunk].data[cursor.at]
    }

    /// Adds `delta` to the cover count of every row in `range`: a fold
    /// hides its rows with +1, unfolding gives -1. A count never goes
    /// below zero.
    pub fn add_cover(&mut self, range: Range<usize>, delta: i8) {
        if range.is_empty() {
            return;
        }
        let first = self.cursor(range.start);
        let last = self.cursor(range.end - 1);
        for c in first.chunk..=last.chunk {
            let chunk = &mut self.chunks[c];
            let lo = if c == first.chunk { first.at } else { 0 };
            let hi = if c == last.chunk {
                last.at + 1
            } else {
                chunk.core.len()
            };
            if lo == 0 && hi == chunk.core.len() && (delta > 0 || chunk.tag > 0) {
                chunk.retry |= delta > 0 && chunk.failed;
                chunk.tag = chunk.tag.saturating_add_signed(i16::from(delta));
            } else {
                // rows covered only by the tag need their own count to lose it
                chunk.push_down();
                for r in &mut chunk.core[lo..hi] {
                    r.cover = r.cover.saturating_add_signed(i16::from(delta));
                    if r.cover > 0 {
                        r.retry();
                    }
                }
                chunk.refresh();
            }
        }
        let chunks = &self.chunks;
        self.tree
            .set_leaves(first.chunk, last.chunk, |c| chunks[c].leaf());
    }

    /// Sets the cover count of every row in `range` to what `cover` says,
    /// called in index order with the row's index, id, depth and the
    /// count it had.
    pub fn rewrite_covers(
        &mut self,
        range: Range<usize>,
        mut cover: impl FnMut(usize, u64, u8, u16) -> u16,
    ) {
        if range.is_empty() {
            return;
        }
        let first = self.cursor(range.start);
        let last = self.cursor(range.end - 1);
        let mut start = first.start;
        for c in first.chunk..=last.chunk {
            let chunk = &mut self.chunks[c];
            chunk.push_down();
            let lo = if c == first.chunk { first.at } else { 0 };
            let hi = if c == last.chunk {
                last.at + 1
            } else {
                chunk.core.len()
            };
            for (k, r) in chunk.core.iter_mut().enumerate().take(hi).skip(lo) {
                r.cover = cover(start + k, r.id, r.depth, r.cover);
                if r.cover > 0 {
                    r.retry();
                }
            }
            start += chunk.core.len();
            chunk.refresh();
        }
        let chunks = &self.chunks;
        self.tree
            .set_leaves(first.chunk, last.chunk, |c| chunks[c].leaf());
    }

    /// The effective cover count of row `index`.
    pub fn cover(&self, index: usize) -> u16 {
        let cursor = self.cursor(index);
        let chunk = &self.chunks[cursor.chunk];
        chunk.tag + chunk.core[cursor.at].cover
    }

    // ---- held rows, for sweeping retained work ----

    /// The rows before chunk `c`.
    pub fn chunk_start(&self, c: usize) -> usize {
        self.tree.prefix(c).1
    }

    pub fn chunk_len(&self, c: usize) -> usize {
        self.chunks[c].core.len()
    }

    /// How many rows of chunk `c` are marked held.
    pub fn chunk_held(&self, c: usize) -> u32 {
        self.chunks[c].held
    }

    /// Calls `release` with the index and payload of each held row in
    /// chunk `c`; the row stays held when it returns false.
    pub fn release_held(
        &mut self,
        c: usize,
        start: usize,
        mut release: impl FnMut(usize, &mut T) -> bool,
    ) {
        let chunk = &mut self.chunks[c];
        for (k, (core, data)) in chunk.core.iter_mut().zip(&mut chunk.data).enumerate() {
            if core.held && release(start + k, data) {
                core.held = false;
                core.measured = (0, 0);
            }
        }
        chunk.refresh();
        self.tree.set_leaf(c, chunk.leaf());
    }
}

mod splice;

#[cfg(test)]
mod tests;
