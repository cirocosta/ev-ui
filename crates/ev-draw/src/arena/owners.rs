//! one ticket per nonempty chunk. its high word names an arena-local
//! slot, its next 30 bits the generation, and the two low bits are for
//! the frame's back and fore lists. zero is reserved for empty chunks.

use std::sync::atomic::{AtomicU64, Ordering};

use super::{Arena, Lease};

const RETIRED: u32 = 1 << 31;
const MAX_GENERATION: u32 = (1 << 30) - 1;

#[derive(Default)]
pub(super) struct Owners {
    slots: Vec<Owner>,
    free: u32,
}

struct Owner {
    generation: u32,
    // while free, links to the next spare slot so retirement never grows a list.
    remaining: u32,
}

impl Owners {
    fn allocate(&mut self, ranges: u32) -> u64 {
        let index = if self.free == 0 {
            self.slots.push(Owner {
                generation: 0,
                remaining: ranges,
            });
            u32::try_from(self.slots.len()).expect("arena owner slots exhausted")
        } else {
            let index = self.free;
            let owner = &mut self.slots[index as usize - 1];
            self.free = owner.remaining;
            owner.generation = (owner.generation & MAX_GENERATION) + 1;
            owner.remaining = ranges;
            index
        };
        u64::from(index) << 32 | u64::from(self.slots[index as usize - 1].generation) << 2
    }

    pub(super) fn retire(&mut self, index: u32) {
        let owner = &mut self.slots[index as usize - 1];
        // losing even one range invalidates the whole chunk. keep the
        // slot until the remaining ranges have also left the queue.
        owner.generation |= RETIRED;
        owner.remaining -= 1;
        if owner.remaining == 0 && owner.generation & MAX_GENERATION != MAX_GENERATION {
            owner.remaining = self.free;
            self.free = index;
        }
    }
}

impl Arena {
    pub(super) fn next_id() -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .expect("arena identities exhausted")
    }

    pub(crate) fn id(&self) -> u64 {
        self.inner.id
    }

    pub(crate) fn own_chunk(&self, back: &mut [Lease], fore: &mut [Lease]) -> u64 {
        let ranges = u32::try_from(back.len() + fore.len()).expect("arena range count");
        if ranges == 0 {
            return 0;
        }
        let ticket = self.inner.shared.state.lock().owners.allocate(ranges);
        for lease in back.iter_mut().chain(fore.iter_mut()) {
            lease.owner = (ticket >> 32) as u32;
        }
        ticket | u64::from(!back.is_empty()) | (u64::from(!fore.is_empty()) << 1)
    }
}

impl Lease {
    pub(crate) fn arena(&self) -> &Arena {
        &self.arena
    }
}
