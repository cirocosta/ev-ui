//! one batch belongs to one contiguous run of unchanged hard lines.
//! only the field holds the result slot alive. workers never borrow the
//! buffer, capture a scroll position, or shape under the slot lock.

use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use ev_draw::text::Shaper;

use super::{Built, Layout, Para, Source, Work};
use crate::frame_wake::FrameWake;
use crate::surface::Pool;

const BATCH_ROWS: usize = 1024;
pub(super) const BATCH_BYTES: usize = 64 * 1024;
// yield to visible surface work and other drafts between small groups.
const STEP_ROWS: usize = 16;
const STEP_BYTES: usize = 2048;

enum ResultSlot {
    Working(FrameWake),
    Ready(Vec<Para>),
    Failed,
}

pub(super) struct Batch {
    range: Range<usize>,
    slot: Arc<Mutex<ResultSlot>>,
}

impl Batch {
    // a revision change invalidates all rows in the splice, including
    // both the old and new marks. survivors keep their original glyphs.
    pub(super) fn rebase(&mut self, old: &Range<usize>, added: usize) -> bool {
        if old.end <= self.range.start {
            self.range.start = self.range.start - old.len() + added;
            self.range.end = self.range.end - old.len() + added;
            true
        } else {
            old.start >= self.range.end
        }
    }

    fn take(&self, wake: &FrameWake) -> Option<Result<Vec<Para>, ()>> {
        let mut slot = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        match &mut *slot {
            ResultSlot::Working(ticket) => {
                ticket.clone_from(wake);
                None
            }
            ResultSlot::Ready(rows) => Some(Ok(std::mem::take(rows))),
            ResultSlot::Failed => Some(Err(())),
        }
    }
}

struct Job {
    slot: Weak<Mutex<ResultSlot>>,
    built: Built,
    text: String,
    start: usize,
    next: usize,
    rows: Vec<Para>,
}

impl Job {
    fn measure(&mut self, shaper: &dyn Shaper) -> bool {
        let begin = self.next;
        for line in self.text[begin..].split('\n').take(STEP_ROWS) {
            if self.next > begin && self.next - begin + line.len() > STEP_BYTES {
                break;
            }
            self.rows
                .push(self.built.measure(shaper, line, self.start + self.next, 0));
            self.next += line.len() + 1;
        }
        self.next <= self.text.len()
    }

    fn step(&mut self, shaper: &dyn Shaper) -> bool {
        let current = {
            let Some(slot) = self.slot.upgrade() else {
                return false;
            };
            let slot = slot.lock().unwrap_or_else(PoisonError::into_inner);
            matches!(&*slot, ResultSlot::Working(ticket) if ticket.current())
        };
        // a repaint may be about to rearm us. publish the completed
        // prefix so repeated repaints cannot starve a large batch.
        let more = catch_unwind(AssertUnwindSafe(|| current && self.measure(shaper)));
        let ready = match more {
            Ok(true) => return true,
            Ok(false) => ResultSlot::Ready(std::mem::take(&mut self.rows)),
            Err(_) => ResultSlot::Failed,
        };
        if let Some(slot) = self.slot.upgrade() {
            let old = {
                let mut slot = slot.lock().unwrap_or_else(PoisonError::into_inner);
                std::mem::replace(&mut *slot, ready)
            };
            if let ResultSlot::Working(wake) = old {
                wake.wake();
            }
        }
        false
    }
}

impl Layout {
    pub fn cancel_batch(&mut self) {
        self.batch = None;
    }

    fn schedule(&mut self, source: Source<'_>, pool: &Pool, wake: &FrameWake, start: usize) {
        self.waited = pool.schedule_draft(wake, self.waited, || {
            let first = self.paras.entry(start);
            let mut bytes = first.start..first.start + first.len;
            let mut end = start + 1;
            while end < self.len() && end - start < BATCH_ROWS {
                let entry = self.paras.entry(end);
                if entry.body.is_some() || entry.start + entry.len - bytes.start > BATCH_BYTES {
                    break;
                }
                bytes.end = entry.start + entry.len;
                end += 1;
            }
            let batch = Batch {
                range: start..end,
                slot: Arc::new(Mutex::new(ResultSlot::Working(wake.clone()))),
            };
            let mut job = Job {
                slot: Arc::downgrade(&batch.slot),
                built: self.built.as_ref().expect("built layout").clone(),
                text: source.buf.slice(bytes.clone()).to_owned(),
                start: bytes.start,
                next: 0,
                rows: Vec::with_capacity(batch.range.len()),
            };
            self.batch = Some(batch);
            Box::new(move |shaper| job.step(shaper))
        });
    }

    fn receive(
        &mut self,
        source: Source<'_>,
        scroll: &mut f32,
        page: f32,
        wake: &FrameWake,
    ) -> Work {
        let Some(batch) = &self.batch else {
            return Work::default();
        };
        let Some(result) = batch.take(wake) else {
            return Work::default();
        };
        let start = batch.range.start;
        self.batch = None;
        let Ok(rows) = result else {
            // a worker failure falls back to bounded foreground passes.
            self.failed = true;
            return Work::default();
        };
        let first = self.visible(*scroll, 0.0).start;
        let before = self.para(first).top;
        let mut rows = rows.into_iter();
        self.paras.update(start..start + rows.len(), |_, _, entry| {
            let mut row = rows.next().expect("one result per hard line");
            if entry.body.is_some() {
                // a jump or input has already prepared this row.
                return false;
            }
            self.next_generation += 1;
            row.generation = self.next_generation;
            entry.body = Some(row);
            true
        });
        self.restore_anchor(source, scroll, page, first, before, false)
    }

    /// apply at most one result per declaration. a waiting field only
    /// wakes when the worker has progress, or room for a new snapshot.
    pub fn progress(
        &mut self,
        source: Source<'_>,
        scroll: &mut f32,
        page: f32,
        worker: Option<(&Pool, &FrameWake)>,
    ) -> (Work, bool) {
        let Some((pool, wake)) = worker else {
            self.waited = 0;
            self.cancel_batch();
            let work = self.inline(source, scroll, page, false);
            return (work, self.pending());
        };
        let mut work = self.receive(source, scroll, page, wake);
        let width = self.built.as_ref().expect("built layout").width;
        self.next_wrap = self.next_wrap.and_then(|k| self.paras.next_wrap(k, width));
        let Some(start) = self.next_wrap else {
            self.waited = 0;
            self.cancel_batch();
            return (work, false);
        };
        let first = self.paras.entry(start);
        let waiting = !self.failed && first.body.is_none() && first.len <= BATCH_BYTES;
        if waiting {
            if self.batch.is_none() {
                self.schedule(source, pool, wake, start);
            }
            self.just_indexed = false;
        }
        if !waiting || self.long.is_some() {
            work += self.inline(source, scroll, page, !self.failed);
        }
        (work, self.pending() && (!waiting || self.long.is_some()))
    }
}
