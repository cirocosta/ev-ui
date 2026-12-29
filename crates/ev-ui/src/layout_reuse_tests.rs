//! compare retained layout and hashes with a full run on the same declarations.

use std::sync::Arc;

use ev_draw::arena::HeapBlocks;
use ev_draw::text::FixedShaper;
use ev_host::{Time, WindowId};

use super::*;
use crate::core::Core;
use crate::layout::{self, Env, Laid};
use crate::{Anchor, Sizing, Style, Ui};

struct Frames {
    retained: Core,
    full: Core,
    laid: Laid,
    painter: Painter,
}

impl Frames {
    fn new() -> Self {
        Self {
            retained: Core::new(Theme::dark(&FixedShaper)),
            full: Core::new(Theme::dark(&FixedShaper)),
            laid: Laid::default(),
            painter: Painter::new(),
        }
    }

    fn frame(&mut self, scale: f32, measure: bool, build: impl Fn(&mut Ui)) -> bool {
        let env = Env {
            window: Size::new(140.0, 80.0),
            scale,
        };
        let arena = Arena::new(Arc::new(HeapBlocks::new()), 64);
        let atlas = Atlas::default();
        let wakes = crate::frame_wake::FrameWakes::default();
        let wake = wakes.begin(ev_host::Waker::new(Arc::default(), Arc::new(|| {})));
        let old = self.painter.hashes.clone();
        let mut kept = false;
        for (core, full) in [(&mut self.retained, false), (&mut self.full, true)] {
            core.begin(env.window, Scale(scale), Time::default(), WindowId(1));
            build(&mut Ui {
                core,
                shaper: &FixedShaper,
                draft_pool: None,
            });
            core.finish_build();
            let mut fresh = Laid::default();
            // disable reuse for layout only. commit needs the original ranges
            // to retain state under copied nodes in both frames.
            let records = full.then(|| std::mem::take(&mut core.table.cached.records));
            // every full measurement sizes the grow scratch to the node count
            let mut frozen = Vec::new();
            let same = layout::layout(
                &mut core.table,
                &mut core.prev,
                &mut frozen,
                &mut core.texts,
                env,
                if full { &mut fresh } else { &mut self.laid },
            );
            if let Some(records) = records {
                core.table.cached.records = records;
            }
            assert_eq!(!frozen.is_empty(), full || measure);
            let paint = PaintEnv {
                frame_wake: &wake,
                table: &core.table,
                texts: &core.texts,
                shaper: &FixedShaper,
                arena: &arena,
                atlas: &atlas,
                scale,
            };
            if full {
                for i in 0..core.table.units.len() {
                    let mut expected = UnitHash::default();
                    expected.compute(&paint, i);
                    assert_eq!(self.painter.hashes[i], expected, "unit {i}");
                }
            } else {
                kept = same;
                if !same {
                    self.painter.hash(&paint);
                }
            }
            core.commit();
        }
        let (a, b) = (&self.retained.prev, &self.full.prev);
        assert_eq!(a.intrinsic, b.intrinsic);
        assert_eq!(a.min, b.min);
        assert_eq!(a.xsize, b.xsize);
        assert_eq!(a.size, b.size);
        assert_eq!(a.pos, b.pos);
        assert_eq!(a.clip, b.clip);
        assert!(a.labels == b.labels);
        assert_eq!(self.retained.texts.wrapped, self.full.texts.wrapped);
        for label in &a.labels {
            let (glyphs, lines) = self.retained.texts.parts(label.slot);
            let (expected, broken) = self.full.texts.parts(label.slot);
            assert_eq!(glyphs.glyphs(), expected.glyphs());
            assert_eq!(lines.lines, broken.lines);
        }
        assert_eq!(a.units.len(), b.units.len());
        if !measure {
            assert_eq!(kept, old == self.painter.hashes);
        }
        for (i, (u, v)) in a.units.iter().zip(&b.units).enumerate() {
            assert_eq!((u.origin, u.clip), (v.origin, v.clip));
            if !measure && !kept {
                assert_eq!(
                    u.reuse != NONE,
                    old[i] == self.painter.hashes[i],
                    "unit {i}"
                );
            }
        }
        for (s, t) in a.scrolls.iter().zip(&b.scrolls) {
            assert_eq!(
                (s.logical, s.offset, s.max, s.content),
                (t.logical, t.offset, t.max, t.content)
            );
        }
        kept
    }
}

