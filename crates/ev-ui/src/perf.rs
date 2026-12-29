//! Perf cases for `ev-gauge`, under the `perf` feature. Run them with
//! `cargo run --release -p ev-ui --features perf --example perf`.
//!
//! Every sample is one full frame through the driver (input, build,
//! layout, hash, paint, null render) with the fixed-metrics shaper. The
//! fixture is built, and its buffers warmed, before the first sample.

// fixture arithmetic on counts far below any precision or width limit
#![allow(clippy::cast_precision_loss)]

use std::fmt::Write as _;
use std::sync::Arc;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::color::Paint;
use ev_draw::geom::{Scale, Size};
use ev_draw::render::NullRenderer;
use ev_draw::text::{FixedShaper, FontId, TextStyle};
use ev_gauge::{Case, Run};
use ev_host::{
    Event, Modifiers, Pointer, PointerKind, Script, Scroll, ScrollUnit, Time, WindowId,
    WindowOptions,
};

use crate::core::Core;
use crate::layout::{self, Env};
use crate::perf_grid as grid;
use crate::perf_text_field as field;
use crate::{Align, Anchor, App, Driver, Id, NullPresenter, Role, Sizing, Style, Theme, Ui};

/// The cases of this crate, with p95 budgets in microseconds.
pub const CASES: &[Case] = &[
    Case::new("ui.frame.steady", 40, frame_steady).zero_alloc(),
    Case::new("ui.frame.hover", 50, frame_hover).zero_alloc(),
    Case::new("ui.frame.scroll", 50, frame_scroll).zero_alloc(),
    Case::new("ui.frame.cached", 10, frame_cached).zero_alloc(),
    Case::new("ui.frame.text", 80, frame_text),
    Case::new("ui.frame.resize", 150, frame_resize).zero_alloc(),
    Case::new("ui.frame.big", 300, frame_big).zero_alloc(),
    Case::new("ui.frame.big_cached", 30, frame_big_cached).zero_alloc(),
    Case::new("ui.frame.stateful_list", 60, frame_stateful::<600>).zero_alloc(),
    Case::new("ui.frame.stateful_rows", 60, frame_stateful::<1>).zero_alloc(),
    Case::new("ui.frame.rows_cached", 60, frame_rows_cached).zero_alloc(),
    Case::new("ui.frame.rows_scroll", 2_000, frame_rows_scroll).zero_alloc(),
    Case::new("ui.frame.rows_pointer", 2_000, frame_rows_pointer).zero_alloc(),
    Case::new("ui.frame.rows_wheel", 2_000, frame_rows_wheel).zero_alloc(),
    Case::new("ui.frame.rows_reorder", 2_000, frame_rows_reorder).zero_alloc(),
    Case::new("ui.frame.rows_swap_front", 2_000, frame_rows_swap_front).zero_alloc(),
    Case::new("ui.layout", 30, layout_only).zero_alloc(),
    Case::new("ui.field.steady", 20, field::steady).zero_alloc(),
    Case::new("ui.field.caret", 20, field::caret),
    Case::new("ui.field.type", 60, field::typing),
    Case::new("ui.field.type_64k", 400, field::typing_64k),
    Case::new("ui.field.type_64k_p1", 4000, field::typing_64k_p1),
    Case::new("ui.field.type_64k_p64", 400, field::typing_64k_p64),
    Case::new("ui.field.type_64k_p1024", 400, field::typing_64k_p1024),
    Case::new("ui.field.type_64k_p8192", 600, field::typing_64k_p8192),
    Case::new("ui.field.select_drag", 30, field::select_drag),
    Case::new("ui.field.resize_64k_p1", 0, field::resize::<1>).report_only(),
    Case::new("ui.field.resize_1k", 0, field::resize::<1_000>).report_only(),
    Case::new("ui.field.resize_10k", 0, field::resize::<10_000>).report_only(),
    Case::new("ui.field.resize_50k", 0, field::resize::<50_000>).report_only(),
    Case::new("ui.grid.steady", 30, grid::steady).zero_alloc(),
    Case::new("ui.grid.redraw", 2500, grid::redraw),
    Case::new("ui.grid.scroll_burst", 500, grid::scroll_burst),
];

const SAMPLES: usize = 300;
const WIDTH: f32 = 1280.0;
const HEIGHT: f32 = 800.0;

