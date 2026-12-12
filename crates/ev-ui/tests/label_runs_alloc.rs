//! Shaping a truncating label again (its text changed) builds its style
//! runs without a heap allocation when nothing in it is marked: the one
//! run lives on the stack. A marked label keeps its runs in a scratch
//! buffer that the cache reuses.
//!
//! This is its own test target, not a module of the combined binary: it
//! installs a global allocator that counts allocations, which no other
//! test may share.

#[path = "ui/common/mod.rs"]
mod common;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use common::Rig;
use ev_draw::color::Paint;
use ev_draw::text::{FontId, TextStyle};
use ev_gauge::alloc::{Counting, thread_counts};
use ev_host::Event;
use ev_ui::{Id, Sizing, Style, Ui};

#[global_allocator]
static ALLOC: Counting = Counting;

fn style(paint: u8) -> TextStyle {
    TextStyle {
        font: FontId(0),
        size: 10.0,
        line_height: 12.0,
        paint: Paint::indexed(paint),
        underline: false,
        strike: false,
        background: None,
    }
}

/// What a frame that shapes `text` again allocates, with `marks` on it.
fn reshape_allocations(marks: &'static [std::ops::Range<usize>]) -> Vec<u64> {
    let text = Rc::new(RefCell::new(String::from("abcdefghijklmnop")));
    let flip = Rc::new(Cell::new(false));
    let (t, f) = (Rc::clone(&text), Rc::clone(&flip));
    let mut rig = Rig::new(400.0, 100.0, 1.0, move |ui: &mut Ui| {
        let boxed = Style::row().size(Sizing::Fixed(60.0), Sizing::Fixed(20.0));
        ui.container(Id::new("box"), &boxed, |ui| {
            let text = t.borrow();
            if marks.is_empty() {
                ui.label_truncated(Id::new("t"), &text, &style(3));
            } else {
                ui.label_marked(Id::new("t"), &text, &style(3), marks, &style(5));
            }
            f.set(!f.get());
        });
    });
    let mut counts = Vec::new();
    for round in 0..6 {
        // another text of the same length: shaped again every frame
        *text.borrow_mut() = if round % 2 == 0 {
            "ponmlkjihgfedcba".into()
        } else {
            "abcdefghijklmnop".into()
        };
        let before = thread_counts().0;
        rig.send(Event::Visibility(true));
        rig.settle();
        counts.push(thread_counts().0 - before);
    }
    counts
}

/// What shaping a sixteen glyph truncating label again allocates once
/// the cache is warm: the shaper's own vectors and the cut points. The
/// style runs are not among them. A marked label shapes the same glyphs
/// and costs no more once its scratch buffer has grown.
const RESHAPE: u64 = 22;

#[test]
fn an_unmarked_reshape_makes_its_runs_on_the_stack() {
    let plain = reshape_allocations(&[]);
    assert!(plain[2..].iter().all(|&n| n <= RESHAPE), "{plain:?}");
}

#[test]
fn a_marked_reshape_reuses_its_scratch_runs() {
    let marked = reshape_allocations(&[2..5, 9..11]);
    assert!(marked[2..].iter().all(|&n| n <= RESHAPE), "{marked:?}");
}
