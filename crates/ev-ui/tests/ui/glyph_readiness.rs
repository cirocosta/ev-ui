//! a worker may be descheduled between claiming a glyph and publishing it.

mod clip;
#[cfg(target_os = "macos")]
mod metal;

use std::sync::{Arc, mpsc};
use std::time::Duration;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::{Atlas, Bitmap, GlyphKey, GlyphSlot};
use ev_draw::color::Paint;
use ev_draw::geom::Point;
use ev_draw::text::{FixedShaper, FontId, FontMetrics, ShapedGlyph, Shaper, StyleRun, TextStyle};
use ev_host::{Event, Script};
use ev_ui::{Anchor, Id, Sizing, Style, TextFieldState};

use crate::common::{
    Rig, driver_shaped,
    events::{resized, scroll},
    field,
};

pub(crate) fn text() -> TextStyle {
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

pub(crate) fn hold(atlas: &Atlas, letter: char, size_q: u16) -> impl FnOnce() -> GlyphSlot + use<> {
    let key = GlyphKey {
        font: text().font,
        glyph: u32::from(letter),
        size_q,
        subpixel: 0,
    };
    hold_key(atlas.clone(), key, Arc::new(FixedShaper))
}

fn hold_key(atlas: Atlas, key: GlyphKey, shaper: Arc<dyn Shaper>) -> impl FnOnce() -> GlyphSlot {
    let (entered, ready) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    let producer = std::thread::spawn(move || {
        let mut released = false;
        let slot = atlas.glyph(key, &mut |bitmap| {
            entered.send(()).unwrap();
            // watchdog only. success requires the foreground to release us.
            released = resume.recv_timeout(Duration::from_secs(5)).is_ok();
            shaper.rasterize(key, bitmap);
        });
        (slot, released)
    });
    ready.recv().unwrap();
    move || {
        let _ = release.send(());
        let (slot, released) = producer.join().unwrap();
        assert!(released, "the frame waited for the held glyph producer");
        slot
    }
}

fn drawn(rig: &Rig) -> Vec<GlyphSlot> {
    rig.driver()
        .presenter()
        .0
        .resolved()
        .filter_map(|(i, _)| i.glyph_slot())
        .collect()
}

#[test]
fn a_visible_label_returns_before_publication_then_repaints_on_wake() {
    let atlas = Atlas::default();
    let release = hold(&atlas, 'k', 40);
    let mut rig = Rig::with_atlas(200.0, 100.0, 1.0, atlas.clone(), |ui| {
        ui.label(Id::new("pending"), "kk", &text(), false);
        ui.container(Id::new("other"), &Style::row().layer(), |ui| {
            ui.label(Id::new("ready"), "x ", &text(), false);
        });
    });
    let before = drawn(&rig);
    let slot = release();
    assert_eq!(before.len(), 1, "the other key paints immediately");
    assert!(!rig.wants_frame(), "waiting for publication must not poll");
    assert!(rig.script.wake_pending());
    assert!(!rig.script.wake_pending());
    assert_eq!(rig.settle(), 1);
    assert_eq!(drawn(&rig), [slot, slot, before[0]]);
    assert_eq!(rig.stats().layers_rebuilt, 1, "only the affected unit");
    assert_eq!(rig.stats().render.atlas_bytes, 6 * 10);
    assert_eq!(atlas.stats().misses, 3, "k, x and an empty space");
}

#[test]
fn a_reset_in_app_paint_after_publication_retries_the_stale_frame() {
    for floating in [false, true] {
        let atlas = Atlas::with_page_limit(16, 1);
        let release = hold(&atlas, 'k', 40);
        let mut rig = Rig::with_atlas(200.0, 100.0, 1.0, atlas.clone(), move |ui| {
            ui.label(Id::new("pending"), "k", &text(), false);
            if floating {
                ui.floating(
                    Id::new("float"),
                    Anchor::Point(Point::default()),
                    &Style::row(),
                    |_| {},
                );
            }
        });
        let mut once = Some(atlas.clone());
        let mut reset = move || {
            if let Some(atlas) = once.take() {
                for _ in 0..2 {
                    atlas.image(16, 16, &[0; 16 * 16 * 4]);
                }
            }
        };
        if floating {
            rig.app().paint_float = Some(Box::new(move |_, _| reset()));
        } else {
            rig.app().paint = Some(Box::new(move |_| reset()));
        }
        let first = release();
        assert!(rig.script.wake_pending());
        assert!(rig.frame());
        assert_eq!(atlas.entry(first).w, 0);
        assert_eq!(rig.settle(), 1, "late reset in float = {floating}");
        let visible = drawn(&rig);
        assert_eq!(visible.len(), 1);
        assert_eq!(atlas.entry(visible[0]).w, 6);
    }
}

#[test]
fn late_resets_are_bounded_and_skip_frames_with_no_atlas_demand() {
    for label in [false, true] {
        let atlas = Atlas::with_page_limit(16, 1);
        let mut rig = Rig::with_atlas(200.0, 100.0, 1.0, atlas.clone(), move |ui| {
            if label {
                ui.label(Id::new("x"), "x", &text(), false);
            }
        });
        rig.app().paint = Some(Box::new(move |_| {
            for _ in 0..2 {
                atlas.image(16, 16, &[0; 16 * 16 * 4]);
            }
        }));
        rig.send(Event::Visibility(true));
        if label {
            assert!((2..=4).contains(&rig.settle()));
        } else {
            assert_eq!(rig.settle(), 1);
        }
    }
}

#[test]
fn scale_a_b_a_drops_the_superseded_interest_and_rearms_the_current_one() {
    let atlas = Atlas::default();
    let a = hold(&atlas, 'k', 40);
    let b = hold(&atlas, 'k', 80);
    let mut rig = Rig::with_atlas(200.0, 100.0, 1.0, atlas, |ui| {
        ui.label(Id::new("pending"), "k", &text(), false);
    });
    for scale in [2.0, 1.0] {
        rig.send(resized(200.0, 100.0, scale));
        assert_eq!(rig.settle(), 1);
        assert_eq!(drawn(&rig), []);
    }
    b();
    assert!(!rig.script.wake_pending());
    let current = a();
    assert!(rig.script.wake_pending());
    assert_eq!(rig.settle(), 1);
    assert_eq!(drawn(&rig), [current]);
}

#[test]
fn reset_rearms_the_same_key_and_ignores_late_publication() {
    let atlas = Atlas::with_page_limit(16, 1);
    let old = hold(&atlas, 'k', 40);
    let mut rig = Rig::with_atlas(200.0, 100.0, 1.0, atlas.clone(), |ui| {
        ui.label(Id::new("pending"), "k", &text(), false);
    });
    for _ in 0..2 {
        atlas.image(16, 16, &[0; 16 * 16 * 4]);
    }
    let new = hold(&atlas, 'k', 40);
    assert!(rig.script.wake_pending(), "a reset invalidates the receipt");
    assert_eq!(rig.settle(), 1);
    assert_eq!(drawn(&rig), []);
    old();
    assert!(!rig.script.wake_pending());
    let current = new();
    assert!(rig.script.wake_pending());
    assert_eq!(rig.settle(), 1);
    assert_eq!(drawn(&rig), [current]);
}

#[test]
fn clipped_content_does_not_request_a_frame_and_is_fresh_when_revealed() {
    let atlas = Atlas::default();
    let release = hold(&atlas, 'k', 40);
    let mut rig = Rig::with_atlas(200.0, 100.0, 1.0, atlas, |ui| {
        ui.container(
            Id::new("panel"),
            &Style::column().width(Sizing::Fixed(0.0)).clip(),
            |ui| {
                ui.label(Id::new("pending"), "k", &text(), false);
            },
        );
    });
    let slot = release();
    assert!(!rig.script.wake_pending());
    rig.app().build = Box::new(|ui| {
        ui.container(
            Id::new("panel"),
            &Style::column().width(Sizing::Fixed(100.0)).clip(),
            |ui| {
                ui.label(Id::new("pending"), "k", &text(), false);
            },
        );
    });
    rig.send(Event::Visibility(true));
    assert_eq!(rig.settle(), 1);
    assert_eq!(drawn(&rig), [slot]);
}

#[test]
fn a_long_field_rebuilds_its_missing_line_block_on_publication() {
    let atlas = Atlas::default();
    let release = hold(&atlas, 'k', 40);
    let mut state = TextFieldState::new();
    state.set_text(&"k".repeat(1_000));
    let mut rig = Rig::with_atlas(200.0, 100.0, 1.0, atlas, move |ui| {
        ui.text_field(field::FIELD, &mut state, "", &field::style());
    });
    assert_eq!(drawn(&rig), []);
    let slot = release();
    assert!(rig.script.wake_pending());
    assert_eq!(rig.settle(), 1);
    let glyphs = drawn(&rig);
    assert_ne!(glyphs.len(), 0);
    assert!(glyphs.iter().all(|s| *s == slot));
}

fn cold_text(atlas: Atlas) -> Rig {
    cold_with(atlas, Arc::new(FixedShaper), 0x4e00)
}

fn cold_with(atlas: Atlas, shaper: Arc<dyn Shaper>, start: u32) -> Rig {
    let many: String = (start..start + 321).filter_map(char::from_u32).collect();
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 14);
    let driver = driver_shaped(
        Box::new(move |ui| {
            ui.label(Id::new("cold"), &many, &text(), false);
        }),
        4000.0,
        100.0,
        (atlas, arena, heap),
        shaper,
    );
    let script = Script::new(driver);
    let window = script.windows()[0];
    let mut rig = Rig { script, window };
    rig.send(resized(4000.0, 100.0, 1.0));
    rig
}

