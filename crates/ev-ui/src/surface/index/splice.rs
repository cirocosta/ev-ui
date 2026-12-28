//! Structural edits of the height index: splicing rows in and out, and
//! splitting and merging chunks to keep them between `MIN` and `MAX` rows.

use std::ops::Range;

use super::{Chunk, Core, Cursor, HeightIndex, MAX, MIN, NewRow, Removed, TARGET};

impl<T> HeightIndex<T> {
    /// Replaces rows `range` with `new`, appending the removed rows to
    /// `removed`. New rows start with a cover count of zero; the caller
    /// sets the counts of the rows around the change.
    pub fn splice(
        &mut self,
        range: Range<usize>,
        new: impl IntoIterator<Item = NewRow<T>>,
        removed: &mut Vec<Removed<T>>,
    ) {
        debug_assert!(range.start <= range.end && range.end <= self.len);
        self.scratch_core.clear();
        self.scratch_data.clear();
        for row in new {
            self.scratch_core.push(Core {
                id: row.id,
                h: row.height,
                cover: 0,
                depth: row.depth,
                held: false,
                measured: (0, 0),
            });
            self.scratch_data.push(row.data);
        }
        let added = self.scratch_core.len();
        if range.len() == self.len {
            // forget every row at once, not one by one below
            self.ids.clear();
        }
        self.ids.reserve(added);
        if self.chunks.is_empty() {
            if added > 0 {
                let core = std::mem::take(&mut self.scratch_core);
                let data = std::mem::take(&mut self.scratch_data);
                self.chunks = self.pieces(core, data);
                self.len = added;
                self.rebuild();
            }
            return;
        }
        let end_is_last = range.end == self.len;
        let (first, last) = if range.start == self.len {
            let c = self.chunks.len() - 1;
            let at = self.chunks[c].core.len();
            let start = self.len - at;
            (
                Cursor {
                    index: self.len,
                    chunk: c,
                    at,
                    start,
                },
                (c, at),
            )
        } else {
            let first = self.cursor(range.start);
            let last = if range.is_empty() {
                (first.chunk, first.at)
            } else if end_is_last {
                let c = self.chunks.len() - 1;
                (c, self.chunks[c].core.len())
            } else {
                let l = self.cursor(range.end - 1);
                (l.chunk, l.at + 1)
            };
            (first, last)
        };
        self.len = self.len - range.len() + added;
        if first.chunk == last.0 {
            self.splice_within(first.chunk, first.at..last.1, added, removed);
        } else {
            self.splice_across(first.chunk, first.at, last, added, removed);
        }
    }

    fn make_chunk(&mut self, core: Vec<Core>, data: Vec<T>) -> Chunk<T> {
        let uid = self.free_uids.pop().unwrap_or_else(|| {
            self.uid_pos.push(0);
            u32::try_from(self.uid_pos.len() - 1).unwrap_or(u32::MAX)
        });
        for r in &core {
            self.ids.insert(r.id, uid);
        }
        let mut chunk = Chunk {
            core,
            data,
            tag: 0,
            sum0: 0.0,
            tallest: 0.0,
            min_exponent: u8::MAX,
            failed: false,
            retry: false,
            vis0: 0,
            mind: u8::MAX,
            held: 0,
            measured: (0, 0),
            uid,
        };
        chunk.refresh();
        chunk
    }

    fn take_out(&mut self, core: Core, data: T, removed: &mut Vec<Removed<T>>) {
        self.ids.remove(&core.id);
        removed.push(Removed {
            id: core.id,
            height: core.h,
            depth: core.depth,
            data,
        });
    }

    fn splice_within(
        &mut self,
        c: usize,
        rows: Range<usize>,
        added: usize,
        removed: &mut Vec<Removed<T>>,
    ) {
        let chunk = &mut self.chunks[c];
        chunk.push_down();
        let uid = chunk.uid;
        let at = rows.start;
        let gone_core: Vec<Core>;
        let gone_data: Vec<T>;
        {
            // the iterators insert the new rows when they drop
            let cores = chunk.core.splice(rows.clone(), self.scratch_core.drain(..));
            gone_core = cores.collect();
            let datas = chunk.data.splice(rows, self.scratch_data.drain(..));
            gone_data = datas.collect();
        }
        for (core, data) in gone_core.into_iter().zip(gone_data) {
            self.take_out(core, data, removed);
        }
        let len = self.chunks[c].core.len();
        if len > MAX {
            self.split(c);
            self.rebuild();
            return;
        }
        for r in &self.chunks[c].core[at..at + added] {
            self.ids.insert(r.id, uid);
        }
        self.chunks[c].refresh();
        if len == 0 {
            self.drop_chunk(c);
            self.rebuild();
        } else if len < MIN && self.chunks.len() > 1 && self.merge_small(c) {
            self.rebuild();
        } else {
            self.tree.set_leaf(c, self.chunks[c].leaf());
        }
    }

