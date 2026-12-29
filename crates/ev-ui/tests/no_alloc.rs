//! A steady frame allocates nothing. The counting allocator counts per
//! thread, so each test sees only its own allocations.
//!
//! The fixture is a realistic chrome of about 300 nodes: a title bar with
//! 12 tabs, a sidebar of 40 list items with two labels each, a status
//! bar, a surface, and one open menu of 10 items.
//!
//! This is its own test target, not a module of the combined binary: it
//! installs a global allocator that counts allocations, which no other
//! test may share.

#[path = "ui/common/mod.rs"]
mod common;

#[path = "ui/logical_flow_support.rs"]
mod logical_flow_support;

#[path = "ui/surface_support/mod.rs"]
mod surface_support;

use std::cell::RefCell;
use std::rc::Rc;

use common::Rig;
use common::events::{pointer_move, resized};
use ev_draw::color::Paint;
use ev_draw::text::{FontId, TextStyle};
use ev_gauge::alloc::{Counting, thread_counts};
use ev_host::Event;
use ev_ui::{Align, Anchor, Id, Role, Sizing, Style, Ui};

#[global_allocator]
static ALLOC: Counting = Counting;

fn allocations<R>(work: impl FnOnce() -> R) -> (u64, R) {
    let before = thread_counts().0;
    let value = work();
    (thread_counts().0 - before, value)
}

struct Chrome {
    tabs: Vec<String>,
    titles: Vec<String>,
    subtitles: Vec<String>,
    menu: Vec<String>,
    status: RefCell<String>,
}

