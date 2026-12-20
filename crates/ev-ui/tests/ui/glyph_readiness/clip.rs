use std::sync::Arc;

use ev_draw::atlas::{Atlas, GlyphKey, ReadyGlyph};
use ev_draw::text::FixedShaper;
use ev_host::Event;
use ev_ui::{Edges, Id, Sizing, Style, TextFieldState};

use super::{Rig, drawn, hold, hold_key, text};
use crate::common::{events::scroll, field};

fn panel() -> Style {
    Style::column().size(Sizing::Fixed(200.0), Sizing::Fixed(12.0))
}

#[test]
fn a_hidden_child_of_a_visible_clip_cannot_starve_another_layer() {
    for (atlas, gap) in [
        (Atlas::default(), 12.0),
        (Atlas::with_page_limit(16, 1), 96.0),
    ] {
        let cold: String = (0x4e00..0x4e00 + 321).filter_map(char::from_u32).collect();
        let mut rig = Rig::with_atlas(200.0, 100.0, 1.0, atlas.clone(), move |ui| {
            ui.container(Id::new("clip"), &panel().clip(), |ui| {
                ui.spacer(Sizing::Fixed(1.0), Sizing::Fixed(gap));
                ui.label(Id::new("hidden"), &cold, &text(), false);
            });
            ui.container(Id::new("layer"), &Style::row().layer(), |ui| {
                ui.label(Id::new("visible"), "x", &text(), false);
            });
        });
        assert_eq!(rig.frames(), 1);
        assert_eq!(atlas.stats().misses, 1);
        assert_eq!(atlas.epoch(), 0);
        assert_eq!(drawn(&rig).len(), 1);
        rig.send(Event::Visibility(true));
        assert_eq!(rig.settle(), 1);
        assert_eq!(rig.stats().layers_rebuilt, 0);
    }
}

fn scroll_panel(atlas: Atlas) -> Rig {
    Rig::with_atlas(200.0, 100.0, 1.0, atlas, |ui| {
        ui.scroll(Id::new("clip"), &panel(), |ui| {
            ui.spacer(Sizing::Fixed(1.0), Sizing::Fixed(96.0));
            ui.label(Id::new("reveal"), "k", &text(), false);
        });
    })
}

#[test]
fn a_completion_behind_a_nonempty_clip_leaves_the_window_idle() {
    let atlas = Atlas::default();
    let release = hold(&atlas, 'k', 40);
    let mut rig = scroll_panel(atlas);
    let slot = release();
    assert!(!rig.script.wake_pending());
    rig.send(scroll(4.0, 4.0, 0.0, -96.0));
    assert_eq!(rig.settle(), 1);
    assert_eq!(drawn(&rig), [slot]);
}

#[test]
fn a_cold_child_arms_only_after_a_scroll_reveals_it() {
    let atlas = Atlas::default();
    let release = hold(&atlas, 'k', 40);
    let mut rig = scroll_panel(atlas);
    rig.send(Event::Visibility(true));
    assert_eq!(rig.settle(), 1);
    assert_eq!(rig.stats().layers_rebuilt, 0);
    rig.send(scroll(4.0, 4.0, 0.0, -96.0));
    assert_eq!(rig.settle(), 1);
    assert_eq!(drawn(&rig), []);
    let slot = release();
    assert!(rig.script.wake_pending());
    assert_eq!(rig.settle(), 1);
    assert_eq!(drawn(&rig), [slot]);
}

#[test]
fn a_shadow_reaching_past_the_last_box_keeps_the_part_visible() {
    for scale in [1.0, 1.25, 1.75, 2.0] {
        let mut rig = Rig::new(200.0, 100.0, scale, |ui| {
            ui.scroll(Id::new("clip"), &panel(), |ui| {
                for _ in 0..254 {
                    ui.spacer(Sizing::Fixed(1.0), Sizing::Fixed(1.0));
                }
                let style = Style::row()
                    .size(Sizing::Fixed(40.0), Sizing::Fixed(10.0))
                    .shadow(ev_ui::Shadow {
                        paint: ev_draw::color::Paint::indexed(2),
                        blur: 12.0,
                        y: 0.0,
                    });
                ui.container(Id::new("shadow"), &style, |_| {});
                for _ in 0..300 {
                    ui.spacer(Sizing::Fixed(1.0), Sizing::Fixed(1.0));
                }
            });
        });
        let submitted = |rig: &Rig| {
            rig.driver()
                .presenter()
                .0
                .resolved()
                .any(|(ins, _)| ins.blur() > 0.0)
        };
        // the box ends at 264, but its shadow reaches 276.
        rig.send(scroll(4.0, 4.0, 0.0, -270.0));
        rig.settle();
        assert!(submitted(&rig));
        rig.send(scroll(4.0, 4.0, 0.0, -30.0));
        rig.settle();
        assert!(!submitted(&rig));
    }
}

