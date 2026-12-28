//! The gallery application: a tab bar, a sidebar surface over 50,000
//! sessions, a feed surface per tab over 300,000 rows, and a status bar
//! with live counters. It knows nothing about the scripted run: a
//! [`Script`], when one is installed, is called at the start of every
//! frame and steers the application through its public methods.

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use ev_ui::draw::color::Palette;
use ev_ui::draw::geom::{Point, Size};
use ev_ui::host::{Event, Time};
use ev_ui::surface::{Anchor, Change, RowList, Surface};
use ev_ui::{
    Align, App, Capture, Context, EventCx, FrameStats, Id, PaintCx, Role, Sizing, Style,
    SurfaceView, Theme, Ui, ViewResponse,
};
use ev_ui::{Anchor as FloatAnchor, Edges};

use super::content::{BIG_GROUP, Feed, Kind, Sessions};
use super::rows::{self, FeedPrepare, SessionPrepare, Styles};

/// Tabs of the window; each holds a feed of its own.
pub const TABS: usize = 8;
const LABELS: [&str; TABS] = [
    "Feed A", "Feed B", "Feed C", "Feed D", "Feed E", "Feed F", "Feed G", "Feed H",
];
const SIDEBAR_WIDTH: f32 = 280.0;
/// How long the size must hold before background tabs are prepared for it.
const SETTLE: Duration = Duration::from_millis(60);
const STATUS_EVERY: Duration = Duration::from_millis(250);
/// A streaming tick every 1/60 s.
const TICK: Duration = Duration::from_nanos(16_666_667);

type FeedView = SurfaceView<Feed, FeedPrepare>;

struct Tab {
    feed: Feed,
    view: FeedView,
}

/// Streaming ticks made ahead of time, which stand in for the data
/// plane: in the application, snapshots arrive from another thread, so the
/// UI thread does not build them.
const STREAM_AHEAD: usize = 240;
/// Every this many ticks, a new row starts.
const NEW_BLOCK_EVERY: usize = 8;

struct Planned {
    tab: usize,
    before: Feed,
    after: Feed,
    changes: Vec<Change>,
}

/// What one finished frame cost, as the next frame sees it.
#[derive(Copy, Clone, Debug, Default)]
pub struct FrameSample {
    /// CPU time of the UI thread's phases before the present (input,
    /// build, layout, hash, paint), nanoseconds.
    pub cpu: u64,
    /// GPU time of the newest completed frame, nanoseconds.
    pub gpu: Option<u64>,
    /// Allocations on the UI thread between the previous frame's start
    /// and this one's: the whole previous frame cycle.
    pub allocs: u64,
    /// Time since the previous frame began, nanoseconds.
    pub interval: u64,
    /// The present phase: encoding, and the wait for a drawable.
    pub present: u64,
}

/// Steers the application from frame callbacks.
pub trait Script {
    /// Called at the start of every frame, before the tree is built.
    /// `sample` describes the frame before, once there is one.
    fn frame(&mut self, gallery: &mut Gallery, ui: &mut Ui, sample: Option<&FrameSample>);
    fn captured(&mut self, _tag: u64, _capture: &Capture) {}
}

/// The application.
pub struct Gallery {
    palettes: [Palette; 2],
    dark: bool,
    theme: Theme,
    tabs: Vec<Tab>,
    active: usize,
    sidebar: SurfaceView<Sessions, SessionPrepare>,
    streaming: bool,
    upcoming: std::collections::VecDeque<Planned>,
    warm_key: Option<(u32, u32, u32)>,
    next_tick: Option<Time>,
    status: String,
    status_at: Option<Time>,
    status_frozen: bool,
    cpu: Vec<u64>,
    cpu_next: usize,
    allocs_before: u64,
    last_alloc_delta: u64,
    previous_start: Option<Time>,
    script: Option<Box<dyn Script>>,
}

/// The theme for a palette choice: the toolkit's, plus the gallery's slots.
pub fn make_theme(context: &Context, dark: bool) -> Theme {
    let mut theme = if dark {
        Theme::dark(&*context.shaper)
    } else {
        Theme::light(&*context.shaper)
    };
    rows::set_extras(&mut theme.palette, dark);
    theme
}