fn style(size: f32) -> TextStyle {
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

fn build(ui: &mut Ui, c: &Chrome) {
    let tab_bar = Style::row()
        .layer()
        .size(Sizing::GROW, Sizing::Fixed(32.0))
        .fill(Paint::indexed(1))
        .pad(4.0)
        .gap(4.0)
        .align(Align::Start, Align::Center);
    ui.container(Id::new("titlebar"), &tab_bar, |ui| {
        for (i, tab) in c.tabs.iter().enumerate() {
            let tab_style = Style::row()
                .size(Sizing::Fixed(96.0), Sizing::Fixed(24.0))
                .fill(Paint::indexed(2))
                .radius(4.0)
                .align(Align::Center, Align::Center);
            ui.clickable(
                Id::new("tab").with(i as u64),
                Role::Tab,
                tab,
                &tab_style,
                |ui, _| {
                    // a dot for the session's state, then its name
                    let dot = Style::row()
                        .size(Sizing::Fixed(6.0), Sizing::Fixed(6.0))
                        .fill(Paint::indexed(5))
                        .radius(3.0);
                    ui.container(Id::new("dot"), &dot, |_| {});
                    ui.label(Id::new("t"), tab, &style(12.0), false);
                },
            );
        }
    });
    ui.container(
        Id::new("middle"),
        &Style::row().size(Sizing::GROW, Sizing::GROW),
        |ui| {
            let sidebar = Style::column()
                .size(Sizing::Fixed(240.0), Sizing::GROW)
                .fill(Paint::indexed(1));
            ui.scroll(Id::new("sidebar"), &sidebar, |ui| {
                for i in 0..c.titles.len() {
                    let item = Style::row()
                        .size(Sizing::GROW, Sizing::Fixed(44.0))
                        .pad(4.0)
                        .gap(8.0);
                    let id = Id::new("item").with(i as u64);
                    ui.clickable(id, Role::ListItem, &c.titles[i], &item, |ui, _| {
                        let avatar = Style::row()
                            .size(Sizing::Fixed(32.0), Sizing::Fixed(32.0))
                            .fill(Paint::indexed(2))
                            .radius(16.0);
                        ui.container(Id::new("avatar"), &avatar, |_| {});
                        ui.container(Id::new("text"), &Style::column(), |ui| {
                            ui.label(Id::new("title"), &c.titles[i], &style(13.0), false);
                            ui.label(Id::new("sub"), &c.subtitles[i], &style(11.0), false);
                        });
                    });
                }
            });
            ui.reserve(Id::new("surface"), Role::List, Sizing::GROW, Sizing::GROW);
        },
    );
    let status = Style::row()
        .layer()
        .size(Sizing::GROW, Sizing::Fixed(20.0))
        .fill(Paint::indexed(1))
        .pad(2.0);
    ui.container(Id::new("status"), &status, |ui| {
        ui.label(
            Id::new("status-text"),
            &c.status.borrow(),
            &style(11.0),
            false,
        );
    });
    ui.floating(
        Id::new("menu"),
        Anchor::below(Id::within(Id::new("titlebar"), Id::new("tab").with(3))),
        &Style::column().fill(Paint::indexed(2)).pad(4.0).radius(6.0),
        |ui| {
            for (i, item) in c.menu.iter().enumerate() {
                let row = Style::row().size(Sizing::Fixed(160.0), Sizing::Fixed(24.0));
                ui.clickable(
                    Id::new("mi").with(i as u64),
                    Role::MenuItem,
                    item,
                    &row,
                    |ui, _| {
                        ui.label(Id::new("l"), item, &style(12.0), false);
                        ui.label(Id::new("k"), "Cmd+K", &style(11.0), false);
                    },
                );
            }
        },
    );
}

fn chrome_rig() -> (Rig, Rc<Chrome>) {
    let chrome = Rc::new(Chrome {
        tabs: (0..12).map(|i| format!("Session {i}")).collect(),
        titles: (0..40).map(|i| format!("Refactor module {i}")).collect(),
        subtitles: (0..40).map(|i| format!("claude  {i}m ago")).collect(),
        menu: (0..10).map(|i| format!("Command {i}")).collect(),
        status: RefCell::new(String::from("status 0")),
    });
    let shared = chrome.clone();
    let rig = Rig::new(1280.0, 800.0, 2.0, move |ui: &mut Ui| build(ui, &shared));
    (rig, chrome)
}

/// One frame on demand, allocations counted over the send and the frame.
fn steady_frame(rig: &mut Rig) -> u64 {
    let (count, drawn) = allocations(|| {
        rig.send(Event::Visibility(true));
        rig.frame()
    });
    assert!(drawn);
    count
}

#[test]
fn the_fixture_is_a_realistic_chrome() {
    let (rig, _) = chrome_rig();
    let s = rig.stats();
    assert!((270..=330).contains(&s.nodes), "{} nodes", s.nodes);
    assert_eq!(s.layers, 5, "root, title bar, sidebar, status, menu");
    assert!(s.render.instances > 500, "{} instances", s.render.instances);
}

#[test]
fn a_steady_frame_allocates_nothing() {
    let (mut rig, _) = chrome_rig();
    for _ in 0..5 {
        steady_frame(&mut rig); // warm-up
    }
    for n in 0..50 {
        assert_eq!(steady_frame(&mut rig), 0, "steady frame {n}");
        let s = rig.stats();
        assert_eq!(
            (s.texts_shaped, s.texts_wrapped, s.layers_rebuilt),
            (0, 0, 0)
        );
    }
}

#[test]
fn a_frame_with_the_applications_own_intervals_allocates_nothing() {
    let (_, chrome) = chrome_rig();
    let mut rig = Rig::new(1280.0, 800.0, 2.0, move |ui: &mut Ui| {
        let _chrome = ev_ui::signpost::interval(c"chrome");
        build(ui, &chrome);
    });
    rig.app().paint = Some(Box::new(|_| {
        drop(ev_ui::signpost::interval(c"ink"));
    }));
    for _ in 0..5 {
        steady_frame(&mut rig); // warm-up
    }
    for n in 0..50 {
        assert_eq!(steady_frame(&mut rig), 0, "steady frame {n}");
    }
}

#[cfg(feature = "perf")]
#[test]
fn a_traced_animating_frame_allocates_nothing() {
    use std::cell::Cell;

    use ev_ui::selection_measure::{annotate, start_draws_with_capacity, stop};

    let (_, chrome) = chrome_rig();
    let built = Rc::new(Cell::new(None::<u64>));
    let count = built.clone();
    // the animation starts once the rig has settled.
    let mut rig = Rig::new(1280.0, 800.0, 2.0, move |ui: &mut Ui| {
        build(ui, &chrome);
        if let Some(n) = count.get() {
            count.set(Some(n + 1));
            annotate(ui.window(), "frame", n);
            ui.request_frame();
        }
    });
    built.set(Some(0));
    start_draws_with_capacity(rig.window, 64);
    rig.send(Event::Visibility(true));
    for _ in 0..5 {
        assert!(rig.frame()); // warm-up
    }
    for n in 0..50 {
        let (count, drawn) = allocations(|| rig.frame());
        assert!(drawn);
        assert_eq!(count, 0, "traced frame {n}");
    }
    let report = stop().unwrap();
    assert_eq!(report.draws.len(), 55);
    let last = report.draws[54];
    assert_eq!(last.cause.kind, "build");
    assert_eq!(last.next.map(|c| c.kind), Some("build"));
    assert_eq!(last.annotations, [Some(("frame", 54)), None]);
    assert_eq!(last.render_stats, rig.stats().render);
}

#[test]
fn tracking_and_draining_delayed_presentation_reports_allocates_nothing() {
    use std::sync::{Arc, Weak};

    use common::events::{at, scroll};
    use ev_draw::arena::{Arena, HeapBlocks};
    use ev_draw::atlas::Atlas;
    use ev_draw::color::Palette;
    use ev_draw::frame::Frame;
    use ev_draw::render::RenderStats;
    use ev_draw::text::FixedShaper;
    use ev_host::{FrameTime, Script, Time, Window, WindowOptions};
    use ev_ui::{App, Driver, Presenter, Theme};

    struct Empty;
    impl App for Empty {
        fn build(&mut self, _: &mut Ui) {}
    }

    #[derive(Default)]
    struct Delayed {
        serial: u64,
        ready: bool,
        drop_now: bool,
        signal: Option<Weak<dyn Fn() + Send + Sync>>,
    }
    impl Presenter for Delayed {
        fn wake_on_drop(&mut self, signal: Option<&Arc<dyn Fn() + Send + Sync>>) -> bool {
            self.signal = signal.map(Arc::downgrade);
            signal.is_some()
        }

        fn present(
            &mut self,
            _: &Frame,
            _: &Palette,
            _: &mut dyn Window,
            _: &FrameTime,
        ) -> RenderStats {
            self.ready = false;
            self.serial += 1;
            if self.drop_now
                && let Some(signal) = self.signal.take().and_then(|s| s.upgrade())
            {
                signal();
            }
            RenderStats::default()
        }

        fn serial(&self) -> u64 {
            self.serial
        }

        fn presented_at(&self, serial: u64) -> Option<Time> {
            (self.ready && serial.is_multiple_of(2)).then(|| Time::from_nanos(serial * 100))
        }

        fn was_dropped(&self, serial: u64) -> bool {
            self.drop_now || (self.ready && !serial.is_multiple_of(2))
        }
    }

    let mut script = Script::new(Driver::new(
        Empty,
        Delayed::default(),
        Arc::new(FixedShaper),
        Atlas::default(),
        Arena::new(Arc::new(HeapBlocks::new()), 64),
        WindowOptions::default(),
        Theme::dark(&FixedShaper),
    ));
    let window = script.windows()[0];
    while script.frame(window) {}
    for batch in 1..=70 {
        let (count, (counts, summary)) = allocations(|| {
            for _ in 0..10 {
                script.send(window, at(scroll(10.0, 10.0, 0.0, 1.0), 1));
                assert!(script.frame(window));
            }
            let driver = script.handler_mut();
            driver.presenter_mut().ready = true;
            (driver.poll_latency(), driver.latency())
        });
        if batch > 2 {
            assert_eq!(count, 0, "batch {batch}");
        }
        assert_eq!(counts.presented, batch * 4);
        assert_eq!(counts.dropped, batch * 4);
        assert_eq!(counts.evicted, batch * 2);
        assert_eq!(counts.pending, 0);
        assert_eq!(u64::from(summary.samples), counts.presented.min(256));
    }
    script.handler_mut().presenter_mut().drop_now = true;
    for _ in 0..32 {
        let (count, ()) = allocations(|| {
            script.send(window, Event::Visibility(true));
            assert!(script.frame(window));
            assert!(script.wake_pending());
            assert!(script.frame(window));
            assert!(!script.wake_pending());
            assert!(!script.frame(window));
        });
        assert_eq!(count, 0);
    }
}

#[test]
fn a_static_logical_page_allocates_nothing_and_stops_requesting_frames() {
    let mut w = logical_flow_support::Window::new(16_777_216.5, 2.0);
    w.script.handler_mut().app_mut().cache = true;
    for _ in 0..5 {
        w.frame();
    }
    for n in 0..30 {
        assert_eq!(allocations(|| w.frame()).0, 0, "logical frame {n}");
        let stats = w.script.handler().stats();
        assert_eq!(
            (
                stats.texts_shaped,
                stats.texts_wrapped,
                stats.layers_rebuilt
            ),
            (0, 0, 0)
        );
        assert!(
            !w.script.frame(w.id),
            "an idle page must not request another frame"
        );
    }
}

#[test]
fn a_frame_with_a_pointer_move_that_changes_hover_allocates_nothing() {
    let (mut rig, _) = chrome_rig();
    // warm up every path: hover on, hover off, over a list item and a tab
    let spots = [
        (120.0, 90.0),
        (120.0, 140.0),
        (300.0, 16.0),
        (900.0, 500.0),
        (120.0, 190.0),
    ];
    for _ in 0..3 {
        for (x, y) in spots {
            rig.send(pointer_move(x, y));
            rig.settle();
        }
    }
    for n in 0..60 {
        let (x, y) = spots[n % spots.len()];
        let (count, drawn) = allocations(|| {
            rig.send(pointer_move(x, y));
            rig.frame()
        });
        assert!(drawn, "move {n} changes hover");
        assert_eq!(count, 0, "hover change {n}");
        assert_eq!(rig.stats().layers_rebuilt, 0);
    }
}

#[test]
fn a_press_and_release_allocate_nothing() {
    let (mut rig, _) = chrome_rig();
    let down = common::events::pointer_down(120.0, 90.0);
    let up = common::events::pointer_up(120.0, 90.0);
    for _ in 0..3 {
        rig.send(down.clone());
        rig.settle();
        rig.send(up.clone());
        rig.settle();
    }
    let (count, ()) = allocations(|| {
        rig.send(down.clone());
        rig.frame();
        rig.send(up.clone());
        rig.frame();
    });
    assert_eq!(count, 0);
}

#[test]
fn recoloring_warm_labels_keeps_their_storage() {
    let mut alternate = false;
    let mut rig = Rig::new(120.0, 100.0, 1.0, move |ui: &mut Ui| {
        alternate = !alternate;
        let ink = Paint::indexed(if alternate { 4 } else { 5 });
        let text = style(12.0).with_paint(ink);
        ui.label(Id::new("body"), "one\n\ntwo", &text, true);
        ui.label_truncated(Id::new("title"), "a long title with an ellipsis", &text);
    });
    for _ in 0..5 {
        steady_frame(&mut rig);
    }
    for _ in 0..20 {
        assert_eq!(steady_frame(&mut rig), 0);
        let s = rig.stats();
        assert_eq!(
            (s.texts_shaped, s.texts_wrapped, s.layers_rebuilt),
            (0, 0, 1)
        );
    }
}

/// a reshape allocates the shaper's four vectors (runs, glyphs, paragraphs,
/// break flags), the `Arc<Shaped>`, the lines vector and its `Arc<Lines>`.
/// the label's layout lives in the text cache, so painting the line slice
/// needs no additional box of placed texts in the retained chunk.
const RESHAPE: u64 = 7;

#[test]
fn a_changed_label_allocates_only_what_the_reshape_needs() {
    let (mut rig, chrome) = chrome_rig();
    // warm up: every digit's glyphs enter the atlas, every buffer reaches
    // its final capacity
    for _ in 0..3 {
        for n in 0..10 {
            *chrome.status.borrow_mut() = format!("status {n}");
            steady_frame(&mut rig);
        }
    }
    let mut seen = Vec::new();
    for n in 0..20 {
        // writing the new text is the application's cost, not the toolkit's
        let mut text = chrome.status.borrow_mut();
        text.clear();
        text.push_str("status ");
        text.push(char::from(b'0' + u8::try_from(n % 10).unwrap_or(0)));
        drop(text);
        let count = steady_frame(&mut rig);
        let s = rig.stats();
        assert_eq!(s.texts_shaped, 1);
        assert_eq!(s.layers_rebuilt, 1, "only the status layer");
        seen.push(count);
    }
    assert!(
        seen.iter().all(|&c| c == RESHAPE),
        "allocations per re-shape: {seen:?}, expected {RESHAPE}"
    );
}

#[test]
fn expiring_a_hidden_menu_does_not_allocate() {
    use std::cell::Cell;

    let visible = Rc::new(Cell::new(true));
    let menu = visible.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        ui.label(Id::new("title"), "Project", &style(12.0), false);
        if menu.get() {
            for i in 0..24 {
                ui.label(Id::new("item").with(i), "Open", &style(12.0), false);
            }
        }
    });
    visible.set(false);
    // settle the changed tree, then keep drawing past the idle timeout.
    for frame in 0..200 {
        let count = steady_frame(&mut rig);
        if frame >= 2 {
            assert_eq!(count, 0, "frame {frame}");
        }
    }
}

