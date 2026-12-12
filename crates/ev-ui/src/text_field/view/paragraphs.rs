//! A two-level prefix index by paragraph number, byte offset and height.
//! Shifting a suffix updates one base per block. Splitting a hard line
//! moves only the paragraphs of its block. Accumulate heights in f64 so
//! changing block boundaries does not change the rendered f32 coordinates.

use std::ops::{Deref, Range};

use super::{Para, same_width};

/// blocks split above twice this size and merge below half
const BLOCK: usize = 128;

#[derive(Default, Clone, Copy, PartialEq)]
struct Position {
    index: usize,
    byte: usize,
    top: f64,
}

#[derive(Default)]
struct Block {
    base: Position,
    paras: Vec<Entry>,
    mixed_widths: bool,
}

/// an unloaded hard line has an exact byte range and an estimated height.
/// it is distinct from a measured paragraph with no wrap width yet.
pub(super) struct Entry {
    offset: usize,
    y: f64,
    pub len: usize,
    height: f32,
    pub body: Option<Para>,
}

impl Entry {
    pub fn new(len: usize, line: f32, body: Option<Para>) -> Self {
        Self {
            offset: 0,
            y: 0.0,
            len,
            height: body.as_ref().map_or(line, |p| p.lines.size.h),
            body,
        }
    }

    fn ready(&self, width: Option<f32>) -> bool {
        self.body
            .as_ref()
            .is_some_and(|p| same_width(p.wrapped_to, width))
    }
}

/// absolute coordinates with either optional or measured geometry
pub(crate) struct Placed<T> {
    pub body: T,
    pub start: usize,
    pub len: usize,
    pub top: f32,
    pub height: f32,
}

impl Deref for Placed<&Para> {
    type Target = Para;

    fn deref(&self) -> &Para {
        self.body
    }
}

impl Block {
    #[allow(clippy::cast_possible_truncation)] // the drawing API uses f32
    fn place<'a>(&self, para: &'a Entry) -> Placed<Option<&'a Para>> {
        Placed {
            body: para.body.as_ref(),
            start: self.base.byte + para.offset,
            len: para.len,
            top: (self.base.top + para.y) as f32,
            height: para.height,
        }
    }

    fn refresh_widths(&mut self) {
        let width = self.paras[0].body.as_ref().and_then(|p| p.wrapped_to);
        self.mixed_widths = self.paras.iter().any(|p| !p.ready(width));
    }

    fn end(&self) -> Position {
        let last = self.paras.last().expect("nonempty block");
        Position {
            index: self.base.index + self.paras.len(),
            byte: self.base.byte + last.offset + last.len + 1,
            top: self.base.top + last.y + f64::from(last.height),
        }
    }
}

#[derive(Default)]
pub(crate) struct Paragraphs {
    blocks: Vec<Block>,
    end: Position,
}

impl Paragraphs {
    /// keep destruction of thousands of separate glyph and line arrays
    /// from monopolizing the worker when a visible prepare arrives.
    pub(super) fn release(self) -> impl FnMut() -> bool {
        let mut blocks = self.blocks;
        move || {
            blocks.pop();
            !blocks.is_empty()
        }
    }

    pub fn len(&self) -> usize {
        self.end.index
    }

    #[allow(clippy::cast_possible_truncation)] // the drawing API uses f32
    pub fn height(&self) -> f32 {
        self.end.top as f32
    }

    fn block(&self, index: usize) -> usize {
        self.blocks
            .partition_point(|b| b.base.index <= index)
            .saturating_sub(1)
    }

    // a whole-line insertion preserves both neighbors, even at the
    // start of a block. split only the block at the insertion point.
    fn splice_blocks(&self, old: &Range<usize>) -> (usize, usize) {
        let first = self.block(old.start);
        let last = if old.is_empty() {
            first
        } else {
            self.block(old.end - 1)
        };
        (first, last)
    }

    fn lookup(&self, index: usize) -> Option<Placed<Option<&Para>>> {
        let b = self.blocks.get(self.block(index))?;
        Some(b.place(b.paras.get(index - b.base.index)?))
    }

    pub fn entry(&self, index: usize) -> Placed<Option<&Para>> {
        self.lookup(index).expect("paragraph in layout")
    }

    pub fn get(&self, index: usize) -> Option<Placed<&Para>> {
        let p = self.lookup(index)?;
        Some(Placed {
            body: p.body?,
            start: p.start,
            len: p.len,
            top: p.top,
            height: p.height,
        })
    }

    pub fn partition_point(&self, before: impl Fn(Placed<Option<&Para>>) -> bool) -> usize {
        let k = self
            .blocks
            .partition_point(|b| before(b.place(&b.paras[0])));
        let Some(b) = k.checked_sub(1).map(|i| &self.blocks[i]) else {
            return 0;
        };
        b.base.index + b.paras.partition_point(|p| before(b.place(p)))
    }

    /// update local coordinates only inside changed blocks
    fn reindex(&mut self, changed: Range<usize>) {
        let mut base = changed
            .start
            .checked_sub(1)
            .map_or_else(Position::default, |i| self.blocks[i].end());
        for (i, b) in self.blocks.iter_mut().enumerate().skip(changed.start) {
            if i < changed.end {
                b.refresh_widths();
                let (mut byte, mut top) = (0, 0.0);
                for p in &mut b.paras {
                    p.offset = byte;
                    p.y = top;
                    byte += p.len + 1;
                    top += f64::from(p.height);
                }
            } else if base == b.base {
                return;
            }
            b.base = base;
            base = b.end();
        }
        self.end = base;
    }

