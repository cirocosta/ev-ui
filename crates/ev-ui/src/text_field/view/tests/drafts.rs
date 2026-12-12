//! deterministic foreground and worker interleavings.

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_host::Waker;

use super::*;
use crate::frame_wake::{FrameWake, FrameWakes};

fn lane() -> Pool {
    Pool::inline(
        Arc::new(FixedShaper),
        Atlas::default(),
        Arena::new(Arc::new(HeapBlocks::new()), 64),
    )
}

fn ticket(frames: &FrameWakes) -> FrameWake {
    frames.begin(Waker::new(Arc::default(), Arc::new(|| {})))
}

fn draft() -> TextFieldStyle {
    let mut field = style();
    field.max_lines = 4;
    field.text.line_height = 23.0;
    field
}

#[test]
fn the_byte_budgets_limit_both_the_snapshot_and_each_step() {
    let pool = lane();
    let frames = FrameWakes::default();
    let mut text = buf(&("a".repeat(1023) + "\n").repeat(300));
    let mut layout = Layout::default();
    let mut scroll = 0.0;
    layout.ensure(
        &mut text,
        1,
        &draft(),
        Some(10000.0),
        &FixedShaper,
        Mask::Plain,
    );
    jump(&mut layout, &mut text, 299, &mut scroll);
    let first = ticket(&frames);
    layout.progress(source(&text), &mut scroll, 92.0, Some((&pool, &first)));
    // two 1023-byte rows per step and 64 rows per snapshot.
    assert_eq!(pool.run_pending(1000), 32);
    assert!(frames.take());
    let current = ticket(&frames);
    layout.progress(source(&text), &mut scroll, 92.0, Some((&pool, &current)));
    assert!(layout.paras.get(63).is_some());
    assert!(layout.paras.get(64).is_none());
}

fn jump(layout: &mut Layout, text: &mut Buffer, k: usize, scroll: &mut f32) {
    text.head = layout.paras.entry(k).start;
    text.anchor = text.head;
    layout.forget_anchor();
    *scroll = layout.paras.entry(k).top - 7.0;
    layout.prepare(
        source(text),
        Affinity::Downstream,
        scroll,
        92.0,
        92.0,
        false,
    );
}

#[test]
fn a_delayed_height_batch_uses_the_current_anchor_in_either_order() {
    // only the first twenty rows wrap. the worker receives no scroll
    // state. a selection change alone leaves its snapshot valid.
    for ready_before_jump in [true, false] {
        let pool = lane();
        let frames = FrameWakes::default();
        let mut text = buf(&("0123456789\n".repeat(20) + &"z\n".repeat(500)));
        let mut layout = Layout::default();
        layout.ensure(
            &mut text,
            1,
            &draft(),
            Some(36.0),
            &FixedShaper,
            Mask::Plain,
        );
        layout.rewrap(source(&text), 20..21);
        let mut scroll = 0.0;
        jump(&mut layout, &mut text, 100, &mut scroll);
        assert_eq!(scroll, 2293.0);
        let first = ticket(&frames);
        let next = layout.progress(source(&text), &mut scroll, 92.0, Some((&pool, &first)));
        assert_eq!(next, (Work::default(), false));
        assert_eq!(pool.queued(), 1);
        if ready_before_jump {
            assert_eq!(pool.run_pending(10), 2);
            assert!(frames.take());
        }
        let current = ticket(&frames);
        jump(&mut layout, &mut text, 400, &mut scroll);
        assert_eq!(scroll, 9193.0);
        if !ready_before_jump {
            let next = layout.progress(source(&text), &mut scroll, 92.0, Some((&pool, &current)));
            assert_eq!(next, (Work::default(), false));
            assert_eq!(pool.run_pending(10), 2);
            assert!(frames.take());
        }
        let adopt = ticket(&frames);
        layout.progress(source(&text), &mut scroll, 92.0, Some((&pool, &adopt)));
        assert_eq!(scroll, 9653.0);
        assert_eq!(
            layout.caret(text.head, Affinity::Downstream).y - scroll,
            7.0
        );
        assert_eq!(layout.index_at(Point::new(0.0, scroll + 8.0)).0, text.head);
        assert_eq!(layout.para(19).height, 46.0);
    }
}

