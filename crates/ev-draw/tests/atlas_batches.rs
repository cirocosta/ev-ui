//! Upload batches: what `Atlas::take_batches` hands a renderer for a frame.
//! A 40 by 40 mask occupies a 2 KiB row run of 43 rows (88 KB) for quota
//! purposes, so each such glyph below is a sealed batch of its own.

use ev_draw::atlas::{Atlas, AtlasUpdates, BatchLimits, Bitmap, GlyphKey, GlyphSlot, UploadBatch};
use ev_draw::text::FontId;

fn key(glyph: u32) -> GlyphKey {
    GlyphKey {
        font: FontId(1),
        glyph,
        size_q: 40,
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

/// `n` glyphs of 40 by 40, each its own sealed batch; returns their slots.
fn backlog(atlas: &Atlas, n: u32) -> Vec<GlyphSlot> {
    (0..n)
        .map(|i| {
            atlas.glyph(
                key(i),
                &mut filled(40, 40, 1 + u8::try_from(i).unwrap_or(0)),
            )
        })
        .collect()
}

fn take(atlas: &Atlas, needed: u32, quota: usize) -> Vec<UploadBatch> {
    let mut out = Vec::new();
    atlas.take_batches(BatchLimits { needed, quota }, &mut out);
    out
}

fn slots(batches: &[UploadBatch]) -> Vec<u32> {
    batches
        .iter()
        .flat_map(|b| b.entries.iter().map(|(slot, _)| slot.0))
        .collect()
}

#[test]
fn a_single_bitmap_stages_only_its_pixels() {
    let atlas = Atlas::new(4096);
    let slot = atlas.glyph(key(1), &mut filled(10, 10, 9));
    let got = take(&atlas, slot.0 + 1, 0);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].rects.len(), 1);
    assert_eq!(got[0].rects[0].stride, 10);
    assert_eq!(got[0].bytes, vec![9; 100]);
}

#[test]
fn interleaved_runs_keep_their_pixels_and_zero_holes_when_they_widen() {
    let atlas = Atlas::new(4096);
    let first_mask = atlas.glyph(key(1), &mut filled(10, 6, 9));
    let first_color = atlas.image(3, 2, &[17; 24]);
    let last_mask = atlas.glyph(key(2), &mut filled(4, 8, 23));
    let last_color = atlas.image(2, 1, &[31; 8]);
    let got = take(&atlas, last_color.0 + 1, 0);
    assert_eq!(got.len(), 1);
    let batch = &got[0];
    assert_eq!(batch.rects.len(), 2);
    for (rect, first, last, bpp, before, after) in [
        (&batch.rects[0], first_mask, last_mask, 1, 9, 23),
        (&batch.rects[1], first_color, last_color, 4, 17, 31),
    ] {
        let first = atlas.entry(first);
        let last = atlas.entry(last);
        assert_eq!((rect.x, rect.y), (first.x, first.y));
        assert_eq!(rect.y, last.y);
        assert_eq!(rect.stride, 2048 / bpp);
        for y in 0..rect.h {
            for x in rect.x..rect.x + rect.w {
                let value = if x < first.x + first.w && y < first.h {
                    before
                } else if x >= last.x && y < last.h {
                    after
                } else {
                    0
                };
                let offset =
                    rect.offset + usize::from(y * rect.stride + x - rect.x) * usize::from(bpp);
                assert_eq!(
                    batch.bytes[offset..offset + usize::from(bpp)],
                    vec![value; usize::from(bpp)]
                );
            }
        }
    }
}

#[test]
fn a_frame_gets_every_batch_up_to_its_slot_whatever_the_quota() {
    let atlas = Atlas::new(4096);
    let made = backlog(&atlas, 6);
    // the frame draws slot 2: batches 0..=2 come, though the quota is zero
    let got = take(&atlas, made[2].0 + 1, 0);
    assert_eq!(slots(&got), vec![0, 1, 2]);
    // nothing else is asked for and the quota is zero: nothing more
    assert!(take(&atlas, 0, 0).is_empty());
    // a quota of one byte takes one batch: the quota is checked before
    // each, so a batch that starts under it is whole
    assert_eq!(slots(&take(&atlas, 0, 1)), vec![3]);
    // 100 KB covers one more 88 KB batch and starts under it for the next
    assert_eq!(slots(&take(&atlas, 0, 100_000)), vec![4, 5]);
    assert!(take(&atlas, 0, usize::MAX).is_empty());
}

