use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::time::Duration;

use ev_draw::atlas::{Atlas, AtlasUpdates, Bitmap, GlyphKey};
use ev_draw::text::FontId;

fn key(glyph: u32) -> GlyphKey {
    GlyphKey {
        font: FontId(0),
        glyph,
        size_q: 48,
        subpixel: 0,
    }
}

fn filled(w: u16, h: u16, value: u8) -> impl FnMut(&mut Bitmap) {
    move |b| {
        b.width = w;
        b.height = h;
        b.data.resize(usize::from(w) * usize::from(h), value);
    }
}

struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

#[test]
fn same_key_same_slot_and_different_keys_differ() {
    let atlas = Atlas::new(128);
    let a = atlas.glyph(key(1), &mut filled(4, 4, 1));
    let b = atlas.glyph(key(1), &mut |_| panic!("second lookup must hit"));
    let c = atlas.glyph(key(2), &mut filled(4, 4, 2));
    assert_eq!(a, b);
    assert_ne!(a, c);
    assert_eq!(atlas.stats().misses, 2);
}

#[test]
fn a_miss_rasterizes_once_across_eight_threads() {
    let atlas = Atlas::new(128);
    let calls = Arc::new(AtomicUsize::new(0));
    let start = Arc::new(Barrier::new(8));
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let (atlas, calls, start) = (atlas.clone(), calls.clone(), start.clone());
            std::thread::spawn(move || {
                start.wait();
                atlas.glyph(key(7), &mut |b| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    // slow, so that every thread arrives while it runs
                    std::thread::sleep(Duration::from_millis(30));
                    filled(6, 6, 9)(b);
                })
            })
        })
        .collect();
    let slots: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(slots.iter().all(|s| *s == slots[0]));
}

#[test]
fn other_keys_do_not_wait_behind_a_rasterization() {
    let atlas = Atlas::new(128);
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let slow = {
        let atlas = atlas.clone();
        std::thread::spawn(move || {
            atlas.glyph(key(1), &mut |b| {
                started_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                filled(3, 3, 1)(b);
            })
        })
    };
    started_rx.recv().unwrap();
    // while key 1 rasterizes, other keys and take_updates must proceed;
    // if they waited, this thread would deadlock on release_rx.
    atlas.glyph(key(2), &mut filled(3, 3, 2));
    let mut up = AtlasUpdates::default();
    atlas.take_updates(&mut up);
    assert_eq!(up.entries.len(), 1);
    release_tx.send(()).unwrap();
    slow.join().unwrap();
}

/// Rebuilds the pages from the updates, so the test also proves that the
/// dirty rects cover every pixel that was written.
#[test]
fn shelf_packing_never_overlaps_and_updates_carry_the_pixels() {
    const PAGE: u16 = 96;
    let atlas = Atlas::with_page_limit(PAGE, 64);
    let mut rng = XorShift(0x9E37_79B9_7F4A_7C15);
    let mut entries = Vec::new();
    for glyph in 0..400u32 {
        let w = u16::try_from(1 + rng.below(30)).unwrap();
        let h = u16::try_from(1 + rng.below(30)).unwrap();
        let value = u8::try_from(1 + glyph % 250).unwrap();
        let slot = atlas.glyph(key(glyph), &mut filled(w, h, value));
        entries.push((atlas.entry(slot), value));
    }
    for (i, (a, _)) in entries.iter().enumerate() {
        assert!(u32::from(a.x) + u32::from(a.w) <= u32::from(PAGE));
        assert!(u32::from(a.y) + u32::from(a.h) <= u32::from(PAGE));
        for (b, _) in &entries[i + 1..] {
            let apart = a.page != b.page
                || a.x + a.w <= b.x
                || b.x + b.w <= a.x
                || a.y + a.h <= b.y
                || b.y + b.h <= a.y;
            assert!(apart, "{a:?} overlaps {b:?}");
        }
    }
    assert!(atlas.stats().pages > 1, "400 glyphs must span pages");

    let mut up = AtlasUpdates::default();
    atlas.take_updates(&mut up);
    let edge = usize::from(PAGE);
    let mut pages = vec![vec![0u8; edge * edge]; up.new_pages.len()];
    for r in &up.rects {
        let rows = &up.bytes[r.offset..];
        for y in 0..usize::from(r.h) {
            let dst = (usize::from(r.y) + y) * edge + usize::from(r.x);
            let w = usize::from(r.w);
            pages[usize::from(r.page)][dst..dst + w].copy_from_slice(&rows[y * w..(y + 1) * w]);
        }
    }
    for (e, value) in entries {
        for y in 0..usize::from(e.h) {
            for x in 0..usize::from(e.w) {
                let at = (usize::from(e.y) + y) * edge + usize::from(e.x) + x;
                assert_eq!(pages[usize::from(e.page)][at], value);
            }
        }
    }
}

#[test]
fn take_updates_reports_each_dirty_rect_once() {
    let atlas = Atlas::new(64);
    let mut up = AtlasUpdates::default();
    atlas.take_updates(&mut up);
    assert!(up.is_empty());

    let slot = atlas.glyph(key(1), &mut filled(5, 5, 3));
    atlas.take_updates(&mut up);
    assert_eq!(up.new_pages.len(), 1);
    assert_eq!(up.rects.len(), 1);
    assert_eq!(up.bytes, vec![3; 25]);
    assert_eq!(up.entries.len(), 1);
    assert_eq!(up.entries[0].0, slot);

    atlas.take_updates(&mut up);
    assert!(up.is_empty(), "nothing changed since the last call");

    atlas.glyph(key(2), &mut filled(5, 5, 4));
    atlas.take_updates(&mut up);
    assert!(up.new_pages.is_empty(), "the page already exists");
    assert_eq!(up.bytes, vec![4; 25], "only the new rect is reported");
    assert_eq!(up.entries.len(), 1);
}

#[test]
fn a_full_page_opens_a_new_page() {
    let atlas = Atlas::new(16);
    let a = atlas.entry(atlas.glyph(key(1), &mut filled(10, 10, 1)));
    let b = atlas.entry(atlas.glyph(key(2), &mut filled(10, 10, 2)));
    assert_eq!((a.page, b.page), (0, 1));
    assert_eq!(atlas.stats().pages, 2);
    let mut up = AtlasUpdates::default();
    atlas.take_updates(&mut up);
    assert_eq!(up.new_pages.len(), 2);
}

#[test]
fn masks_and_colors_use_separate_pages() {
    let atlas = Atlas::new(32);
    let mask = atlas.entry(atlas.glyph(key(1), &mut filled(4, 4, 1)));
    let color = atlas.entry(atlas.glyph(key(2), &mut |b| {
        b.width = 2;
        b.height = 2;
        b.color = true;
        b.data.resize(16, 5);
    }));
    assert_eq!((mask.kind, color.kind), (0, 1));
    assert_ne!(mask.page, color.page);
}
