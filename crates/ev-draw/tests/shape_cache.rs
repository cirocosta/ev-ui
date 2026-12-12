//! The shaped text cache: counts, keys, the byte bound, threads, and that a
//! hit allocates nothing.

#![allow(clippy::similar_names)]

use std::sync::Arc;

use ev_draw::color::Paint;
use ev_draw::text::{FixedShaper, FontId, ShapeCache, Shaper, StyleRun, TextStyle};
use ev_gauge::alloc::{Counting, thread_counts};

#[global_allocator]
static ALLOC: Counting = Counting;

fn style(size: f32) -> TextStyle {
    TextStyle {
        font: FontId(0),
        size,
        line_height: size * 1.25,
        paint: Paint::indexed(2),
        underline: false,
        strike: false,
        background: None,
    }
}

fn runs(text: &str, style: TextStyle) -> Vec<StyleRun> {
    vec![StyleRun {
        len: u32::try_from(text.len()).unwrap(),
        style,
    }]
}

/// A 40 character label, different for each `n`.
fn label(n: usize) -> String {
    format!("{n:08} session branch running tool out")[..40].to_string()
}

/// A shaper that counts its calls, to see what the cache saves.
#[derive(Default)]
struct Counted(std::sync::atomic::AtomicUsize);

impl Counted {
    fn calls(&self) -> usize {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Shaper for Counted {
    fn font(&self, family: &str, weight: u16, italic: bool) -> FontId {
        FixedShaper.font(family, weight, italic)
    }

    fn metrics(&self, font: FontId) -> ev_draw::text::FontMetrics {
        FixedShaper.metrics(font)
    }

    fn shape(&self, text: &str, runs: &[StyleRun], out: &mut Vec<ev_draw::text::ShapedGlyph>) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        FixedShaper.shape(text, runs, out);
    }

    fn rasterize(&self, key: ev_draw::atlas::GlyphKey, out: &mut ev_draw::atlas::Bitmap) {
        FixedShaper.rasterize(key, out);
    }
}

#[test]
fn identical_text_is_shaped_once_and_shared() {
    let (cache, shaper) = (ShapeCache::default(), Counted::default());
    let text = label(1);
    let r = runs(&text, style(13.0));
    let first = cache.shape(&shaper, &text, &r);
    let second = cache.shape(&shaper, &text, &r);
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(shaper.calls(), 1);
    let stats = cache.stats();
    assert_eq!((stats.hits, stats.misses, stats.entries), (1, 1, 1));
    assert!(stats.bytes > 40);
    // another text is another miss
    cache.shape(&shaper, &label(2), &runs(&label(2), style(13.0)));
    assert_eq!((cache.stats().hits, cache.stats().misses), (1, 2));
    assert_eq!(shaper.calls(), 2);
}

#[test]
fn the_same_text_in_different_runs_is_a_different_entry() {
    let (cache, shaper) = (ShapeCache::default(), Counted::default());
    let text = "hello world";
    let plain = style(13.0);
    let variants = [
        plain,
        style(14.0),
        TextStyle {
            underline: true,
            ..plain
        },
        TextStyle {
            strike: true,
            ..plain
        },
        TextStyle {
            background: Some(Paint::indexed(5)),
            ..plain
        },
        TextStyle {
            paint: Paint::indexed(3),
            ..plain
        },
        TextStyle {
            line_height: 30.0,
            ..plain
        },
        TextStyle {
            font: FontId(2),
            ..plain
        },
    ];
    let shaped: Vec<_> = variants
        .iter()
        .map(|s| cache.shape(&shaper, text, &runs(text, *s)))
        .collect();
    for (i, a) in shaped.iter().enumerate() {
        for b in &shaped[i + 1..] {
            assert!(!Arc::ptr_eq(a, b));
        }
    }
    assert_eq!(cache.stats().misses, variants.len() as u64);
    // the sizes really differ in what they return
    assert!((shaped[0].width() - 11.0 * 13.0 * 0.6).abs() < 0.01);
    assert!((shaped[1].width() - 11.0 * 14.0 * 0.6).abs() < 0.01);

    // two runs against one: split the text differently
    let split = [
        StyleRun {
            len: 5,
            style: plain,
        },
        StyleRun {
            len: 6,
            style: plain,
        },
    ];
    let two = cache.shape(&shaper, text, &split);
    assert!(!Arc::ptr_eq(&two, &shaped[0]));
    let again = cache.shape(&shaper, text, &split);
    assert!(Arc::ptr_eq(&two, &again));
}

#[test]
fn the_cache_stays_within_its_bound_and_evicts() {
    const BOUND: usize = 64 << 10;
    let (cache, shaper) = (ShapeCache::new(BOUND), Counted::default());
    let style = style(13.0);
    for n in 0..5_000 {
        let text = label(n);
        cache.shape(&shaper, &text, &runs(&text, style));
        assert!(cache.stats().bytes <= BOUND as u64, "after {n}");
    }
    let stats = cache.stats();
    assert!(stats.evictions > 4_000, "{stats:?}");
    assert!(stats.entries > 20 && stats.entries < 1_000, "{stats:?}");
    assert_eq!(stats.misses, 5_000);
    // the newest label is still there; an old one is not
    let before = shaper.calls();
    let newest = label(4_999);
    cache.shape(&shaper, &newest, &runs(&newest, style));
    assert_eq!(shaper.calls(), before, "the newest hits");
    let oldest = label(0);
    cache.shape(&shaper, &oldest, &runs(&oldest, style));
    assert_eq!(shaper.calls(), before + 1, "the oldest was evicted");
}

#[test]
fn entries_that_are_hit_survive_a_flood() {
    let (cache, shaper) = (ShapeCache::new(64 << 10), Counted::default());
    let style = style(13.0);
    let hot = label(1_000_000);
    cache.shape(&shaper, &hot, &runs(&hot, style));
    for n in 0..5_000 {
        let text = label(n);
        cache.shape(&shaper, &text, &runs(&text, style));
        if n % 4 == 0 {
            cache.shape(&shaper, &hot, &runs(&hot, style));
        }
    }
    // shaped once at the start, then only hits (the hot entry shares its
    // shard with ~300 of the flood's entries, hit every 16 or so)
    let hot_calls = shaper.calls() - 5_000;
    assert_eq!(hot_calls, 1, "the hot label was shaped {hot_calls} times");
}

#[test]
fn an_entry_larger_than_a_shard_is_returned_but_not_kept() {
    let (cache, shaper) = (ShapeCache::new(16 * 1024), Counted::default());
    let text = "word ".repeat(2_000);
    let r = runs(&text, style(13.0));
    let shaped = cache.shape(&shaper, &text, &r);
    assert_eq!(shaped.glyphs().len(), text.chars().count());
    assert_eq!(cache.stats().entries, 0);
    cache.shape(&shaper, &text, &r);
    assert_eq!(shaper.calls(), 2);
}

#[test]
fn clear_drops_everything_but_not_what_is_in_use() {
    let (cache, shaper) = (ShapeCache::default(), Counted::default());
    let text = label(7);
    let kept = cache.shape(&shaper, &text, &runs(&text, style(13.0)));
    cache.clear();
    assert_eq!((cache.stats().entries, cache.stats().bytes), (0, 0));
    assert_eq!(kept.glyphs().len(), 40);
    cache.shape(&shaper, &text, &runs(&text, style(13.0)));
    assert_eq!(shaper.calls(), 2);
}

#[test]
fn a_hit_allocates_nothing() {
    let (cache, shaper) = (ShapeCache::default(), Counted::default());
    let style = style(13.0);
    let labels: Vec<(String, Vec<StyleRun>)> = (0..64)
        .map(|n| {
            let text = label(n);
            let r = runs(&text, style);
            (text, r)
        })
        .collect();
    for (text, r) in &labels {
        cache.shape(&shaper, text, r);
    }
    let before = thread_counts().0;
    let mut glyphs = 0;
    for _ in 0..100 {
        for (text, r) in &labels {
            glyphs += cache.shape(&shaper, text, r).glyphs().len();
        }
    }
    assert_eq!(thread_counts().0 - before, 0);
    assert_eq!(glyphs, 100 * 64 * 40);
    assert_eq!(cache.stats().hits, 6_400);
}

#[test]
fn eight_threads_agree_and_share_one_entry_per_text() {
    const THREADS: usize = 8;
    const TEXTS: usize = 50;
    let cache = Arc::new(ShapeCache::default());
    let shaper = Arc::new(Counted::default());
    let workers: Vec<_> = (0..THREADS)
        .map(|t| {
            let (cache, shaper) = (Arc::clone(&cache), Arc::clone(&shaper));
            std::thread::spawn(move || {
                let style = style(13.0);
                let mut seen = Vec::new();
                for round in 0..40 {
                    for k in 0..TEXTS {
                        // each thread walks the texts from its own start
                        let n = (k + t * 7 + round) % TEXTS;
                        let text = label(n);
                        let shaped = cache.shape(&*shaper, &text, &runs(&text, style));
                        assert_eq!(shaped.glyphs().len(), 40);
                        assert_eq!(shaped.len(), 40);
                        if round == 0 {
                            seen.push((n, shaped));
                        }
                    }
                }
                seen
            })
        })
        .collect();
    let mut by_text: Vec<Option<Arc<ev_draw::text::Shaped>>> = vec![None; TEXTS];
    for worker in workers {
        for (n, shaped) in worker.join().unwrap() {
            match &by_text[n] {
                Some(first) => assert!(Arc::ptr_eq(first, &shaped), "text {n}"),
                None => by_text[n] = Some(shaped),
            }
        }
    }
    let stats = cache.stats();
    assert_eq!(stats.hits + stats.misses, (THREADS * 40 * TEXTS) as u64);
    assert_eq!(stats.entries, TEXTS as u64);
    // racing misses shape more than once, never more than once per thread
    assert!(shaper.calls() >= TEXTS && shaper.calls() <= TEXTS * THREADS);
}
