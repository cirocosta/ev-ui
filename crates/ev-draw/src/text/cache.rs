//! A cache of shaped text, so identical text is never shaped twice.
//!
//! Shaping is the dearest step of text (about 7 us for a 40 character label
//! with CoreText, which also leaks about 118 bytes per `CTLine` when the
//! system UI font falls back to CJK), and a feed shapes the same labels,
//! tool names and paths over and over. [`ShapeCache::shape`] returns the
//! `Arc<Shaped>` it made the first time the same text and style runs were
//! asked for.
//!
//! Keys: the text's bytes and the style runs, compared in full. A 64-bit
//! Fx hash of both picks the shard and the entry; an entry matches only
//! when its text and runs are equal, so a hash collision costs a
//! comparison and never a wrong answer. Runs that differ in any style
//! field (font, size, line height, paint, decoration, background) are
//! different keys for the same text. One cache serves one [`Shaper`]: font
//! ids mean something only to the shaper that made them.
//!
//! Bound: the cache holds at most `max_bytes` of keys and shaped text,
//! split evenly over 16 shards. Each shard evicts by the clock algorithm:
//! entries sit in a ring in insertion order, a hit marks its entry, and
//! when room is needed the hand clears marks and drops the first entry that
//! was not hit since it last passed. An entry larger than a shard's budget
//! is shaped and returned, but not kept.
//!
//! Locking: a hit takes one shard's read lock, one hash, one comparison,
//! one atomic store and an `Arc` clone, and allocates nothing. A miss shapes
//! outside every lock, then inserts under the shard's write lock; two
//! threads that miss on the same text both shape it, and the second finds
//! the first's entry and returns that one, so callers share one `Arc`.

use std::collections::VecDeque;
use std::hash::Hasher;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use parking_lot::RwLock;
use rustc_hash::{FxHashMap, FxHasher};

use super::{Shaped, Shaper, StyleRun};
use crate::color::Paint;

const SHARDS: usize = 16;

/// The bytes a cache keeps unless another size is asked for.
pub const DEFAULT_CACHE_BYTES: usize = 8 << 20;

/// What a cache has done, for tests and reports.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub hits: u64,
    /// Texts shaped because they were not cached (including ones too big
    /// to keep).
    pub misses: u64,
    pub evictions: u64,
    pub entries: u64,
    /// The bytes the kept entries count for.
    pub bytes: u64,
}

struct Entry {
    hash: u64,
    runs: Box<[StyleRun]>,
    shaped: Arc<Shaped>,
    /// Counted against the bound: the key and the shaped text.
    bytes: usize,
    /// Set by a hit; cleared by the clock hand.
    hit: AtomicBool,
}

impl Entry {
    fn matches(&self, text: &str, runs: &[StyleRun]) -> bool {
        self.shaped.source() == Some(text) && *self.runs == *runs
    }
}

#[derive(Default)]
struct Inner {
    /// Entries by key hash; a bucket holds more than one only on a
    /// collision.
    map: FxHashMap<u64, Vec<Arc<Entry>>>,
    /// Insertion order, for the clock.
    ring: VecDeque<Arc<Entry>>,
    bytes: usize,
}

/// One shard, padded so that threads on different shards do not share a
/// cache line.
#[repr(align(128))]
#[derive(Default)]
struct Shard(RwLock<Inner>);

/// A bounded, thread-safe cache from text and style runs to shaped text.
/// Share it behind an `Arc`, or by reference.
pub struct ShapeCache {
    shards: [Shard; SHARDS],
    shard_bytes: usize,
    hits: AtomicU64,
    misses: AtomicU64,
    evictions: AtomicU64,
}

impl Default for ShapeCache {
    fn default() -> Self {
        Self::new(DEFAULT_CACHE_BYTES)
    }
}

fn mix_paint(hasher: &mut FxHasher, paint: Paint) {
    match paint {
        Paint::Literal(color) => hasher.write_u64(u64::from(color.pack()) << 1),
        Paint::Indexed { index, alpha } => {
            hasher.write_u64(u64::from(index.0) << 9 | u64::from(alpha) << 1 | 1);
        }
    }
}

fn hash_key(text: &str, runs: &[StyleRun]) -> u64 {
    let mut hasher = FxHasher::default();
    hasher.write(text.as_bytes());
    hasher.write_usize(runs.len());
    for run in runs {
        let style = &run.style;
        hasher.write_u32(run.len);
        hasher.write_u16(style.font.0);
        hasher.write_u32(style.size.to_bits());
        hasher.write_u32(style.line_height.to_bits());
        mix_paint(&mut hasher, style.paint);
        hasher.write_u8(u8::from(style.underline) | u8::from(style.strike) << 1);
        match style.background {
            Some(paint) => {
                hasher.write_u8(1);
                mix_paint(&mut hasher, paint);
            }
            None => hasher.write_u8(0),
        }
    }
    // Fx leaves its entropy in the high bits
    hasher.finish()
}

#[allow(clippy::cast_possible_truncation)] // the shard index is four bits
fn shard_of(hash: u64) -> usize {
    (hash >> 60) as usize
}

impl ShapeCache {
    /// A cache that keeps at most about `max_bytes` (keys, glyphs and
    /// layout tables of the shaped texts).
    pub fn new(max_bytes: usize) -> Self {
        Self {
            shards: std::array::from_fn(|_| Shard::default()),
            shard_bytes: max_bytes / SHARDS,
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            evictions: AtomicU64::new(0),
        }
    }

