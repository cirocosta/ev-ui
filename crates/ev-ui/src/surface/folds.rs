//! Folds. A folded row hides every following row that is deeper than it,
//! up to the next row at its depth or shallower; folds nest. The fold state
//! is a set of row ids kept by the surface, so it survives snapshots, and
//! it applies to rows that arrive later.
//!
//! The index keeps, per row, how many folds hide it (its cover count).
//! Toggling a fold adds or removes one cover over the fold's range, which
//! costs O(log m + chunk size + chunks covered): no work per hidden row and
//! none on chunks. A snapshot that inserts or removes rows rewrites the
//! covers of the changed rows, and of the rows after them while those are
//! deeper than the shallowest changed row, because only they can have
//! gained or lost an ancestor.

use std::ops::Range;

use super::state::Surface;
use super::{Anchor, Prepare, Row, RowList};

impl<L: RowList, P: Prepare<Row = L::Row>> Surface<L, P> {
    /// A fold the reader chose, as [`Surface::set_folded`], that keeps the
    /// row that folds where it is on screen when it is in view: it becomes
    /// the anchor, whatever the view was anchored to (the tail would let the
    /// content grow upward, away from the pointer). A restore or a reveal
    /// uses `set_folded` and leaves the anchor alone.
    pub fn toggle_folded(&mut self, id: u64, folded: bool) {
        // pinning a new anchor can round its offset and move the view.
        if self.is_folded(id) == folded {
            return;
        }
        if let Some(at) = self.index.find(id) {
            let top = self.index.top(at) - self.resolve_scroll();
            if self.index.get(at).is_some_and(|r| !r.hidden)
                && (0.0..f64::from(self.viewport.h)).contains(&top)
            {
                #[allow(clippy::cast_possible_truncation)] // within the view
                let offset = top as f32;
                self.anchor = Anchor::Row { id, offset };
            }
        }
        self.set_folded(id, folded);
    }

    /// Folds or unfolds a row. A fold hides the rows after it that are
    /// deeper. When the anchor row becomes hidden, the folded row takes
    /// over as the anchor.
    pub fn set_folded(&mut self, id: u64, folded: bool) {
        let changed = if folded {
            self.folded.insert(id)
        } else {
            self.folded.remove(&id)
        };
        if !changed {
            return;
        }
        let Some(at) = self.index.find(id) else {
            return;
        };
        self.external.index_changed();
        let scroll_before = self.resolve_scroll();
        let depth = self.index.get(at).map_or(0, |r| r.depth);
        let end = self.index.next_shallow(at, depth);
        self.index
            .add_cover(at + 1..end, if folded { 1 } else { -1 });
        // the row after the fold's rows is shown under the fold when it
        // is closed, and under the last of its rows when it is open
        self.refresh_row(end);
        self.hand_over_to_fold(scroll_before);
        self.touch();
    }

    /// The row shown directly above the row at `index`: see
    /// [`HeightIndex::above`](super::index::HeightIndex::above). The row
    /// before it, unless a closed fold that ends at `index` hides that
    /// row.
    pub fn shown_above(&self, index: usize) -> Option<usize> {
        self.index.above(index)
    }

    /// The row shown directly below the shown row at `index`: the next
    /// row, or the first after a closed fold's rows. A row a closed fold
    /// hides is skipped with the fold, never read one by one.
    pub fn shown_below(&self, index: usize) -> Option<usize> {
        let row = self.index.get(index)?;
        let next = if self.folded.contains(&row.id) {
            self.index.next_shallow(index, row.depth)
        } else {
            index + 1
        };
        (next < self.index.len()).then_some(next)
    }

    /// Whether a closed fold hides the row at `index`.
    pub fn is_hidden(&self, index: usize) -> bool {
        self.index.get(index).is_some_and(|row| row.hidden)
    }

    /// True when the row is folded, whether or not it is in the list.
    pub fn is_folded(&self, id: u64) -> bool {
        self.folded.contains(&id)
    }

    /// Fetches the row at `index` again with the row shown above it, and
    /// takes its revision, which says what the row reads of that row. The
    /// retained chunk stays until the row prepares again.
    pub(super) fn refresh_row(&mut self, index: usize) {
        let Some(rows) = self.rows.as_ref().filter(|_| L::READS_ABOVE) else {
            return;
        };
        if index >= self.index.len() {
            return;
        }
        let above = self.index.above(index);
        let Some(rev) = rows.get_at(index, above).map(|row| row.rev()) else {
            return;
        };
        self.set_revision(&self.index.cursor(index), rev);
    }

