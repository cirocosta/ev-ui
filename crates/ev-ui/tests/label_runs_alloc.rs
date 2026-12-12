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

use std::cell::RefCell;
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

// fresh shapes include the cache key and glyph storage. a hit needs
// only cut points, lines and the rebuilt chunk's placed texts.
const RESHAPE: u64 = 22;
const REUSE: u64 = 7;

fn check_allocations(marks: &'static [std::ops::Range<usize>]) {
    let text = Rc::new(RefCell::new(String::from("abcdefghijklmnop")));
    let t = Rc::clone(&text);
    let mut rig = Rig::new(400.0, 100.0, 1.0, move |ui: &mut Ui| {
        let boxed = Style::row().size(Sizing::Fixed(60.0), Sizing::Fixed(20.0));
        ui.container(Id::new("box"), &boxed, |ui| {
            let text = t.borrow();
            if marks.is_empty() {
                ui.label_truncated(Id::new("t"), &text, &style(3));
            } else {
                ui.label_marked(Id::new("t"), &text, &style(3), marks, &style(5));
            }
        });
    });
    let mut counts = Vec::new();
    for _ in 0..16 {
        // rotate the visible prefix. seven fresh shapes, then only hits.
        let first = text.borrow_mut().remove(0);
        text.borrow_mut().insert(7, first);
        let before = thread_counts().0;
        rig.send(Event::Visibility(true));
        rig.settle();
        counts.push(thread_counts().0 - before);
    }
    // the first two frames also grow the driver's own buffers.
    assert!(counts[2..7].iter().all(|&n| n <= RESHAPE), "{counts:?}");
    assert!(counts[7..].iter().all(|&n| n <= REUSE), "{counts:?}");
}

#[test]
fn an_unmarked_reshape_makes_its_runs_on_the_stack() {
    check_allocations(&[]);
}

#[test]
fn a_marked_reshape_reuses_its_scratch_runs() {
    check_allocations(&[2..5, 9..11]);
}