const LIST: Id = Id::new("list");
const ROW: Id = Id::new("row");

#[test]
fn a_copied_row_keeps_its_state_with_or_without_layout_reuse() {
    let mut frames = Frames::new();
    for (revision, measure) in [(0, true), (0, false), (1, false)] {
        frames.frame(2.0, measure, |ui| {
            ui.set_state_grace(1);
            ui.cached(LIST, revision, |ui| {
                ui.container(ROW, &Style::column().grow(), |ui| {
                    let count = ui.state::<u64>(Id::new("count"));
                    assert_eq!(*count, revision);
                    *count += 1;
                });
            });
        });
    }
}

#[test]
fn switching_a_clip_to_scrolling_invalidates_its_local_geometry() {
    let mut frames = Frames::new();
    let mut keys = Vec::new();
    for scroll in [false, true, false] {
        frames.frame(1.5, true, |ui| {
            let children = |ui: &mut Ui| {
                let row = Style::row()
                    .size(Sizing::GROW, Sizing::Fixed(13.0))
                    .fill(Paint::indexed(2));
                ui.container(ROW, &row, |_| {});
            };
            let style = Style::column().grow().clip();
            if scroll {
                ui.scroll(LIST, &style, children);
            } else {
                ui.container(LIST, &style, children);
            }
        });
        keys.push(frames.painter.hashes[1].first);
    }
    assert_ne!(keys[0], keys[1]);
    assert_eq!(keys[0], keys[2]);
}

#[test]
fn fractional_scroll_reuses_placement_until_the_hit_boundary_moves() {
    let mut frames = Frames::new();
    for (step, offset) in [0.0, 0.2, 0.3, 0.4].into_iter().enumerate() {
        let kept = frames.frame(2.0, step == 0, |ui| {
            ui.set_scroll_offset(LIST, offset);
            ui.scroll(LIST, &Style::column().grow(), |ui| {
                let row = Style::row()
                    .size(Sizing::GROW, Sizing::Fixed(50.0))
                    .fill(Paint::indexed(1));
                for i in 0..2 {
                    ui.clickable(ROW.with(i), Role::ListItem, "row", &row, |_, _| {});
                }
            });
        });
        assert_eq!(kept, step != 0);
        let table = &frames.retained.prev;
        assert_eq!(table.position_calls.is_empty(), step == 1 || step == 3);
        let hit = table.hit(Point::new(10.0, 49.9)).unwrap();
        assert_eq!(
            table.id(hit),
            Id::within(LIST, ROW.with(u64::from(step >= 2)))
        );
    }
}

#[test]
fn scroll_keeps_measurements_and_hashes_through_clips_and_floats() {
    let mut frames = Frames::new();
    for (step, offset) in [0.0, 6.0, 18.0, 64.0, 0.0].into_iter().enumerate() {
        let kept = frames.frame(2.0, step == 0, |ui| {
            let body = ui.theme().body;
            ui.set_scroll_offset(LIST, offset);
            ui.scroll(LIST, &Style::column().grow(), |ui| {
                let row = Style::row()
                    .size(Sizing::GROW, Sizing::Fixed(32.0))
                    .clip()
                    .fill(Paint::indexed(1));
                for i in 0..5 {
                    ui.container(ROW.with(i), &row, |ui| {
                        ui.label(Id::new("name"), "abc", &body, false);
                    });
                }
            });
            let target = Id::within(LIST, ROW.with(1));
            let panel = Style::column()
                .size(Sizing::Fixed(40.0), Sizing::Fixed(12.0))
                .fill(Paint::indexed(2));
            ui.floating_clipped(Id::new("menu"), Anchor::below(target), LIST, &panel, |_| {});
        });
        assert_eq!(kept, step > 0);
    }
}