#[test]
fn returning_to_a_short_menu_needs_no_shaping_or_allocation() {
    use std::cell::Cell;

    let page = Rc::new(Cell::new(0));
    let current = page.clone();
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        let menu = Id::new("menu").with(current.get());
        for item in 0..24 {
            ui.label(menu.with(item), "Open project", &style(12.0), false);
        }
    });
    for i in 0..256 {
        page.set(i % 4);
        let count = steady_frame(&mut rig);
        if i >= 12 {
            assert_eq!(
                rig.stats().texts_shaped,
                0,
                "frame {i}, {count} allocations"
            );
            assert_eq!(count, 0, "frame {i}");
        }
    }
}

#[test]
fn a_resize_shapes_nothing() {
    // texts here do not wrap, so a resize changes rectangles and rebuilds
    // chunks but must not shape anything
    let (mut rig, _) = chrome_rig();
    let sizes = [(1100.0, 800.0), (1280.0, 800.0)];
    for _ in 0..3 {
        for (w, h) in sizes {
            rig.send(resized(w, h, 2.0));
            rig.settle();
        }
    }
    rig.send(resized(1100.0, 800.0, 2.0));
    rig.frame();
    assert_eq!(rig.stats().texts_shaped, 0);
}

#[test]
fn a_frame_that_copies_cached_subtrees_allocates_nothing() {
    let rev = Rc::new(std::cell::Cell::new(0u64));
    let key = rev.clone();
    let mut rig = Rig::new(800.0, 600.0, 2.0, move |ui: &mut Ui| {
        ui.cached(Id::new("panel"), key.get(), |ui| {
            ui.scroll(
                Id::new("list"),
                &Style::column().size(Sizing::Fixed(200.0), Sizing::GROW),
                |ui| {
                    for i in 0..30u64 {
                        let row = Style::row()
                            .size(Sizing::GROW, Sizing::Fixed(24.0))
                            .fill(Paint::indexed(1));
                        ui.clickable(
                            Id::new("row").with(i),
                            Role::ListItem,
                            "row",
                            &row,
                            |ui, _| {
                                ui.label(Id::new("t"), "some row text", &style(12.0), false);
                            },
                        );
                    }
                },
            );
        });
    });
    for _ in 0..5 {
        steady_frame(&mut rig);
    }
    for n in 0..30 {
        assert_eq!(steady_frame(&mut rig), 0, "frame {n}");
        assert!(rig.stats().nodes_cached > 60);
    }
    for n in 0..35 {
        let (count, drawn) = allocations(|| {
            rig.send(common::events::scroll(10.0, 10.0, 0.0, -0.2));
            rig.frame()
        });
        assert!(drawn);
        if n >= 5 {
            assert_eq!(count, 0, "fractional scroll frame {n}");
            assert!(rig.stats().nodes_cached > 60);
            assert_eq!(rig.stats().layers_rebuilt, 0);
        }
    }
}