#[test]
fn a_cold_label_spends_a_bounded_budget_and_completes_without_input() {
    let atlas = Atlas::default();
    let mut rig = cold_text(atlas.clone());
    assert!(rig.frame());
    assert_eq!(atlas.stats().misses, 128);
    assert_eq!(drawn(&rig), [], "never show a truncated label");
    assert_eq!(rig.settle(), 2);
    assert_eq!(atlas.stats().misses, 321);
    assert_eq!(drawn(&rig).len(), 321);
    assert!(!rig.script.wake_pending());
}

#[test]
fn a_hidden_cold_label_pauses_until_revealed() {
    let mut rig = cold_text(Atlas::default());
    assert!(rig.frame());
    rig.send(Event::Visibility(false));
    assert!(rig.frame());
    assert!(!rig.wants_frame());
    assert!(!rig.script.wake_pending());

    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(drawn(&rig).len(), 321);
    assert!(!rig.script.wake_pending());
}

fn full_atlas() -> Atlas {
    let atlas = Atlas::with_page_limit(256, 1);
    let full = GlyphKey {
        font: FontId(9),
        glyph: 0,
        size_q: 40,
        subpixel: 0,
    };
    atlas.glyph(full, &mut |bitmap| {
        bitmap.width = 256;
        bitmap.height = 256;
        bitmap.data.resize(256 * 256, 255);
    });
    atlas
}