    /// The shaped `text` in `runs` (which cover it exactly, as for
    /// [`shape`](super::shape)): the cached one when the same text and
    /// runs were shaped before and not evicted since, else a fresh one,
    /// kept for next time. A hit allocates nothing.
    pub fn shape(&self, shaper: &dyn Shaper, text: &str, runs: &[StyleRun]) -> Arc<Shaped> {
        let hash = hash_key(text, runs);
        let shard = &self.shards[shard_of(hash)].0;
        if let Some(found) = Self::find(&shard.read(), hash, text, runs) {
            self.hits.fetch_add(1, Ordering::Relaxed);
            return found;
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        // shaping may be slow, and nobody waits for it
        let mut made = super::shape(shaper, text, runs);
        made.source = Some(text.into());
        let made = Arc::new(made);
        // callers may index positions after we share the shaping.
        let bytes =
            size_of_val(runs) + made.heap_bytes() + made.position_bytes() + size_of::<Entry>();
        if bytes > self.shard_bytes {
            return made;
        }
        let mut inner = shard.write();
        // another thread may have shaped it meanwhile: share that one
        if let Some(found) = Self::find(&inner, hash, text, runs) {
            return found;
        }
        self.make_room(&mut inner, bytes);
        let entry = Arc::new(Entry {
            hash,
            runs: runs.into(),
            shaped: Arc::clone(&made),
            bytes,
            hit: AtomicBool::new(false),
        });
        inner.bytes += bytes;
        inner.map.entry(hash).or_default().push(Arc::clone(&entry));
        inner.ring.push_back(entry);
        made
    }

    fn find(inner: &Inner, hash: u64, text: &str, runs: &[StyleRun]) -> Option<Arc<Shaped>> {
        let entry = inner
            .map
            .get(&hash)?
            .iter()
            .find(|e| e.matches(text, runs))?;
        // a store under the read lock: the hand clears it under the write
        // lock, so the two never race on more than a flag
        entry.hit.store(true, Ordering::Relaxed);
        Some(Arc::clone(&entry.shaped))
    }

    /// Evicts until `extra` more bytes fit in the shard.
    fn make_room(&self, inner: &mut Inner, extra: usize) {
        while inner.bytes + extra > self.shard_bytes {
            let Some(entry) = inner.ring.pop_front() else {
                return;
            };
            if entry.hit.swap(false, Ordering::Relaxed) {
                // hit since the hand last passed: a second chance
                inner.ring.push_back(entry);
                continue;
            }
            inner.bytes -= entry.bytes;
            self.evictions.fetch_add(1, Ordering::Relaxed);
            if let Some(bucket) = inner.map.get_mut(&entry.hash) {
                bucket.retain(|e| !Arc::ptr_eq(e, &entry));
                if bucket.is_empty() {
                    inner.map.remove(&entry.hash);
                }
            }
        }
    }

    /// Drops every entry. Shaped texts in use stay alive through their
    /// `Arc`s.
    pub fn clear(&self) {
        for shard in &self.shards {
            let mut inner = shard.0.write();
            inner.map.clear();
            inner.ring.clear();
            inner.bytes = 0;
        }
    }

    pub fn stats(&self) -> CacheStats {
        let (mut entries, mut bytes) = (0u64, 0u64);
        for shard in &self.shards {
            let inner = shard.0.read();
            entries += inner.ring.len() as u64;
            bytes += inner.bytes as u64;
        }
        CacheStats {
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            evictions: self.evictions.load(Ordering::Relaxed),
            entries,
            bytes,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::{FixedShaper, FontId, TextStyle};

    fn runs(text: &str) -> Vec<StyleRun> {
        vec![StyleRun {
            len: u32::try_from(text.len()).unwrap(),
            style: TextStyle {
                font: FontId(0),
                size: 10.0,
                line_height: 12.0,
                paint: Paint::indexed(1),
                underline: false,
                strike: false,
                background: None,
            },
        }]
    }

    /// A hash match is only a candidate: an entry with the same hash but
    /// other text (forced here, since Fx collisions are hard to make) must
    /// not answer, and both then live in one bucket.
    #[test]
    fn an_equal_hash_with_other_text_is_not_a_hit() {
        let cache = ShapeCache::default();
        let (a, b) = ("alpha", "bravo!");
        let first = cache.shape(&FixedShaper, a, &runs(a));
        // plant a's entry under b's hash
        let (hash_a, hash_b) = (hash_key(a, &runs(a)), hash_key(b, &runs(b)));
        assert_ne!(hash_a, hash_b);
        {
            let mut inner = cache.shards[shard_of(hash_b)].0.write();
            let entry = Arc::new(Entry {
                hash: hash_b,
                runs: runs(a).into(),
                shaped: Arc::clone(&first),
                bytes: 1,
                hit: AtomicBool::new(false),
            });
            inner.map.entry(hash_b).or_default().push(entry);
        }
        let second = cache.shape(&FixedShaper, b, &runs(b));
        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!(second.glyphs().len(), 6);
        assert_eq!(second.source(), Some(b));
        let again = cache.shape(&FixedShaper, b, &runs(b));
        assert!(Arc::ptr_eq(&second, &again), "b's own entry answers now");
        let inner = cache.shards[shard_of(hash_b)].0.read();
        assert_eq!(inner.map[&hash_b].len(), 2, "a collision shares a bucket");
    }

    #[test]
    fn shards_are_padded() {
        assert_eq!(align_of::<Shard>(), 128);
    }
}