#[test]
fn a_culled_part_reveals_fresh_glyphs_after_an_atlas_reset() {
    let atlas = Atlas::with_page_limit(32, 1);
    let mut rig = Rig::with_atlas(200.0, 100.0, 1.0, atlas.clone(), |ui| {
        ui.scroll(Id::new("clip"), &panel(), |ui| {
            ui.label(Id::new("label"), "k", &text(), false);
            for _ in 0..520 {
                ui.spacer(Sizing::Fixed(1.0), Sizing::Fixed(1.0));
            }
        });
    });
    assert_eq!(drawn(&rig).len(), 1);
    rig.send(scroll(4.0, 4.0, 0.0, -400.0));
    rig.settle();
    assert_eq!(drawn(&rig), []);
    for _ in 0..2 {
        atlas.image(32, 32, &[0; 32 * 32 * 4]);
    }
    assert_eq!(atlas.epoch(), 1);
    let release = hold(&atlas, 'k', 40);
    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(drawn(&rig), []);
    rig.send(scroll(4.0, 4.0, 0.0, 400.0));
    rig.settle();
    assert_eq!(drawn(&rig), []);
    let fresh = release();
    assert!(rig.script.wake_pending());
    rig.settle();
    assert_eq!(drawn(&rig), [fresh]);
}

#[test]
fn a_distant_part_rearms_when_its_overhang_reaches_the_viewport() {
    let atlas = Atlas::default();
    let release = hold(&atlas, 'k', 40);
    let mut rig = Rig::with_atlas(200.0, 100.0, 1.0, atlas, |ui| {
        let mut tight = text();
        tight.line_height = 2.0;
        ui.scroll(Id::new("clip"), &panel(), |ui| {
            for _ in 0..520 {
                ui.spacer(Sizing::Fixed(1.0), Sizing::Fixed(1.0));
            }
            ui.label(Id::new("overhang"), "k", &tight, false);
            ui.spacer(Sizing::Fixed(1.0), Sizing::Fixed(100.0));
        });
    });
    rig.send(scroll(4.0, 4.0, 0.0, -4.0));
    assert_eq!(rig.settle(), 1);
    assert_eq!(rig.stats().layers_rebuilt, 0);
    // the line starts just outside the viewport but its ink extends up.
    rig.send(scroll(4.0, 4.0, 0.0, -504.0));
    assert_eq!(rig.settle(), 1);
    assert_eq!(drawn(&rig), []);
    let slot = release();
    assert!(rig.script.wake_pending());
    assert_eq!(rig.settle(), 1);
    assert_eq!(drawn(&rig), [slot]);
}

#[test]
fn moving_a_cold_label_above_the_old_hash_limit_reveals_it() {
    use std::cell::Cell;
    use std::rc::Rc;

    let moved = Rc::new(Cell::new(false));
    let change = Rc::clone(&moved);
    let mut rig = Rig::new(200.0, 100.0, 1.0, move |ui| {
        let id = Id::new("clip");
        let moved = moved.get();
        ui.set_scroll_offset(id, if moved { 40_000_000.0 } else { 0.0 });
        ui.scroll(id, &Style::column().grow(), |ui| {
            // keep the total height fixed while moving the label from
            // 50 to 40 million pixels. both exceed i32::MAX / 64.
            for _ in 0..500 {
                ui.spacer(
                    Sizing::Fixed(1.0),
                    Sizing::Fixed(if moved { 80_000.0 } else { 100_000.0 }),
                );
            }
            ui.label(Id::new("label"), "k", &text(), false);
            for _ in 0..20 {
                ui.spacer(
                    Sizing::Fixed(1.0),
                    Sizing::Fixed(if moved { 600_000.0 } else { 100_000.0 }),
                );
            }
        });
    });
    assert_eq!(drawn(&rig), []);
    change.set(true);
    rig.send(Event::Visibility(true));
    rig.settle();
    assert_eq!(drawn(&rig).len(), 1);
}

