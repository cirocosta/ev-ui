//! resident keys ordered by a lower bound on last use. a draw only advances
//! the atomic timestamp. refreshing a stale head can only move it back, so
//! the first up-to-date head is the true oldest, with ties broken by key.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::{Entry, Image, ImageKey, Kind, Pixels, Shared, Table};

pub(super) const NEVER: u64 = u64::MAX;

// last use, key, incarnation
type Candidate = (u64, ImageKey, u64);

#[derive(Default)]
pub(super) struct Residents {
    textures: BTreeSet<Candidate>,
    decoded: BTreeSet<Candidate>,
}

impl Residents {
    pub(super) fn has_textures(&self) -> bool {
        !self.textures.is_empty()
    }

    pub(super) fn remove(&mut self, key: ImageKey, entry: &Entry) {
        let old = (entry.indexed_at, key, entry.incarnation);
        if entry.image.is_some() && !entry.pinned {
            self.textures.remove(&old);
        }
        if entry.decoded.is_some() {
            self.decoded.remove(&old);
        }
    }

    pub(super) fn index(&mut self, key: ImageKey, entry: &mut Entry) {
        let used = entry.used.load(Ordering::Relaxed);
        if used != entry.indexed_at {
            self.remove(key, entry);
            entry.indexed_at = used;
        }
        let candidate = (used, key, entry.incarnation);
        if entry.image.is_some() {
            self.textures.insert(candidate);
        }
        if entry.decoded.is_some() {
            self.decoded.insert(candidate);
        }
    }
}

impl Shared {
    /// consume each deadline once even if several windows advance the clock
    pub(super) fn request_maintenance(&self, now: u64) {
        let due = self.maintenance_at.load(Ordering::SeqCst);
        if due <= now
            && self
                .maintenance_at
                .compare_exchange(due, NEVER, Ordering::SeqCst, Ordering::Relaxed)
                .is_ok()
        {
            self.queue_maintenance();
        }
    }

    /// every evictable resident came from a worker, possibly an isolated one
    pub(super) fn queue_maintenance(&self) {
        let mut queue = self.queue.lock();
        if !queue.maintenance {
            queue.maintenance = true;
            if !self.work.notify_one() {
                self.isolated_work.notify_one();
            }
        }
    }

    /// reclaim what was eligible at entry. each write hold handles at most
    /// one resident, even when every timestamp is stale. retire outside
    /// both locks before taking another victim or admitting another load.
    pub(super) fn maintain(&self) {
        let epoch = self.now();
        loop {
            let mut table = self.table.write();
            let texture = table.texture_bytes > self.texture_budget.load(Ordering::Relaxed);
            let decoded = table.decoded_bytes > self.decoded_budget.load(Ordering::Relaxed);
            let Some(candidate) = table.oldest(texture, decoded) else {
                self.maintenance_at.store(NEVER, Ordering::SeqCst);
                return;
            };
            // before the first frame there is no protection
            let due = candidate.0.saturating_add(2);
            if due > epoch && self.now() != 0 {
                // pair with advance_frame's increment then deadline check.
                // if that frame raced our rearm, we must supply the wake.
                self.maintenance_at.store(due, Ordering::SeqCst);
                drop(table);
                self.request_maintenance(self.clock.load(Ordering::SeqCst));
                return;
            }
            let retired = table.retire(candidate, texture, decoded);
            let count = u64::from(retired.0.is_some()) + u64::from(retired.1.is_some());
            if count != 0 {
                self.evictions.fetch_add(count, Ordering::Relaxed);
            }
            drop(table);
            drop(retired);
        }
    }
}

impl Table {
    fn oldest(&self, texture: bool, decoded: bool) -> Option<Candidate> {
        let texture = texture.then(|| self.residents.textures.first()).flatten();
        let decoded = decoded.then(|| self.residents.decoded.first()).flatten();
        texture.into_iter().chain(decoded).min().copied()
    }

    fn retire(
        &mut self,
        candidate @ (indexed, key, incarnation): Candidate,
        texture: bool,
        decoded: bool,
    ) -> (Option<Image>, Option<Arc<Pixels>>) {
        let Some(entry) = self.map.get_mut(&key).filter(|entry| {
            entry.incarnation == incarnation && entry.indexed_at == indexed && !entry.pinned
        }) else {
            self.residents.textures.remove(&candidate);
            self.residents.decoded.remove(&candidate);
            return (None, None);
        };
        if entry.used.load(Ordering::Relaxed) != indexed {
            self.residents.index(key, entry);
            return (None, None);
        }

        // if both parts are over budget and present, this is the oldest
        // for both. a retained copy can also be the only resident part.
        let image = (texture && self.residents.textures.remove(&candidate))
            .then(|| entry.image.take())
            .flatten();
        let pixels = (decoded && self.residents.decoded.remove(&candidate))
            .then(|| entry.decoded.take())
            .flatten();
        if let Some(image) = &image {
            self.texture_bytes -= image.bytes();
            if entry.kind == Kind::Ready {
                entry.kind = Kind::Evicted;
            }
        }
        if let Some(pixels) = &pixels {
            self.decoded_bytes -= pixels.bytes();
        }
        (image, pixels)
    }
}