fn feed_view(context: &Context, styles: Styles, feed: &Feed) -> FeedView {
    let prepare = Arc::new(FeedPrepare {
        styles,
        shapes: Arc::clone(&context.shapes),
    });
    let mut surface = Surface::new(prepare, &context.pool);
    surface.set_rows(feed.clone(), &feed.everything());
    let mut view = SurfaceView::new(Id::new("feed"), surface);
    view.set_line_height(40.0);
    view
}

impl Gallery {
    /// The application, with its surfaces built and its theme chosen from
    /// the system appearance.
    pub fn new(context: &Context) -> Gallery {
        let styles = Styles::new(&*context.shaper);
        let dark = context.appearance == ev_ui::host::Appearance::Dark;
        let tabs = (0..TABS as u64)
            .map(|n| {
                let feed = Feed::new(0xFEED + n);
                Tab {
                    view: feed_view(context, styles, &feed),
                    feed,
                }
            })
            .collect();
        let sessions = Sessions;
        let prepare = Arc::new(SessionPrepare {
            styles,
            shapes: Arc::clone(&context.shapes),
        });
        let mut surface = Surface::new(prepare, &context.pool);
        surface.set_rows(sessions.clone(), &sessions.everything());
        surface.scroll_to_top();
        let mut sidebar = SurfaceView::new(Id::new("sidebar"), surface);
        sidebar.set_line_height(54.0);
        let theme = make_theme(context, dark);
        let palettes = [
            make_theme(context, false).palette,
            make_theme(context, true).palette,
        ];
        sidebar.set_highlight(Some(theme.hover));
        Gallery {
            palettes,
            dark,
            theme,
            tabs,
            active: 0,
            sidebar,
            streaming: false,
            upcoming: std::collections::VecDeque::with_capacity(STREAM_AHEAD),
            warm_key: None,
            next_tick: None,
            status: String::with_capacity(256),
            status_at: None,
            status_frozen: false,
            cpu: vec![0; 128],
            cpu_next: 0,
            allocs_before: 0,
            last_alloc_delta: 0,
            previous_start: None,
            script: None,
        }
    }

    /// Installs a script that steers the application.
    pub fn set_script(&mut self, script: Box<dyn Script>) {
        self.script = Some(script);
    }

    /// The active tab's feed view.
    pub fn feed(&mut self) -> &mut FeedView {
        &mut self.tabs[self.active].view
    }

    /// The sidebar's view.
    pub fn sidebar(&mut self) -> &mut SurfaceView<Sessions, SessionPrepare> {
        &mut self.sidebar
    }

    /// The active tab.
    pub fn active(&self) -> usize {
        self.active
    }

    /// Shows tab `index`.
    pub fn switch_tab(&mut self, index: usize) {
        self.active = index % TABS;
    }

    /// Starts or stops appending to the active feed 60 times a second.
    pub fn set_streaming(&mut self, on: bool) {
        self.streaming = on;
        self.next_tick = None;
        if on {
            self.plan_stream();
        }
    }

    /// Makes the next ticks of the active feed.
    fn plan_stream(&mut self) {
        self.upcoming.clear();
        let tab = self.active;
        let mut feed = self.tabs[tab].feed.clone();
        for n in 0..STREAM_AHEAD {
            // the answer in view grows every tick; a new block starts
            // every few ticks
            let (after, changes) = feed.streamed(5, (n % NEW_BLOCK_EVERY == 0).then_some(6));
            self.upcoming.push_back(Planned {
                tab,
                before: feed,
                after: after.clone(),
                changes,
            });
            feed = after;
        }
    }

    /// Freezes or thaws the status bar's counters.
    pub fn freeze_status(&mut self, frozen: bool) {
        self.status_frozen = frozen;
    }

    /// Switches the palette, and nothing else, in the frame being built.
    pub fn set_dark(&mut self, ui: &mut Ui, dark: bool) {
        self.dark = dark;
        ui.set_palette(self.palettes[usize::from(dark)].clone());
    }