#[test]
fn overhanging_ink_outside_the_line_box_still_arms_and_paints() {
    let atlas = Atlas::default();
    let release = hold(&atlas, 'k', 40);
    let mut rig = Rig::with_atlas(200.0, 100.0, 1.0, atlas, |ui| {
        let mut tight = text();
        tight.line_height = 2.0;
        ui.container(Id::new("clip"), &panel().clip(), |ui| {
            ui.spacer(Sizing::Fixed(1.0), Sizing::Fixed(12.0));
            ui.label(Id::new("overhang"), "k", &tight, false);
        });
    });
    let slot = release();
    assert!(rig.script.wake_pending());
    assert_eq!(rig.settle(), 1);
    assert_eq!(drawn(&rig), [slot]);
}

#[test]
fn field_overscan_cannot_hide_visible_neighbors_or_request_a_wake() {
    for style in [field::single_style(), field::style()] {
        let atlas = Atlas::default();
        let release = hold(&atlas, 'k', 40);
        let mut state = TextFieldState::new();
        // 32 columns and at most four lines in view. the held glyph
        // falls inside the retained span but outside the viewport.
        let at = if style.single_line { 64 } else { 32 * 6 };
        state.set_text(&format!("{}k{}", "a".repeat(at), "a".repeat(4096)));
        state.select(0, 0);
        let mut rig = Rig::with_atlas(200.0, 100.0, 1.0, atlas, move |ui| {
            ui.text_field(field::FIELD, &mut state, "", &style);
        });
        let initial = drawn(&rig);
        let slot = release();
        assert_ne!(initial.len(), 0, "visible field was blank at {at}");
        assert!(!initial.contains(&slot));
        assert!(!rig.script.wake_pending());
        let (dx, dy) = if style.single_line {
            (-360.0, 0.0)
        } else {
            (0.0, -70.0)
        };
        rig.send(scroll(20.0, 10.0, dx, dy));
        assert_eq!(rig.settle(), 1);
        assert!(drawn(&rig).contains(&slot));
    }
}

#[test]
fn clipped_fields_rearm_each_visible_window_across_repeated_rollovers() {
    let atlas = Atlas::with_page_limit(32, 1);
    let mut release = hold(&atlas, 'k', 40);
    let open = |at| {
        let mut state = TextFieldState::new();
        state.set_text(&format!("{}kk{}", "a".repeat(at), "a".repeat(4096)));
        state.select(0, 0);
        Rig::with_atlas(200.0, 100.0, 1.0, atlas.clone(), move |ui| {
            ui.text_field(field::FIELD, &mut state, "", &field::single_style());
        })
    };
    let mut visible = [2, 4, 6, 8].map(open);
    let mut hidden = open(64);
    assert_ne!(drawn(&hidden).len(), 0);
    assert!(visible.iter().all(|rig| drawn(rig).is_empty()));

    // fill the color page, then force three resets while the same
    // clipped mask is being rasterized. no window gets any input.
    let fill = || atlas.image(32, 32, &[0; 32 * 32 * 4]);
    fill();
    for epoch in 1..=3 {
        fill();
        assert_eq!(atlas.epoch(), epoch);
        let next = hold(&atlas, 'k', 40);
        for rig in &mut visible {
            assert!(rig.script.wake_pending());
            assert_eq!(rig.settle(), 1);
            assert_eq!(drawn(rig), []);
        }
        assert_eq!(atlas.entry(release()).w, 0);
        release = next;
        assert!(!hidden.script.wake_pending());
        for rig in &mut visible {
            assert!(
                !rig.script.wake_pending(),
                "a stale worker woke this window"
            );
            assert!(!rig.wants_frame());
        }
    }
    let ready = release();
    assert_eq!(atlas.entry(ready).w, 6);
    for rig in &mut visible {
        assert!(rig.script.wake_pending());
        assert!(!rig.script.wake_pending());
        assert_eq!(rig.settle(), 1);
        assert_eq!(drawn(rig).iter().filter(|&&slot| slot == ready).count(), 2);
        assert_eq!(rig.stats().layers_rebuilt, 1);
    }
    assert!(!hidden.script.wake_pending());
    assert!(!hidden.wants_frame());
}

