//! newest-first normal loads. a queued entry carries its slot index. a
//! worker frees the slot on pop, before it takes the table lock, so a late
//! cancellation must also match the incarnation in that slot.

use super::Job;

pub(super) const PENDING: usize = 1024;

#[derive(Default)]
pub(super) struct Jobs {
    pub(super) started: bool,
    pub(super) retry_demand: bool,
    slots: Vec<Slot>,
    newest: Option<u16>,
    free: Option<u16>,
    len: usize,
    #[cfg(test)]
    pub(super) cancel_probes: usize,
}

#[derive(Default)]
struct Slot {
    job: Option<Job>,
    // vacant slots use older to link to the next free slot
    older: Option<u16>,
    newer: Option<u16>,
}

impl Jobs {
    pub(super) fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub(super) fn push(&mut self, job: Job) -> Option<u16> {
        if self.len == PENDING {
            return None;
        }
        let index = if let Some(index) = self.free {
            self.free = self.slots[usize::from(index)].older;
            index
        } else {
            let index = u16::try_from(self.slots.len()).unwrap();
            self.slots.push(Slot::default());
            index
        };
        self.slots[usize::from(index)] = Slot {
            job: Some(job),
            older: self.newest,
            newer: None,
        };
        if let Some(older) = self.newest {
            self.slots[usize::from(older)].newer = Some(index);
        }
        self.newest = Some(index);
        self.len += 1;
        Some(index)
    }

    pub(super) fn cancel(&mut self, index: u16, incarnation: u64) -> bool {
        #[cfg(test)]
        {
            self.cancel_probes += 1;
        }
        if self.slots[usize::from(index)]
            .job
            .is_some_and(|job| job.incarnation == incarnation)
        {
            self.unlink(index);
            return true;
        }
        false
    }

    pub(super) fn pop(&mut self) -> Option<Job> {
        Some(self.unlink(self.newest?))
    }

    fn unlink(&mut self, index: u16) -> Job {
        let slot = &mut self.slots[usize::from(index)];
        let job = slot.job.take().unwrap();
        let older = std::mem::replace(&mut slot.older, self.free);
        let newer = slot.newer;
        self.free = Some(index);
        if let Some(newer) = newer {
            self.slots[usize::from(newer)].older = older;
        } else {
            self.newest = older;
        }
        if let Some(older) = older {
            self.slots[usize::from(older)].newer = newer;
        }
        self.len -= 1;
        job
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.len
    }

    #[cfg(test)]
    pub(super) fn capacity(&self) -> usize {
        self.slots.capacity()
    }

    #[cfg(test)]
    pub(super) fn bytes(&self) -> usize {
        self.capacity() * size_of::<Slot>()
    }
}