#[test]
fn a_frame_that_draws_no_glyphs_is_bounded_by_the_quota_not_the_backlog() {
    let atlas = Atlas::new(4096);
    backlog(&atlas, 40);
    let quota = 256 * 1024;
    let mut frames = 0;
    let mut left = 40;
    while left > 0 {
        let got = take(&atlas, 0, quota);
        assert!(!got.is_empty(), "the backlog drains");
        assert!(got.len() <= 3, "{} batches in frame {frames}", got.len());
        left -= got.len();
        frames += 1;
    }
    assert!(
        frames > 10,
        "a backlog of 3.5 MB takes many frames: {frames}"
    );
}

#[test]
fn the_open_batch_joins_when_a_frame_needs_its_slot() {
    let atlas = Atlas::new(4096);
    // a 5x5 mask fits within the open batch
    let small = atlas.glyph(key(1), &mut filled(5, 5, 9));
    // no slot named and no quota: it stays where the workers fill it
    assert!(take(&atlas, 0, 0).is_empty());
    let got = take(&atlas, small.0 + 1, 0);
    assert_eq!(slots(&got), vec![small.0]);
    assert_eq!(got[0].new_pages.len(), 1);
    assert_eq!(got[0].rects.len(), 1);
    assert_eq!((got[0].rects[0].w, got[0].rects[0].h), (5, 5));
}

#[test]
fn the_open_batch_is_background_work_too() {
    let atlas = Atlas::new(4096);
    let small = atlas.glyph(key(1), &mut filled(5, 5, 9));
    // with quota to spare, a frame takes it so that upcoming rows land
    assert_eq!(slots(&take(&atlas, 0, 1024)), vec![small.0]);
}

#[test]
fn batches_apply_in_order_and_cover_each_slot_once() {
    let atlas = Atlas::new(4096);
    let made = backlog(&atlas, 8);
    let mut all = Vec::new();
    for _ in 0..8 {
        all.extend(take(&atlas, 0, 1));
    }
    assert_eq!(slots(&all), made.iter().map(|s| s.0).collect::<Vec<_>>());
    // pages are created once, in the first batch that needs them
    let pages: usize = all.iter().map(|b| b.new_pages.len()).sum();
    assert_eq!(u32::try_from(pages).ok(), Some(atlas.stats().pages));
}

#[test]
fn a_new_epoch_drops_the_batches_not_yet_taken() {
    // a full 256px mask stages 64 KiB and seals the batch. The next mask
    // cannot fit on the page, so it starts an epoch with that batch queued.
    let atlas = Atlas::with_page_limit(256, 1);
    atlas.glyph(key(1), &mut filled(256, 256, 1));
    let last = atlas.glyph(key(2), &mut filled(256, 256, 2));
    assert_eq!(atlas.epoch(), 1);
    let got = take(&atlas, 0, usize::MAX);
    // the old epoch's pixels never reach a renderer; the new one resets it
    assert_eq!(got.len(), 1);
    assert!(got[0].reset);
    assert_eq!((got[0].epoch, got[0].slot_base), (1, last.0));
    assert_eq!(slots(&got), vec![last.0]);
}

#[test]
fn take_updates_still_hands_over_everything_copied_tightly() {
    let atlas = Atlas::new(4096);
    backlog(&atlas, 3);
    atlas.glyph(key(9), &mut filled(5, 5, 9));
    let mut up = AtlasUpdates::default();
    atlas.take_updates(&mut up);
    assert_eq!(up.entries.len(), 4);
    assert_eq!(up.rects.len(), 4);
    assert_eq!(up.bytes.len(), 3 * 1600 + 25);
    assert!(up.rects.iter().all(|r| r.stride == r.w));
}