#[test]
fn repairing_an_epoch_rollover_shares_the_frames_cold_budget() {
    let atlas = full_atlas();
    let mut rig = cold_text(atlas.clone());
    assert!(rig.frame());
    assert_eq!(atlas.epoch(), 1);
    assert_eq!(atlas.stats().misses, 1 + 128);
    assert_eq!(drawn(&rig), []);
    assert_eq!(rig.settle(), 2);
    assert_eq!(atlas.stats().misses, 1 + 321);
    assert_eq!(drawn(&rig).len(), 321);
}

#[test]
fn a_dirty_page_retries_mixed_sizes_in_label_order() {
    // an empty shelf fits a and the taller glyph. after a rollover
    // starting with the taller glyph leaves no room for the next shelf.
    for (held, upload) in [(false, false), (true, false), (true, true)] {
        for dirty in [false, true] {
            let atlas = Atlas::with_page_limit(24, 1);
            if dirty {
                hold(&atlas, 'j', 40)();
            }
            let release = held.then(|| hold(&atlas, 'a', 40));
            let mut rig = Rig::with_atlas(200.0, 100.0, 1.0, atlas.clone(), move |ui| {
                let taller = TextStyle {
                    size: 11.0,
                    ..text()
                };
                if held {
                    let middle = 1..4;
                    ui.label_styled(
                        Id::new("mixed"),
                        "a一二",
                        &text(),
                        (&[middle], &[taller]),
                        false,
                    );
                } else {
                    ui.label(Id::new("first"), "a", &text(), false);
                    ui.label(Id::new("second"), "一", &taller, false);
                    ui.label(Id::new("third"), "二", &text(), false);
                }
            });
            if let Some(release) = release {
                assert_eq!(drawn(&rig), []);
                release();
                assert!(rig.script.wake_pending());
                if upload {
                    assert!(rig.frame());
                    atlas.image(1, 1, &[255; 4]);
                }
                assert!(rig.settle() <= 3);
            }
            let ink: Vec<_> = drawn(&rig)
                .iter()
                .map(|&slot| atlas.entry(slot).w)
                .collect();
            assert_eq!(
                ink,
                [6, 14, 12],
                "dirty = {dirty}, held = {held}, upload = {upload}"
            );
            assert!(!rig.script.wake_pending());
        }
    }
}

#[test]
fn worker_rollovers_after_build_cannot_strand_a_ready_label() {
    let atlas = Atlas::with_page_limit(16, 1);
    let release = hold(&atlas, 'k', 40);
    let mut rig = Rig::with_atlas(200.0, 100.0, 1.0, atlas.clone(), |ui| {
        ui.label(Id::new("pending"), "k", &text(), false);
    });
    let other = atlas.clone();
    let mut bursts = 4;
    rig.app().paint = Some(Box::new(move |_| {
        if bursts > 0 {
            bursts -= 1;
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    for _ in 0..2 {
                        other.image(16, 16, &[0; 16 * 16 * 4]);
                    }
                });
            });
        }
    }));
    release();
    assert!(rig.script.wake_pending());
    let frames = rig.settle();
    let ink: Vec<_> = drawn(&rig)
        .iter()
        .map(|&slot| atlas.entry(slot).w)
        .collect();
    assert_eq!(ink, [6], "gave up after {frames} frames");
    assert!(!rig.script.wake_pending());
}

#[test]
fn a_working_set_larger_than_the_atlas_cannot_spin_frames() {
    // the second page fits more than two frame budgets, but not 321 keys.
    for (edge, limit) in [(16, 2), (240, 6)] {
        let mut rig = cold_text(Atlas::with_page_limit(edge, 1));
        assert!(rig.settle() <= limit);
        assert!(!rig.script.wake_pending());
    }
}

