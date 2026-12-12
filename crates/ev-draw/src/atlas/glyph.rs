//! one producer per key. only a worker may wait for its result.

use std::collections::hash_map::Entry;
use std::sync::{Arc, OnceLock, Weak};

use super::{Atlas, Bitmap, GlyphKey, GlyphSlot, Resolved, SlotEntry, shard_of};

// a producer that unwinds removes its cell before publishing None, so
// existing worker waiters can retry and new readers never see a failure.
pub(super) type Cell = OnceLock<Option<Resolved>>;

/// why a foreground glyph lookup could not supply a slot.
#[derive(Debug)]
pub enum GlyphMiss {
    /// no producer and no cold lookups left in the caller's budget.
    Absent,
    /// another thread owns this key. retry after publication or reset.
    Pending(PendingGlyph),
}

/// a receipt for the exact cell and epoch observed by a foreground lookup.
pub struct PendingGlyph {
    atlas: Atlas,
    shard: usize,
    cell: Arc<Cell>,
    epoch: u64,
}

impl std::fmt::Debug for PendingGlyph {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingGlyph")
            .field("epoch", &self.epoch)
            .finish_non_exhaustive()
    }
}

type Wake = Weak<dyn Fn() + Send + Sync>;

// most pending glyphs belong to one window. only shared glyphs need
// a separate allocation, bounded by the peak number of live windows.
pub(super) struct Interests {
    first: Wake,
    others: Vec<Wake>,
}

impl Interests {
    fn register(&mut self, wake: Wake) {
        let mut registered = self.first.ptr_eq(&wake);
        self.others.retain(|w| {
            registered |= w.ptr_eq(&wake);
            w.strong_count() != 0
        });
        if !registered {
            if self.first.strong_count() == 0 {
                self.first = wake;
            } else {
                self.others.push(wake);
            }
        }
    }

    fn notify(self) {
        for weak in std::iter::once(self.first).chain(self.others) {
            if let Some(wake) = weak.upgrade() {
                wake();
            }
        }
    }
}

impl PendingGlyph {
    /// request one retry when the glyph is published or invalidated. this
    /// can call `wake` immediately if publication raced registration. keep
    /// the callback alive only while the content is visible. dropping it
    /// cancels the interest. callbacks run outside atlas locks.
    pub fn wake_when_ready(self, wake: &Arc<dyn Fn() + Send + Sync>) {
        let mut waiting = self.atlas.inner.shards[self.shard].waiting.lock();
        if self.cell.get().is_some() || self.epoch != self.atlas.epoch() {
            drop(waiting);
            wake();
            return;
        }
        // the producer owns this address until it removes its entry.
        // after a reset a reused address has a different epoch.
        let key = (Arc::as_ptr(&self.cell).addr(), self.epoch);
        let wake = Arc::downgrade(wake);
        match waiting.entry(key) {
            Entry::Occupied(mut e) => e.get_mut().register(wake),
            Entry::Vacant(e) => {
                e.insert(Interests {
                    first: wake,
                    others: Vec::new(),
                });
            }
        }
    }
}

pub(super) struct Producer<'a> {
    atlas: &'a Atlas,
    key: GlyphKey,
    epoch: u64,
    cell: Arc<Cell>,
}

impl Producer<'_> {
    // placing this glyph cleared its own key. keep its new slot
    // discoverable unless another producer has claimed the key.
    pub(super) fn restore_after_reset(&self) {
        self.atlas.inner.shards[shard_of(&self.key)]
            .cells
            .write()
            .entry(self.key)
            .or_insert_with(|| Arc::clone(&self.cell));
    }

    pub(super) fn current(&self, epoch: u64) -> bool {
        // a reset clears each shard before publishing the new epoch.
        // a producer that entered an already cleared shard belongs to it.
        self.epoch == epoch
            || self.atlas.inner.shards[shard_of(&self.key)]
                .cells
                .read()
                .get(&self.key)
                .is_some_and(|c| Arc::ptr_eq(c, &self.cell))
    }
}

impl Drop for Producer<'_> {
    fn drop(&mut self) {
        let shard = &self.atlas.inner.shards[shard_of(&self.key)];
        if self.cell.get().is_none() {
            let mut map = shard.cells.write();
            if map
                .get(&self.key)
                .is_some_and(|c| Arc::ptr_eq(c, &self.cell))
            {
                map.remove(&self.key);
            }
            drop(map);
            let _ = self.cell.set(None);
        }
        // the reset path takes care of interests from previous epochs.
        let ready = shard
            .waiting
            .lock()
            .remove(&(Arc::as_ptr(&self.cell).addr(), self.atlas.epoch()));
        if let Some(ready) = ready {
            ready.notify();
        }
    }
}

impl Atlas {
    pub(super) fn notify_reset(&self) {
        let mut stale = Vec::new();
        for shard in &self.inner.shards {
            let mut waiting = shard.waiting.lock();
            let epoch = self.epoch();
            stale.extend(waiting.extract_if(|&(_, e), _| e != epoch).map(|(_, v)| v));
        }
        for interest in stale {
            interest.notify();
        }
    }

