//! Retained widget state, by node id and type. An entry is created with
//! `T::default()` on first use and survives while its node keeps being
//! declared. It is dropped when no frame touched it for `grace` frames
//! (default 2), so a node that is merely hidden for a frame does not lose
//! its scroll offset, and the state of a node that went away does not leak
//! or come back stale when an id is reused much later.
//!
//! A hidden subtree (an inactive tab) is not declared at all, so the
//! application keeps its state alive by marking the scope it lives in with
//! `retain_scope` in every frame: an entry whose scope chain includes a
//! retained scope is kept, and counts as touched, until the scope stops
//! being retained; the grace period then starts. `touch` marks one entry
//! as used without reading it.
//!
//! Each entry remembers the chain of scope ids it was created under. The
//! table holds at most [`LIMIT`] entries: past that, the ones touched
//! longest ago go first, retained or not.
//!
//! Limits: one value per (id, type); a lookup is one hash and one type
//! check; values are boxed once, on creation.

use std::any::{Any, TypeId};

use rustc_hash::{FxHashMap, FxHashSet};

use crate::id::Id;

/// The most entries the table keeps.
pub(crate) const LIMIT: usize = 1 << 16;

/// Frames an untouched entry survives, by default.
const GRACE: u64 = 2;

struct Entry {
    seen: u64,
    value: Box<dyn Any>,
    /// The scopes the entry was created in, outermost first.
    ancestors: Box<[Id]>,
}

/// The retained state table.
pub(crate) struct StateStore {
    map: FxHashMap<(Id, TypeId), Entry>,
    epoch: u64,
    grace: u64,
    // Once all entries have been touched, retaining additional scopes
    // cannot extend any lifetime this frame.
    unseen: usize,
    // each copied root retains its scope, even for one cache per row
    retained: FxHashSet<Id>,
}

impl StateStore {
    pub fn new() -> Self {
        Self {
            map: FxHashMap::default(),
            epoch: 0,
            grace: GRACE,
            unseen: 0,
            retained: FxHashSet::default(),
        }
    }

    pub fn begin(&mut self) {
        self.epoch += 1;
        self.unseen = self.map.len();
        self.retained.clear();
    }

    /// How many frames an untouched entry survives; at least one.
    pub fn set_grace(&mut self, frames: u64) {
        self.grace = frames.max(1);
    }

    /// The value for `id`, created if absent, marked as used this frame.
    /// `chain` is the scopes the call is made in.
    pub fn get<T: Default + 'static>(&mut self, chain: &[Id], id: Id) -> &mut T {
        let epoch = self.epoch;
        let entry = self
            .map
            .entry((id, TypeId::of::<T>()))
            .or_insert_with(|| Entry {
                seen: epoch,
                value: Box::new(T::default()),
                ancestors: chain.into(),
            });
        if entry.seen != epoch {
            self.unseen -= 1;
            entry.seen = epoch;
        }
        // a node that moved to another scope belongs to the new one
        if !chain.is_empty() && entry.ancestors.last() != chain.last() {
            entry.ancestors = chain.into();
        }
        match entry.value.downcast_mut::<T>() {
            Some(value) => value,
            None => unreachable!("the key includes the type id"),
        }
    }

    /// Marks an entry as used this frame, if there is one.
    pub fn touch(&mut self, id: Id, kind: TypeId) {
        if let Some(entry) = self.map.get_mut(&(id, kind))
            && entry.seen != self.epoch
        {
            self.unseen -= 1;
            entry.seen = self.epoch;
        }
    }

    /// Only entries that predate this frame can still need retention.
    pub fn has_unseen(&self) -> bool {
        self.unseen != 0
    }

    /// Keeps the entries created under `scope` alive this frame.
    pub fn retain(&mut self, scope: Id) {
        if self.unseen != 0 {
            self.retained.insert(scope);
        }
    }

    /// Drops what no frame used for `grace` frames and no retained scope
    /// holds, and trims the table to its limit.
    pub fn sweep(&mut self) {
        if self.unseen == 0 && self.map.len() <= LIMIT {
            return;
        }
        let (epoch, grace) = (self.epoch, self.grace);
        let retained = &self.retained;
        self.map.retain(|_, e| {
            if e.seen == epoch {
                return true;
            }
            if !retained.is_empty() && e.ancestors.iter().any(|a| retained.contains(a)) {
                e.seen = epoch;
            }
            epoch - e.seen < grace
        });
        if self.map.len() > LIMIT {
            let mut seen: Vec<u64> = self.map.values().map(|e| e.seen).collect();
            seen.sort_unstable();
            let cut = seen[self.map.len() - LIMIT];
            self.map.retain(|_, e| e.seen >= cut);
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.map.len()
    }
}

/// keep increments smaller than an f32 step even far down the content.
#[derive(Default)]
pub(crate) struct ScrollState {
    pub offset: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_live_through_one_absent_frame_and_die_after_two() {
        let mut s = StateStore::new();
        let id = Id::new("x");
        s.begin();
        *s.get::<u32>(&[], id) = 5;
        *s.get::<String>(&[], id) = "a".into();
        s.sweep();
        assert_eq!(s.len(), 2);
        s.begin();
        assert_eq!(*s.get::<u32>(&[], id), 5);
        s.sweep();
        assert_eq!(s.len(), 2, "the string was absent one frame");
        s.begin();
        s.sweep();
        assert_eq!(s.len(), 1, "the string was absent two frames");
        s.begin();
        s.sweep();
        assert_eq!(s.len(), 0);
        s.begin();
        assert_eq!(*s.get::<u32>(&[], id), 0, "a dropped value starts over");
    }

    #[test]
    fn a_retained_scope_keeps_what_lives_under_it() {
        let mut s = StateStore::new();
        let (tab, inner, other) = (Id::new("tab"), Id::new("inner"), Id::new("other"));
        let id = Id::new("scroll");
        s.begin();
        *s.get::<u32>(&[tab, inner], id) = 7;
        *s.get::<u32>(&[other], Id::new("else")) = 1;
        s.sweep();
        for _ in 0..10 {
            s.begin();
            s.retain(tab);
            s.sweep();
        }
        assert_eq!(s.len(), 1, "only the entry under the retained scope");
        // the scope stops being retained: the grace period starts
        s.begin();
        s.sweep();
        assert_eq!(s.len(), 1);
        s.begin();
        s.sweep();
        assert_eq!(s.len(), 0);
    }

    #[test]
    fn the_table_follows_the_live_set() {
        let mut s = StateStore::new();
        // transient ids come and go: the table follows the live set
        for frame in 0..100u64 {
            s.begin();
            for i in 0..1000u64 {
                *s.get::<u8>(&[], Id::new("t").with(frame * 1000 + i)) = 1;
            }
            s.sweep();
            assert!(s.len() <= 2002, "{}", s.len());
        }
    }
}