#[test]
fn freed_text_slots_release_their_payloads_and_steady_frames_still_allocate_nothing() {
    use std::cell::Cell;

    const LABELS: usize = 30;
    let big = Rc::new(Cell::new(true));
    let flag = big.clone();
    let paragraph = "a long label that wraps over several lines of the box ".repeat(6);
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        let body = Style::column()
            .layer()
            .size(Sizing::GROW, Sizing::GROW)
            .fill(Paint::indexed(1));
        ui.container(Id::new("body"), &body, |ui| {
            if flag.get() {
                for i in 0..LABELS as u64 {
                    ui.label(Id::new("big").with(i), &paragraph, &style(10.0), true);
                }
            } else {
                ui.label(Id::new("small"), "small", &style(10.0), false);
            }
        });
    });
    let weak = rig.driver().text_payloads();
    assert!(weak.len() >= LABELS, "{} payloads", weak.len());
    assert!(
        weak.iter()
            .all(|(s, l)| s.strong_count() > 0 && l.strong_count() > 0)
    );
    // the labels go away; the frames that follow rebuild the layer that
    // held their chunks
    big.set(false);
    rig.send(Event::Visibility(true));
    rig.settle();
    rig.send(Event::Visibility(true));
    rig.settle();
    let alive = weak
        .iter()
        .filter(|(s, l)| s.strong_count() > 0 || l.strong_count() > 0)
        .count();
    // the one small label may have taken a freed slot
    assert_eq!(alive, 0, "payloads still owned by the cache");
    for _ in 0..5 {
        steady_frame(&mut rig);
    }
    for n in 0..20 {
        assert_eq!(steady_frame(&mut rig), 0, "steady frame {n}");
    }
}