#[test]
fn a_partial_result_skips_foreground_rows_and_converges_to_exact_layout() {
    let pool = lane();
    let mut frames = FrameWakes::default();
    let mut text = buf(&"one\nabcdefghij\n界ab\n\n".repeat(800));
    let mut layout = Layout::default();
    let width = Some(36.0);
    layout.ensure(&mut text, 1, &draft(), width, &FixedShaper, Mask::Plain);
    let mut scroll = 0.0;
    jump(&mut layout, &mut text, 3000, &mut scroll);
    let first = ticket(&frames);
    layout.progress(source(&text), &mut scroll, 92.0, Some((&pool, &first)));
    assert_eq!(pool.run_pending(1), 1);
    assert!(!frames.take());
    // the field disappears before the next step. no stale signal.
    frames.set_visible(false);
    assert_eq!(pool.run_pending(100), 1);
    assert!(!frames.take());
    frames.set_visible(true);
    layout.rewrap(source(&text), 4..5);
    let saved = Arc::clone(&layout.para(4).shaped);
    let mut callbacks = 0;
    loop {
        let now = ticket(&frames);
        let (work, redraw) = layout.progress(source(&text), &mut scroll, 92.0, Some((&pool, &now)));
        assert!(!redraw);
        assert_eq!(work.shaped, 0);
        assert_eq!(
            layout.caret(text.head, Affinity::Downstream).y - scroll,
            7.0
        );
        if callbacks == 0 {
            assert!(layout.paras.get(15).is_some());
            assert!(layout.paras.get(16).is_none());
        }
        if !layout.pending() {
            break;
        }
        assert_eq!(pool.queued(), 1);
        assert!(pool.run_pending(1000) > 0);
        assert!(frames.take());
        callbacks += 1;
        assert!(callbacks <= 5);
    }
    assert!(!frames.take());
    assert_eq!(pool.queued(), 0);
    assert!(Arc::ptr_eq(&saved, &layout.para(4).shaped));
    let mut eager = Layout::default();
    let mut field = draft();
    field.max_lines = u32::MAX;
    eager.ensure(&mut text, 1, &field, width, &FixedShaper, Mask::Plain);
    for k in 0..layout.len() {
        let (p, q) = (layout.para(k), eager.para(k));
        assert_eq!(
            (p.start, p.len, p.top, p.height),
            (q.start, q.len, q.top, q.height)
        );
        assert_eq!(p.lines.lines, q.lines.lines);
        assert_eq!(p.shaped.glyphs(), q.shaped.glyphs());
    }
}

#[test]
fn an_unchanged_run_moves_with_an_earlier_edit() {
    let pool = lane();
    let frames = FrameWakes::default();
    let mut text = buf(&("a\n".repeat(4) + "different\n" + &"b\n".repeat(2000)));
    let mut layout = Layout::default();
    let mut scroll = 0.0;
    let width = Some(36.0);
    layout.ensure(&mut text, 1, &draft(), width, &FixedShaper, Mask::Plain);
    jump(&mut layout, &mut text, 0, &mut scroll);
    let first = ticket(&frames);
    layout.progress(source(&text), &mut scroll, 92.0, Some((&pool, &first)));
    assert!(layout.paras.get(4).is_none());
    text.splice(0..0, "xx\n");
    layout.ensure(&mut text, 2, &draft(), width, &FixedShaper, Mask::Plain);
    assert!(layout.batch.is_some());
    assert_eq!(pool.run_pending(100), 64);
    assert!(frames.take());
    let current = ticket(&frames);
    jump(&mut layout, &mut text, 0, &mut scroll);
    layout.progress(source(&text), &mut scroll, 92.0, Some((&pool, &current)));
    assert_eq!(layout.para(4).height, 23.0);
    assert_eq!(layout.para(5).height, 46.0);
    assert_eq!(layout.para(5).shaped.glyphs().len(), 9);
    assert!(layout.paras.get(1028).is_some());
    assert!(layout.paras.get(1029).is_none());
}

#[test]
fn changed_inputs_or_closure_discard_a_late_batch_without_waking() {
    for change in [
        "width", "style", "edit", "mark", "replace", "secret", "close",
    ] {
        let pool = lane();
        let frames = FrameWakes::default();
        let mut text = buf(&"line\n".repeat(1300));
        let mut layout = Layout::default();
        let mut scroll = 0.0;
        let mut width = Some(36.0);
        let mut field = draft();
        let mut mask = Mask::Plain;
        layout.ensure(&mut text, 1, &field, width, &FixedShaper, mask);
        jump(&mut layout, &mut text, 1200, &mut scroll);
        let first = ticket(&frames);
        layout.progress(source(&text), &mut scroll, 92.0, Some((&pool, &first)));
        assert_eq!(pool.run_pending(1), 1);
        let mut rev = 1;
        match change {
            "width" => width = Some(48.0),
            "style" => field.text.size += 2.0,
            "secret" => mask = Mask::Bullets,
            "edit" => {
                text.splice(6..6, "yy");
                rev += 1;
            }
            "mark" => {
                text.comp = Some(6..8);
                rev += 1;
            }
            "replace" => {
                text.splice(0..text.len(), "replacement");
                rev += 1;
            }
            "close" => {}
            _ => unreachable!(),
        }
        if change == "close" {
            drop(layout);
        } else {
            layout.ensure(&mut text, rev, &field, width, &FixedShaper, mask);
            assert!(layout.batch.is_none(), "{change}");
        }
        assert_eq!(pool.run_pending(100), 1, "{change}");
        assert!(!frames.take(), "{change}");
    }
}