    /// Rows drawn in view (not the index range, which spans the hidden rows
    /// of a folded group) and placeholders of the active feed.
    pub fn feed_counts(&mut self) -> (usize, u32) {
        self.feed()
            .layout()
            .map_or((0, 0), |l| (l.visible_rows as usize, l.placeholders))
    }

    /// Toggles the fold of the group `id` in the active feed.
    pub fn toggle_fold(&mut self, id: u64) {
        let tab = &mut self.tabs[self.active];
        let (feed, changes) = tab.feed.toggled(id);
        let folded = feed.is_folded(id);
        tab.view.surface_mut().set_rows(feed.clone(), &changes);
        tab.view.surface_mut().set_folded(id, folded);
        tab.feed = feed;
    }

    /// Scrolls the active feed so that the big group's header is near the
    /// top.
    pub fn show_big_group(&mut self) {
        let anchor = Anchor::Row {
            id: BIG_GROUP,
            offset: 40.0,
        };
        self.feed().surface_mut().scroll_to(anchor);
    }

    /// One streaming tick: the last row grows, and now and then a row is
    /// appended.
    pub fn stream_tick(&mut self) {
        let active = self.active;
        // a snapshot made for another tab, or from before a fold, is stale
        let planned = loop {
            match self.upcoming.pop_front() {
                Some(p) if p.tab == active && p.before.same(&self.tabs[active].feed) => break p,
                Some(_) => {}
                None => self.plan_stream(),
            }
        };
        let tab = &mut self.tabs[active];
        tab.view
            .surface_mut()
            .set_rows(planned.after.clone(), &planned.changes);
        tab.feed = planned.after;
    }

    /// What the frame before cost, from the stats and the allocator.
    fn sample(&mut self, ui: &Ui) -> Option<FrameSample> {
        let allocs_now = ev_gauge::alloc::thread_counts().0;
        let delta = allocs_now - self.allocs_before;
        let start = ui.frame_time().now;
        let interval = self
            .previous_start
            .map_or(0, |p| start.since(p).as_nanos() as u64);
        self.previous_start = Some(start);
        self.allocs_before = allocs_now;
        let stats: &FrameStats = ui.stats();
        if stats.frames == 0 {
            return None;
        }
        self.last_alloc_delta = delta;
        let p = &stats.phases;
        // the present phase is left out: it blocks for the next drawable
        let cpu = p.input + p.build + p.layout + p.hash + p.paint;
        self.cpu[self.cpu_next] = cpu;
        self.cpu_next = (self.cpu_next + 1) % self.cpu.len();
        Some(FrameSample {
            cpu,
            gpu: stats.gpu_time.map(|d| d.as_nanos() as u64),
            allocs: delta,
            interval,
            present: p.render,
        })
    }

    fn cpu_percentiles(&self) -> (f64, f64) {
        let mut sorted = [0u64; 128];
        sorted.copy_from_slice(&self.cpu);
        sorted.sort_unstable();
        let at = |p: usize| sorted[(sorted.len() - 1) * p / 100] as f64 / 1e6;
        (at(50), at(95))
    }

    /// Rewrites the status text when it is due; the text changes, so the
    /// label is shaped again, which is why this is not done every frame.
    fn refresh_status(&mut self, ui: &Ui) {
        let now = ui.frame_time().now;
        let due = self.status_at.is_none_or(|t| now.since(t) >= STATUS_EVERY);
        if self.status_frozen || !due {
            return;
        }
        self.status_at = Some(now);
        let (p50, p95) = self.cpu_percentiles();
        let stats = ui.stats();
        if cfg!(target_os = "linux") {
            let (rows, placeholders) = self.feed_counts();
            self.status.clear();
            let _ = write!(
                self.status,
                "UI {p50:.2}/{p95:.2} ms   render submit {:.2} ms   allocs {}   rows {rows}   placeholders {placeholders}   display timing unavailable",
                stats.phases.render as f64 / 1e6,
                self.last_alloc_delta
            );
            return;
        }
        let gpu = stats.gpu_time.map_or(0.0, |d| d.as_secs_f64() * 1e3);
        let latency = ui.latency();
        let (rows, placeholders) = self.feed_counts();
        let ms = |d: Duration| d.as_secs_f64() * 1e3;
        self.status.clear();
        let _ = write!(
            self.status,
            "cpu {p50:.2}/{p95:.2} ms   gpu {gpu:.2} ms   draws {}   instances {}   allocs {}   \
             input-to-present {:.1}/{:.1} ms   rows {rows}   placeholders {placeholders}",
            stats.render.draw_calls,
            stats.render.instances,
            self.last_alloc_delta,
            ms(latency.p50),
            ms(latency.p95),
        );
    }