    /// Takes the revisions of the rows that read the row above, after a
    /// change put `region` (new indices) in the list. Rows fetch with the
    /// row before them as the row above while the index is changing; that
    /// is right except after a closed fold, so this takes the revision of
    /// the rows that follow the end of one, in the region and after it:
    /// the row at the region's end, and the row after each closed fold of
    /// the region that outlasts it. Where nothing is folded it only reads
    /// the rows' depth and cover, a row each.
    pub(super) fn refresh_above(&mut self, region: Range<usize>) {
        let len = self.index.len();
        let (start, end) = (region.start, region.end.min(len));
        if !L::READS_ABOVE || start >= len {
            return;
        }
        let mut prev = (start > 0).then(|| {
            let cursor = self.index.cursor(start - 1);
            (
                start - 1,
                self.index.row(&cursor).depth,
                self.index.cover_of(&cursor),
            )
        });
        let mut cursor = self.index.cursor(start);
        loop {
            let at = cursor.index();
            let depth = self.index.row(&cursor).depth;
            let cover = self.index.cover_of(&cursor);
            if let Some((before, before_depth, before_cover)) = prev {
                // a closed fold ends here: it hides the row before
                if at < end && before_depth >= depth && before_cover > cover {
                    self.refresh_row(at);
                }
                // this row is in the fold of the row before: the row that
                // ends the fold may be past the region
                if before >= start && depth > before_depth && cover > before_cover {
                    let after = self.index.next_shallow(before, before_depth);
                    if after > end {
                        self.refresh_row(after);
                    }
                }
            }
            prev = Some((at, depth, cover));
            if at >= end || !self.index.step(&mut cursor) {
                break;
            }
        }
        self.refresh_row(end);
    }

    /// Rewrites the covers of `inserted` rows at `start` and of the rows
    /// after them that the change can affect. `min_depth` is the shallowest
    /// row that came or went.
    /// Returns where the rewrite ended: the first row after the rows it
    /// rewrote, whose row above the change may have moved.
    pub(super) fn recompute_covers(
        &mut self,
        start: usize,
        inserted: usize,
        min_depth: u8,
    ) -> usize {
        let len = self.index.len();
        if len == 0 || start >= len {
            return len;
        }
        let mut end = start + inserted;
        if min_depth < u8::MAX && end < len {
            // rows after the change are affected while they are deeper than
            // the shallowest row that came or went
            let first_deep = self.index.get(end).is_some_and(|r| r.depth > min_depth);
            end = if first_deep {
                self.index.next_shallow(end, min_depth)
            } else {
                end
            };
        }
        // new rows start uncovered, which is right while nothing is folded
        let plain = self.folded.is_empty() && self.index.visible_len() == len;
        if end <= start || plain {
            return end.max(start);
        }
        // the open ancestors of the first row: its predecessor and that
        // row's parents, root first, with the covers their children inherit
        let mut open = std::mem::take(&mut self.open);
        open.clear();
        if start > 0 {
            let mut at = Some(start - 1);
            while let Some(i) = at {
                if let Some(row) = self.index.get(i) {
                    let own = u16::from(self.folded.contains(&row.id));
                    open.push((row.depth, self.index.cover(i) + own));
                }
                at = self.index.parent(i);
            }
            open.reverse();
        }
        let folded = &self.folded;
        // a row after the new rows follows a closed fold's end now, or did
        // before the change, when the row before it was hidden by a fold
        // that does not hide it: its row above may have moved. The
        // rewrite visits each of these rows anyway, so this finds them
        let first = start + inserted;
        let mut bounds = std::mem::take(&mut self.bounds);
        let live = L::READS_ABOVE;
        // the depth and the old and new covers of the row before
        let mut before = (0u8, 0u16, 0u16);
        self.index.rewrite_covers(start..end, |at, id, depth, was| {
            while open.last().is_some_and(|&(d, _)| d >= depth) {
                open.pop();
            }
            let cover = open.last().map_or(0, |&(_, c)| c);
            open.push((depth, cover + u16::from(folded.contains(&id))));
            if live && at > first && before.0 >= depth && (before.1 > was || before.2 > cover) {
                bounds.push(id);
            }
            before = (depth, was, cover);
            cover
        });
        self.bounds = bounds;
        self.open = open;
        end
    }
}
