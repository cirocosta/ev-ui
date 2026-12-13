//! budgets and dependencies shared by the GPU renderers. one renderer owns
//! the drain for an atlas. only that renderer can have a batch detached.

use super::{Atlas, DirtyRect, UploadBatch, bytes_per_pixel};
use crate::arena::Range;
use crate::frame::Frame;
#[cfg(target_os = "macos")]
use std::time::{Duration, Instant};

/// the hard pixel limit for one presentation opportunity. even a single
/// row of the widest possible RGBA bitmap (`u16::MAX` pixels) fits.
pub(crate) const PIXEL_BUDGET: usize = 256 * 1024;
const BATCH_BUDGET: usize = 64;

#[derive(Default)]
pub(crate) struct Demand {
    /// every slot before this one is already resident or stale. a sparse
    /// upload never advances this past an earlier, still pending batch.
    ready: u32,
    sparse: SparseFrame,
    slots: Vec<u32>,
    partial: Option<UploadBatch>,
    #[cfg(test)]
    pub(crate) visits: usize,
    #[cfg(test)]
    pub(crate) sorts: usize,
}

/// one completed sparse frame. owner tickets identify immutable chunks
/// across range reuse. tickets are arena-local and atlas ids never repeat.
#[derive(Default)]
struct SparseFrame {
    arena_id: u64,
    owners: Vec<u64>,
    transient: Vec<u32>,
}

fn ranges(frame: &Frame) -> impl Iterator<Item = Range> {
    frame
        .back()
        .iter()
        .chain(frame.fore())
        .map(|span| span.range)
}

fn transient(frame: &Frame) -> impl Iterator<Item = u32> {
    frame
        .mid_instances()
        .iter()
        .chain(frame.over_instances())
        .filter_map(|(item, _)| item.glyph.checked_sub(1))
}

impl SparseFrame {
    fn matches(&self, frame: &Frame) -> bool {
        self.arena_id == frame.arena_id
            && self.owners == frame.owners
            && transient(frame).eq(self.transient.iter().copied())
    }

    fn remember(&mut self, frame: &Frame) {
        self.arena_id = frame.arena_id;
        self.owners.clone_from(&frame.owners);
        self.transient.clear();
        self.transient.extend(transient(frame));
    }
}

#[derive(Default)]
pub(crate) struct Checkout {
    pub pending: bool,
    #[cfg(all(target_os = "linux", feature = "linux-preview"))]
    pub stale: bool,
    #[cfg(target_os = "macos")]
    pub lock_wait: Duration,
    #[cfg(target_os = "macos")]
    pub base: u32,
    #[cfg(all(target_os = "macos", feature = "perf"))]
    pub prefix_bytes: usize,
    #[cfg(all(target_os = "macos", feature = "perf"))]
    pub visible_bytes: usize,
}

pub(crate) struct Budget {
    pixels: usize,
    batches: usize,
    background: usize,
    #[cfg(target_os = "macos")]
    pub retry_epoch: Option<u64>,
}

impl Budget {
    pub fn new(background: usize) -> Self {
        Self {
            pixels: PIXEL_BUDGET,
            batches: BATCH_BUDGET,
            background,
            #[cfg(target_os = "macos")]
            retry_epoch: None,
        }
    }

    // an oversized batch gets an opportunity to itself. transfer splits
    // the actual texture work into rows before any copy takes place.
    fn fits(&self, pixels: usize) -> bool {
        self.batches != 0 && (pixels <= self.pixels || self.batches == BATCH_BUDGET)
    }

    pub fn charge(&mut self, batch: &UploadBatch, pixels: usize) {
        self.batches -= 1;
        self.pixels = self.pixels.saturating_sub(pixels);
        self.background = self.background.saturating_sub(batch.quota_bytes());
    }
}

