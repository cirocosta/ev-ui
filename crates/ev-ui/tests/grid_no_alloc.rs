//! A steady frame of a grid allocates nothing, and neither does a frame
//! that only blinks the cursor or scrolls through lines already built.
//!
//! This is its own test target, not a module of the combined binary: it
//! installs a global allocator that counts allocations, which no other
//! test may share.

// tests build their fixtures with plain arithmetic
#![allow(clippy::cast_precision_loss)]

#[path = "ui/common/mod.rs"]
mod common;
#[path = "ui/grid_support/mod.rs"]
mod grid_support;

use std::time::Duration;

use common::events::{pointer_with, resized, scroll};
use ev_gauge::alloc::{Counting, thread_counts};
use ev_host::{Modifiers, PointerKind};
use ev_ui::grid::CursorShape;
use grid_support::{Grid, Lines, cursor};

#[global_allocator]
static ALLOC: Counting = Counting;

fn allocations(work: impl FnOnce()) -> u64 {
    let before = thread_counts().0;
    work();
    thread_counts().0 - before
}

fn fixture() -> Grid {
    let mut lines = Lines::numbered(200);
    lines.cursor = cursor(199, 4, CursorShape::Block);
    let mut g = Grid::quiet(lines);
    g.focus();
    // the buffers reach their final size
    for _ in 0..30 {
        g.refresh();
    }
    g
}

#[test]
fn a_steady_frame_allocates_nothing() {
    let mut g = fixture();
    for round in 0..20 {
        let n = allocations(|| g.refresh());
        assert_eq!(n, 0, "round {round}: a steady frame allocated");
    }
}

#[test]
fn replacing_a_chunk_already_drawn_this_frame_allocates_nothing() {
    let mut lines = Lines::texts(&["a", "bc", "def"]);
    lines.lines[2].id = 1;
    lines.lines[2].rev = 2;
    let mut g = Grid::quiet(lines);
    for _ in 0..8 {
        g.refresh();
    }
    for _ in 0..20 {
        let before = g.built();
        assert_eq!(allocations(|| g.refresh()), 0);
        assert_eq!(g.built(), before + 2);
    }
}

#[test]
fn rebuilding_the_ascii_table_does_not_allocate_per_glyph() {
    fn rebuild(text: &str, distinct: u64) -> u64 {
        let mut g = Grid::quiet(Lines::texts(&[text]));
        // returning to scale 1 rebuilds the grid's tables with warm
        // shape and atlas caches. both lines draw the same glyph count.
        g.send(resized(300.0, 200.0, 2.0));
        let misses = g.atlas.stats().misses;
        let built = g.built();
        let count = allocations(|| g.send(resized(300.0, 200.0, 1.0)));
        assert_eq!(g.built(), built + 1);
        assert_eq!(g.view.borrow().stats().shaped, distinct);
        assert_eq!(g.atlas.stats().misses, misses);
        count
    }
    assert_eq!(
        rebuild("abcdefghijklmnopqrstuvwxyz", 26),
        rebuild("aaaaaaaaaaaaaaaaaaaaaaaaaa", 1)
    );
}

#[test]
fn a_frame_that_only_blinks_the_cursor_allocates_nothing() {
    let mut g = fixture();
    for round in 0..8 {
        g.rig.script.advance(Duration::from_millis(540));
        let n = allocations(|| {
            g.settle();
        });
        assert_eq!(n, 0, "blink {round} allocated");
    }
}

#[test]
fn scrolling_through_built_lines_allocates_nothing() {
    let mut g = fixture();
    // up and down over lines whose chunks are kept
    for _ in 0..6 {
        g.send(scroll(10.0, 10.0, 0.0, 28.0));
    }
    for _ in 0..6 {
        g.send(scroll(10.0, 10.0, 0.0, -28.0));
    }
    for round in 0..6 {
        let n = allocations(|| {
            g.send(scroll(10.0, 10.0, 0.0, 28.0));
        });
        assert_eq!(n, 0, "scroll up {round} allocated");
    }
    for round in 0..6 {
        let n = allocations(|| {
            g.send(scroll(10.0, 10.0, 0.0, -28.0));
        });
        assert_eq!(n, 0, "scroll down {round} allocated");
    }
}

#[test]
fn a_selection_drag_allocates_only_what_the_toolkits_pointer_path_does() {
    let mut g = fixture();
    g.send(pointer_with(
        PointerKind::Down,
        7.0,
        7.0,
        1,
        Modifiers::NONE,
    ));
    for round in 0..5 {
        let n = allocations(|| {
            g.send(pointer_with(
                PointerKind::Moved,
                40.0 + round as f32 * 6.0,
                60.0,
                1,
                Modifiers::NONE,
            ));
        });
        // not zero, and not the grid's alone: the toolkit's pointer path
        // (the event queue and the drag state) allocates too, which this
        // bound keeps from growing
        assert!(n <= 4, "drag step {round} allocated {n} times");
    }
}