#[test]
fn a_deep_field_fragment_retries_the_exact_subpixel_key_on_wake() {
    let atlas = Atlas::default();
    let mut style = field::single_style();
    style.padding = Edges::all(5.0);
    style.text.size = 14.0;
    // this pen lands on phase 3 when accumulated from the original
    // line start. restarting the pen inside the viewport would miss it.
    let key = GlyphKey {
        font: style.text.font,
        glyph: u32::from('k'),
        size_q: 84,
        subpixel: 3,
    };
    let release = hold_key(atlas.clone(), key, Arc::new(FixedShaper));
    let mut line = "a".repeat(5300);
    line.replace_range(4078..=4078, "k");
    let mut state = TextFieldState::new();
    state.set_text(&line);
    state.select(0, 0);
    let mut rig = Rig::with_atlas(300.0, 100.0, 1.5, atlas, move |ui| {
        ui.text_field(field::FIELD, &mut state, "", &style);
    });
    assert_ne!(drawn(&rig).len(), 0);
    rig.send(scroll(12.0, 8.0, 0.0, -34_000.0));
    assert_eq!(rig.settle(), 1);
    assert_eq!(drawn(&rig), [], "a partial block leaked ink");
    let ready = release();
    assert!(rig.script.wake_pending());
    assert_eq!(rig.settle(), 1);
    let x = rig
        .driver()
        .presenter()
        .0
        .resolved()
        .filter(|(glyph, _)| glyph.glyph_slot() == Some(ready))
        .map(|(glyph, slot)| glyph.rect().x + slot.offset[0])
        .collect::<Vec<_>>();
    assert_eq!(x, [260.0]);
    assert!(drawn(&rig).len() < 1024, "painted the entire line");
    assert!(!rig.script.wake_pending());
}

#[test]
fn a_clipped_prefix_leaves_both_visible_glyphs_on_a_two_slot_page() {
    for pending in [None, Some('y')] {
        let atlas = Atlas::with_page_limit(16, 1);
        let worker = pending.map(|c| hold(&atlas, c, 40));
        let mut rig = clipped_word(atlas.clone(), "xyz");
        if let Some(release) = worker {
            assert_eq!(drawn(&rig), []);
            let slot = release();
            assert!(rig.script.wake_pending());
            assert_eq!(rig.settle(), 1);
            assert_eq!(drawn(&rig).first(), Some(&slot));
        }
        let key = |c: char| GlyphKey {
            font: text().font,
            glyph: c.into(),
            size_q: 40,
            subpixel: 0,
        };
        let slot = |c| {
            let Some(ReadyGlyph::Slot(slot, entry)) = atlas.glyph_if_ready(key(c)) else {
                panic!("missing {c}");
            };
            assert_eq!((entry.w, entry.h), (6, 10));
            slot
        };
        let ink: Vec<_> = rig
            .driver()
            .presenter()
            .0
            .resolved()
            .filter_map(|(i, s)| Some((i.glyph_slot()?, i.rect().x + s.offset[0])))
            .collect();
        assert_eq!(ink, [(slot('y'), 0.0), (slot('z'), 6.0)]);
        assert_eq!(atlas.stats().misses, 2);
        assert_eq!(atlas.epoch(), 0);
        assert!(!rig.script.wake_pending());
    }
}

fn clipped_word(atlas: Atlas, word: &'static str) -> Rig {
    Rig::with_atlas(200.0, 100.0, 1.0, atlas, move |ui| {
        let id = Id::new("row");
        ui.set_scroll_offset(id, 6.0);
        let row = Style::row().size(Sizing::Fixed(12.0), Sizing::Fixed(12.0));
        ui.scroll(id, &row, |ui| {
            ui.label(Id::new("label"), word, &text(), false);
        });
    })
}

fn offset_word(atlas: Atlas) -> Rig {
    Rig::with_atlas(200.0, 100.0, 1.25, atlas, |ui| {
        ui.container(Id::new("outer"), &Style::row(), |ui| {
            ui.spacer(Sizing::Fixed(16.0), Sizing::Fixed(1.0));
            let id = Id::new("row");
            ui.set_scroll_offset(id, 6.0);
            let row = Style::row().size(Sizing::Fixed(12.0), Sizing::Fixed(12.0));
            ui.scroll(id, &row, |ui| {
                ui.label(Id::new("label"), "xyz", &text(), false);
            });
        });
    })
}

