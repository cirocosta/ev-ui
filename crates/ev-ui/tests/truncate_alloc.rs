//! A warmed label can reflow or move its ellipsis without allocating.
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
fn reflowing_a_warm_label_allocates_nothing() {
    let words = "abc def ghi jkl mno";
    // hanging spaces inflate the estimate even with just one or two lines.
    let spaces = " ".repeat(1024);
    for (mode, text) in [
        (Truncate::None, words.to_owned()),
        (Truncate::None, format!("x{spaces}")),
        (Truncate::None, format!("abc de{spaces}")),
        (Truncate::End, words.to_owned()),
        (Truncate::Middle, words.to_owned()),
    ] {
        let bytes = text.len();
        let width = Rc::new(Cell::new(40.0f32));
        let w = Rc::clone(&width);
        let mut rig = Rig::with_shaper(
            400.0,
            100.0,
            1.0,
            Arc::new(FixedShaper),
            move |ui: &mut Ui| {
                let boxed = Style::column().size(Sizing::Fixed(w.get()), Sizing::FIT);
                ui.container(Id::new("box"), &boxed, |ui| {
                    let id = Id::new("title");
                    if mode == Truncate::None {
                        ui.label(id, &text, &style(), true);
                    } else {
                        ui.label_truncating(id, &text, &style(), mode);
                    }
                });
            },
        );
        // warm both widths before counting
        for px in [40.0, 30.0, 40.0, 30.0] {
            width.set(px);
            rig.send(Event::Visibility(true));
            rig.settle();
        }
        for px in [40.0, 30.0] {
            width.set(px);
            rig.send(Event::Visibility(true));
            let before = thread_counts().0;
            let frames = rig.settle();
            let allocs = thread_counts().0 - before;
            let stats = rig.stats();
            assert_eq!(frames, 1);
            assert_eq!((stats.texts_shaped, stats.texts_wrapped), (0, 1));
            assert_eq!(allocs, 0, "{mode:?}, {bytes} bytes at {px}");
        }
    }
}

#[test]
#[ignore = "release benchmark"]
fn width_changes_with_thirty_two_end_truncated_labels() {
    use std::time::Instant;
    let samples = std::env::var("EV_UI_TRUNCATE_SAMPLES")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(1000);
    assert!(samples >= 100);
    for chars in [32, 128, 512, 4096, 16384] {
        let text = "x".repeat(chars);
        let width = Rc::new(Cell::new(80.0f32));
        let w = Rc::clone(&width);
        let mut rig = Rig::with_shaper(
            800.0,
            1200.0,
            1.0,
            Arc::new(FixedShaper),
            move |ui: &mut Ui| {
                let boxed = Style::column().size(Sizing::Fixed(w.get()), Sizing::FIT);
                ui.container(Id::new("box"), &boxed, |ui| {
                    for row in 0..32 {
                        ui.label_truncating(
                            Id::new("row").with(row),
                            &text,
                            &style(),
                            Truncate::End,
                        );
                    }
                });
            },
        );
        let mut times = Vec::with_capacity(samples);
        let mut allocations = Vec::with_capacity(samples);
        for i in 0..samples + 100 {
            width.set(80.0 + f32::from(u16::try_from(i % 13).unwrap()) * 0.5);
            rig.send(Event::Visibility(true));
            let before = thread_counts().0;
            let start = Instant::now();
            let frames = rig.settle();
            let elapsed = start.elapsed().as_nanos();
            let allocs = thread_counts().0 - before;
            if i >= 100 {
                assert_eq!(frames, 1);
                assert_eq!(rig.script.handler().stats().texts_wrapped, 32);
                assert_eq!(rig.script.handler().stats().texts_shaped, 0);
                times.push(elapsed);
                allocations.push(allocs);
            }
        }
        times.sort_unstable();
        allocations.sort_unstable();
        println!(
            "frame {chars} {} {} {} allocs {}",
            times[samples / 2],
            times[samples * 95 / 100],
            times[samples * 99 / 100],
            allocations[samples / 2]
        );
    }
}