    fn splice_across(
        &mut self,
        c0: usize,
        at0: usize,
        last: (usize, usize),
        added: usize,
        removed: &mut Vec<Removed<T>>,
    ) {
        let (c1, end1) = last;
        for c in c0..=c1 {
            self.chunks[c].push_down();
        }
        // rows after the range in the last chunk survive
        let tail_core = self.chunks[c1].core.split_off(end1);
        let tail_data = self.chunks[c1].data.split_off(end1);
        let head_core = self.chunks[c0].core.split_off(at0);
        let head_data = self.chunks[c0].data.split_off(at0);
        for (core, data) in head_core.into_iter().zip(head_data) {
            self.take_out(core, data, removed);
        }
        for c in c0 + 1..=c1 {
            let (core, data) = {
                let chunk = &mut self.chunks[c];
                (
                    std::mem::take(&mut chunk.core),
                    std::mem::take(&mut chunk.data),
                )
            };
            for (core, data) in core.into_iter().zip(data) {
                self.take_out(core, data, removed);
            }
        }
        let chunk = &mut self.chunks[c0];
        chunk.core.append(&mut self.scratch_core);
        chunk.data.append(&mut self.scratch_data);
        debug_assert_eq!(added, chunk.core.len() - at0);
        // the surviving tail joins the first chunk when it fits
        if chunk.core.len() + tail_core.len() <= MAX {
            chunk.core.extend(tail_core);
            chunk.data.extend(tail_data);
        } else {
            let keep = &mut self.chunks[c1];
            keep.core = tail_core;
            keep.data = tail_data;
            keep.refresh();
        }
        // chunks between, and the last one when it was emptied or merged
        let keep_last = !self.chunks[c1].core.is_empty();
        let from = c0 + 1;
        let to = if keep_last { c1 } else { c1 + 1 };
        for c in from..to {
            self.free_uids.push(self.chunks[c].uid);
        }
        self.chunks.drain(from..to);
        let chunk = &mut self.chunks[c0];
        if chunk.core.len() > MAX {
            self.split(c0);
        } else if chunk.core.is_empty() {
            self.drop_chunk(c0);
        } else {
            // the rows before the range already point here
            for r in &chunk.core[at0..] {
                self.ids.insert(r.id, chunk.uid);
            }
            chunk.refresh();
        }
        self.rebuild();
    }

    fn drop_chunk(&mut self, c: usize) {
        let chunk = self.chunks.remove(c);
        self.free_uids.push(chunk.uid);
    }

    /// Splits chunk `c` into pieces of about TARGET rows. New rows get
    /// their id here, so that a large insert looks each one up once.
    fn split(&mut self, c: usize) {
        let chunk = &mut self.chunks[c];
        let core = std::mem::take(&mut chunk.core);
        let data = std::mem::take(&mut chunk.data);
        self.free_uids.push(chunk.uid);
        let pieces = self.pieces(core, data);
        self.chunks.splice(c..=c, pieces);
    }

    /// Every row moves once, so a huge first insert stays linear, and no
    /// piece keeps the room of the whole.
    fn pieces(&mut self, core: Vec<Core>, data: Vec<T>) -> Vec<Chunk<T>> {
        let len = core.len();
        if len <= MAX {
            return vec![self.make_chunk(core, data)];
        }
        let count = len.div_ceil(TARGET);
        let (mut core, mut data) = (core.into_iter(), data.into_iter());
        (0..count)
            .map(|piece| {
                let rows = len * (piece + 1) / count - len * piece / count;
                let core = core.by_ref().take(rows).collect();
                self.make_chunk(core, data.by_ref().take(rows).collect())
            })
            .collect()
    }

    /// Moves a small chunk into the smaller neighbor when both fit in one.
    fn merge_small(&mut self, c: usize) -> bool {
        let neighbor = match (
            c.checked_sub(1),
            (c + 1 < self.chunks.len()).then_some(c + 1),
        ) {
            (Some(p), Some(n)) => {
                if self.chunks[p].core.len() <= self.chunks[n].core.len() {
                    p
                } else {
                    n
                }
            }
            (Some(p), None) => p,
            (None, Some(n)) => n,
            (None, None) => return false,
        };
        if self.chunks[c].core.len() + self.chunks[neighbor].core.len() > MAX {
            return false;
        }
        let (a, b) = (c.min(neighbor), c.max(neighbor));
        self.chunks[a].push_down();
        self.chunks[b].push_down();
        let moved = self.chunks.remove(b);
        self.free_uids.push(moved.uid);
        let uid = self.chunks[a].uid;
        for r in &moved.core {
            self.ids.insert(r.id, uid);
        }
        let into = &mut self.chunks[a];
        into.core.extend(moved.core);
        into.data.extend(moved.data);
        into.refresh();
        true
    }

    fn rebuild(&mut self) {
        for (pos, chunk) in self.chunks.iter().enumerate() {
            self.uid_pos[chunk.uid as usize] = u32::try_from(pos).unwrap_or(u32::MAX);
        }
        self.tree.build(self.chunks.iter().map(Chunk::leaf));
    }
}