    /// replace complete paragraphs, keeping untouched blocks in place
    pub fn splice(
        &mut self,
        old: Range<usize>,
        fresh: &mut Vec<Entry>,
        mut incoming: impl Iterator<Item = Entry>,
    ) -> usize {
        fresh.extend(incoming.by_ref().take(BLOCK * 2));
        let inserted = fresh.len();
        if inserted == BLOCK * 2 {
            let survivors = self.len() - old.len();
            self.replace_blocks(old, fresh.drain(..).chain(incoming));
            return self.len() - survivors;
        }
        let (mut first, last) = self.splice_blocks(&old);
        if self.blocks.is_empty() || (old.len() == self.len() && self.blocks.len() > 1) {
            self.blocks.clear();
            self.blocks.push(Block {
                mixed_widths: false,
                base: Position::default(),
                paras: std::mem::take(fresh),
            });
        } else {
            let lo = old.start - self.blocks[first].base.index;
            let hi = old.end - self.blocks[last].base.index;
            if first == last {
                self.blocks[first].paras.splice(lo..hi, fresh.drain(..));
            } else {
                let tail = self.blocks[last].paras.split_off(hi);
                self.blocks.drain(first + 1..=last);
                let paras = &mut self.blocks[first].paras;
                paras.truncate(lo);
                paras.append(fresh);
                paras.extend(tail);
            }
            if self.blocks.len() > 1 && self.blocks[first].paras.len() < BLOCK / 2 {
                first = first.saturating_sub(1);
                let next = self.blocks.remove(first + 1);
                self.blocks[first].paras.extend(next.paras);
            }
        }
        let len = self.blocks[first].paras.len();
        let count = if len > BLOCK * 2 {
            len.div_ceil(BLOCK)
        } else {
            1
        };
        if count > 1 {
            let mut paras = std::mem::take(&mut self.blocks[first].paras).into_iter();
            let split = (0..count).map(|i| Block {
                mixed_widths: false,
                base: Position::default(),
                paras: paras
                    .by_ref()
                    .take(len / count + usize::from(i < len % count))
                    .collect(),
            });
            self.blocks.splice(first..=first, split);
        }
        self.reindex(first..first + count);
        inserted
    }

    // stream long drafts into their destination blocks. only the two
    // boundary blocks can contribute survivors to the replacement.
    fn replace_blocks(&mut self, old: Range<usize>, incoming: impl Iterator<Item = Entry>) {
        let (first, last) = self.splice_blocks(&old);
        let (end, head, tail) = if self.blocks.is_empty() {
            (0, Vec::new(), Vec::new())
        } else {
            let lo = old.start - self.blocks[first].base.index;
            let hi = old.end - self.blocks[last].base.index;
            let tail = self.blocks[last].paras.split_off(hi);
            let mut head = std::mem::take(&mut self.blocks[first].paras);
            head.truncate(lo);
            (last + 1, head, tail)
        };
        let mut remaining = head.into_iter().chain(incoming).chain(tail).peekable();
        let mut count = 0;
        let split = std::iter::from_fn(|| {
            remaining.peek()?;
            let mut paras = Vec::with_capacity(BLOCK);
            paras.extend(remaining.by_ref().take(BLOCK));
            count += 1;
            Some(Block {
                paras,
                ..Block::default()
            })
        });
        self.blocks.splice(first..end, split);
        self.reindex(first..first + count);
    }

    /// on a resize back to the previous width, skip blocks we never touched
    pub fn next_wrap(&self, mut from: usize, width: Option<f32>) -> Option<usize> {
        for b in &self.blocks[self.block(from)..] {
            if b.mixed_widths {
                let local = from - b.base.index;
                if let Some(offset) = b.paras[local..].iter().position(|p| !p.ready(width)) {
                    return Some(from + offset);
                }
            } else if !b.paras[0].ready(width) {
                return (from < self.len()).then_some(from);
            }
            from = b.base.index + b.paras.len();
        }
        None
    }

    /// update line breaks, adjusting positions once for the entire range
    pub fn update(
        &mut self,
        range: Range<usize>,
        mut visit: impl FnMut(usize, usize, &mut Entry) -> bool,
    ) {
        if range.is_empty() {
            return;
        }
        let blocks = self.block(range.start)..self.block(range.end - 1) + 1;
        let mut moved = false;
        for b in &mut self.blocks[blocks.clone()] {
            let lo = range.start.saturating_sub(b.base.index);
            let hi = (range.end - b.base.index).min(b.paras.len());
            let mut changed = false;
            for (j, p) in b.paras[lo..hi].iter_mut().enumerate() {
                if visit(b.base.index + lo + j, b.base.byte + p.offset, p) {
                    changed = true;
                    let height = p.body.as_ref().expect("measured paragraph").lines.size.h;
                    moved |= p.height.to_bits() != height.to_bits();
                    p.height = height;
                }
            }
            if changed && !moved {
                b.refresh_widths();
            }
        }
        if moved {
            self.reindex(blocks);
        }
    }
}