#[test]
fn an_app_packing_an_image_each_frame_cannot_keep_an_oversized_label_retrying() {
    let atlas = Atlas::with_page_limit(16, 1);
    let mut rig = cold_text(atlas.clone());
    rig.app().paint = Some(Box::new(move |_| {
        atlas.image(1, 1, &[0; 4]);
    }));
    for _ in 0..4 {
        if !rig.frame() {
            return;
        }
    }
    assert!(
        !rig.wants_frame(),
        "an unrelated upload kept an oversized label retrying"
    );
}

#[test]
fn unrelated_clips_cannot_restart_an_oversized_label() {
    let mut rig = cold_text(Atlas::with_page_limit(240, 1));
    let line: String = (0x4e00..0x4e00 + 321).filter_map(char::from_u32).collect();
    let mut offset = 0.0;
    rig.app().build = Box::new(move |ui| {
        ui.label(Id::new("cold"), &line, &text(), false);
        let row = Style::row().size(Sizing::Fixed(96.0), Sizing::Fixed(12.0));
        let id = Id::new("other");
        offset = 8.0 - offset;
        ui.set_scroll_offset(id, offset);
        ui.scroll(id, &row, |ui| {
            ui.spacer(Sizing::Fixed(24.0), Sizing::Fixed(12.0));
            ui.label(Id::new("stationary"), "x", &text(), false);
            ui.spacer(Sizing::Fixed(192.0), Sizing::Fixed(12.0));
        });
    });
    for _ in 0..6 {
        rig.frame();
    }
    assert!(!rig.wants_frame());
}

#[test]
fn competing_image_uploads_cannot_hide_repeated_self_evictions() {
    // 16px rolls many times per callback. a 240px page holds 306
    // masks and takes more than two callbacks to overflow.
    for (edge, limit) in [(16, 6), (240, 64)] {
        let atlas = Atlas::with_page_limit(edge, 1);
        let mut rig = cold_text(atlas.clone());
        for _ in 0..limit {
            if !rig.frame() {
                break;
            }
            atlas.image(1, 1, &[0; 4]);
        }
        assert!(
            !rig.wants_frame(),
            "page size {edge}, epoch {}",
            atlas.epoch()
        );
    }
}

#[test]
fn a_new_label_replaces_the_previous_recovery_attempt() {
    let atlas = full_atlas();
    let mut rig = cold_text(atlas);
    assert!(rig.frame());
    let replacement: String = (0x5200..0x5200 + 321).filter_map(char::from_u32).collect();
    rig.app().build = Box::new(move |ui| {
        ui.label(Id::new("cold"), &replacement, &text(), false);
    });
    rig.settle();
    assert_eq!(drawn(&rig).len(), 321);
}

fn fill_remaining_space(atlas: &Atlas) {
    // 19 columns by 18 shelves of 12 x 10 masks on a 256 x 256 page.
    let epoch = atlas.epoch();
    add_masks(atlas, 128..19 * 18);
    assert_eq!(
        atlas.epoch(),
        epoch,
        "the next foreground key will roll the page"
    );
}

fn add_masks(atlas: &Atlas, glyphs: std::ops::Range<u32>) {
    for glyph in glyphs {
        let key = GlyphKey {
            font: FontId(9),
            glyph,
            size_q: 40,
            subpixel: 0,
        };
        atlas.glyph(key, &mut |bitmap| {
            bitmap.width = 12;
            bitmap.height = 10;
            bitmap.data.resize(120, 255);
        });
    }
}

struct Competing {
    before: Box<dyn Fn() + Send + Sync>,
    color: bool,
}

impl Shaper for Competing {
    fn font(&self, name: &str, weight: u16, italic: bool) -> FontId {
        FixedShaper.font(name, weight, italic)
    }

    fn metrics(&self, font: FontId) -> FontMetrics {
        FixedShaper.metrics(font)
    }

    fn shape(&self, text: &str, runs: &[StyleRun], out: &mut Vec<ShapedGlyph>) {
        FixedShaper.shape(text, runs, out);
    }

    fn rasterize(&self, key: GlyphKey, out: &mut Bitmap) {
        (self.before)();
        FixedShaper.rasterize(key, out);
        if self.color {
            out.color = true;
            out.data.resize(out.data.len() * 4, 255);
        }
    }
}

fn cold_color_text(atlas: Atlas) -> Rig {
    let color = Competing {
        before: Box::new(|| {}),
        color: true,
    };
    cold_with(atlas, Arc::new(color), 0x4e00)
}

#[test]
fn images_filling_the_color_page_cannot_strand_color_glyphs() {
    let atlas = Atlas::with_page_limit(256, 1);
    let mut rig = cold_color_text(atlas.clone());
    for n in 0..32 {
        assert!(rig.frame(), "stalled after {n} bursts");
        assert_eq!(atlas.epoch(), n);
        for _ in 128..19 * 18 {
            atlas.image(12, 10, &[255; 12 * 10 * 4]);
        }
    }
    assert_eq!(rig.settle(), 3);
    assert_eq!(drawn(&rig).len(), 321);
}

