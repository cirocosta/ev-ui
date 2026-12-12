//! The atlas page limit and its epochs, headless.

use std::sync::Arc;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::{Atlas, AtlasUpdates, Bitmap, GlyphKey};
use ev_draw::chunk::ChunkBuilder;
use ev_draw::color::Paint;
use ev_draw::geom::{Point, Scale, Size};
use ev_draw::instance::Instance;
use ev_draw::text::{FixedShaper, FontId, Lines, StyleRun, TextStyle, shape};

fn key(glyph: u32) -> GlyphKey {
    GlyphKey {
        font: FontId(0),
        glyph,
        size_q: 48,
        subpixel: 0,
    }
}

/// A bitmap that fills a 16 pixel page's width, so one fits per row group.
fn big(value: u8) -> impl FnMut(&mut Bitmap) {
    move |b| {
        b.width = 10;
        b.height = 10;
        b.data.resize(100, value);
    }
}

fn color(b: &mut Bitmap) {
    b.width = 10;
    b.height = 10;
    b.color = true;
    b.data.resize(400, 9);
}

#[test]
fn the_default_limit_is_16_pages_of_2048_per_kind() {
    let atlas = Atlas::default();
    assert_eq!((atlas.page_limit(), atlas.page_size()), (16, 2048));
    assert_eq!(atlas.epoch(), 0);
}

#[test]
fn a_full_atlas_starts_an_epoch_and_stale_slots_are_empty() {
    // each page takes one 10 by 10 bitmap; two pages per kind
    let atlas = Atlas::with_page_limit(16, 2);
    let a = atlas.glyph(key(1), &mut big(1));
    let b = atlas.glyph(key(2), &mut big(2));
    assert_eq!(atlas.epoch(), 0);
    assert_eq!(atlas.stats().pages, 2);
    let entry_a = atlas.entry(a);
    assert_eq!((entry_a.w, entry_a.page), (10, 0));

    let c = atlas.glyph(key(3), &mut big(3));
    assert_eq!(atlas.epoch(), 1, "the third page was over the limit");
    assert_eq!(atlas.stats().pages, 1, "the old pages are gone");
    assert!(c.0 > b.0, "slot ids are never reused");
    assert_eq!(atlas.entry(a).w, 0, "an old slot resolves to nothing");
    assert_eq!(atlas.entry(b).w, 0);
    let entry_c = atlas.entry(c);
    assert_eq!((entry_c.w, entry_c.page, entry_c.x), (10, 0, 0));

    // the key map was dropped: an old key rasterizes again, in a new slot
    let a2 = atlas.glyph(key(1), &mut big(1));
    assert_ne!(a2, a);
    assert_eq!(atlas.stats().misses, 4);
    assert_eq!(atlas.entry(a2).w, 10);
    assert_eq!(
        atlas.entry(a).w,
        0,
        "and the old slot still resolves to nothing"
    );
}

#[test]
fn the_glyph_that_starts_an_epoch_stays_cached() {
    let atlas = Atlas::with_page_limit(16, 1);
    atlas.glyph(key(1), &mut big(1));
    let slot = atlas.glyph(key(2), &mut big(2));
    assert_eq!(atlas.epoch(), 1);
    let again = atlas.glyph(key(2), &mut |_| panic!("a new copy would evict the first"));
    assert_eq!(again, slot);
    assert_eq!(atlas.entry(slot).w, 10);
}

#[test]
fn updates_tell_a_renderer_to_reset_once_and_start_at_the_new_base() {
    let atlas = Atlas::with_page_limit(16, 1);
    let mut up = AtlasUpdates::default();
    let first = atlas.glyph(key(1), &mut big(1));
    atlas.take_updates(&mut up);
    assert!(!up.reset);
    assert_eq!((up.epoch, up.slot_base), (0, 0));
    assert_eq!(up.entries.len(), 1);

    // two epochs pass between calls: one reset covers both
    atlas.glyph(key(2), &mut big(2));
    let last = atlas.glyph(key(3), &mut big(3));
    assert_eq!(atlas.epoch(), 2);
    atlas.take_updates(&mut up);
    assert!(up.reset);
    assert_eq!(up.epoch, 2);
    assert_eq!(
        up.slot_base, last.0,
        "the table starts at this epoch's first slot"
    );
    assert!(up.slot_base > first.0 + 1);
    assert_eq!(up.new_pages.len(), 1);
    assert_eq!(up.entries, vec![(last, atlas.entry(last))]);
    assert_eq!(up.rects.len(), 1);
    assert_eq!(up.bytes, vec![3; 100]);

    atlas.take_updates(&mut up);
    assert!(up.is_empty() && !up.reset, "reset is reported once");
    assert_eq!(up.slot_base, last.0);
}

#[test]
fn each_kind_has_its_own_limit() {
    let atlas = Atlas::with_page_limit(16, 1);
    atlas.glyph(key(1), &mut big(1));
    atlas.glyph(key(2), &mut color);
    assert_eq!(
        atlas.epoch(),
        0,
        "one page of each kind is within the limit"
    );
    assert_eq!(atlas.stats().pages, 2);
    atlas.glyph(key(3), &mut color);
    assert_eq!(atlas.epoch(), 1, "the color kind ran out");
    assert_eq!(atlas.stats().pages, 1, "and the masks went with it");
}

#[test]
fn a_bitmap_larger_than_a_page_is_empty_and_starts_no_epoch() {
    let atlas = Atlas::with_page_limit(16, 1);
    atlas.glyph(key(1), &mut big(1));
    let huge = atlas.glyph(key(2), &mut |b| {
        b.width = 17;
        b.height = 3;
        b.data.resize(51, 1);
    });
    assert_eq!(atlas.entry(huge).w, 0);
    assert_eq!(atlas.epoch(), 0);
}