fn text(size: f32) -> TextStyle {
    TextStyle {
        font: FontId(0),
        size,
        line_height: size * 1.4,
        paint: Paint::indexed(3),
        underline: false,
        strike: false,
        background: None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Cache {
    Off,
    Panels,
    Stateful { rows: usize, revision: u64 },
    Rows,
}

/// A title bar with 12 tabs, a sidebar of list items with two labels each,
/// a paragraph that wraps, a status bar, and one open menu of 10 items:
/// about 300 nodes for 40 items.
struct Chrome {
    tabs: Vec<String>,
    titles: Vec<String>,
    subtitles: Vec<String>,
    menu: Vec<String>,
    status: String,
    paragraph: String,
    cache: Cache,
    row_order: Vec<usize>,
    /// The key of the status bar: bumped when its text changes.
    status_rev: u64,
    #[cfg(test)]
    activated: Option<Id>,
    #[cfg(test)]
    nested: bool,
    #[cfg(test)]
    targets: Vec<Option<Id>>,
    #[cfg(test)]
    wheel_owners: Vec<Option<Id>>,
}

impl Chrome {
    fn new(items: usize, cache: Cache) -> Self {
        Self {
            cache,
            row_order: (0..items).collect(),
            status_rev: 0,
            #[cfg(test)]
            activated: None,
            #[cfg(test)]
            nested: false,
            #[cfg(test)]
            targets: Vec::new(),
            #[cfg(test)]
            wheel_owners: Vec::new(),
            tabs: (0..12).map(|i| format!("Session {i}")).collect(),
            titles: (0..items).map(|i| format!("Refactor module {i}")).collect(),
            subtitles: (0..items).map(|i| format!("claude  {i}m ago")).collect(),
            menu: (0..10).map(|i| format!("Command {i}")).collect(),
            status: String::from("status 0"),
            paragraph: "the quick brown fox jumps over the lazy dog ".repeat(30),
        }
    }

    /// Replaces the status text without allocating once it has grown.
    fn set_status(&mut self, n: usize) {
        self.status.clear();
        let _ = write!(self.status, "status {}", n % 10);
        self.status_rev += 1;
    }
}

impl Chrome {
    fn tab_bar(&self, ui: &mut Ui) {
        let tab_bar = Style::row()
            .layer()
            .size(Sizing::GROW, Sizing::Fixed(32.0))
            .fill(Paint::indexed(1))
            .pad(4.0)
            .gap(4.0)
            .align(Align::Start, Align::Center);
        ui.container(Id::new("titlebar"), &tab_bar, |ui| {
            for (i, tab) in self.tabs.iter().enumerate() {
                let style = Style::row()
                    .size(Sizing::Fixed(96.0), Sizing::Fixed(24.0))
                    .fill(Paint::indexed(2))
                    .radius(4.0)
                    .align(Align::Center, Align::Center);
                let id = Id::new("tab").with(i as u64);
                ui.clickable(id, Role::Tab, tab, &style, |ui, _| {
                    let dot = Style::row()
                        .size(Sizing::Fixed(6.0), Sizing::Fixed(6.0))
                        .fill(Paint::indexed(5))
                        .radius(3.0);
                    ui.container(Id::new("dot"), &dot, |_| {});
                    ui.label(Id::new("t"), tab, &text(12.0), false);
                });
            }
        });
    }

    fn sidebar(&self, ui: &mut Ui) {
        let sidebar = Style::column()
            .size(Sizing::Fixed(240.0), Sizing::GROW)
            .fill(Paint::indexed(1));
        ui.scroll(Id::new("sidebar"), &sidebar, |ui| {
            if let Cache::Stateful { rows, revision } = self.cache {
                // keep the same contents for a single list or one cache per row.
                // state read before a row opens needs an explicit claim.
                for group in self.row_order.chunks(rows) {
                    ui.cached(Id::new("list").with(group[0] as u64), revision, |ui| {
                        for &i in group {
                            let builds = ui.state::<u64>(Id::new("builds").with(i as u64));
                            assert_eq!(*builds, revision);
                            *builds += 1;
                            self.item(ui, i);
                        }
                    });
                }
                return;
            }
            for &i in &self.row_order {
                if self.cache == Cache::Rows {
                    ui.cached(Id::new("row").with(i as u64), 0, |ui| self.item(ui, i));
                } else {
                    self.item(ui, i);
                }
            }
            #[cfg(test)]
            if self.nested {
                // an empty child layer forces one unsplit sidebar chunk.
                let layer = Style::row()
                    .size(Sizing::Fixed(0.0), Sizing::Fixed(0.0))
                    .layer();
                ui.container(Id::new("layer"), &layer, |_| {});
            }
        });
    }

    fn item(&self, ui: &mut Ui, i: usize) {
        let item = Style::row()
            .size(Sizing::GROW, Sizing::Fixed(44.0))
            .pad(4.0)
            .gap(8.0);
        let id = Id::new("item").with(i as u64);
        ui.clickable(id, Role::ListItem, &self.titles[i], &item, |ui, _| {
            let avatar = Style::row()
                .size(Sizing::Fixed(32.0), Sizing::Fixed(32.0))
                .fill(Paint::indexed(2))
                .radius(16.0);
            ui.container(Id::new("avatar"), &avatar, |_| {});
            ui.container(Id::new("text"), &Style::column(), |ui| {
                ui.label(Id::new("title"), &self.titles[i], &text(13.0), false);
                ui.label(Id::new("sub"), &self.subtitles[i], &text(11.0), false);
            });
        });
    }

    fn status_bar(&self, ui: &mut Ui) {
        let status = Style::row()
            .layer()
            .size(Sizing::GROW, Sizing::Fixed(20.0))
            .fill(Paint::indexed(1))
            .pad(2.0);
        ui.container(Id::new("status"), &status, |ui| {
            ui.label(Id::new("status-text"), &self.status, &text(11.0), false);
        });
    }
}

impl App for Chrome {
    #[cfg(test)]
    fn pre_input(&mut self, cx: &mut crate::EventCx, target: Option<Id>, event: &Event) {
        if matches!(event, Event::Pointer(_) | Event::Scroll(_)) {
            self.targets.push(target);
        }
        if let Event::Scroll(wheel) = event {
            let p = crate::interact::point(wheel.position);
            self.wheel_owners
                .push(cx.geometry().wheel_target(p).map(|n| n.id()));
        }
    }

    fn build(&mut self, ui: &mut Ui) {
        #[cfg(test)]
        if let Some(id) = ui.focused()
            && ui.last_click_order(id).is_some()
        {
            self.activated = Some(id);
        }
        // with caching, the stable panels are copied while their key (a
        // revision number the owner bumps when their data changes) holds
        if self.cache == Cache::Off {
            self.tab_bar(ui);
        } else {
            ui.cached(Id::new("tabs"), 0, |ui| self.tab_bar(ui));
        }
        ui.container(Id::new("middle"), &Style::row().grow(), |ui| {
            if self.cache == Cache::Panels {
                ui.cached(Id::new("side"), 0, |ui| self.sidebar(ui));
            } else {
                self.sidebar(ui);
            }
            ui.container(Id::new("main"), &Style::column().grow().pad(8.0), |ui| {
                ui.label(Id::new("paragraph"), &self.paragraph, &text(13.0), true);
                ui.reserve(Id::new("surface"), Role::List, Sizing::GROW, Sizing::GROW);
            });
        });
        if self.cache == Cache::Off {
            self.status_bar(ui);
        } else {
            ui.cached(Id::new("bar"), self.status_rev, |ui| self.status_bar(ui));
        }
        let menu = Style::column().fill(Paint::indexed(2)).pad(4.0).radius(6.0);
        ui.floating(
            Id::new("menu"),
            Anchor::below(Id::within(Id::new("titlebar"), Id::new("tab").with(3))),
            &menu,
            |ui| {
                for (i, item) in self.menu.iter().enumerate() {
                    let row = Style::row().size(Sizing::Fixed(160.0), Sizing::Fixed(24.0));
                    let id = Id::new("mi").with(i as u64);
                    ui.clickable(id, Role::MenuItem, item, &row, |ui, _| {
                        ui.label(Id::new("l"), item, &text(12.0), false);
                        ui.label(Id::new("k"), "Cmd+K", &text(11.0), false);
                    });
                }
            },
        );
    }
}

type Bench = Script<Driver<Chrome, NullPresenter>>;

fn bench(items: usize, cache: Cache) -> (Bench, WindowId) {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 16);
    let atlas = Atlas::default();
    let renderer = NullRenderer::new(arena.clone(), heap, atlas.clone());
    let shaper = Arc::new(FixedShaper);
    let theme = Theme::dark(&*shaper);
    let options = WindowOptions {
        size: (WIDTH, HEIGHT),
        ..WindowOptions::default()
    };
    let driver = Driver::new(
        Chrome::new(items, cache),
        NullPresenter(renderer),
        shaper,
        atlas,
        arena,
        options,
        theme,
    );
    let mut script = Script::new(driver);
    let window = script.windows()[0];
    script.send(window, resize(WIDTH));
    settle(&mut script, window);
    (script, window)
}

fn settle(script: &mut Bench, window: WindowId) {
    while script.frame(window) {}
}

fn resize(width: f32) -> Event {
    Event::Resized {
        size: (width, HEIGHT),
        scale: 2.0,
    }
}

fn pointer_move(x: f32, y: f32) -> Event {
    Event::Pointer(Pointer {
        kind: PointerKind::Moved,
        position: (x, y),
        button: None,
        clicks: 0,
        modifiers: Modifiers::NONE,
        time: Time::default(),
    })
}

/// Any frame that changes nothing: the window becomes visible again.
fn nudge(script: &mut Bench, window: WindowId) {
    script.send(window, Event::Visibility(true));
    assert!(script.frame(window));
}

/// Draws a few frames of the kind the case will sample, outside the
/// samples, so buffers and the atlas are at their final size.
fn warm(script: &mut Bench, window: WindowId, mut frame: impl FnMut(&mut Bench, WindowId, usize)) {
    for n in 0..40 {
        frame(script, window, n);
    }
}

/// Mean nanoseconds per phase over the samples of a case, noted on it:
/// where a frame's time goes.
#[derive(Default)]
struct Phases {
    sum: [u64; 6],
    frames: u64,
}

impl Phases {
    fn add(&mut self, script: &Bench) {
        let p = script.handler().stats().phases;
        for (sum, v) in self
            .sum
            .iter_mut()
            .zip([p.input, p.build, p.layout, p.hash, p.paint, p.render])
        {
            *sum += v;
        }
        self.frames += 1;
    }

    fn note(&self, run: &mut Run) {
        let mean = |i: usize| (self.sum[i] / self.frames.max(1)) as f64;
        run.note("ns_input", mean(0));
        run.note("ns_build", mean(1));
        run.note("ns_layout", mean(2));
        run.note("ns_hash", mean(3));
        run.note("ns_paint", mean(4));
        run.note("ns_render", mean(5));
    }
}

fn frame_steady(run: &mut Run) {
    let (mut script, window) = bench(40, Cache::Off);
    warm(&mut script, window, |s, w, _| nudge(s, w));
    let mut phases = Phases::default();
    for _ in 0..SAMPLES {
        run.sample(|| nudge(&mut script, window));
        phases.add(&script);
    }
    phases.note(run);
    run.note("nodes", f64::from(script.handler().stats().nodes));
}

fn frame_cached(run: &mut Run) {
    cached_frame(run, 40, Cache::Panels);
}

fn frame_big_cached(run: &mut Run) {
    cached_frame(run, 600, Cache::Panels);
}

fn frame_stateful<const ROWS: usize>(run: &mut Run) {
    cached_frame(
        run,
        600,
        Cache::Stateful {
            rows: ROWS,
            revision: 0,
        },
    );
}

fn frame_rows_cached(run: &mut Run) {
    cached_frame(run, 600, Cache::Rows);
}

// Swap one pair among the last four offscreen rows. Alternating pairs
// gives four orders, so neither of the two frame buffers stays in order.
fn reorder(script: &mut Bench, window: WindowId, n: usize) {
    let order = &mut script.handler_mut().app_mut().row_order;
    let at = order.len() - 2 - (n % 2) * 2;
    order.swap(at, at + 1);
    nudge(script, window);
}

fn frame_rows_reorder(run: &mut Run) {
    sample_frames(run, 600, Cache::Rows, reorder);
}

// leave a long, unchanged suffix after a visible edit. alternate pairs
// here too so that both frame buffers see a change.
fn swap_front(script: &mut Bench, window: WindowId, n: usize) {
    let at = 4 + (n % 2) * 2;
    script.handler_mut().app_mut().row_order.swap(at, at + 1);
    nudge(script, window);
}

fn frame_rows_swap_front(run: &mut Run) {
    sample_frames(run, 600, Cache::Rows, swap_front);
}

#[test]
fn changing_the_tail_keeps_the_copied_rows_in_order() {
    check_reorder(reorder);
}

#[test]
fn changing_the_front_keeps_the_copied_rows_in_order() {
    check_reorder(swap_front);
}

#[cfg(test)]
fn check_reorder(step: fn(&mut Bench, WindowId, usize)) {
    let (mut script, window) = bench(600, Cache::Rows);
    let ids: Vec<_> = script
        .handler()
        .geometry()
        .iter()
        .filter(|row| row.role() == Role::ListItem)
        .map(|row| row.id())
        .collect();
    for n in 0..8 {
        step(&mut script, window, n);
        let driver = script.handler();
        let geometry = driver.geometry();
        let mut rows = geometry.iter().filter(|node| node.role() == Role::ListItem);
        for (position, &index) in driver.app().row_order.iter().enumerate() {
            let row = rows.next().unwrap();
            assert_eq!(row.id(), ids[index]);
            assert_eq!(geometry.rect(ids[index]), Some(row.rect()));
            assert_eq!(row.label(), driver.app().titles[index]);
            let expected = 32.0 + position as f32 * 44.0;
            assert!((row.rect().y - expected).abs() < f32::EPSILON);
            if position == 4 {
                let point = ev_draw::geom::Point::new(100.0, expected + 20.0);
                assert_eq!(geometry.hit(point).unwrap().id(), ids[index]);
            }
        }
        assert!(rows.next().is_none());
        assert_eq!(driver.stats().nodes_cached, 3039);
        let emitted = driver.stats().instances_emitted;
        assert!(emitted < 4096, "swap emitted {emitted} instances");
    }
}

#[cfg(test)]
fn visible((ins, slot): &(ev_draw::instance::Instance, ev_draw::frame::Slot)) -> bool {
    let [x, y, w, h] = slot.clip;
    let rect = ins.rect().translate(slot.offset[0], slot.offset[1]);
    // keep a margin for glyph snapping, shadow and edge coverage.
    let clip = ev_draw::geom::Rect::new(x, y, w, h).inset(-ins.blur() - 1.0);
    w <= 0.0 || h <= 0.0 || !rect.intersect(clip).is_empty()
}

#[test]
fn scrolling_reuses_only_parts_whose_missing_ink_stays_hidden() {
    let (mut list, window) = bench(600, Cache::Rows);
    let (mut reference, other) = bench(600, Cache::Rows);
    reference.handler_mut().app_mut().nested = true;
    let draws = |script: &Bench| {
        script
            .handler()
            .presenter()
            .0
            .resolved()
            .filter(visible)
            .collect::<Vec<_>>()
    };
    let mut most = 0;
    // cross several part boundaries with cold labels in both directions.
    for dy in [
        -6.0, -97.0, -2210.0, -6800.0, -4000.0, 120.0, 7800.0, 7000.0,
    ] {
        for (script, id) in [(&mut list, window), (&mut reference, other)] {
            let wheel = Scroll::new((0.0, dy), ScrollUnit::Pixels).with_position((120.0, 350.0));
            script.send(id, Event::Scroll(wheel));
            assert!(script.frame(id));
            settle(script, id);
        }
        let actual = draws(&list);
        let expected = draws(&reference);
        assert_eq!(actual.len(), expected.len(), "scroll {dy}");
        for (i, (a, b)) in actual.iter().zip(&expected).enumerate() {
            assert_eq!(a, b, "scroll {dy}, instance {i}");
        }
        let submitted = list.handler().stats().render.instances;
        assert!(
            submitted < 6000,
            "scroll {dy} submitted {submitted} instances"
        );
        most = most.max(list.handler().stats().instances_emitted);
    }
    assert!(most < 6000, "scroll emitted {most} instances");
}

#[test]
fn fractional_scroll_keeps_the_same_glyph_rows_after_a_round_trip() {
    for scale in [1.25, 1.5, 1.75] {
        let (mut list, window) = bench(600, Cache::Rows);
        let (mut reference, other) = bench(600, Cache::Rows);
        reference.handler_mut().app_mut().nested = true;
        for (script, id) in [(&mut list, window), (&mut reference, other)] {
            script.send(
                id,
                Event::Resized {
                    size: (WIDTH, HEIGHT),
                    scale,
                },
            );
            settle(script, id);
        }
        let glyphs = |script: &Bench| {
            script
                .handler()
                .presenter()
                .0
                .resolved()
                .filter(visible)
                .filter(|(ins, _)| ins.glyph != 0)
                .collect::<Vec<_>>()
        };
        // return through the top of the list with a different set of
        // retained chunks. a fractional baseline can land on a half pixel.
        for i in 0..52 {
            let dy = if (i / 24) % 2 == 0 { -187.0 } else { 187.0 };
            for (script, id) in [(&mut list, window), (&mut reference, other)] {
                let wheel =
                    Scroll::new((0.0, dy), ScrollUnit::Pixels).with_position((100.0, 100.0));
                script.send(id, Event::Scroll(wheel));
                assert!(script.frame(id));
                settle(script, id);
            }
            let actual = glyphs(&list);
            let expected = glyphs(&reference);
            assert!(actual.len() > 100);
            assert_eq!(actual.len(), expected.len(), "scale {scale}, step {i}");
            for (j, (a, b)) in actual.iter().zip(&expected).enumerate() {
                assert_eq!(a, b, "scale {scale}, step {i}, glyph {j}");
            }
        }
    }
}

#[test]
fn changed_rows_draw_the_same_instances_as_one_unsplit_layer() {
    let (mut list, window) = bench(600, Cache::Rows);
    let (mut reference, other) = bench(600, Cache::Rows);
    reference.handler_mut().app_mut().nested = true;
    // warm all subpixel variants, then change visible and offscreen
    // labels, cross part boundaries, shrink below the split and regrow.
    for (count, a, b, height, scale) in [
        (600, 0, 1, 28_000.0, 1.5),
        (600, 1, 512, HEIGHT, 1.5),
        (600, 50, 51, HEIGHT, 1.5),
        (600, 598, 599, 28_000.0, 2.0),
        (600, 598, 599, HEIGHT, 2.0),
        (100, 0, 99, HEIGHT, 2.0),
        (103, 2, 102, HEIGHT, 2.0),
        (600, 0, 550, HEIGHT, 2.0),
    ] {
        for (script, id) in [(&mut list, window), (&mut reference, other)] {
            let order = &mut script.handler_mut().app_mut().row_order;
            *order = (0..count).collect();
            order.swap(a, b);
            script.send(
                id,
                Event::Resized {
                    size: (WIDTH, height),
                    scale,
                },
            );
            nudge(script, id);
            settle(script, id);
        }
        let draws = |script: &Bench| {
            script
                .handler()
                .presenter()
                .0
                .resolved()
                // compare every instance for the fully exposed list.
                .filter(|pair| height > HEIGHT || visible(pair))
                .collect::<Vec<_>>()
        };
        let actual = draws(&list);
        let expected = draws(&reference);
        assert_eq!(actual.len(), expected.len(), "swap {a}, {b}");
        for (i, pair) in actual.iter().zip(expected.iter()).enumerate() {
            assert_eq!(pair.0, pair.1, "swap {a}, {b}, instance {i}");
        }
    }
}

fn cached_frame(run: &mut Run, items: usize, cache: Cache) {
    sample_frames(run, items, cache, |s, w, _| nudge(s, w));
}

fn sample_frames(
    run: &mut Run,
    items: usize,
    cache: Cache,
    mut frame: impl FnMut(&mut Bench, WindowId, usize),
) {
    let (mut script, window) = bench(items, cache);
    warm(&mut script, window, &mut frame);
    let mut phases = Phases::default();
    for n in 0..SAMPLES {
        run.sample(|| frame(&mut script, window, n));
        phases.add(&script);
    }
    phases.note(run);
    run.note("nodes", f64::from(script.handler().stats().nodes));
    run.note("cached", f64::from(script.handler().stats().nodes_cached));
    run.note(
        "submitted",
        f64::from(script.handler().stats().render.instances),
    );
    run.note(
        "emitted",
        f64::from(script.handler().stats().instances_emitted),
    );

    if let Cache::Stateful { rows, revision } = cache {
        // rebuild outside the samples to check that all row values survived.
        let copied = script.handler().stats().nodes_cached;
        script.handler_mut().app_mut().cache = Cache::Stateful {
            rows,
            revision: revision + 1,
        };
        nudge(&mut script, window);
        assert!(script.handler().stats().nodes_cached < copied);
    }
}

fn row_y(n: usize) -> f32 {
    32.0 + 44.0 * (n % 16) as f32 + 20.0
}

fn hover_step(script: &mut Bench, window: WindowId, n: usize) {
    script.send(window, pointer_move(120.0, row_y(n)));
    script.frame(window);
}

// deliver a burst against one committed frame. rotate the first point
// so the last pointer position changes from frame to frame too.
fn pointer_burst(script: &mut Bench, window: WindowId, n: usize) {
    for i in n..n + 16 {
        script.send(window, pointer_move(120.0, row_y(i)));
    }
    assert!(script.frame(window));
}

fn wheel_burst(script: &mut Bench, window: WindowId, n: usize) {
    let dy = if n % 40 < 20 { -1.0 } else { 1.0 };
    for i in n..n + 16 {
        let wheel = Scroll::new((0.0, dy), ScrollUnit::Pixels).with_position((120.0, row_y(i)));
        script.send(window, Event::Scroll(wheel));
    }
    assert!(script.frame(window));
}

fn frame_rows_pointer(run: &mut Run) {
    sample_frames(run, 600, Cache::Rows, pointer_burst);
}

fn frame_rows_wheel(run: &mut Run) {
    sample_frames(run, 600, Cache::Rows, wheel_burst);
}

#[cfg(test)]
const SIDEBAR: Id = Id::within(Id::new("middle"), Id::new("sidebar"));

#[cfg(test)]
fn row_id(index: u64) -> Id {
    Id::within(SIDEBAR, Id::new("item").with(index))
}

#[test]
fn row_bursts_route_every_event_before_the_frame() {
    let (mut script, window) = bench(600, Cache::Rows);
    let rows: Vec<_> = (0..16).map(|i| Some(row_id(i))).collect();
    let check = |script: &mut Bench, step: fn(&mut Bench, WindowId, usize), top: f32| {
        script.handler_mut().app_mut().targets.clear();
        step(script, window, 0);
        let driver = script.handler();
        assert_eq!(driver.app().targets, rows);
        assert_eq!(driver.stats().nodes_cached, 3039);
        let first = driver.geometry().rect(row_id(0)).unwrap();
        assert!((first.y - top).abs() < f32::EPSILON);
    };
    check(&mut script, pointer_burst, 32.0);
    check(&mut script, wheel_burst, 16.0);
    assert_eq!(script.handler().app().wheel_owners, [Some(SIDEBAR); 16]);
}

#[test]
fn input_uses_presented_rows_while_a_press_spans_a_reorder() {
    let (mut script, window) = bench(600, Cache::Rows);
    let [first, second, third] = [0, 1, 2].map(row_id);
    let pointer = |kind| {
        Event::Pointer(
            Pointer::new(kind, (120.0, row_y(0)))
                .with_button(ev_host::Button::Left)
                .with_clicks(1),
        )
    };
    script.send(window, pointer(PointerKind::Down));
    assert_eq!(script.handler().focused_node_id(), Some(first));

    // the app has changed, but the user still sees the old order.
    script.handler_mut().app_mut().row_order.swap(0, 1);
    for i in [1, 2] {
        let wheel = Scroll::new((0.0, -6.0), ScrollUnit::Pixels).with_position((120.0, row_y(i)));
        script.send(window, Event::Scroll(wheel));
    }
    assert!(script.frame(window));
    let driver = script.handler();
    assert_eq!(driver.app().targets, [first, second, third].map(Some));
    assert_eq!(driver.app().wheel_owners, [Some(SIDEBAR); 2]);
    assert_eq!(driver.stats().nodes_cached, 3039);
    let y = driver.geometry().rect(second).unwrap().y;
    assert!((y - 20.0).abs() < f32::EPSILON);

    // release sees the new first row. the press must not transfer to it.
    script.send(window, pointer(PointerKind::Up));
    assert!(script.frame(window));
    let driver = script.handler();
    assert_eq!(
        driver.app().targets,
        [first, second, third, second].map(Some)
    );
    assert_eq!(driver.focused_node_id(), Some(first));
    assert_eq!(driver.app().activated, None);
}

fn frame_hover(run: &mut Run) {
    let (mut script, window) = bench(40, Cache::Off);
    warm(&mut script, window, hover_step);
    let mut phases = Phases::default();
    for n in 0..SAMPLES {
        run.sample(|| hover_step(&mut script, window, n));
        phases.add(&script);
    }
    phases.note(run);
}

fn scroll_step(script: &mut Bench, window: WindowId, n: usize) {
    // reverse before reaching the end so every sample moves the sidebar
    let dy = if n % 40 < 20 { -6.0 } else { 6.0 };
    let wheel = Scroll::new((0.0, dy), ScrollUnit::Pixels).with_position((120.0, 350.0));
    script.send(window, Event::Scroll(wheel));
    assert!(script.frame(window));
}

fn frame_rows_scroll(run: &mut Run) {
    sample_frames(run, 600, Cache::Rows, scroll_step);
}

fn frame_scroll(run: &mut Run) {
    let (mut script, window) = bench(40, Cache::Off);
    warm(&mut script, window, scroll_step);
    let mut phases = Phases::default();
    let mut rebuilt = 0;
    for n in 0..SAMPLES {
        run.sample(|| scroll_step(&mut script, window, n));
        phases.add(&script);
        rebuilt += script.handler().stats().layers_rebuilt;
    }
    phases.note(run);
    run.note("layers_rebuilt", f64::from(rebuilt));
}

fn text_step(script: &mut Bench, window: WindowId, n: usize) {
    script.handler_mut().app_mut().set_status(n);
    nudge(script, window);
}

fn frame_text(run: &mut Run) {
    let (mut script, window) = bench(40, Cache::Off);
    warm(&mut script, window, text_step);
    let mut phases = Phases::default();
    for n in 0..SAMPLES {
        run.sample(|| text_step(&mut script, window, n));
        phases.add(&script);
    }
    phases.note(run);
}

fn resize_step(script: &mut Bench, window: WindowId, n: usize) {
    script.send(window, resize(WIDTH - (n % 2) as f32 * 40.0));
    assert!(script.frame(window));
}

fn frame_resize(run: &mut Run) {
    let (mut script, window) = bench(40, Cache::Off);
    warm(&mut script, window, resize_step);
    let mut phases = Phases::default();
    for n in 0..SAMPLES {
        run.sample(|| resize_step(&mut script, window, n));
        let stats = script.handler().stats();
        assert_eq!((stats.texts_shaped, stats.texts_wrapped), (0, 1));
        phases.add(&script);
    }
    phases.note(run);
}

fn frame_big(run: &mut Run) {
    // 600 items of 5 nodes each: about 3,000 nodes
    let (mut script, window) = bench(600, Cache::Off);
    warm(&mut script, window, |s, w, _| nudge(s, w));
    let mut phases = Phases::default();
    for _ in 0..SAMPLES {
        run.sample(|| nudge(&mut script, window));
        phases.add(&script);
    }
    phases.note(run);
    run.note("nodes", f64::from(script.handler().stats().nodes));
}

fn layout_only(run: &mut Run) {
    let shaper = FixedShaper;
    let mut core = Core::new(Theme::dark(&shaper));
    let size = Size::new(WIDTH, HEIGHT);
    let mut app = Chrome::new(40, Cache::Off);
    core.begin(size, Scale(2.0), ev_host::Time::from_nanos(0), WindowId(1));
    {
        let mut ui = Ui {
            core: &mut core,
            shaper: &shaper,
            draft_pool: None,
        };
        app.build(&mut ui);
    }
    core.finish_build();
    let env = Env {
        window: size,
        scale: 2.0,
    };
    // the previous table only serves anchors this frame cannot place
    let prev = crate::node::Table::new();
    let mut frozen = Vec::new();
    layout::run(&mut core.table, &mut frozen, &mut core.texts, env, &prev);
    for _ in 0..SAMPLES {
        run.sample(|| layout::run(&mut core.table, &mut frozen, &mut core.texts, env, &prev));
    }
    run.note("nodes", core.table.len() as f64);
}

#[test]
fn large_sidebar_scrolls_to_the_last_item() {
    use ev_draw::geom::Rect;
    use ev_host::{Button, Scroll, ScrollUnit};

    let (mut script, window) = bench(3000, Cache::Off);
    let last = script
        .handler()
        .geometry()
        .iter()
        .find(|n| n.role() == Role::ListItem && n.label() == "Refactor module 2999")
        .unwrap();
    assert!(last.rect().intersect(last.clip()).is_empty());
    let id = last.id();
    let all_rows = last.rect().y + HEIGHT;
    let scroll =
        Scroll::new((0.0, -last.rect().y), ScrollUnit::Pixels).with_position((100.0, 100.0));
    for warm in [false, true] {
        if warm {
            // offscreen digits can have cold subpixel variants. expose
            // every row before checking the fully retained scroll path.
            script.send(
                window,
                Event::Resized {
                    size: (WIDTH, all_rows),
                    scale: 2.0,
                },
            );
            settle(&mut script, window);
            script.send(window, resize(WIDTH));
            settle(&mut script, window);
        }
        script.send(window, Event::Scroll(scroll));
        assert!(script.frame(window));
        let driver = script.handler();
        if warm {
            assert_eq!(driver.stats().layers_rebuilt, 0);
            // jumping across the whole list replaces the submitted
            // spans, while the cached instances themselves stay put.
            assert!(!driver.stats().render.index_list_reused);
            assert!(driver.stats().render.instances < 6000);
        } else {
            assert_eq!(driver.stats().layers_rebuilt, 1);
            assert!(driver.stats().render.atlas_bytes > 0);
        }

        // geometry alone would miss a truncated foreground list. check every
        // non-space glyph from the last title and subtitle in the clipped slot.
        let row = driver.geometry().get(id).unwrap();
        assert_eq!(row.rect().intersect(row.clip()), row.rect());
        let glyphs = driver
            .presenter()
            .0
            .resolved()
            .filter(|(instance, slot)| {
                let [x, y, w, h] = slot.clip;
                let rect = instance.rect().translate(slot.offset[0], slot.offset[1]);
                instance.glyph_slot().is_some()
                    && !rect
                        .intersect(row.rect())
                        .intersect(Rect::new(x, y, w, h))
                        .is_empty()
            })
            .count();
        let expected = [row.label(), driver.app().subtitles.last().unwrap()]
            .into_iter()
            .flat_map(str::chars)
            .filter(|c| !c.is_whitespace())
            .count();
        assert_eq!(glyphs, expected);
    }

    // a scroll inside the same set of parts still reuses the index list.
    let small = Scroll::new((0.0, 6.0), ScrollUnit::Pixels).with_position((100.0, 100.0));
    script.send(window, Event::Scroll(small));
    assert!(script.frame(window));
    assert_eq!(script.handler().stats().layers_rebuilt, 0);
    assert!(script.handler().stats().render.index_list_reused);
    let row = script.handler().geometry().get(id).unwrap();
    let point = (100.0, row.rect().y + 20.0);
    for kind in [PointerKind::Down, PointerKind::Up] {
        let p = Pointer::new(kind, point)
            .with_button(Button::Left)
            .with_clicks(1);
        script.send(window, Event::Pointer(p));
    }
    assert!(script.frame(window));
    assert_eq!(script.handler().app().activated, Some(id));
}