#[test]
fn scrolling_to_new_cold_text_restarts_recovery() {
    const WIDTH: f32 = 321.0 * 12.0;
    let atlas = full_atlas();
    let mut rig = cold_text(atlas.clone());
    let line: String = (0x4e00..0x4e00 + 642).filter_map(char::from_u32).collect();
    rig.app().build = Box::new(move |ui| {
        let row = Style::row().size(Sizing::Fixed(WIDTH), Sizing::Fixed(12.0));
        ui.scroll(Id::new("row"), &row, |ui| {
            ui.label(Id::new("cold"), &line, &text(), false);
        });
    });
    assert!(rig.frame());
    assert_eq!(atlas.epoch(), 1);
    assert_eq!(atlas.stats().misses, 1 + 128);

    // each half of the line fits on its own page. only the clip moved.
    rig.send(scroll(4.0, 4.0, -WIDTH, 0.0));
    let frames = rig.settle();
    assert_eq!(atlas.epoch(), 2);
    assert_eq!(drawn(&rig).len(), 321, "{frames} frames after scrolling");
    let last = GlyphKey {
        font: text().font,
        glyph: 0x4e00 + 641,
        size_q: 40,
        subpixel: 0,
    };
    assert!(atlas.glyph_if_ready(last).is_some());
    assert!(!rig.script.wake_pending());
}

fn check_cold_text_after_bursts(bursts: u64) {
    let atlas = full_atlas();
    let mut rig = cold_text(atlas.clone());
    for epoch in 1..=bursts {
        assert!(rig.frame(), "no frame after {} bursts", epoch - 1);
        assert_eq!(atlas.epoch(), epoch);
        fill_remaining_space(&atlas);
    }
    // all other producers stop. the label fits on the next empty page.
    let frames = rig.settle();
    assert_eq!(
        drawn(&rig).len(),
        321,
        "recovery after {bursts} bursts took {frames} frames"
    );
    assert_eq!(frames, 3);
    assert!(!rig.script.wake_pending());
}

#[test]
fn other_producers_between_frames_cannot_strand_cold_text() {
    check_cold_text_after_bursts(2);
}

#[test]
fn cold_text_recovers_after_three_bursts() {
    check_cold_text_after_bursts(3);
}

#[test]
fn cold_text_recovers_after_eight_bursts() {
    check_cold_text_after_bursts(8);
}

#[test]
fn other_producers_during_rasterization_cannot_strand_cold_text() {
    for bursts in [1, 8, 16] {
        let atlas = full_atlas();
        let worker = atlas.clone();
        let shaper = Competing {
            before: Box::new(move || {
                let stats = worker.stats();
                if (1..=bursts).contains(&stats.epoch) && stats.slots == 128 {
                    std::thread::scope(|scope| {
                        scope.spawn(|| fill_remaining_space(&worker));
                    });
                }
            }),
            color: false,
        };
        let mut rig = cold_with(atlas.clone(), Arc::new(shaper), 0x4e00);
        assert!(rig.frame());
        assert_eq!(rig.settle(), bursts + 2);
        assert_eq!(atlas.epoch(), bursts + 1);
        assert_eq!(drawn(&rig).len(), 321);
    }
}

#[test]
fn alternating_windows_each_complete_a_label_that_fits_alone() {
    // each window can finish in three budgets. together they repeatedly
    // fill the 342-slot page before any of their labels can finish.
    for count in [2, 4] {
        for reverse in [false, true] {
            let atlas = Atlas::with_page_limit(256, 1);
            let mut windows: Vec<_> = (0..count)
                .map(|i| cold_with(atlas.clone(), Arc::new(FixedShaper), 0x4e00 + i * 321))
                .collect();
            for _ in 0..64 {
                for rig in &mut windows {
                    rig.script.advance(Duration::from_millis(8));
                }
                if reverse {
                    windows.reverse();
                }
                for rig in &mut windows {
                    rig.script.frame_now(rig.window);
                }
                if windows.iter().all(|rig| !rig.wants_frame()) {
                    break;
                }
            }
            for rig in &mut windows {
                assert!(!rig.wants_frame(), "still competing for one page");
                assert_eq!(drawn(rig).len(), 321);
                assert!(!rig.script.wake_pending());
            }
        }
    }
}

#[test]
fn several_callbacks_in_a_row_do_not_end_a_competing_windows_turn() {
    // a 399-slot page can fit either label. each needs four budgets,
    // but the host gives each window just three consecutive callbacks.
    let atlas = Atlas::with_page_limit(272, 1);
    let mut windows = [0x4e00, 0x5200].map(|start| {
        let mut rig = cold_text(atlas.clone());
        rig.send(resized(4800.0, 100.0, 1.0));
        let line: String = (start..start + 385).filter_map(char::from_u32).collect();
        rig.app().build = Box::new(move |ui| {
            ui.label(Id::new("cold"), &line, &text(), false);
        });
        rig
    });
    for _ in 0..32 {
        for rig in &mut windows {
            for _ in 0..3 {
                rig.script.frame_now(rig.window);
            }
        }
        if windows.iter().all(|rig| !rig.wants_frame()) {
            break;
        }
    }
    for rig in &mut windows {
        assert!(!rig.wants_frame(), "still competing for one page");
        assert_eq!(drawn(rig).len(), 385);
        assert!(!rig.script.wake_pending());
    }
}