#[test]
fn a_sampled_view_can_change_grids_without_allocating_after_warmup() {
    use ev_draw::geom::{Rect, Scale, Size};
    use ev_ui::surface::{Prepare, PrepareCx, Prepared, Surface};
    use std::sync::Arc;
    use std::time::Duration;

    struct Tiny;
    impl Prepare for Tiny {
        type Row = surface_support::R;
        fn estimate(&self, _: &Self::Row, _: f32) -> f32 {
            0.125
        }
        fn prepare(&self, _: &Self::Row, cx: &mut PrepareCx<'_>) -> Prepared {
            let height = 0.125;
            let chunk = cx.builder.finish(Size::new(cx.width, height), cx.arena);
            Prepared { height, chunk }
        }
    }

    let rect = Rect::new(0.0, 0.0, 800.0, 96.0);
    let pool = surface_support::Rig::new().inline_pool();
    let mut surface = Surface::new(Arc::new(Tiny), &pool);
    let rows = surface_support::rows(768);
    surface.set_rows(rows.clone(), &surface_support::everything(&rows));
    for _ in 0..8 {
        if !surface.layout(rect, Scale(1.0), Duration::ZERO).needs_frame {
            break;
        }
        pool.run_pending(usize::MAX);
    }
    assert_eq!(surface.stats().chunks_retained, 768);
    // alternating pixel centers discard 96 samples on each pass. an
    // idle pool should have no references to retire for indexed rows.
    for (n, y) in [0.25, 0.0].into_iter().cycle().take(64).enumerate() {
        let (allocs, layout) =
            allocations(|| surface.layout(Rect { y, ..rect }, Scale(1.0), Duration::ZERO));
        assert!(!layout.needs_frame);
        assert_eq!(
            surface.shown_rows().nth(1).unwrap().id,
            if n % 2 == 0 { 3 } else { 5 }
        );
        assert_eq!(allocs, 0, "layout move {}", n + 1);
    }
    // a splice can also move every presented row to another index.
    // the extra prefix is outside both the view and overscan.
    surface.set_reach(0.0, 0.0, 0.0);
    let (longer, insert) = surface_support::insert(&rows, 0, vec![surface_support::row(769, 0)]);
    let (_, remove) = surface_support::remove(&longer, 0..1);
    for (list, change) in [(&longer, &insert), (&rows, &remove)]
        .into_iter()
        .cycle()
        .take(64)
    {
        surface.set_rows(list.clone(), change);
        let (allocs, layout) = allocations(|| surface.layout(rect, Scale(1.0), Duration::ZERO));
        assert!(!layout.needs_frame);
        assert_eq!(surface.shown_rows().next().unwrap().id, 1);
        assert_eq!(allocs, 0, "shifted snapshot");
    }
    let view = Rc::new(RefCell::new(ev_ui::SurfaceView::new(
        Id::new("held"),
        surface,
    )));
    let declared = view.clone();
    let mut rig = Rig::new(rect.w, rect.h, 1.0, move |ui| {
        ui.container(Id::new("root"), &Style::column().grow(), |ui| {
            declared.borrow_mut().declare(ui);
        });
    });
    let mut pass = 0;
    rig.app().paint = Some(Box::new(move |cx| {
        let mut view = view.borrow_mut();
        let (allocs, ()) = allocations(|| {
            view.paint_with_layout_width(cx, None, true, |_, _, _, _, _| {});
        });
        if pass >= 8 {
            assert_eq!(allocs, 0, "held move {pass}");
        }
        pass += 1;
        let expected = if cx.scale() == Scale(1.0) { 98 } else { 194 };
        assert_eq!(view.surface().shown_rows().count(), expected);
    }));
    for scale in [2.0, 1.0].into_iter().cycle().take(32) {
        rig.send(resized(rect.w, rect.h, scale));
        assert!(rig.frame());
    }
}