#[test]
fn half_pixel_crossing_zero_changes_the_clip_decoration_in_its_parent_unit() {
    let mut frames = Frames::new();
    for offset in [0.0, 16.0] {
        let kept = frames.frame(2.0, offset == 0.0, |ui| {
            ui.set_scroll_offset(LIST, offset);
            ui.scroll(LIST, &Style::column().grow(), |ui| {
                let row = Style::row()
                    .size(Sizing::GROW, Sizing::Fixed(10.25))
                    .clip()
                    .fill(Paint::indexed(1));
                ui.container(ROW, &row, |_| {});
                ui.spacer(Sizing::GROW, Sizing::Fixed(200.0));
            });
        });
        assert!(!kept);
    }
    let units = &frames.retained.prev.units;
    assert_eq!(units[1].reuse, NONE);
    assert_eq!(units[2].reuse, 2);
}

fn scrollers(ui: &mut Ui, mut seed: u32, offset: f32, changed: bool) {
    let mut next = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        seed.to_be_bytes()[0]
    };
    let body = ui.theme().body;
    let count = u64::from(6 + next() % 8);
    ui.set_scroll_offset(LIST, offset);
    ui.scroll(LIST, &Style::column().grow().gap(0.25), |ui| {
        let cross = Id::new("horizontal");
        ui.set_scroll_offset(cross, offset * 0.5);
        let strip = Style::row().size(Sizing::GROW, Sizing::Fixed(18.25));
        ui.scroll(cross, &strip, |ui| {
            ui.spacer(Sizing::Fixed(200.0), Sizing::GROW);
            ui.label(Id::new("end"), "end", &body, false);
        });
        for i in 0..count {
            let height = 20.0 + f32::from(next()) / 16.0;
            let row = Style::row()
                .size(Sizing::GROW, Sizing::Fixed(height))
                .fill(Paint::indexed(1))
                .pad(f32::from(next() % 8) / 4.0);
            let row = match next() % 3 {
                0 => row.clip(),
                1 => row.layer(),
                _ => row,
            };
            ui.container(ROW.with(i), &row, |ui| {
                let text = if changed && i.is_multiple_of(2) {
                    "A line wider than the viewport"
                } else {
                    "a line wider than the viewport"
                };
                ui.label_truncated(Id::new("text"), text, &body);
            });
        }
        ui.cached(Id::new("footer"), 0, |ui| {
            ui.container(
                Id::new("cached"),
                &strip.layer().fill(Paint::indexed(3)),
                |_| {},
            );
        });
    });
    let target = Id::within(LIST, ROW.with(count / 2));
    let panel = Style::column().clip().pad(0.25).fill(Paint::indexed(2));
    ui.floating_clipped(
        Id::new("menu"),
        Anchor::below(target),
        target,
        &panel,
        |ui| {
            ui.label(Id::new("title"), "menu", &body, false);
        },
    );
}

#[test]
fn randomized_scrolls_and_labels_match_full_layout_and_hashing() {
    for seed in 1..=40 {
        let scale = [1.0, 1.5, 2.0, 2.5][seed % 4];
        let mut frames = Frames::new();
        let offsets = [0.0, 3.75, 40.0, 40.0, 540.0, 0.0, 0.0];
        for (step, offset) in offsets.into_iter().enumerate() {
            frames.frame(scale, step == 0, |ui| {
                scrollers(
                    ui,
                    u32::try_from(seed).unwrap(),
                    offset,
                    (3..6).contains(&step),
                );
            });
        }
    }
}

#[test]
fn a_float_anchored_to_a_later_float_still_reads_the_previous_frame() {
    let mut frames = Frames::new();
    for offset in [0.0, 10.0, 24.0] {
        frames.frame(1.5, true, |ui| {
            scrollers(ui, 1, offset, false);
            let late = Id::new("late");
            let style = Style::row().size(Sizing::Fixed(8.0), Sizing::Fixed(8.0));
            ui.floating(Id::new("early"), Anchor::below(late), &style, |_| {});
            let row = Id::within(LIST, ROW.with(0));
            ui.floating(late, Anchor::below(row), &style, |_| {});
        });
    }
}

