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
        let old = self.painter.hashes.clone();
        let mut kept = false;
        for (core, full) in [(&mut self.retained, false), (&mut self.full, true)] {
            core.begin(env.window, Scale(scale), Time::default(), WindowId(1));
            build(&mut Ui {
                core,
                shaper: &FixedShaper,
            });
            core.finish_build();
            let mut fresh = Laid::default();
            if full {
                for range in &mut core.table.cached {
                    range.copied = false;
                }
            }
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
            assert_eq!(!frozen.is_empty(), full || measure);
            let paint = PaintEnv {
                table: &core.table,
                texts: &core.texts,
                shaper: &FixedShaper,
                arena: &arena,
                atlas: &atlas,
                scale,
            };
            if full {
                for i in 0..core.table.units.len() {
                    assert_eq!(self.painter.hashes[i], unit_hash(&paint, i), "unit {i}");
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
            assert_eq!((s.offset, s.content), (t.offset, t.content));
        }
        kept
    }
}

const LIST: Id = Id::new("list");
const ROW: Id = Id::new("row");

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

fn scrollers(ui: &mut Ui, mut seed: u32, offset: f32) {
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
                ui.label_truncated(Id::new("text"), "a line wider than the viewport", &body);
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
fn randomized_scrolls_match_full_measurement_position_and_hashing() {
    for seed in 1..=40 {
        let scale = [1.0, 1.5, 2.0, 2.5][seed % 4];
        let mut frames = Frames::new();
        for (step, offset) in [0.0, 3.75, 98.5, 540.0, 0.0].into_iter().enumerate() {
            frames.frame(scale, step == 0, |ui| {
                scrollers(ui, u32::try_from(seed).unwrap(), offset);
            });
        }
    }
}

#[test]
fn a_float_anchored_to_a_later_float_still_reads_the_previous_frame() {
    let mut frames = Frames::new();
    for offset in [0.0, 10.0, 24.0] {
        frames.frame(1.5, true, |ui| {
            scrollers(ui, 1, offset);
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
