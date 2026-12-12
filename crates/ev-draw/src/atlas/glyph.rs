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

pub(super) struct Interest {
    cell: Arc<Cell>,
    epoch: u64,
    wake: Weak<dyn Fn() + Send + Sync>,
}

impl PendingGlyph {
    /// request one retry when the glyph is published or invalidated. this
    /// can call `wake` immediately if publication raced registration. keep
    /// the callback alive only while the content is visible. dropping it
    /// cancels the interest. callbacks run outside atlas locks.
    pub fn wake_when_ready(self, wake: &Arc<dyn Fn() + Send + Sync>) {
        let mut waiting = self.atlas.inner.waiting.lock();
        if self.cell.get().is_some() || self.epoch != self.atlas.epoch() {
            drop(waiting);
            wake();
            return;
        }
        let wake = Arc::downgrade(wake);
        waiting.retain(|w| w.wake.strong_count() != 0);
        if !waiting
            .iter()
            .any(|w| Arc::ptr_eq(&w.cell, &self.cell) && w.wake.ptr_eq(&wake))
        {
            waiting.push(Interest {
                cell: self.cell,
                epoch: self.epoch,
                wake,
            });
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
    pub(super) fn current(&self, epoch: u64) -> bool {
        // a reset clears each shard before publishing the new epoch.
        // a producer that entered an already cleared shard belongs to it.
        self.epoch == epoch
            || self.atlas.inner.shards[shard_of(&self.key)]
                .0
                .read()
                .get(&self.key)
                .is_some_and(|c| Arc::ptr_eq(c, &self.cell))
    }
}

impl Drop for Producer<'_> {
    fn drop(&mut self) {
        if self.cell.get().is_none() {
            let shard = &self.atlas.inner.shards[shard_of(&self.key)];
            let mut map = shard.0.write();
            if map
                .get(&self.key)
                .is_some_and(|c| Arc::ptr_eq(c, &self.cell))
            {
                map.remove(&self.key);
            }
            drop(map);
            let _ = self.cell.set(None);
        }
        self.atlas.notify_glyphs();
    }
}

impl Atlas {
    pub(super) fn notify_glyphs(&self) {
        let mut waiting = self.inner.waiting.lock();
        if waiting.is_empty() {
            return;
        }
        let epoch = self.epoch();
        let ready: Vec<_> = waiting
            .extract_if(.., |w| w.cell.get().is_some() || w.epoch != epoch)
            .collect();
        drop(waiting);
        for interest in ready {
            if let Some(wake) = interest.wake.upgrade() {
                wake();
            }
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

    #[inline]
    pub(super) fn resolved(&self, key: GlyphKey) -> Option<Resolved> {
        let shard = self.inner.shards[shard_of(&key)].0.read();
        *shard.get(&key)?.get()?
    }

    #[inline]
    fn existing(&self, cell: &Arc<Cell>) -> Result<(GlyphSlot, SlotEntry), PendingGlyph> {
        if let Some(Some(r)) = cell.get() {
            return Ok((r.slot, r.entry));
        }
        Err(PendingGlyph {
            atlas: self.clone(),
            cell: Arc::clone(cell),
            epoch: self.epoch(),
        })
    }

    /// a foreground lookup never waits for a rasterizer. ready glyphs,
    /// including empty bitmaps, cost one shard read and no allocation.
    /// only the first caller for an absent key spends one `remaining` unit
    /// and runs `rasterize` synchronously. pass zero to probe only.
    #[inline]
    pub fn try_glyph_entry(
        &self,
        key: GlyphKey,
        remaining: &mut usize,
        rasterize: &mut dyn FnMut(&mut Bitmap),
    ) -> Result<(GlyphSlot, SlotEntry), GlyphMiss> {
        let shard = &self.inner.shards[shard_of(&key)];
        if let Some(cell) = shard.0.read().get(&key) {
            return self.existing(cell).map_err(GlyphMiss::Pending);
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
        let mut map = self.inner.shards[shard_of(&key)].0.write();
        let cell = match map.entry(key) {
            Entry::Occupied(e) => return self.existing(e.get()),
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
        let r = self.inner.produce(&producer, rasterize);
        let _ = producer.cell.set(Some(r));
        Ok((r.slot, r.entry))
    }
}