#[test]
fn a_distant_scroll_skips_the_glyph_ending_at_the_clip() {
    for offset in [16.0, 1_048_576.0, 2_097_152.0, 4_194_304.0] {
        let atlas = Atlas::default();
        let release = hold(&atlas, 'x', 40);
        let mut rig = Rig::with_atlas(200.0, 100.0, 1.0, atlas, move |ui| {
            let id = Id::new("row");
            ui.set_scroll_offset(id, offset + 6.0);
            let row = Style::row().size(Sizing::Fixed(12.0), Sizing::Fixed(12.0));
            ui.scroll(id, &row, |ui| {
                ui.spacer(Sizing::Fixed(offset), Sizing::Fixed(1.0));
                ui.label(Id::new("label"), "xyz", &text(), false);
            });
        });
        let visible = drawn(&rig);
        let hidden = release();
        assert_eq!(visible.len(), 2, "{offset}");
        assert!(!visible.contains(&hidden));
        assert!(!rig.script.wake_pending());
        assert!(!rig.frame());
    }
}

#[test]
fn a_fractional_scale_keeps_the_snapped_prefix_off_a_two_slot_page() {
    let atlas = Atlas::with_page_limit(20, 1);
    let key = GlyphKey {
        font: text().font,
        glyph: 'y'.into(),
        size_q: 50,
        subpixel: 2,
    };
    let release = hold_key(atlas.clone(), key, Arc::new(FixedShaper));
    let mut rig = offset_word(atlas.clone());
    let first = release();
    assert!(rig.script.wake_pending());
    let frames = rig.settle();
    let ink = drawn(&rig);
    assert_eq!(
        ink.iter().map(|&s| atlas.entry(s).w).collect::<Vec<_>>(),
        [8, 8]
    );
    assert_eq!(ink[0], first);
    assert_eq!(frames, 1);
    assert_eq!(atlas.stats().misses, 2);
    assert_eq!(atlas.epoch(), 0);
}

#[test]
fn a_fractional_scale_keeps_the_snapped_prefix_out_of_the_wake_set() {
    let atlas = Atlas::default();
    let release = hold(&atlas, 'x', 50);
    let mut rig = offset_word(atlas);
    let ink = drawn(&rig);
    release();
    assert_eq!(ink.len(), 2);
    assert!(!rig.script.wake_pending());
    assert!(!rig.frame());
}

#[test]
fn a_clipped_prefix_leaves_three_cold_budgets_for_visible_ink() {
    // 20 columns, 18 shelves. admitting the hidden x costs one slot.
    let atlas = Atlas::with_page_limit(259, 1);
    let release = hold(&atlas, '一', 40);
    let mut line = String::from("x");
    line.extend((0x4e00..0x4e00 + 360).filter_map(char::from_u32));
    let mut rig = Rig::with_atlas(4400.0, 100.0, 1.0, atlas.clone(), move |ui| {
        let id = Id::new("row");
        ui.set_scroll_offset(id, 6.0);
        let row = Style::row().size(Sizing::Fixed(4320.0), Sizing::Fixed(12.0));
        ui.scroll(id, &row, |ui| {
            ui.label(Id::new("line"), &line, &text(), false);
        });
    });
    let first = release();
    assert!(rig.script.wake_pending());
    assert_eq!(rig.settle(), 3);
    let ink = drawn(&rig);
    assert_eq!(ink.len(), 360);
    assert_eq!(ink[0], first);
    assert!(ink.iter().all(|&s| atlas.entry(s).w == 12));
    assert_eq!(atlas.epoch(), 0);
}

#[test]
fn a_worker_at_the_left_clip_edge_cannot_defer_the_visible_word() {
    for (word, first) in [("xyz", 'x'), (" yz", ' ')] {
        let atlas = Atlas::default();
        let release = hold(&atlas, first, 40);
        let mut rig = clipped_word(atlas, word);
        let visible = drawn(&rig);
        let hidden = release();
        assert_eq!(visible.len(), 2, "{word:?}");
        assert!(!visible.contains(&hidden));
        assert!(!rig.script.wake_pending());
        assert!(!rig.frame());
    }
}