impl Demand {
    /// scan retained instances only for a cold frame. never hold the atlas
    /// mutex while reading arena storage or sorting the dependencies.
    fn gather(&mut self, frame: &Frame, mut read: impl FnMut(Range, &mut Vec<u32>)) -> bool {
        self.slots.clear();
        if frame.atlas_slot_limit() <= self.ready || self.sparse.matches(frame) {
            return false;
        }
        for range in ranges(frame) {
            #[cfg(test)]
            {
                self.visits += range.len as usize;
            }
            read(range, &mut self.slots);
        }
        self.slots.extend(transient(frame));
        self.slots.retain(|&id| id >= self.ready);
        #[cfg(test)]
        {
            self.sorts += 1;
        }
        self.slots.sort_unstable();
        self.slots.dedup();
        true
    }

    pub fn take(
        &mut self,
        atlas: &Atlas,
        frame: &Frame,
        read: impl FnMut(Range, &mut Vec<u32>),
        mut budget: Budget,
        batches: &mut Vec<UploadBatch>,
    ) -> Checkout {
        debug_assert!(batches.is_empty());
        let scanned = self.gather(frame, read);
        #[cfg(target_os = "macos")]
        let waiting = Instant::now();
        let mut core = atlas.inner.core.lock();
        let mut checkout = Checkout::default();
        #[cfg(target_os = "macos")]
        {
            checkout.lock_wait = waiting.elapsed();
            checkout.base = core.base;
        }
        let end = core
            .base
            .saturating_add(u32::try_from(core.entries.len()).unwrap_or(u32::MAX));
        #[cfg(all(target_os = "linux", feature = "linux-preview"))]
        {
            // validation and checkout must agree even if a producer resets
            // between queuing the packet and the graphics worker waking.
            let (first, last) = frame.atlas_slot_bounds();
            if last != 0
                && (first <= core.base || first > last || last > end || last > super::EXHAUSTED.0)
            {
                checkout.stale = true;
                return checkout;
            }
        }
        if let Some(partial) = self.partial.take()
            && partial.epoch == core.epoch
        {
            core.sealed.insert(partial.first_slot, partial);
        }
        #[cfg(target_os = "macos")]
        if budget.retry_epoch.is_some_and(|epoch| epoch != core.epoch) {
            // apply the reset even if a retry spent the background share.
            budget.background = budget.background.max(1);
        }
        let limit = frame.atlas_slot_limit();
        if limit > core.open.first_slot && !core.open.entries.is_empty() {
            atlas.inner.seal(&mut core);
        }
        #[cfg(all(target_os = "macos", feature = "perf"))]
        if !self.slots.is_empty() {
            checkout.prefix_bytes = core.sealed.range(..limit).map(|(_, b)| b.pixels()).sum();
            checkout.visible_bytes = self
                .slots
                .iter()
                .filter_map(|id| id.checked_sub(core.base))
                .filter_map(|i| core.entries.get(i as usize))
                .map(|e| usize::from(e.w) * usize::from(e.h) * bytes_per_pixel(e.kind))
                .sum();
        }
        let mut next = core.first_pending();
        for &id in &self.slots {
            if id < next {
                continue;
            }
            let Some((&key, batch)) = core.sealed.range(..=id).next_back() else {
                continue;
            };
            next = key.saturating_add(u32::try_from(batch.entries.len()).unwrap_or(u32::MAX));
            if id >= next {
                // this batch has already left the queue, or the id is unknown.
                continue;
            }
            let pixels = batch.pixels();
            if !budget.fits(pixels) {
                checkout.pending = true;
                break;
            }
            budget.charge(batch, pixels);
            batches.push(core.sealed.remove(&key).expect("selected batch"));
            if pixels > PIXEL_BUDGET {
                checkout.pending = true;
                break;
            }
        }
        // sealing a reset without entries requires room to take it now.
        while !checkout.pending
            && budget.background != 0
            && budget.pixels != 0
            && budget.batches != 0
        {
            if core.sealed.is_empty() {
                if core.open.is_empty() {
                    break;
                }
                atlas.inner.seal(&mut core);
            }
            let (_, batch) = core.sealed.first_key_value().expect("sealed a batch");
            let pixels = batch.pixels();
            if !budget.fits(pixels) {
                break;
            }
            budget.charge(batch, pixels);
            batches.push(core.sealed.pop_first().expect("selected batch").1);
        }
        self.ready = core.first_pending();
        drop(core);
        // like the prefix, this is usable only on the next checkout,
        // after applying the batches (including any allocation retries).
        // an unknown id may become real in a later frame.
        if scanned && !checkout.pending && limit > self.ready && limit <= end {
            self.sparse.remember(frame);
        }
        checkout
    }