#[test]
fn externally_placed_surface_allocates_nothing_when_warm() {
    use surface_support::*;
    let rig = surface_support::Rig::new();
    let pool = rig.inline_pool();
    let mut surface = rig.surface(&pool);
    let rows = rows(100);
    surface.set_rows(rows.clone(), &everything(&rows));
    let mut w = logical_flow_support::Window::new(16_777_216.5, 2.0);
    let app = w.script.handler_mut().app_mut();
    app.anchor = Some(ev_ui::FlowAnchor {
        block: logical_flow_support::FIRST,
        within: 0.0,
        viewport_y: 0.0,
    });
    w.frame();
    let app = w.script.handler_mut().app_mut();
    let area = app.work_areas[0].take().unwrap();
    let span = app.spans[0].unwrap();
    // Explicit passes drain the inline pool; no polling/hidden wait helper.
    for _ in 0..3 {
        let work = surface.work_external(&area, BIG);
        surface
            .place_external(work, span, ev_draw::geom::Scale(2.0))
            .unwrap();
        pool.run_pending(usize::MAX);
    }
    assert_eq!(pool.queued(), 0);
    for n in 0..10 {
        let (allocs, result) = allocations(|| {
            let work = surface.work_external(&area, std::time::Duration::ZERO);
            let result = surface
                .place_external(work, span, ev_draw::geom::Scale(2.0))
                .unwrap();
            assert!(surface.external_current());
            result
        });
        assert_eq!(allocs, 0, "external work/place {n}");
        assert!(!result.needs_frame);
    }
}

