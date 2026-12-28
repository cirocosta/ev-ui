//! Arena block provider for the diagnostic Mesa presenter. Only the
//! render thread calls GL. Block writers leave dirty 64-instance pages.

use std::sync::Arc;

use parking_lot::{Mutex, RwLock};

use crate::arena::{Block, Blocks, Grant};
use crate::instance::Instance;

const PAGE: usize = 64;

// a new block is zeroed memory. a field that is added, or that stops being
// a plain number, has to fail here before it can make that unsound.
const _: fn(Instance) = |instance| {
    let Instance {
        rect,
        fill,
        border,
        glyph,
        shape,
    } = instance;
    let _: ([f32; 4], [u32; 4]) = (rect, [fill, border, glyph, shape]);
};

#[derive(Default)]
pub struct RetainedBlocks {
    blocks: RwLock<Vec<Arc<Memory>>>,
}

pub(super) struct Memory {
    capacity: u32,
    data: Mutex<Data>,
}

struct Data {
    instances: Box<[Instance]>,
    dirty: Vec<bool>,
    dirty_interval: Option<std::ops::Range<usize>>,
}

struct Handle {
    id: u16,
    block: Arc<Memory>,
}

impl Blocks for RetainedBlocks {
    fn new_block(&self, id: u16, capacity: u32) -> Box<dyn Block> {
        let n = capacity as usize;
        // the kernel hands out zeroed pages as they are first touched. to
        // write the default instead faults in the whole block, on whichever
        // thread needs it, and most of a block can stay unused.
        // SAFETY: an Instance holds only f32 and u32, as checked above, and
        // zero is valid for both.
        let instances = unsafe { Box::new_zeroed_slice(n).assume_init() };
        let block = Arc::new(Memory {
            capacity,
            data: Mutex::new(Data {
                instances,
                dirty: vec![false; n.div_ceil(PAGE)],
                dirty_interval: None,
            }),
        });
        let mut blocks = self.blocks.write();
        assert_eq!(blocks.len(), usize::from(id));
        blocks.push(block.clone());
        Box::new(Handle { id, block })
    }
}

impl Block for Handle {
    fn capacity(&self) -> u32 {
        self.block.capacity
    }

    fn write(&self, grant: Grant, data: &[Instance]) {
        let start = grant.claim(self.id, data.len()) as usize;
        if data.is_empty() {
            return;
        }
        let end = start + data.len();
        let mut block = self.block.data.lock();
        block.instances[start..end].copy_from_slice(data);
        let touched = start / PAGE..end.div_ceil(PAGE);
        block.dirty[touched.clone()].fill(true);
        if let Some(interval) = &mut block.dirty_interval {
            interval.start = interval.start.min(touched.start);
            interval.end = interval.end.max(touched.end);
        } else {
            block.dirty_interval = Some(touched);
        }
    }
}

impl RetainedBlocks {
    pub(super) fn block(&self, id: u16) -> Option<Arc<Memory>> {
        self.blocks.read().get(usize::from(id)).cloned()
    }
}

impl Memory {
    pub(super) fn capacity(&self) -> u32 {
        self.capacity
    }

    pub(super) fn glyphs(&self, range: crate::arena::Range, slots: &mut Vec<u32>) {
        let start = range.start as usize;
        let end = start + range.len as usize;
        if end <= self.capacity as usize {
            slots.reserve(range.len as usize);
            let block = self.data.lock();
            slots.extend(
                block.instances[start..end]
                    .iter()
                    .filter_map(|item| item.glyph.checked_sub(1)),
            );
        }
    }

    /// Reuses scratch, copying only dirty contiguous pages. No GL call
    /// takes place under the worker's write mutex.
    pub(super) fn drain(
        &self,
        scratch: &mut Vec<Instance>,
        runs: &mut Vec<(usize, std::ops::Range<usize>)>,
    ) {
        scratch.clear();
        runs.clear();
        let mut block = self.data.lock();
        let Some(dirty) = block.dirty_interval.take() else {
            return;
        };
        let mut first = None;
        for page in dirty.start..=dirty.end {
            if block.dirty.get(page).copied().unwrap_or(false) {
                first.get_or_insert(page);
                block.dirty[page] = false;
            } else if let Some(start) = first.take() {
                let at = start * PAGE;
                let end = (page * PAGE).min(block.instances.len());
                let destination = scratch.len();
                scratch.extend_from_slice(&block.instances[at..end]);
                runs.push((at, destination..scratch.len()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arena::Arena;

    #[test]
    fn a_new_block_holds_default_instances() {
        let blocks = RetainedBlocks::default();
        blocks.new_block(0, 100);
        let block = blocks.block(0).unwrap();
        let data = block.data.lock();
        assert_eq!(*data.instances, [Instance::default(); 100]);
    }

    #[test]
    fn only_written_pages_move_and_clean_frame_stays_empty() {
        let blocks = Arc::new(RetainedBlocks::default());
        let arena = Arena::new(blocks.clone(), 256);
        let item = Instance {
            fill: 0x1020_3040,
            ..Instance::default()
        };
        let first = arena.upload(&[item; 64]);
        let _reserved = arena.upload(&[Instance::default(); 64]);
        let last = arena.upload(&[item; 2]);
        let b = blocks.block(first.range().block).unwrap();
        assert_eq!(last.range().block, first.range().block);
        let (mut scratch, mut runs) = (Vec::new(), Vec::new());
        b.drain(&mut scratch, &mut runs);
        assert_eq!(scratch.len(), 192);
        assert_eq!(runs, [(0, 0..192)]);
        b.drain(&mut scratch, &mut runs);
        assert_eq!(scratch, []);
        assert_eq!(runs, []);
        let added = arena.upload(&[item]);
        b.drain(&mut scratch, &mut runs);
        assert_eq!(scratch.len(), 64);
        let offset = added.range().start as usize;
        assert_eq!(runs, [(offset / 64 * 64, 0..64)]);
        assert_eq!(scratch[offset % 64], item);
    }
}