#[test]
fn a_competing_windows_turn_ends_even_if_more_glyphs_arrive() {
    for per_frame in [1, 128] {
        let atlas = Atlas::with_page_limit(256, 1);
        let mut rig = cold_text(atlas.clone());
        let upload = |frame: u32| {
            for glyph in frame * per_frame..(frame + 1) * per_frame {
                let key = GlyphKey {
                    font: FontId(9),
                    glyph,
                    size_q: 40,
                    subpixel: 0,
                };
                atlas.glyph(key, &mut |_| {});
            }
        };
        // lose two attempts to another window. a new stream of
        // empty glyphs can't keep us waiting for a quiet callback.
        let pixels = vec![0; 256 * 256 * 4];
        assert!(rig.frame());
        atlas.image(256, 256, &pixels);
        atlas.image(256, 256, &pixels);
        upload(0);
        assert!(rig.frame());
        atlas.image(256, 256, &pixels);
        for frame in 1..=12 {
            upload(frame);
            assert!(rig.frame());
            if !rig.wants_frame() {
                break;
            }
        }
        assert_eq!(atlas.epoch(), 2);
        assert_eq!(drawn(&rig).len(), 321, "uploads per frame = {per_frame}");
        assert!(!rig.wants_frame());
    }
}

#[test]
fn resets_between_frames_do_not_strand_a_cold_label() {
    let atlas = Atlas::with_page_limit(256, 1);
    let mut rig = cold_text(atlas.clone());
    assert!(rig.frame());
    let pixels = vec![0; 256 * 256 * 4];
    for _ in 0..3 {
        atlas.image(256, 256, &pixels);
    }
    assert_eq!(atlas.epoch(), 2);
    assert_eq!(rig.settle(), 3);
    assert_eq!(drawn(&rig).len(), 321);
}

#[test]
fn an_empty_clip_cannot_spend_the_next_visible_layers_budget() {
    let atlas = Atlas::default();
    let many: String = (0x4e00..0x4e00 + 321).filter_map(char::from_u32).collect();
    let rig = Rig::with_atlas(200.0, 100.0, 1.0, atlas.clone(), move |ui| {
        ui.container(
            Id::new("hidden"),
            &Style::column().width(Sizing::Fixed(0.0)).clip(),
            |ui| ui.label(Id::new("cold"), &many, &text(), false),
        );
        ui.container(Id::new("visible"), &Style::row().layer(), |ui| {
            ui.label(Id::new("visible"), "x", &text(), false);
        });
    });
    assert_eq!(rig.frames(), 1);
    assert_eq!(atlas.stats().misses, 1);
    assert_eq!(drawn(&rig).len(), 1);
}

fn late_fill(color: bool, worker: bool, mut bursts: Option<usize>) {
    let (atlas, mut rig) = if color {
        let atlas = Atlas::with_page_limit(256, 1);
        atlas.image(256, 256, &vec![0; 256 * 256 * 4]);
        (atlas.clone(), cold_color_text(atlas))
    } else {
        let atlas = full_atlas();
        (atlas.clone(), cold_text(atlas))
    };
    rig.app().paint = Some(Box::new(move |_| {
        if let Some(left) = &mut bursts {
            if *left == 0 {
                return;
            }
            *left -= 1;
        }
        let fill = || {
            if color {
                let epoch = atlas.epoch();
                for _ in 128..19 * 18 {
                    atlas.image(12, 10, &[255; 12 * 10 * 4]);
                }
                if bursts.is_some() {
                    assert_eq!(atlas.epoch(), epoch);
                }
            } else {
                fill_remaining_space(&atlas);
            }
        };
        if worker {
            std::thread::scope(|scope| {
                scope.spawn(fill);
            });
        } else {
            fill();
        }
    }));
    let frames = rig.settle();
    if bursts.is_some() {
        assert_eq!(
            drawn(&rig).len(),
            321,
            "color = {color}, worker = {worker}, stopped after {frames} callbacks"
        );
    } else {
        assert!(frames <= 64, "the app kept this label retrying");
        // a subsequent request after the pressure stops gets a new trial.
        rig.app().paint = None;
        rig.send(Event::Visibility(true));
        rig.settle();
        assert_eq!(drawn(&rig).len(), 321);
    }
    assert!(!rig.script.wake_pending());
}

#[test]
fn late_mask_uploads_cannot_strand_cold_text() {
    late_fill(false, true, Some(2));
}

#[test]
fn late_image_uploads_cannot_strand_color_glyphs() {
    late_fill(true, true, Some(2));
}

#[test]
fn two_late_app_color_fills_cannot_strand_color_glyphs() {
    late_fill(true, false, Some(2));
}

#[test]
fn an_interrupted_label_gets_a_quiet_attempt_when_uploads_stop() {
    late_fill(true, false, Some(17));
}