    fn tab_bar(&mut self, ui: &mut Ui) {
        let t = ui.theme();
        let (surface, raised, body, pad) = (t.surface, t.raised, t.body, t.padding);
        let bar = Style::row()
            .size(Sizing::GROW, Sizing::Fixed(44.0))
            .fill(surface)
            .padding(Edges::xy(pad, 0.0))
            .gap(4.0)
            .align(Align::Start, Align::Center);
        let mut clicked = None;
        let mut stream = false;
        let (active, streaming) = (self.active, self.streaming);
        ui.container(Id::new("tabs"), &bar, |ui| {
            for (i, &label) in LABELS.iter().enumerate() {
                let mut style = Style::row()
                    .padding(Edges::xy(14.0, 6.0))
                    .radius(6.0)
                    .align(Align::Center, Align::Center);
                if i == active {
                    style = style.fill(raised);
                }
                let id = Id::new("tab").with(i as u64);
                let r = ui.clickable(id, Role::Tab, label, &style, |ui, _| {
                    ui.label(Id::new("l"), label, &body, false);
                });
                if r.clicked() {
                    clicked = Some(i);
                }
            }
            ui.spacer(Sizing::GROW, Sizing::Fixed(1.0));
            let text = if streaming {
                "Streaming: on"
            } else {
                "Streaming: off"
            };
            stream = ui.button(Id::new("stream"), text).clicked();
        });
        if let Some(i) = clicked {
            self.active = i;
        }
        if stream {
            self.set_streaming(!self.streaming);
        }
    }

    fn sidebar_column(&mut self, ui: &mut Ui) {
        let t = ui.theme();
        let (surface, heading) = (t.surface, t.heading);
        let style = Style::column()
            .size(Sizing::Fixed(SIDEBAR_WIDTH), Sizing::GROW)
            .fill(surface);
        let sidebar = &mut self.sidebar;
        ui.container(Id::new("side"), &style, |ui| {
            let head = Style::row().padding(Edges::xy(14.0, 10.0));
            ui.container(Id::new("head"), &head, |ui| {
                ui.label(Id::new("t"), "Sessions", &heading, false);
            });
            sidebar.declare(ui);
        });
    }

    fn main_column(&mut self, ui: &mut Ui) {
        let t = ui.theme();
        let (background, accent, body) = (t.background, t.accent, t.body);
        let style = Style::column().grow().fill(background);
        let active = self.active;
        for i in (0..TABS).filter(|&i| i != active) {
            // a hidden tab keeps its retained state
            ui.retain_scope(Id::new("tab").with(i as u64));
        }
        let tab = &mut self.tabs[active];
        let mut folded = None;
        let mut jump = false;
        ui.container(Id::new("main"), &style, |ui| {
            ui.scope(Id::new("tab").with(active as u64), |ui| {
                let response: ViewResponse = tab.view.declare(ui);
                if let Some(click) = &response.click {
                    folded = Some(click.hit.id);
                }
                if tab.view.surface().anchor() != Anchor::Tail {
                    let corner = FloatAnchor::Inside {
                        id: Id::new("feed"),
                        x: Align::End,
                        y: Align::End,
                        offset: Point::new(-20.0, -20.0),
                    };
                    let pill = Style::row()
                        .padding(Edges::xy(14.0, 8.0))
                        .radius(16.0)
                        .fill(accent)
                        .align(Align::Center, Align::Center);
                    ui.floating_clipped(Id::new("jump"), corner, Id::new("feed"), &pill, |ui| {
                        let r = ui.clickable(
                            Id::new("go"),
                            Role::Button,
                            "Jump to latest",
                            &Style::row(),
                            |ui, _| {
                                ui.label(Id::new("l"), "Jump to latest", &body, false);
                            },
                        );
                        jump = r.clicked();
                    });
                }
            });
        });
        if jump {
            self.feed().surface_mut().scroll_to(Anchor::Tail);
        }
        if let Some(id) = folded {
            let kind = usize::try_from(id - 1)
                .ok()
                .and_then(|i| self.tabs[active].feed.get(i))
                .map(|r| r.kind);
            if kind == Some(Kind::Group) {
                self.toggle_fold(id);
            }
        }
    }