#[test]
fn absolute_resource_scopes_reuse_ancestry_after_moves_and_hiding() {
    use std::cell::Cell;

    let moved = Rc::new(Cell::new(false));
    let hidden = Rc::new(Cell::new(false));
    let (placement, visibility) = (moved.clone(), hidden.clone());
    let mut rig = Rig::new(400.0, 300.0, 1.0, move |ui: &mut Ui| {
        for pane in 0..2 {
            let key = u64::from(placement.get()) + 2 * u64::from(visibility.get());
            ui.cached(Id::new("pane-cache").with(pane), key, |ui| {
                ui.container(Id::new("pane").with(pane), &Style::column().grow(), |ui| {
                    for resource in 0..2 {
                        if pane != (resource + u64::from(placement.get())) % 2
                            || (resource == 0 && visibility.get())
                        {
                            continue;
                        }
                        ui.absolute_scope(Id::new("resource").with(resource), |ui| {
                            ui.scope(Id::new("inner"), |ui| {
                                *ui.state::<u64>(Id::new("count")) += 1;
                                ui.container(
                                    Id::new("body"),
                                    &Style::row()
                                        .size(Sizing::Fixed(80.0), Sizing::Fixed(20.0))
                                        .fill(Paint::indexed(1)),
                                    |_| {},
                                );
                            });
                        });
                    }
                });
            });
        }
        ui.retain_absolute_scope(Id::new("resource").with(0));
    });
    for n in 0..12 {
        moved.set(n % 2 == 0);
        hidden.set(n % 3 == 0);
        steady_frame(&mut rig);
    }
    for n in 0..30 {
        moved.set(n % 2 == 0);
        hidden.set(n % 3 == 0);
        assert_eq!(steady_frame(&mut rig), 0, "resource move/hide frame {n}");
    }
    moved.set(false);
    hidden.set(false);
    for _ in 0..3 {
        steady_frame(&mut rig);
    }
    for n in 0..20 {
        assert_eq!(steady_frame(&mut rig), 0, "cached resource frame {n}");
        assert!(rig.stats().nodes_cached > 0);
    }
}