#[test]
fn progress_buys_more_time_for_an_interrupted_label() {
    let atlas = Atlas::with_page_limit(256, 1);
    atlas.image(256, 256, &vec![0; 256 * 256 * 4]);
    let mut rig = cold_color_text(atlas.clone());
    let mut fills = 0;
    let app = atlas.clone();
    rig.app().paint = Some(Box::new(move |_| {
        // let twice as many glyphs fit in each of the later attempts.
        let slots = app.stats().slots;
        if fills >= 24 || (fills >= 12 && slots < 256) {
            return;
        }
        for _ in slots..19 * 18 {
            app.image(12, 10, &[255; 480]);
        }
        fills += 1;
    }));
    rig.settle();
    assert_eq!(atlas.epoch(), 25);
    assert_eq!(drawn(&rig).len(), 321);
    assert!(!rig.script.wake_pending());
}

#[test]
fn a_window_event_can_renew_an_already_requested_retry() {
    let atlas = Atlas::with_page_limit(256, 1);
    atlas.image(256, 256, &vec![0; 256 * 256 * 4]);
    let mut rig = cold_color_text(atlas.clone());
    rig.app().paint = Some(Box::new(move |_| {
        for _ in 128..19 * 18 {
            atlas.image(12, 10, &[255; 480]);
        }
    }));
    for n in 0..32 {
        if n == 12 {
            rig.send(resized(3999.0, 100.0, 1.0));
        }
        if n == 24 {
            rig.send(Event::Visibility(true));
        }
        assert!(rig.frame(), "gave up after {n} callbacks");
    }
    rig.app().paint = None;
    rig.settle();
    assert_eq!(drawn(&rig).len(), 321);
    assert!(!rig.script.wake_pending());
}

#[test]
fn ongoing_color_app_uploads_still_bound_recovery() {
    late_fill(true, false, None);
}

#[test]
fn a_later_local_rollover_cannot_hide_a_worker_image_during_repair() {
    for all_color in [true, false] {
        let atlas = Atlas::with_page_limit(24, 1);
        let upload = move |atlas: &Atlas| {
            if all_color {
                atlas.image(12, 10, &[255; 480]);
            } else {
                atlas.image(24, 24, &[255; 24 * 24 * 4]);
            }
        };
        upload(&atlas);
        let worker = atlas.clone();
        let shaper = Competing {
            before: Box::new(move || {
                // fill part of the empty page on the first natural-order
                // retry. two later rollovers discard the shared color page.
                if worker.stats().slots == 0 && worker.submissions().1 == 1 {
                    std::thread::scope(|scope| {
                        scope.spawn(|| upload(&worker));
                    });
                }
            }),
            color: all_color,
        };
        let mut rig = cold_with(atlas.clone(), Arc::new(shaper), 0x4e00);
        rig.app().build = Box::new(move |ui| {
            // in the mixed label the emoji rolls the color page. the
            // next two masks overflow without the shelf started by a.
            let line = if all_color { "a一二" } else { "a🐀一二" };
            let at = line.find('一').unwrap();
            let middle = at..at + '一'.len_utf8();
            let taller = TextStyle {
                size: 11.0,
                ..text()
            };
            ui.label_styled(
                Id::new("mixed"),
                line,
                &text(),
                (&[middle], &[taller]),
                false,
            );
        });
        let frames = rig.settle();
        assert_eq!(atlas.submissions().1, 2, "the worker ran exactly once");
        let ink: Vec<_> = drawn(&rig).iter().map(|&s| atlas.entry(s).w).collect();
        let expected: &[u16] = if all_color {
            &[6, 14, 12]
        } else {
            &[6, 12, 14, 12]
        };
        assert_eq!(ink, expected, "{frames} frames, {} epochs", atlas.epoch());
        assert!(!rig.script.wake_pending());
    }
}

fn extra_mask(atlas: &Atlas, width: u16, height: u16) {
    let key = GlyphKey {
        font: FontId(9),
        glyph: 23,
        size_q: 40,
        subpixel: 0,
    };
    atlas.glyph(key, &mut |out| {
        out.width = width;
        out.height = height;
        out.data
            .resize(usize::from(width) * usize::from(height), 255);
    });
}