#[test]
fn a_worker_holding_an_empty_glyph_cannot_defer_an_unclipped_label() {
    let atlas = Atlas::default();
    let release = hold(&atlas, '\u{200b}', 40);
    let mut rig = Rig::with_atlas(200.0, 100.0, 1.0, atlas.clone(), |ui| {
        ui.label(Id::new("label"), "y\u{200b}z", &text(), false);
    });
    let visible = drawn(&rig);
    let empty = release();
    assert_eq!(atlas.entry(empty).w, 0);
    assert_eq!(visible.len(), 2);
    assert!(!rig.script.wake_pending());
    assert!(!rig.frame());
}

#[test]
fn a_partly_clipped_label_paints_before_its_hidden_key_completes() {
    let atlas = Atlas::default();
    let release = hold(&atlas, 'k', 40);
    let row = Style::row().size(Sizing::Fixed(192.0), Sizing::Fixed(12.0));
    let line = format!("{}k", "a".repeat(64));
    let mut rig = Rig::with_atlas(200.0, 100.0, 1.0, atlas, move |ui| {
        ui.scroll(Id::new("row"), &row, |ui| {
            ui.label(Id::new("label"), &line, &text(), false);
        });
    });
    let initial = drawn(&rig);
    let slot = release();
    assert!(initial.len() >= 32, "a hidden key blanked the visible text");
    assert!(!initial.contains(&slot));
    assert!(!rig.script.wake_pending());
    rig.send(scroll(4.0, 4.0, -300.0, 0.0));
    assert_eq!(rig.settle(), 1);
    assert!(drawn(&rig).contains(&slot));
}

#[test]
fn a_partly_clipped_label_rasterizes_only_visible_cold_ink() {
    let atlas = Atlas::default();
    let line: String = (0x4e00..0x4e00 + 321).filter_map(char::from_u32).collect();
    let rig = Rig::with_atlas(120.0, 100.0, 1.0, atlas.clone(), move |ui| {
        ui.label(Id::new("label"), &line, &text(), false);
    });
    assert_eq!(rig.frames(), 1);
    assert_eq!(atlas.stats().misses, 10);
    assert_eq!(drawn(&rig).len(), 10);
}

#[test]
fn a_fractional_scroll_reveals_cold_ink_when_the_slot_moves_a_pixel() {
    for scale in [1.0, 1.5, 2.0] {
        let row = Style::row().size(Sizing::Fixed(192.0), Sizing::Fixed(12.0));
        let line = format!("{}k", "a".repeat(32));
        let mut rig = Rig::new(200.0, 100.0, scale, move |ui| {
            ui.scroll(Id::new("row"), &row, |ui| {
                ui.label(Id::new("label"), &line, &text(), false);
            });
        });
        assert_eq!(drawn(&rig).len(), 32);
        rig.send(scroll(4.0, 4.0, -0.4 / scale, 0.0));
        assert_eq!(rig.settle(), 1);
        assert_eq!(drawn(&rig).len(), 32, "before snapping at {scale}x");
        rig.send(scroll(4.0, 4.0, -0.6 / scale, 0.0));
        assert_eq!(rig.settle(), 1);
        assert_eq!(drawn(&rig).len(), 33, "after snapping at {scale}x");
    }
}

#[test]
fn cold_fields_and_labels_share_one_allowance_without_warming_overscan() {
    let atlas = Atlas::default();
    let mut rig = Rig::with_atlas(1160.0, 100.0, 1.0, atlas.clone(), |_| {});
    // 96 wide glyphs in the label, 96 visible in the field. the rest
    // of the unwrapped line has distinct cold glyphs outside the clip.
    let label: String = (0x4e00..0x4e00 + 96).filter_map(char::from_u32).collect();
    let line: String = (0x5000..0x6000).filter_map(char::from_u32).collect();
    let mut state = TextFieldState::new();
    state.set_text(&line);
    state.select(0, 0);
    rig.app().build = Box::new(move |ui| {
        ui.label(Id::new("label"), &label, &text(), false);
        ui.text_field(field::FIELD, &mut state, "", &field::single_style());
    });
    rig.send(Event::Visibility(true));
    assert!(rig.frame());
    assert_eq!(atlas.stats().misses, 128);
    assert_eq!(rig.settle(), 1);
    assert_eq!(atlas.stats().misses, 192);
    assert_eq!(drawn(&rig).len(), 192);
}