#[test]
fn logical_pages_only_reuse_when_declared_offsets_match() {
    let mut core = Core::new(Theme::dark(&FixedShaper));
    let mut laid = Laid::default();
    let mut page = crate::LogicalFlow::new(&[]);
    let env = Env {
        window: Size::new(140.0, 80.0),
        scale: 1.5,
    };
    for (offset, logical, measure) in [(0.0, 0.0, true), (0.0, 6.0, false), (4.0, 6.0, true)] {
        core.begin(env.window, Scale(env.scale), Time::default(), WindowId(1));
        let mut ui = Ui {
            core: &mut core,
            shaper: &FixedShaper,
            draft_pool: None,
        };
        page.set_offset(logical);
        ui.logical_flow(Id::new("page"), &mut page, &Style::column().grow(), |_| {});
        ui.set_scroll_offset(LIST, offset);
        ui.scroll(LIST, &Style::column().grow(), |ui| {
            ui.spacer(Sizing::GROW, Sizing::Fixed(150.0));
        });
        core.finish_build();
        let mut frozen = Vec::new();
        layout::measure_flow(
            &mut core.table,
            &core.prev,
            &mut frozen,
            &mut core.texts,
            env,
            &mut laid,
        );
        assert_eq!(!frozen.is_empty(), measure);
        layout::finish_flows(&mut core.table, &core.prev, env);
        core.commit();
    }
}

#[test]
fn equal_width_glyph_changes_recut_at_the_exact_width_and_keep_hit_targets() {
    let mut frames = Frames::new();
    let title = Id::new("title");
    for (step, (text, visible)) in [("abcdefghij", 4), ("日本語日本", 2), ("ABCDEFGHIJ", 4)]
        .into_iter()
        .enumerate()
    {
        frames.frame(1.5, step == 0, |ui| {
            let mut style = ui.theme().body;
            style.size = 10.0;
            // 35.8 snaps to 36, which would fit one more narrow glyph
            let row = Style::row()
                .clip()
                .size(Sizing::Fixed(35.8), Sizing::Fixed(24.0));
            ui.clickable(ROW, Role::Button, text, &row, |ui, _| {
                ui.label_truncated(title, text, &style);
            });
            ui.label(Id::new("other"), "fixed", &style, false);
        });
        let t = &frames.retained.prev;
        if step > 0 {
            assert_eq!(t.position_calls, [] as [u32; 0]);
        }
        assert_eq!(t.hit(Point::new(30.0, 8.0)), Some(t.find(ROW).unwrap()));
        let at = t.find(Id::within(ROW, title)).unwrap();
        assert_eq!(t.label(at), text);
        let (shaped, lines) = frames.retained.texts.parts(t.labels[0].slot);
        assert_eq!(lines.lines[0].glyphs, 0..visible);
        let ellipsis = lines.lines[1].glyphs.start as usize;
        assert_eq!(shaped.glyphs()[ellipsis].glyph, u32::from('…'));
    }
}

#[test]
fn wrapping_checks_the_minimum_and_final_height_as_well_as_natural_width() {
    let mut frames = Frames::new();
    for (text, measure, count) in [
        ("aa aa bbbb", true, 2),
        ("aa aa cccc", false, 2),
        ("aa cccc aa", true, 3),
        ("aa aaaaa a", true, 3),
        ("aa aaaaa aa", true, 3),
    ] {
        frames.frame(2.0, measure, |ui| {
            let mut style = ui.theme().body;
            style.size = 10.0;
            ui.container(ROW, &Style::column().width(Sizing::Fixed(30.0)), |ui| {
                ui.label(Id::new("text"), text, &style, true);
            });
        });
        let slot = frames.retained.prev.labels[0].slot;
        assert_eq!(frames.retained.texts.parts(slot).1.lines.len(), count);
    }
}

#[test]
fn a_later_width_change_must_not_cut_an_earlier_label_twice() {
    let mut frames = Frames::new();
    for (text, suffix) in [("abcdefghij", "a"), ("ABCDEFGHIJ", "bbb")] {
        frames.frame(1.5, true, |ui| {
            let style = ui.theme().body;
            ui.container(ROW, &Style::row().width(Sizing::Fixed(54.0)), |ui| {
                ui.label_truncated(Id::new("head"), text, &style);
                ui.label(Id::new("tail"), suffix, &style, false);
            });
        });
    }
}