#[test]
fn a_late_mask_does_not_end_the_next_mixed_order_attempt() {
    // color glyphs use the first budget. the three masks fit only
    // in natural order on their own page, just like the 24px case.
    let atlas = Atlas::with_page_limit(256, 1);
    extra_mask(&atlas, 152, 126);
    let mut rig = cold_text(atlas.clone());
    rig.send(resized(4000.0, 300.0, 1.0));
    let mut line: String = (0x1f400..0x1f480).filter_map(char::from_u32).collect();
    let i = line.len();
    line.push_str("a一二");
    rig.app().build = Box::new(move |ui| {
        let base = TextStyle {
            line_height: 130.0,
            ..text()
        };
        let normal = TextStyle {
            size: 126.0,
            ..base
        };
        let tall = TextStyle {
            size: 127.0,
            ..base
        };
        ui.label_styled(
            Id::new("mixed"),
            &line,
            &base,
            (
                &[i..i + 1, i + 1..i + 4, i + 4..i + 7],
                &[normal, tall, normal],
            ),
            false,
        );
    });
    let worker = atlas.clone();
    let mut calls = 0;
    rig.app().paint = Some(Box::new(move |_| {
        calls += 1;
        if calls == 2 {
            std::thread::scope(|scope| {
                scope.spawn(|| extra_mask(&worker, 152, 126));
            });
        }
    }));
    let frames = rig.settle();
    let ink: Vec<_> = drawn(&rig).iter().map(|&s| atlas.entry(s).w).collect();
    assert_eq!(ink.len(), 131, "{frames} frames, {} epochs", atlas.epoch());
    assert!(ink[..128].iter().all(|w| *w == 12));
    assert_eq!(&ink[128..], &[76, 153, 152]);
    assert!(!rig.script.wake_pending());
}

#[test]
fn repeated_late_worker_key_cannot_restart_an_oversized_label() {
    // try a mask in the rollover callback and one callback later.
    for (delay, images) in [(0, false), (1, false), (0, true)] {
        let atlas = Atlas::with_page_limit(240, 1);
        let mut rig = cold_text(atlas.clone());
        let worker = atlas.clone();
        let mut epoch = None;
        let mut frames = 0;
        rig.app().paint = Some(Box::new(move |_| {
            if epoch != Some(worker.epoch()) {
                epoch = Some(worker.epoch());
                frames = 0;
            }
            if frames >= delay {
                std::thread::scope(|scope| {
                    scope.spawn(|| extra_mask(&worker, 12, 10));
                });
            }
            frames += 1;
        }));
        for _ in 0..64 {
            if !rig.frame() {
                break;
            }
            if images {
                atlas.image(1, 1, &[0; 4]);
            }
        }
        assert!(
            !rig.wants_frame(),
            "delay = {delay}, images = {images}, still retrying at epoch {}",
            atlas.epoch()
        );
    }
}

#[test]
fn a_small_upload_between_frames_cannot_restart_an_oversized_label() {
    for color in [false, true] {
        let atlas = Atlas::with_page_limit(240, 1);
        let mut rig = if color {
            cold_color_text(atlas.clone())
        } else {
            cold_text(atlas.clone())
        };
        for _ in 0..64 {
            if !rig.frame() {
                break;
            }
            if color {
                atlas.image(1, 1, &[0; 4]);
            } else {
                // a rollover evicts the same key each time.
                extra_mask(&atlas, 12, 10);
            }
        }
        assert!(
            !rig.wants_frame(),
            "color = {color}, epoch = {}",
            atlas.epoch()
        );
    }
}

#[test]
fn displacements_between_frames_spend_the_retry_allowance() {
    // the other producer can roll the atlas while we give it a turn.
    // handle a long burst, stop under sustained pressure, and let a
    // new request try again once the other producer has finished.
    for (masks, frames, stop) in [(128, 32, false), (128, 256, true), (0, 64, true)] {
        let atlas = Atlas::with_page_limit(256, 1);
        let mut rig = cold_text(atlas.clone());
        let pixels = vec![0; 256 * 256 * 4];
        for _ in 0..frames {
            if !rig.frame() {
                break;
            }
            atlas.image(256, 256, &pixels);
            add_masks(&atlas, 0..masks);
        }
        if stop {
            assert!(
                !rig.wants_frame(),
                "masks = {masks}, epoch = {}",
                atlas.epoch()
            );
            rig.send(Event::Visibility(true));
        }
        rig.settle();
        assert_eq!(drawn(&rig).len(), 321);
        assert!(!rig.script.wake_pending());
    }
}

#[test]
fn unrelated_fills_cannot_restart_an_oversized_label() {
    let mut rig = cold_text(Atlas::with_page_limit(240, 1));
    let line: String = (0x4e00..0x4e00 + 321).filter_map(char::from_u32).collect();
    let mut dark = false;
    rig.app().build = Box::new(move |ui| {
        ui.label(Id::new("cold"), &line, &text(), false);
        dark = !dark;
        let style = Style::row()
            .size(Sizing::Fixed(10.0), Sizing::Fixed(10.0))
            .fill(Paint::indexed(if dark { 1 } else { 2 }));
        ui.container(Id::new("unrelated"), &style, |_| {});
    });
    assert_eq!(rig.settle(), 3);
}

#[test]
fn recoloring_cannot_restart_an_oversized_label() {
    let mut rig = cold_text(Atlas::with_page_limit(240, 1));
    let line: String = (0x4e00..0x4e00 + 321).filter_map(char::from_u32).collect();
    let mut dark = false;
    rig.app().build = Box::new(move |ui| {
        dark = !dark;
        let style = TextStyle {
            paint: Paint::indexed(if dark { 1 } else { 2 }),
            ..text()
        };
        ui.label(Id::new("cold"), &line, &style, false);
    });
    assert_eq!(rig.settle(), 3);
}