    fn status_bar(&self, ui: &mut Ui) {
        let t = ui.theme();
        let (surface, caption) = (t.surface, t.caption);
        let style = Style::row()
            .size(Sizing::GROW, Sizing::Fixed(28.0))
            .fill(surface)
            .padding(Edges::xy(14.0, 0.0))
            .align(Align::Start, Align::Center);
        ui.container(Id::new("status"), &style, |ui| {
            ui.label(Id::new("text"), &self.status, &caption, false);
        });
    }
}

impl App for Gallery {
    fn build(&mut self, ui: &mut Ui) {
        let sample = self.sample(ui);
        if let Some(mut script) = self.script.take() {
            script.frame(self, ui, sample.as_ref());
            self.script = Some(script);
        }
        if self.streaming {
            let now = ui.frame_time().now;
            let mut next = self.next_tick.unwrap_or(now);
            // at most two ticks a frame: a stall does not queue a burst
            for _ in 0..2 {
                if next > now {
                    break;
                }
                self.stream_tick();
                next = next + TICK;
            }
            self.next_tick = Some(next.max(now));
            ui.request_frame();
        }
        self.refresh_status(ui);
        let column = Style::column().grow();
        ui.container(Id::new("root"), &column, |ui| {
            self.tab_bar(ui);
            let body = Style::row().grow();
            ui.container(Id::new("body"), &body, |ui| {
                self.sidebar_column(ui);
                self.main_column(ui);
            });
            self.status_bar(ui);
        });
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        self.sidebar.paint(cx);
        let active = self.active;
        self.tabs[active].view.paint(cx);
        // the tabs that are not shown prepare their rows around the
        // anchor for the size the shown one has, so that a switch finds
        // them ready
        if let Some(rect) = self.tabs[active].view.rect(cx) {
            let size = Size::new(rect.w, rect.h);
            let scale = cx.scale();
            let key = (size.w.to_bits(), size.h.to_bits(), scale.0.to_bits());
            if self.warm_key == Some(key) {
                for (i, tab) in self.tabs.iter_mut().enumerate() {
                    if i != active {
                        tab.view.surface_mut().warm(size, scale);
                    }
                }
            } else {
                // a size that is still changing is not worth preparing
                // for: plan once it has held for a frame
                self.warm_key = Some(key);
                cx.request_frame_at(cx.now() + SETTLE);
            }
        }
    }

    fn event(&mut self, cx: &mut EventCx, _target: Option<Id>, event: &Event) {
        if let Event::Appearance(appearance) = event {
            let dark = *appearance == ev_ui::host::Appearance::Dark;
            if dark != self.dark {
                self.dark = dark;
                self.theme.palette = self.palettes[usize::from(dark)].clone();
                cx.set_theme(self.theme.clone());
            }
        }
    }

    fn captured(&mut self, tag: u64, capture: &Capture) {
        if let Some(script) = &mut self.script {
            script.captured(tag, capture);
        }
    }

    fn capture_failed(&mut self, tag: u64, (width, height): (u32, u32)) {
        eprintln!("gallery: capture {tag} is too large ({width}x{height})");
        std::process::exit(1);
    }
}