#[test]
fn warm_cached_rows_allocate_nothing_in_either_order() {
    const ROWS: u32 = 600;
    let mut reverse = false;
    let mut rig = Rig::new(400.0, 800.0, 1.0, move |ui: &mut Ui| {
        reverse = !reverse;
        for at in 0..ROWS {
            let i = u64::from(if reverse { ROWS - 1 - at } else { at });
            // two keys per range id exercise both forms of lookup
            let cache = Id::new("row").with(i / 2);
            ui.cached(cache, i, |ui| {
                ui.container(
                    Id::new("item").with(i),
                    &Style::column().size(Sizing::GROW, Sizing::Fixed(1.0)),
                    |_| {},
                );
            });
        }
    });
    for _ in 0..2 {
        for _ in 0..5 {
            steady_frame(&mut rig);
        }
        for n in 0..20 {
            assert_eq!(steady_frame(&mut rig), 0, "reordered frame {n}");
            assert_eq!(rig.stats().nodes_cached, ROWS);
        }
        rig.driver_mut().clear_caches();
        steady_frame(&mut rig);
        assert_eq!(rig.stats().nodes_cached, 0);
    }
}

#[test]
fn a_layer_that_comes_into_view_allocates_nothing_when_warm() {
    // rows with a clip or a layer of their own do this on every scroll.
    let mut turn = 0_u64;
    let mut rig = Rig::new(400.0, 800.0, 1.0, move |ui: &mut Ui| {
        turn += 1;
        for row in turn..turn + 8 {
            let style = Style::column()
                .layer()
                .size(Sizing::GROW, Sizing::Fixed(20.0))
                .fill(Paint::indexed(1));
            ui.container(Id::new("row").with(row), &style, |_| {});
        }
    });
    for _ in 0..40 {
        steady_frame(&mut rig);
    }
    for n in 0..40 {
        assert_eq!(steady_frame(&mut rig), 0, "frame {n}");
        assert_ne!(rig.stats().layers_rebuilt, 0, "a new layer is painted");
    }
}
