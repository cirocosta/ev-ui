use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::time::Duration;

use ev_draw::atlas::{Atlas, AtlasUpdates, Bitmap, GlyphKey, GlyphMiss, PendingGlyph, ReadyGlyph};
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

fn pending(atlas: &Atlas) -> PendingGlyph {
    let mut budget = 1;
    let Err(GlyphMiss::Pending(receipt)) =
        atlas.try_glyph_entry(key(1), &mut budget, &mut |_| panic!("duplicate producer"))
    else {
        panic!("the producer is still running");
    };
    assert_eq!(budget, 1);
    receipt
}

#[test]
fn foreground_charges_cold_glyphs_once_and_empty_ink_is_ready() {
    let atlas = Atlas::default();
    let mut budget = 1;
    let Ok(first) = atlas.try_glyph_entry(key(1), &mut budget, &mut |_| {}) else {
        panic!("one cold lookup allowed");
    };
    assert_eq!(budget, 0);
    assert_eq!(first.1.w, 0);
    let again = atlas.try_glyph_entry(key(1), &mut budget, &mut |_| panic!());
    assert_eq!(again.ok(), Some(first));
    assert!(matches!(
        atlas.try_glyph_entry(key(2), &mut budget, &mut |_| panic!()),
        Err(GlyphMiss::Absent)
    ));
    assert_eq!(atlas.stats().slots, 1);
}

#[test]
fn publication_before_or_after_registration_wakes_without_holding_locks() {
    let atlas = Atlas::default();
    let count = Arc::new(AtomicUsize::new(0));
    let wake: Arc<dyn Fn() + Send + Sync> = {
        let (atlas, count) = (atlas.clone(), count.clone());
        Arc::new(move || {
            assert!(atlas.glyph_if_ready(key(1)).is_some());
            atlas.glyph(key(2), &mut filled(1, 1, 2));
            count.fetch_add(1, Ordering::Relaxed);
        })
    };
    let mut late = None;
    atlas.glyph(key(1), &mut |bitmap| {
        for _ in 0..10 {
            pending(&atlas).wake_when_ready(&wake);
        }
        let canceled: Arc<dyn Fn() + Send + Sync> = Arc::new(|| panic!("canceled"));
        pending(&atlas).wake_when_ready(&canceled);
        late = Some(pending(&atlas));
        filled(1, 1, 1)(bitmap);
    });
    assert_eq!(count.load(Ordering::Relaxed), 1);
    late.unwrap().wake_when_ready(&wake);
    assert_eq!(count.load(Ordering::Relaxed), 2);
}

#[test]
fn a_failed_producer_releases_waiters_and_leaves_no_pending_key() {
    let atlas = Atlas::default();
    let (tx, rx) = std::sync::mpsc::channel();
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || tx.send(()).unwrap());
    let failed = {
        let atlas = atlas.clone();
        std::thread::spawn(move || {
            atlas.glyph(key(1), &mut |_| {
                pending(&atlas).wake_when_ready(&wake);
                panic!("aborted");
            })
        })
    };
    assert!(failed.join().is_err());
    assert!(rx.try_recv().is_ok());
    assert!(
        atlas
            .try_glyph_entry(key(1), &mut 1, &mut filled(2, 2, 1))
            .is_ok()
    );
}

#[test]
fn a_reset_wakes_waiters_and_late_work_cannot_evict_the_new_epoch() {
    let atlas = Atlas::with_page_limit(8, 1);
    let (tx, rx) = std::sync::mpsc::channel();
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || tx.send(()).unwrap());
    let mut current = None;
    let late = atlas.glyph(key(1), &mut |bitmap| {
        pending(&atlas).wake_when_ready(&wake);
        for _ in 0..2 {
            atlas.image(8, 8, &[0; 8 * 8 * 4]);
        }
        assert_eq!(atlas.epoch(), 1);
        assert!(rx.try_recv().is_ok());
        current = Some(atlas.glyph(key(1), &mut filled(8, 8, 2)));
        filled(8, 8, 1)(bitmap);
    });
    assert_eq!(atlas.epoch(), 1);
    assert_eq!(atlas.entry(late).w, 0);
    assert_eq!(atlas.entry(current.unwrap()).w, 8);
    assert!(rx.try_recv().is_err());
}

#[test]
fn a_glyph_rollover_is_retried_only_once_and_only_while_unchanged() {
    let atlas = Atlas::with_page_limit(8, 1);
    let observe = || atlas.local_rollover(atlas.epoch()).unwrap();
    assert!(atlas.local_rollover(0).is_none());
    atlas.glyph(key(1), &mut filled(8, 8, 1));
    atlas.glyph(key(2), &mut filled(2, 2, 2));
    let foreign = observe();
    std::thread::scope(|scope| {
        scope.spawn(move || assert!(!foreign.retry()));
    });
    let retry = observe();
    let slot = atlas.glyph(key(3), &mut filled(2, 2, 3));
    assert!(!retry.retry());
    assert_eq!(atlas.entry(slot).w, 2);
    let retry = observe();
    let icon = atlas.image(8, 8, &[0; 8 * 8 * 4]);
    assert!(!retry.retry());
    assert_eq!(atlas.entry(icon).w, 8);

    atlas.image(8, 8, &[0; 8 * 8 * 4]);
    assert!(!observe().retry(), "image overflow");
    atlas.glyph(key(1), &mut filled(8, 8, 1));
    atlas.glyph(key(2), &mut filled(2, 2, 2));
    let duplicate = observe();
    assert!(observe().retry());
    assert!(!duplicate.retry());
    assert!(!observe().retry(), "the retry is not a glyph overflow");
}

