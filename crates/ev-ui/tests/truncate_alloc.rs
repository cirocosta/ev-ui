//! What a truncated label allocates when its width changes: the new
//! lines it keeps, and no scratch beside them.
//!
//! This is its own test target, not a module of the combined binary: it
//! installs a global allocator that counts allocations, which no other
//! test may share.

#[path = "ui/common/mod.rs"]
mod common;

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use common::Rig;
use ev_draw::color::Paint;
use ev_draw::text::{FixedShaper, FontId, TextStyle};
use ev_gauge::alloc::{Counting, thread_counts};
use ev_host::Event;
use ev_ui::{Id, Sizing, Style, Truncate, Ui};

#[global_allocator]
static ALLOC: Counting = Counting;

/// What cutting a label again for a new width allocates, measured: the
/// frame's other work is the same before and after the scratch went.
const CUT: u64 = 3;

fn style() -> TextStyle {
    TextStyle {
        font: FontId(0),
        size: 10.0,
        line_height: 12.0,
        paint: Paint::indexed(3),
        underline: false,
        strike: false,
        background: None,
    }
}

#[test]
fn a_truncated_label_cut_for_a_new_width_allocates_only_its_lines() {
    for mode in [Truncate::End, Truncate::Middle] {
        let width = Rc::new(Cell::new(40.0f32));
        let w = Rc::clone(&width);
        let mut rig = Rig::with_shaper(
            400.0,
            100.0,
            1.0,
            Arc::new(FixedShaper),
            move |ui: &mut Ui| {
                let boxed = Style::row().size(Sizing::Fixed(w.get()), Sizing::Fixed(20.0));
                ui.container(Id::new("box"), &boxed, |ui| {
                    ui.label_truncating(Id::new("title"), "abcdefghijklmnop", &style(), mode);
                });
            },
        );
        // the first cuts at each width warm the frame's own buffers
        for px in [40.0, 30.0, 40.0, 30.0] {
            width.set(px);
            rig.send(Event::Visibility(true));
            rig.settle();
        }
        width.set(40.0);
        rig.send(Event::Visibility(true));
        let before = thread_counts().0;
        rig.settle();
        let allocs = thread_counts().0 - before;
        assert!(
            allocs <= CUT,
            "{mode:?}: {allocs} allocations, at most {CUT}"
        );
    }
}
