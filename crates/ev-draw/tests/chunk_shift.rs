//! `ChunkBuilder::shift`: what is added after it lands lower, instances
//! (also those put under others later), hit regions and images alike,
//! and a finished chunk starts from no shift again.

use std::sync::Arc;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::chunk::ChunkBuilder;
use ev_draw::color::Paint;
use ev_draw::geom::{Point, Rect, Size};
use ev_draw::instance::Instance;

fn quad(y: f32) -> Instance {
    Instance::quad(Rect::new(1.0, y, 30.0, 10.0), Paint::indexed(1))
}

#[test]
fn a_shift_moves_what_follows_and_resets_when_the_chunk_ends() {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 2);
    let mut builder = ChunkBuilder::new();
    builder.back(quad(0.0));
    builder.shift(16.0);
    builder.back(quad(2.0));
    let mark = builder.back_len();
    builder.back(quad(4.0));
    builder.back_at(mark, [quad(6.0)]);
    builder.fore(quad(8.0));
    builder.hit(Rect::new(0.0, 1.0, 5.0, 5.0), 7);
    let chunk = builder.finish(Size::new(40.0, 60.0), &arena);
    let ys = |range| heap.read(range).into_iter().map(|i| i.rect().y);
    let back: Vec<f32> = chunk.back_ranges().flat_map(ys).collect();
    assert_eq!(back, [0.0, 18.0, 22.0, 20.0]);
    let fore: Vec<f32> = chunk.fore_ranges().flat_map(ys).collect();
    assert_eq!(fore, [24.0]);
    assert_eq!(chunk.hit(Point::new(2.0, 18.0)), Some(7));
    assert_eq!(chunk.hit(Point::new(2.0, 3.0)), None);
    // the next chunk is unshifted
    builder.back(quad(3.0));
    let next = builder.finish(Size::new(40.0, 20.0), &arena);
    assert!(next.back_ranges().flat_map(ys).eq([3.0]));
}