#[test]
fn a_mask_rollover_keeps_the_epoch_of_the_last_color_overflow() {
    let atlas = Atlas::with_page_limit(8, 1);
    for _ in 0..2 {
        atlas.image(8, 8, &[0; 8 * 8 * 4]);
    }
    let color = atlas.epoch();
    atlas.glyph(key(1), &mut filled(8, 8, 1));
    atlas.glyph(key(2), &mut filled(8, 8, 2));
    assert_eq!(atlas.epoch(), color + 1);
    assert!(atlas.color_overflow_since(0));
    assert!(!atlas.color_overflow_since(color));
}

#[test]
fn a_glyph_retry_releases_waiters_outside_the_packer_lock() {
    let atlas = Atlas::with_page_limit(8, 1);
    atlas.glyph(key(2), &mut filled(8, 8, 1));
    atlas.glyph(key(3), &mut filled(2, 2, 2));
    let retry = atlas.local_rollover(atlas.epoch()).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let wake: Arc<dyn Fn() + Send + Sync> = {
        let atlas = atlas.clone();
        Arc::new(move || tx.send(atlas.stats().slots).unwrap())
    };
    let mut retry = Some(retry);
    let stale = atlas.glyph(key(1), &mut |bitmap| {
        pending(&atlas).wake_when_ready(&wake);
        assert!(retry.take().unwrap().retry());
        assert_eq!(rx.try_recv(), Ok(0));
        filled(2, 2, 1)(bitmap);
    });
    assert_eq!(atlas.entry(stale).w, 0);
    assert!(rx.try_recv().is_err());
}

#[test]
fn a_reset_publishes_its_first_glyph_before_waking_windows() {
    let atlas = Atlas::with_page_limit(8, 1);
    atlas.glyph(key(2), &mut filled(8, 8, 2));
    let (tx, rx) = std::sync::mpsc::channel();
    let wake: Arc<dyn Fn() + Send + Sync> = {
        let atlas = atlas.clone();
        Arc::new(move || {
            assert!(atlas.glyph_if_ready(key(2)).is_none());
            let Some(ReadyGlyph::Slot(slot, _)) = atlas.glyph_if_ready(key(1)) else {
                panic!("the rollover glyph must already be visible");
            };
            tx.send(slot).unwrap();
        })
    };
    let first = atlas.glyph(key(1), &mut |bitmap| {
        pending(&atlas).wake_when_ready(&wake);
        filled(8, 8, 1)(bitmap);
    });
    assert_eq!(rx.try_recv().unwrap(), first);
    assert!(rx.try_recv().is_err());
}

#[test]
fn stale_publication_cannot_take_the_new_producers_interests() {
    let atlas = Atlas::with_page_limit(8, 1);
    let (started, entered) = std::sync::mpsc::channel();
    let (resume, release) = std::sync::mpsc::channel();
    let worker = {
        let atlas = atlas.clone();
        std::thread::spawn(move || {
            atlas.glyph(key(1), &mut |_| {
                started.send(()).unwrap();
                release.recv_timeout(Duration::from_secs(5)).unwrap();
            });
        })
    };
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || tx.send(()).unwrap());
    pending(&atlas).wake_when_ready(&wake);
    let late = pending(&atlas);
    for _ in 0..2 {
        atlas.image(8, 8, &[0; 8 * 8 * 4]);
    }
    rx.try_recv()
        .expect("the reset must invalidate the old receipt");
    late.wake_when_ready(&wake);
    rx.try_recv()
        .expect("registration after reset must retry immediately");
    let mut old = Some(worker);
    atlas.glyph(key(1), &mut |_| {
        pending(&atlas).wake_when_ready(&wake);
        resume.send(()).unwrap();
        old.take().unwrap().join().unwrap();
        assert!(rx.try_recv().is_err(), "the replacement is still pending");
    });
    rx.try_recv()
        .expect("the new producer must wake its subscriber");
    assert!(rx.try_recv().is_err());
}

#[test]
fn only_workers_on_the_overflowing_kind_affect_glyph_retries() {
    for image in [false, true] {
        let atlas = Atlas::with_page_limit(16, 1);
        atlas.glyph(key(1), &mut filled(4, 4, 1));
        std::thread::scope(|scope| {
            scope.spawn(|| {
                if image {
                    atlas.image(4, 4, &[255; 4 * 4 * 4]);
                } else {
                    atlas.glyph(key(2), &mut filled(4, 4, 2));
                }
            });
        });
        assert_eq!(atlas.epoch(), 0);
        atlas.glyph(key(3), &mut filled(16, 16, 3));
        assert_eq!(atlas.epoch(), 1);
        assert_eq!(atlas.local_rollover(1).is_some(), image);
    }
}