#[test]
fn a_changed_cached_label_rechecks_local_edges_after_fractional_motion() {
    let panel = Style::column()
        .layer()
        .fill(Paint::indexed(1))
        .size(Sizing::GROW, Sizing::Fixed(20.25));
    for cached_first in [true, false] {
        let mut frames = Frames::new();
        for (pad, key, measure) in [(0.25, 0, true), (0.25, 1, false), (0.0, 1, true)] {
            frames.frame(2.0, measure, |ui| {
                ui.spacer(Sizing::GROW, Sizing::Fixed(pad));
                let style = ui.theme().body;
                let text = if key == 0 { "A" } else { "B" };
                let build = |ui: &mut Ui| {
                    ui.container(ROW, &panel, |ui| {
                        ui.label(Id::new("name"), text, &style, false);
                    });
                };
                if cached_first || key != 0 {
                    ui.cached(Id::new("cache"), key, build);
                } else {
                    build(ui);
                }
            });
        }
    }
}

#[test]
fn mixed_scroll_rechecks_a_cached_row_crossing_zero_with_or_without_a_rebuild() {
    let panel = Style::column()
        .layer()
        .fill(Paint::indexed(1))
        .size(Sizing::GROW, Sizing::Fixed(20.0));
    for (scale, key) in [(2.0, 1), (2.0, 0), (1.5, 1), (1.5, 0)] {
        let mut frames = Frames::new();
        for (offset, rev, text, measure) in [
            (0.0, 0, "A", true),
            (0.0, key, "A", false),
            (2.0 / scale, key, "B", true),
            (0.0, key, "A", true),
        ] {
            frames.frame(scale, measure, |ui| {
                ui.set_scroll_offset(LIST, offset);
                ui.scroll(LIST, &Style::column().grow(), |ui| {
                    ui.spacer(Sizing::GROW, Sizing::Fixed(0.5 / scale));
                    ui.cached(Id::new("cache"), rev, |ui| {
                        ui.container(ROW, &panel, |_| {});
                    });
                    ui.spacer(Sizing::GROW, Sizing::Fixed(200.0));
                });
                let body = ui.theme().body;
                ui.label(Id::new("status"), text, &body, false);
            });
        }
        assert_eq!(frames.retained.prev.units[2].reuse, NONE);
    }
}

#[test]
fn mixed_scroll_compares_reordered_cached_units_with_their_sources() {
    let mut frames = Frames::new();
    for (offset, order) in [(0.0, [0, 1]), (31.0, [1, 0])] {
        frames.frame(2.0, true, |ui| {
            ui.set_scroll_offset(LIST, offset);
            ui.scroll(LIST, &Style::column().grow(), |ui| {
                ui.spacer(Sizing::GROW, Sizing::Fixed(0.25));
                for i in order {
                    ui.cached(Id::new("cache").with(i), 0, |ui| {
                        let height = if i == 0 { 20.0 } else { 30.0 };
                        let panel = Style::column()
                            .layer()
                            .size(Sizing::GROW, Sizing::Fixed(height));
                        ui.container(ROW.with(i), &panel, |ui| {
                            let fill = Style::column().grow().fill(Paint::indexed(1));
                            if i == 0 {
                                ui.container(Id::new("clip"), &fill.clip(), |_| {});
                            } else {
                                ui.spacer(Sizing::GROW, Sizing::Fixed(10.0));
                                ui.container(Id::new("stable"), &fill, |_| {});
                            }
                        });
                    });
                }
                ui.spacer(Sizing::GROW, Sizing::Fixed(200.0));
            });
        });
    }
    let units = &frames.retained.prev.units;
    assert_eq!(units[2].reuse, 4);
    // only the parent paints the clipped child's changed decoration
    assert_eq!(units[3].reuse, NONE);
    assert_eq!(units[4].reuse, 3);
}

#[test]
fn paint_only_labels_reuse_layout_but_mixed_changes_remeasure() {
    let mut frames = Frames::new();
    for (scale, offset, color, measure) in [
        (2.0, 0.0, 1, true),
        (2.0, 0.0, 2, false),
        (2.0, 0.0, 2, false),
        (2.0, 3.0, 3, true),
        (1.5, 3.0, 4, true),
    ] {
        frames.frame(scale, measure, |ui| {
            let mut style = ui.theme().body;
            style.paint = Paint::indexed(color);
            ui.set_scroll_offset(LIST, offset);
            ui.scroll(LIST, &Style::column().grow(), |ui| {
                ui.label(ROW, "unchanged", &style, false);
                ui.spacer(Sizing::GROW, Sizing::Fixed(120.0));
            });
        });
    }
}
