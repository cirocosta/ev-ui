use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{Arena, COLLECT_BATCH, Frame, REPLAY_HANDOFF};
use crate::arena::{Completed, FrameReclaims, HeapBlocks};
use crate::chunk::{Chunk, ChunkBuilder};
use crate::frame::Slot;
use crate::geom::Size;
use crate::instance::Instance;

fn chunk(arena: &Arena, count: usize) -> Chunk {
    let mut builder = ChunkBuilder::new();
    for _ in 0..count {
        builder.back(Instance::default());
    }
    builder.finish(Size::default(), arena)
}

fn draw(chunks: &[Chunk]) -> Frame {
    let mut frame = Frame::new();
    let slot = frame.slot(Slot::default());
    for chunk in chunks {
        frame.draw(chunk, slot);
    }
    frame
}

#[cfg(target_pointer_width = "64")]
#[test]
fn tickets_fit_the_existing_lease_and_release_entry_padding() {
    use super::{Lease, Owner};
    use crate::arena::Range;

    assert_eq!(size_of::<Lease>(), size_of::<(Arena, Range)>());
    assert_eq!(size_of::<(u64, Range, u32)>(), size_of::<(u64, Range)>());
    assert_eq!(size_of::<Owner>(), 16);
}

#[test]
fn a_stale_last_ticket_wakes_the_worker_and_preserves_prior_readers() {
    let arena = Arena::new(Arc::new(HeapBlocks::new()), 512);
    let mut chunks: Vec<_> = (0..=COLLECT_BATCH).map(|_| chunk(&arena, 1)).collect();
    let stale = draw(&chunks);
    let valid = draw(&chunks[..COLLECT_BATCH]);
    assert_eq!(arena.begin_submission(&stale), Ok(1));
    drop(chunks.pop());
    assert_eq!(arena.begin_frame(), 2);
    arena.collect(Completed::new(2));
    assert_eq!(arena.stats().pending, 0);

    drop(chunks);
    assert_eq!(arena.begin_frame(), 3);
    assert_eq!(arena.begin_submission(&valid), Ok(4));
    let other = arena.clone();
    REPLAY_HANDOFF.set(Some(Box::new(move || {
        // serial 3 covers all the pending releases but the first 256
        // still have reader 4 and are tentatively reserved a second time.
        other.collect(Completed::new(3));
        let start = Instant::now();
        while !other.inner.shared.state.lock().waiting_for_replay {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::yield_now();
        }
    })));
    assert!(arena.begin_submission(&stale).is_err());
    arena.wait_for_reclaims();
    assert_eq!(arena.stats().pending, COLLECT_BATCH as u64);
    assert_eq!(arena.reclaim_stats().worker_reclaims, 0);
    arena.collect(Completed::new(4));
    assert_eq!(arena.stats().pending, 0);
    assert_eq!(arena.begin_frame(), 5, "rejected replay took a serial");
}

#[test]
fn losing_the_first_of_many_ranges_invalidates_the_whole_chunk() {
    let arena = Arena::new(Arc::new(HeapBlocks::new()), 1);
    let _held = arena.hold_reclaimer();
    let frame = draw(&[chunk(&arena, COLLECT_BATCH + 1)]);
    assert_eq!(arena.begin_submission(&frame), Ok(1));
    arena.collect(Completed::new(1));
    assert_eq!(arena.stats().pending, 1);
    assert!(arena.begin_submission(&frame).is_err());
    let new = draw(&[chunk(&arena, 1)]);
    assert_ne!(new.owners[0] >> 32, frame.owners[0] >> 32);
    arena.collect(Completed::new(1));
    assert_eq!(arena.stats().pending, 1, "newer release retired too early");
}

#[test]
fn deferrals_spend_the_frame_and_growth_budgets_without_counting_as_frees() {
    let arena = Arena::new(Arc::new(HeapBlocks::new()), 1);
    let _held = arena.hold_reclaimer();
    let frame = draw(&[chunk(&arena, 3 * COLLECT_BATCH)]);
    assert_eq!(arena.begin_submission(&frame), Ok(1));
    assert_eq!(arena.begin_submission(&frame), Ok(2));
    for _ in 0..2 {
        arena.collect_frame(Completed::new(1), &frame.reclaims);
        assert_eq!(arena.reclaim_stats().frame_reclaims, 0);
        assert_eq!(arena.reclaim_stats().eligible, 2 * COLLECT_BATCH);
    }
    let mut st = arena.inner.shared.state.lock();
    let end = st.growth_end();
    for _ in 0..2 {
        assert!(st.reclaim_for_growth(end, 1));
    }
    assert!(!st.reclaim_for_growth(end, 1));
    assert_eq!(st.visited, end);
    assert_eq!(st.reclaims.growth_reclaims, 0);
    drop(st);
    assert_eq!(arena.stats().pending, 3 * COLLECT_BATCH as u64);
    arena.collect(Completed::new(2));
    assert_eq!(arena.reclaim_stats().frame_reclaims, COLLECT_BATCH);
}

#[test]
fn discard_proof_belongs_only_to_the_ranges_already_queued() {
    let arena = Arena::new(Arc::new(HeapBlocks::new()), 2);
    let old = draw(&[chunk(&arena, 1)]);
    arena.collect_after_discard(Completed::new(0), &FrameReclaims::default());
    let new = draw(&[chunk(&arena, 1)]);
    assert_eq!(old.back(), new.back());
    assert!(arena.begin_submission(&old).is_err());
    assert_eq!(arena.begin_submission(&new), Ok(1));
    arena.collect_after_discard(Completed::new(0), &FrameReclaims::default());
    assert_eq!(arena.stats().pending, 1);
    assert_eq!(arena.begin_submission(&new), Ok(2));
    arena.collect(Completed::new(1));
    assert_eq!(arena.stats().pending, 1);
    arena.collect(Completed::new(2));
    assert_eq!(arena.stats().pending, 0);
}
