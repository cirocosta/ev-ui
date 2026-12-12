//! isolate the process-wide mark switch and the counting allocator.

use std::sync::Arc;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::chunk::{ChunkBuilder, ImageContent, MarkKind, set_trace};
use ev_draw::frame::{Frame, Slot};
use ev_draw::geom::{Point, Rect, Size};
use ev_draw::image::{ImageDraw, ImageKey, ImageStore};
use ev_gauge::alloc::{Counting, thread_counts};

#[global_allocator]
static ALLOC: Counting = Counting;

#[test]
fn replacing_image_tables_reuses_storage_and_releases_only_retired_owners() {
    let arena = Arena::new(Arc::new(HeapBlocks::new()), 64);
    let store = ImageStore::new();
    let size = Size::new(48.0, 48.0);
    let rect = Rect::new(0.0, 0.0, 16.0, 16.0);
    set_trace(true);
    let mut builder = ChunkBuilder::new();
    set_trace(false);
    let add = |b: &mut ChunkBuilder, key: ImageKey| {
        let register = |key| {
            store
                .register_scoped(key, None, |_| unreachable!())
                .unwrap()
        };
        b.hit(rect, key.0);
        b.image(ImageDraw::new(rect, key));
        b.keep_image(register(key));
        b.keep_image(register(ImageKey(3)));
        b.set_image_content(ImageContent {
            key,
            size,
            raster: [16, 16, 1, 1],
            factor: 1.0,
            first: 0,
            layout: Arc::new(key),
        });
    };
    builder.shift(20.0);
    builder.mark_conditional_copy();
    add(&mut builder, ImageKey(1));
    let old = builder.finish(size, &arena);
    let mut frame = Frame::new();
    let slot = frame.slot(Slot::default());
    frame.draw(&old, slot);
    assert!(old.conditional_copy());
    assert!(store.contains(ImageKey(1)));

    add(&mut builder, ImageKey(2));
    let before = thread_counts();
    let new = builder.finish_reusing(size, &arena, Some(old));
    assert_eq!(thread_counts(), before);
    assert!(!store.contains(ImageKey(1)));
    assert!(store.contains(ImageKey(2)));
    assert!(store.contains(ImageKey(3)));
    assert_eq!(frame.image_draws()[0].0.key, ImageKey(1));
    assert_eq!(new.images(), &[ImageDraw::new(rect, ImageKey(2))]);
    assert_eq!(new.image_content().unwrap().key, ImageKey(2));
    assert_eq!(new.hit(Point::new(2.0, 2.0)), Some(2));
    assert_eq!(new.hit_rect(1), None);
    assert_eq!(new.marks()[0].kind, MarkKind::Image);
    assert_eq!(new.marks()[0].rect, rect);
    assert!(!new.conditional_copy());

    let empty = builder.finish_reusing(Size::default(), &arena, Some(new));
    assert_eq!(empty.images(), []);
    assert!(empty.image_content().is_none());
    assert_eq!(empty.marks(), []);
    assert_eq!(empty.hit_rect(2), None);
    assert!(!store.contains(ImageKey(2)));
    assert!(!store.contains(ImageKey(3)));
}