#[test]
fn images_go_stale_with_the_epoch_too() {
    let atlas = Atlas::with_page_limit(16, 1);
    let image = atlas.image(10, 10, &[5; 400]);
    assert_eq!(atlas.entry(image).w, 10);
    atlas.image(10, 10, &[6; 400]);
    assert_eq!(atlas.epoch(), 1);
    assert_eq!(atlas.entry(image).w, 0);
}

#[test]
#[should_panic(expected = "pages per kind")]
fn a_zero_page_limit_is_refused() {
    let _ = Atlas::with_page_limit(16, 0);
}

fn built(
    arena: &Arena,
    atlas: &Atlas,
    builder: &mut ChunkBuilder,
    text: &str,
) -> ev_draw::chunk::Chunk {
    let style = TextStyle {
        font: FontId(0),
        size: 10.0,
        line_height: 12.0,
        paint: Paint::indexed(1),
        underline: false,
        strike: false,
        background: None,
    };
    let runs = [StyleRun {
        len: u32::try_from(text.len()).unwrap(),
        style,
    }];
    let shaped = Arc::new(shape(&FixedShaper, text, &runs));
    let mut lines = Lines::default();
    shaped.wrap(None, &mut lines);
    builder.text(
        Point::new(0.0, 0.0),
        &shaped,
        &Arc::new(lines),
        &FixedShaper,
        atlas,
        Scale(1.0),
    );
    builder.finish(Size::new(100.0, 12.0), arena)
}

#[test]
fn chunks_record_the_epoch_they_started_in() {
    let arena = Arena::new(Arc::new(HeapBlocks::new()), 8);
    // 64 px pages hold 36 glyphs of 6 by 10; one page per kind
    let atlas = Atlas::with_page_limit(64, 1);
    let mut builder = ChunkBuilder::new();
    let letters = |first: u32, n: u32| -> String {
        (first..first + n)
            .map(|c| char::from_u32(c).unwrap())
            .collect()
    };

    let plain = {
        let mut b = ChunkBuilder::new();
        b.back(Instance::default());
        b.finish(Size::new(1.0, 1.0), &arena)
    };
    assert_eq!(plain.atlas_epoch(), None);

    let a = built(&arena, &atlas, &mut builder, &letters(0x21, 30));
    assert_eq!(a.fore_ranges().len(), 4);
    assert_eq!(a.atlas_epoch(), Some(0));
    assert!(!a.is_stale(&atlas));
    // 30 new glyphs do not fit beside A's: this chunk straddles the epoch
    let b = built(&arena, &atlas, &mut builder, &letters(0x100, 30));
    assert_eq!(atlas.epoch(), 1);
    assert_eq!(b.atlas_epoch(), Some(0), "the epoch it started in");
    assert!(a.is_stale(&atlas) && b.is_stale(&atlas));
    assert!(!plain.is_stale(&atlas), "no slots, nothing to go stale");

    let c = built(&arena, &atlas, &mut builder, &letters(0x100, 30));
    assert_eq!(c.atlas_epoch(), Some(1));
    assert!(!c.is_stale(&atlas));
}

#[test]
fn use_atlas_covers_images_and_keeps_the_first_epoch() {
    let arena = Arena::new(Arc::new(HeapBlocks::new()), 1 << 10);
    let atlas = Atlas::with_page_limit(16, 1);
    let mut builder = ChunkBuilder::new();
    builder.use_atlas(&atlas);
    let slot = atlas.image(10, 10, &[1; 400]);
    atlas.image(10, 10, &[2; 400]);
    assert_eq!(atlas.epoch(), 1);
    builder.use_atlas(&atlas);
    builder.fore(Instance::glyph(
        ev_draw::geom::Rect::new(0.0, 0.0, 10.0, 10.0),
        slot,
        Paint::indexed(1),
    ));
    let chunk = builder.finish(Size::new(10.0, 10.0), &arena);
    assert_eq!(chunk.atlas_epoch(), Some(0));
    assert!(chunk.is_stale(&atlas));
}

#[test]
fn threads_building_chunks_never_lose_a_fresh_chunks_glyphs() {
    // a working set that fits: epochs may start while the atlas fills, but a
    // chunk that reports itself fresh holds only slots that resolve
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 14);
    let atlas = Atlas::with_page_limit(64, 2);
    let workers: Vec<_> = (0..4u32)
        .map(|t| {
            let (arena, atlas, heap) = (arena.clone(), atlas.clone(), heap.clone());
            std::thread::spawn(move || {
                let mut builder = ChunkBuilder::new();
                let mut fresh = 0;
                for round in 0..60u32 {
                    let first = 0x100 + (t * 7 + round * 3) % 200;
                    let text: String = (first..first + 20)
                        .map(|c| char::from_u32(c).unwrap())
                        .collect();
                    let chunk = built(&arena, &atlas, &mut builder, &text);
                    if chunk.is_stale(&atlas) {
                        continue;
                    }
                    let resolved = chunk
                        .fore_ranges()
                        .flat_map(|r| heap.read(r))
                        .all(|i| i.glyph_slot().is_some_and(|s| atlas.entry(s).w > 0));
                    // no epoch started meanwhile: every glyph must resolve
                    if !chunk.is_stale(&atlas) {
                        assert!(resolved, "a fresh chunk names a slot that is empty");
                        fresh += 1;
                    }
                }
                fresh
            })
        })
        .collect();
    let fresh: u32 = workers.into_iter().map(|w| w.join().unwrap()).sum();
    assert!(fresh > 0, "some chunks come out fresh");
    assert!(atlas.epoch() > 0, "and the limit was hit");
}