    // a large item retains its staging storage until the next checkout.
    // a newer scene can preempt it, even with the background share off.
    pub fn defer(&mut self, batch: UploadBatch) {
        self.ready = self.ready.min(batch.first_slot);
        self.partial = Some(batch);
    }
}

impl UploadBatch {
    pub(crate) fn pixels(&self) -> usize {
        self.rects
            .iter()
            .map(|r| usize::from(r.h) * row_bytes(r))
            .sum()
    }

    /// returns true only once every row is on the device. upload from the
    /// original staging bytes, advancing offset by stride, never by width.
    pub(crate) fn transfer<E>(
        &mut self,
        mut upload: impl FnMut(DirtyRect, &[u8]) -> Result<(), E>,
    ) -> Result<bool, E> {
        let mut remaining = PIXEL_BUDGET;
        for (i, rect) in self.rects.iter_mut().enumerate() {
            let row = row_bytes(rect);
            let rows = usize::from(rect.h).min(remaining / row);
            let h = u16::try_from(rows).expect("at most the height of the rect");
            if h > 0 {
                upload(DirtyRect { h, ..*rect }, &self.bytes)?;
                remaining -= rows * row;
            }
            if h < rect.h {
                rect.y += h;
                rect.h -= h;
                rect.offset += rows * usize::from(rect.stride) * bytes_per_pixel(rect.kind);
                self.rects.drain(..i);
                return Ok(false);
            }
        }
        Ok(true)
    }
}

