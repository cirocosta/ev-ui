//! one ticket per nonempty chunk. its high word names an arena-local
//! slot, its next 30 bits the generation, and the two low bits are for
//! the frame's back and fore lists. zero is reserved for empty chunks.

use std::sync::atomic::{AtomicU64, Ordering};

use super::{Arena, COLLECT_BATCH, Lease, State};
use crate::frame::Frame;

const RETIRED: u32 = 1 << 31;
const CHECKING: u32 = 1 << 30;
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
    reader: u64,
}

impl Owners {
    fn allocate(&mut self, ranges: u32) -> u64 {
        let index = if self.free == 0 {
            self.slots.push(Owner {
                generation: 0,
                remaining: ranges,
                reader: 0,
            });
            u32::try_from(self.slots.len()).expect("arena owner slots exhausted")
        } else {
            let index = self.free;
            let owner = &mut self.slots[index as usize - 1];
            self.free = owner.remaining;
            owner.generation = (owner.generation & MAX_GENERATION) + 1;
            owner.remaining = ranges;
            owner.reader = 0;
            index
        };
        u64::from(index) << 32 | u64::from(self.slots[index as usize - 1].generation) << 2
    }

    pub(super) fn reader(&self, index: u32) -> Option<u64> {
        let owner = &self.slots[index as usize - 1];
        (owner.generation & CHECKING == 0).then_some(owner.reader)
    }

    fn check(&mut self, ticket: u64) -> bool {
        let owner = &mut self.slots[(ticket >> 32) as usize - 1];
        let generation =
            u32::try_from((ticket >> 2) & u64::from(MAX_GENERATION)).expect("30-bit generation");
        // duplicates share the same mark. a partly retired owner fails
        // even while its remaining ranges still occupy the slot.
        if owner.generation & !CHECKING != generation {
            return false;
        }
        owner.generation |= CHECKING;
        true
    }

    fn finish(&mut self, ticket: u64, serial: Option<u64>) {
        let owner = &mut self.slots[(ticket >> 32) as usize - 1];
        // a duplicate may already have cleared this mark. only one
        // replay at a time can create marks, including across unlocks.
        if owner.generation & CHECKING != 0 {
            owner.generation &= !CHECKING;
            if let Some(serial) = serial {
                owner.reader = serial;
            }
        }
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

    pub(crate) fn epoch(&self) -> u64 {
        self.inner.epoch.load(Ordering::Relaxed)
    }

    pub(super) fn issue(&self, st: &mut State) -> u64 {
        st.serial += 1;
        self.inner.epoch.fetch_add(1, Ordering::Relaxed);
        st.serial
    }

    /// no submission or discard since the first draw means that even a
    /// dropped chunk is still covered by its normal next-serial tag.
    /// compare under the same lock used to issue and discard.
    pub(crate) fn begin_submission(&self, frame: &Frame) -> Result<u64, &'static str> {
        if !frame.owners.is_empty() && frame.arena_id != self.id() {
            return Err("frame contains spans from another arena");
        }
        let mut st = self.inner.shared.state.lock();
        if frame.owners.is_empty() || frame.arena_epoch == self.epoch() {
            return Ok(self.issue(&mut st));
        }
        drop(st);
        self.replay(&frame.owners)
    }

    // only delayed submissions touch the checking bits. don't wait for
    // another replay with the allocator locked. once checked, an owner
    // cannot retire until we publish the reader or undo all the marks.
    fn replay(&self, tickets: &[u64]) -> Result<u64, &'static str> {
        let _permit = self.inner.replay.lock();
        let shared = &self.inner.shared;
        let mut checked = 0;
        let mut st = shared.state.lock();
        let serial = 'check: loop {
            for &ticket in tickets[checked..].iter().take(COLLECT_BATCH) {
                if !st.owners.check(ticket) {
                    break 'check None;
                }
                checked += 1;
            }
            if checked == tickets.len() {
                break Some(self.issue(&mut st));
            }
            shared.finish_batch(st);
            #[cfg(test)]
            if let Some(handoff) = REPLAY_HANDOFF.take() {
                handoff();
            }
            st = shared.state.lock();
        };
        while checked != 0 {
            let start = checked.saturating_sub(COLLECT_BATCH);
            for &ticket in &tickets[start..checked] {
                st.owners.finish(ticket, serial);
            }
            checked = start;
            if checked != 0 {
                shared.finish_batch(st);
                st = shared.state.lock();
            }
        }
        // a worker encountering a tentative ticket parked instead of
        // spinning. wake it even when the last batch rejected the frame.
        let wake = std::mem::take(&mut st.waiting_for_replay);
        drop(st);
        if wake && let Some(worker) = &self.inner.worker {
            worker.unpark();
        }
        serial.ok_or("frame references reclaimed instance ranges")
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

#[cfg(test)]
thread_local! {
    static REPLAY_HANDOFF: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}

impl Lease {
    pub(crate) fn arena(&self) -> &Arena {
        &self.arena
    }
}

#[cfg(test)]
mod tests;