    /// like [`Atlas::glyph`], returning the slot and its entry under one
    /// shard read on hits. waits for an existing producer on the same key.
    #[inline]
    pub fn glyph_entry(
        &self,
        key: GlyphKey,
        rasterize: &mut dyn FnMut(&mut Bitmap),
    ) -> (GlyphSlot, SlotEntry) {
        if let Some(r) = self.resolved(key) {
            return (r.slot, r.entry);
        }
        self.wait_or_produce(key, rasterize)
    }

    #[cold]
    fn wait_or_produce(
        &self,
        key: GlyphKey,
        rasterize: &mut dyn FnMut(&mut Bitmap),
    ) -> (GlyphSlot, SlotEntry) {
        loop {
            match self.claim_glyph(key, &mut 1, rasterize) {
                Ok(result) => return result,
                Err(pending) => {
                    if let Some(r) = pending.cell.wait() {
                        return (r.slot, r.entry);
                    }
                }
            }
        }
    }

    #[expect(
        clippy::inline_always,
        reason = "draw.atlas.hit saves a return copy of the full entry"
    )]
    #[inline(always)]
    pub(super) fn resolved(&self, key: GlyphKey) -> Option<Resolved> {
        let shard = self.inner.shards[shard_of(&key)].cells.read();
        *shard.get(&key)?.get()?
    }

    #[inline]
    fn existing(
        &self,
        cell: &Arc<Cell>,
        shard: usize,
    ) -> Result<(GlyphSlot, SlotEntry), PendingGlyph> {
        if let Some(Some(r)) = cell.get() {
            return Ok((r.slot, r.entry));
        }
        Err(PendingGlyph {
            atlas: self.clone(),
            shard,
            cell: Arc::clone(cell),
            epoch: self.epoch(),
        })
    }

    /// a foreground lookup never waits for a rasterizer. ready glyphs,
    /// including empty bitmaps, cost one shard read and no allocation.
    /// only the first caller for an absent key spends one `remaining` unit
    /// and runs `rasterize` synchronously. pass zero to probe only.
    #[expect(
        clippy::inline_always,
        reason = "draw.atlas.foreground.hit avoids copying the result on each glyph"
    )]
    #[inline(always)]
    pub fn try_glyph_entry(
        &self,
        key: GlyphKey,
        remaining: &mut usize,
        rasterize: &mut dyn FnMut(&mut Bitmap),
    ) -> Result<(GlyphSlot, SlotEntry), GlyphMiss> {
        let shard = shard_of(&key);
        if let Some(cell) = self.inner.shards[shard].cells.read().get(&key) {
            return self.existing(cell, shard).map_err(GlyphMiss::Pending);
        }
        if *remaining == 0 {
            return Err(GlyphMiss::Absent);
        }
        self.claim_glyph(key, remaining, rasterize)
            .map_err(GlyphMiss::Pending)
    }

    #[cold]
    fn claim_glyph(
        &self,
        key: GlyphKey,
        remaining: &mut usize,
        rasterize: &mut dyn FnMut(&mut Bitmap),
    ) -> Result<(GlyphSlot, SlotEntry), PendingGlyph> {
        let shard = shard_of(&key);
        let mut map = self.inner.shards[shard].cells.write();
        let cell = match map.entry(key) {
            Entry::Occupied(e) => return self.existing(e.get(), shard),
            Entry::Vacant(e) => Arc::clone(e.insert(Arc::default())),
        };
        let producer = Producer {
            atlas: self,
            key,
            epoch: self.epoch(),
            cell,
        };
        drop(map);
        *remaining -= 1;
        let (r, reset) = self.inner.produce(&producer, rasterize);
        let _ = producer.cell.set(Some(r));
        if reset {
            self.notify_reset();
        }
        Ok((r.slot, r.entry))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::text::FontId;

    #[test]
    fn four_windows_replacing_interests_on_one_held_cell_stay_bounded() {
        let atlas = Atlas::default();
        let key = GlyphKey {
            font: FontId(0),
            glyph: 65,
            size_q: 40,
            subpixel: 0,
        };
        let count = Arc::new(AtomicUsize::new(0));
        let windows: [Arc<dyn Fn() + Send + Sync>; 4] = std::array::from_fn(|_| {
            let count = count.clone();
            Arc::new(move || {
                count.fetch_add(1, Ordering::Relaxed);
            }) as Arc<dyn Fn() + Send + Sync>
        });
        let shard = &atlas.inner.shards[shard_of(&key)];
        atlas.glyph(key, &mut |_| {
            let register = |wake: &Arc<dyn Fn() + Send + Sync>| {
                let Err(GlyphMiss::Pending(glyph)) =
                    atlas.try_glyph_entry(key, &mut 0, &mut |_| unreachable!())
                else {
                    panic!("the cell is still held");
                };
                glyph.wake_when_ready(wake);
            };
            std::thread::scope(|scope| {
                for window in &windows {
                    scope.spawn(move || {
                        for _ in 0..128 {
                            let stale: Arc<dyn Fn() + Send + Sync> = Arc::new(|| panic!("stale"));
                            register(&stale);
                        }
                        register(window);
                        register(window);
                    });
                }
            });
            let waiting = shard.waiting.lock();
            assert_eq!(waiting.len(), 1);
            let subscribers = waiting.values().next().unwrap();
            assert_eq!(subscribers.others.len(), windows.len() - 1);
        });
        assert_eq!(count.load(Ordering::Relaxed), windows.len());
        assert!(shard.waiting.lock().is_empty());
    }
}