fn row_bytes(rect: &DirtyRect) -> usize {
    usize::from(rect.w) * bytes_per_pixel(rect.kind)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arena::{Arena, Completed, HeapBlocks};
    use crate::atlas::GlyphSlot;
    use crate::chunk::ChunkBuilder;
    use crate::color::Paint;
    use crate::frame::SlotId;
    use crate::geom::{Rect, Size};
    use crate::instance::Instance;
    use std::sync::Arc;

    #[global_allocator]
    static ALLOC: ev_gauge::alloc::Counting = ev_gauge::alloc::Counting;

    fn checkout(
        demand: &mut Demand,
        atlas: &Atlas,
        slots: &[GlyphSlot],
        background: usize,
        batches: &mut Vec<UploadBatch>,
    ) -> bool {
        let mut frame = Frame::new();
        for &slot in slots {
            frame.over(
                Instance::glyph(Rect::default(), slot, Paint::indexed(1)),
                SlotId(0),
            );
        }
        let checkout = demand.take(
            atlas,
            &frame,
            |_, _| unreachable!(),
            Budget::new(background),
            batches,
        );
        let admitted = batches.iter().map(|b| b.pixels().min(PIXEL_BUDGET));
        assert!(admitted.sum::<usize>() <= PIXEL_BUDGET);
        checkout.pending
    }

    #[test]
    fn foreground_and_background_share_a_hard_ceiling() {
        let atlas = Atlas::default();
        let mut demand = Demand::default();
        let mut out = Vec::new();
        let data = vec![1; 128 * 128 * 4];
        let slots: Vec<_> = (0..10).map(|_| atlas.image(128, 128, &data)).collect();
        let ids =
            |batches: &[UploadBatch]| batches.iter().map(|b| b.entries[0].0).collect::<Vec<_>>();

        // the newest six take two attempts. only the second has room for
        // background work. duplicate references do not double charge.
        let visible = &slots[4..];
        assert!(checkout(&mut demand, &atlas, visible, usize::MAX, &mut out));
        assert_eq!(ids(&out), slots[4..8]);
        atlas.recycle(&mut out);
        assert!(!checkout(
            &mut demand,
            &atlas,
            visible,
            usize::MAX,
            &mut out
        ));
        assert_eq!(ids(&out), [slots[8], slots[9], slots[0], slots[1]]);
        atlas.recycle(&mut out);
        assert!(!checkout(
            &mut demand,
            &atlas,
            &[slots[9], slots[3], slots[3]],
            0,
            &mut out
        ));
        assert_eq!(ids(&out), [slots[3]]);
        atlas.recycle(&mut out);
        assert!(!checkout(&mut demand, &atlas, &slots, 0, &mut out));
        assert_eq!(ids(&out), [slots[2]]);
        atlas.recycle(&mut out);
        assert!(!checkout(&mut demand, &atlas, &slots, 0, &mut out));
        assert!(out.is_empty());
        assert!(demand.slots.is_empty(), "the warm prefix needs no lookup");
    }

    #[test]
    fn a_future_slot_cannot_separate_a_reset_from_its_first_entry() {
        let atlas = Atlas::new(256);
        let mut demand = Demand::default();
        let mut out = Vec::new();
        atlas
            .inner
            .new_epoch(&mut atlas.inner.core.lock(), None, None);
        let future = GlyphSlot(0);
        assert!(!checkout(&mut demand, &atlas, &[future], 0, &mut out));
        assert!(out.is_empty());

        let slot = atlas.image(1, 1, &[255; 4]);
        assert_eq!(slot, future);
        assert!(!checkout(&mut demand, &atlas, &[slot], 0, &mut out));
        assert_eq!(out.len(), 1);
        assert!(out[0].reset);
        assert_eq!(out[0].entries, [(slot, atlas.entry(slot))]);
    }

    #[test]
    fn an_exhausted_batch_budget_keeps_a_reset_for_the_next_image() {
        let atlas = Atlas::new(256);
        let mut demand = Demand::default();
        let mut out = Vec::new();
        atlas
            .inner
            .new_epoch(&mut atlas.inner.core.lock(), None, None);
        let mut budget = Budget::new(usize::MAX);
        budget.batches = 0;
        let empty = demand.take(
            &atlas,
            &Frame::new(),
            |_, _| unreachable!(),
            budget,
            &mut out,
        );
        assert!(!empty.pending);
        assert!(out.is_empty());

        let slot = atlas.image(256, 256, &vec![255; 256 * 256 * 4]);
        assert!(!checkout(&mut demand, &atlas, &[slot], 0, &mut out));
        assert_eq!(out.len(), 1);
        assert!(out[0].reset);
        assert_eq!(out[0].entries, [(slot, atlas.entry(slot))]);
    }

    #[test]
    fn an_oversized_background_image_cannot_hold_an_earlier_open_slot() {
        let atlas = Atlas::new(512);
        let mut demand = Demand::default();
        let mut out = Vec::new();
        let small = atlas.image(16, 16, &[1; 1024]);
        atlas.image(512, 512, &vec![2; 512 * 512 * 4]);
        assert!(!checkout(&mut demand, &atlas, &[small], 0, &mut out));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].pixels(), 1024);
    }

    #[test]
    fn a_reused_range_with_the_same_high_slot_needs_a_fresh_check() {
        let heap = Arc::new(HeapBlocks::new());
        let arena = Arena::new(heap.clone(), 2);
        let atlas = Atlas::default();
        let data = vec![1; 128 * 128 * 4];
        let early = atlas.image(128, 128, &data);
        let later = atlas.image(128, 128, &data);
        let mut demand = Demand::default();
        let mut out = Vec::new();
        let mut previous = None;
        for first in [later, early] {
            let mut builder = ChunkBuilder::new();
            for glyph in [first, later] {
                builder.fore(Instance::glyph(Rect::default(), glyph, Paint::indexed(1)));
            }
            let chunk = builder.finish(Size::default(), &arena);
            let range = chunk.fore_ranges().next().unwrap();
            if let Some(old) = previous.replace(range) {
                assert_eq!(range, old);
            }
            let mut frame = Frame::new();
            frame.draw(&chunk, SlotId(0));
            let result = demand.take(
                &atlas,
                &frame,
                |range, slots| {
                    slots.extend(heap.read(range).iter().map(|item| item.glyph - 1));
                },
                Budget::new(0),
                &mut out,
            );
            assert!(!result.pending);
            assert_eq!(out.len(), 1);
            assert_eq!(out[0].entries[0].0, first);
            atlas.recycle(&mut out);
            drop(chunk);
            arena.collect_after_discard(Completed::new(0), &frame.reclaims);
        }
    }

    #[test]
    fn changing_a_transient_or_filling_a_future_slot_breaks_the_match() {
        let atlas = Atlas::default();
        let data = vec![1; 128 * 128 * 4];
        let early = atlas.image(128, 128, &data);
        let later = atlas.image(128, 128, &data);
        let future = GlyphSlot(later.0 + 1);
        let mut demand = Demand::default();
        let mut out = Vec::new();
        for (slots, expected) in [
            ([later, later], Some(later)),
            ([later, later], None),
            ([early, later], Some(early)),
            ([later, future], None),
        ] {
            assert!(!checkout(&mut demand, &atlas, &slots, 0, &mut out));
            assert_eq!(out.first().map(|b| b.entries[0].0), expected);
            atlas.recycle(&mut out);
        }
        assert_eq!(atlas.image(128, 128, &data), future);
        assert!(!checkout(
            &mut demand,
            &atlas,
            &[later, future],
            0,
            &mut out
        ));
        assert_eq!(out[0].entries[0].0, future);
    }

    #[test]
    fn a_partial_batch_can_yield_and_resume_without_repeating_rows() {
        let atlas = Atlas::new(512);
        let mut demand = Demand::default();
        let mut out = Vec::new();
        let large = atlas.image(512, 512, &vec![1; 512 * 512 * 4]);
        let small = atlas.image(16, 16, &[2; 1024]);
        for step in 0..4 {
            assert_eq!(
                checkout(&mut demand, &atlas, &[large], 0, &mut out),
                step < 3
            );
            let mut batch = out.pop().unwrap();
            let complete = batch
                .transfer(|rect, _| {
                    assert_eq!((rect.y, rect.h), (128 * step, 128));
                    Ok::<_, ()>(())
                })
                .unwrap();
            assert_eq!(complete, step == 3);
            if !complete {
                demand.defer(batch);
            }
            assert!(!checkout(&mut demand, &atlas, &[small], 0, &mut out));
            assert_eq!(out.len(), usize::from(step == 0));
            atlas.recycle(&mut out);
        }
    }

    #[test]
    fn partial_transfers_follow_stride_and_preserve_every_row() {
        let mut batch = UploadBatch::default();
        batch.rects.push(DirtyRect {
            page: 1,
            x: 2,
            y: 3,
            w: 1023,
            h: 130,
            stride: 1024,
            kind: 1,
            offset: 12,
        });
        let mut rows = Vec::new();
        for step in 0..3 {
            let complete = batch
                .transfer(|rect, _| {
                    assert_eq!(rect.offset, 12 + rows.len() * 4096);
                    let y = usize::from(rect.y);
                    rows.extend(y..y + usize::from(rect.h));
                    Ok::<_, ()>(())
                })
                .unwrap();
            assert_eq!(complete, step == 2);
        }
        assert_eq!(rows, (3..133).collect::<Vec<_>>());
    }
}
