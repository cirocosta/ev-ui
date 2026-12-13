#![allow(
    clippy::cast_sign_loss,
    clippy::cast_possible_truncation,
    clippy::unreadable_literal
)]
//! A view follows the live tail until the user touches the timeline.
//! Once paused, all ranges are indices into a fixed snapshot.

use crate::VISIBLE;
use crate::canvas::{
    Canvas,
    Face::{Bold, Normal, Small, Title, Value},
    Label,
};
use crate::record::{History, Scope};
use crate::stats::{DeltaUs, Summary};
use ev_draw::geom::{Point, Rect};
use ev_host::{Button, Event, Key, KeyState, Modifiers, PointerKind, ScrollUnit};
use ev_ui::Latency;
use std::ops::Range;
use std::time::Instant;

const BG: u32 = 0x0e1117;
const PANEL: u32 = 0x171b23;
const LINE: u32 = 0x2a313e;
const TEXT: u32 = 0xeceff4;
const MUTED: u32 = 0x9aa6b8;
const DIM: u32 = 0x768498;
const ORANGE: u32 = 0xffad78;
const GREEN: u32 = 0x71dfbf;

impl Scope {
    fn label(self) -> &'static str {
        match self {
            Self::Frame => "Driver frame",
            Self::Build => "Build",
            Self::Layout => "Layout",
            Self::Hash => "Hash",
            Self::Paint => "Paint",
            Self::Present => "Present",
            Self::Analyze => "Analyze",
            Self::Header => "Metrics",
            Self::Timeline => "Timeline",
            Self::Bars => "Draw bars",
            Self::Flame => "Flame graph",
            Self::Table => "Hot spots",
            Self::Footer => "Status",
        }
    }
    fn color(self) -> u32 {
        match self {
            Self::Frame => 0x8190a8,
            Self::Build => 0xb9a0fc,
            Self::Analyze => 0xd1bfff,
            Self::Layout => 0xf08093,
            Self::Hash => 0xe4cb76,
            Self::Paint => GREEN,
            Self::Header => 0x91cbd0,
            Self::Timeline => 0x49c0ad,
            Self::Bars => 0x7ee3d0,
            Self::Flame => 0x89d795,
            Self::Table => 0x74c1d9,
            Self::Footer => 0x7fb4b7,
            Self::Present => ORANGE,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Live,
    Paused,
    Replay,
}

pub struct View {
    mode: Mode,
    window: Range<usize>,
    selection: Option<Range<usize>>,
    drag: Option<usize>,
    gesture: Option<(f64, f64)>,
    pointer: Option<Point>,
    focus: Scope,
    baseline: Option<Summary>,
    stats: Summary,
    summarized: Option<Range<usize>>,
    last: Option<u64>,
    peaks: Peaks,
    scratch: Vec<u64>,
    plot: Rect,
    targets: Vec<(Rect, Action)>,
}

// A paused plot needs only the index of the slowest frame per column.
// Keep its vertical scale independent of a smaller selection.
#[derive(Default)]
struct Peaks {
    window: Range<usize>,
    indices: Vec<usize>,
    max: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Pause,
    Pin,
    Reset,
    Worst,
    Focus(Scope),
}

impl View {
    pub fn new(capacity: usize) -> Self {
        Self {
            mode: Mode::Live,
            window: 0..0,
            selection: None,
            drag: None,
            gesture: None,
            pointer: None,
            focus: Scope::Frame,
            baseline: None,
            stats: Summary::default(),
            summarized: None,
            last: None,
            peaks: Peaks::default(),
            scratch: Vec::with_capacity(capacity),
            plot: Rect::default(),
            targets: Vec::with_capacity(48),
        }
    }
    pub fn replay(history: &History, baseline: Option<Summary>) -> Self {
        let len = history.samples.len();
        Self {
            mode: Mode::Replay,
            window: 0..len,
            baseline,
            ..Self::new(len)
        }
    }

    pub fn live(&self) -> bool {
        self.mode == Mode::Live
    }

    fn pause(&mut self) {
        if self.live() {
            self.mode = Mode::Paused;
        }
    }

    fn selected(&self) -> Range<usize> {
        self.selection
            .clone()
            .unwrap_or_else(|| self.window.clone())
    }

    pub fn update(&mut self, history: &History) {
        let len = history.samples.len();
        if self.live() {
            self.window = len.saturating_sub(VISIBLE)..len;
        }
        let last = history.samples.back().map(|s| s.number);
        if self.live() || self.last != last {
            self.peaks.indices.clear();
            self.summarized = None;
            self.last = last;
        }
        let selected = self.selected();
        if self.summarized.as_ref() != Some(&selected) {
            self.stats = Summary::of(history.samples.range(selected.clone()), &mut self.scratch);
            self.summarized = Some(selected);
        }
    }

    fn action(&mut self, history: &History, action: Action) {
        self.drag = None;
        self.gesture = None;
        match action {
            Action::Pause => {
                if self.mode == Mode::Paused {
                    self.mode = Mode::Live;
                    self.selection = None;
                } else {
                    self.pause();
                }
            }
            Action::Pin => {
                self.baseline = if self.baseline.is_some() {
                    None
                } else {
                    Some(Summary::of(
                        history.samples.range(self.selected()),
                        &mut self.scratch,
                    ))
                }
            }
            Action::Reset => {
                self.focus = Scope::Frame;
                self.selection = None;
                self.window = 0..history.samples.len();
            }
            Action::Worst => {
                if let Some(idx) = self
                    .window
                    .clone()
                    .max_by_key(|&idx| history.samples[idx].elapsed())
                {
                    self.pause();
                    self.selection = Some(idx..idx + 1);
                }
            }
            Action::Focus(scope) => {
                self.focus = if scope == self.focus {
                    Scope::Frame
                } else {
                    scope
                }
            }
        }
    }

    fn hit(&self, plot: Point) -> Option<Action> {
        self.targets
            .iter()
            .rev()
            .find_map(|&(rect, action)| rect.contains(plot).then_some(action))
    }

    fn fraction(&self, x: f32) -> f32 {
        ((x - self.plot.x) / self.plot.w.max(1.)).clamp(0., 1.)
    }

    pub fn evict_first(&mut self) {
        // input targets the last displayed bars even after the ring rolls.
        self.window.start = self.window.start.saturating_sub(1);
        self.window.end = self.window.end.saturating_sub(1);
    }

    fn columns(&self) -> usize {
        self.window.len().min(self.plot.w.max(1.) as usize)
    }

    // Recompute only when the visible range, history or plot width changes.
    // A live view has at most VISIBLE samples and typically one per bar.
    fn prepare_plot(&mut self, history: &History) -> u64 {
        let count = self.columns();
        if !self.live() && count < self.window.len() {
            if self.peaks.window != self.window || self.peaks.indices.len() != count {
                self.peaks.window = self.window.clone();
                self.peaks.indices.clear();
                self.peaks.max = 0;
                for column in 0..count {
                    let index = self.column_peak(history, column, count);
                    self.peaks.max = self.peaks.max.max(history.samples[index].elapsed());
                    self.peaks.indices.push(index);
                }
            }
            return self.peaks.max;
        }
        if self.selection.is_none() {
            self.stats.peak
        } else {
            history
                .samples
                .range(self.window.clone())
                .map(crate::record::Sample::elapsed)
                .max()
                .unwrap_or(0)
        }
    }

    // The hover, click and bar use the same peak when zoomed out. An
    // input event can change the viewport before the next paint.
    fn peak_at(&self, history: &History, column: usize) -> usize {
        let count = self.columns();
        if count == self.window.len() {
            return self.window.start + column;
        }
        if self.peaks.window == self.window && self.peaks.indices.len() == count {
            return self.peaks.indices[column];
        }
        self.column_peak(history, column, count)
    }

    fn column_peak(&self, history: &History, column: usize, count: usize) -> usize {
        let start = self.window.start + column * self.window.len() / count;
        let end = self.window.start + (column + 1) * self.window.len() / count;
        (start..end)
            .max_by_key(|&i| history.samples[i].elapsed())
            .unwrap()
    }

    fn index(&self, history: &History, x: f32) -> usize {
        let columns = self.columns();
        let column = (self.fraction(x) * columns as f32) as usize;
        self.peak_at(history, column.min(columns - 1))
    }

    fn viewport(&mut self, total: usize, x: f32, factor: f32, dx: f32) {
        if total == 0 {
            return;
        }
        // keep fractional movement between events. rounding each tick
        // traps a fine zoom on a single sample and loses slow pans.
        let (left, old) = self
            .gesture
            .unwrap_or((self.window.start as f64, self.window.len() as f64));
        let span = (old * f64::from(factor)).clamp(1., total as f64);
        let len = span.round() as usize;
        // pan against the bars actually displayed, including at either edge.
        let bars = self.window.len() as f64;
        let shift = f64::from(self.fraction(x)) * (bars - len as f64)
            - f64::from(dx) * bars / f64::from(self.plot.w.max(1.));
        let left = (left + shift).clamp(0., (total - len) as f64);
        self.gesture = Some((left, span));
        let start = (left.round() as usize).min(total - len);
        self.window = start..start + len;
        self.selection = None;
        self.drag = None;
        self.pause();
    }

    fn step(&mut self, len: usize, right: bool) {
        if len == 0 {
            return;
        }
        self.drag = None;
        self.gesture = None;
        let source = self.selected();
        let i = if right {
            source.end.min(len - 1)
        } else {
            source.start.saturating_sub(1)
        };
        let width = self.window.len().max(1);
        let start = self.window.start.clamp((i + 1).saturating_sub(width), i);
        self.window = start..(start + width).min(len);
        self.selection = Some(i..i + 1);
        self.pause();
    }

    pub fn input(&mut self, history: &History, event: &Event) -> bool {
        let len = history.samples.len();
        match event {
            Event::Key(k) if k.state == KeyState::Down && k.modifiers == Modifiers::NONE => {
                match k.key {
                    Key::Space if !k.repeat => self.action(history, Action::Pause),
                    Key::Left | Key::Right => self.step(len, k.key == Key::Right),
                    Key::Escape => self.action(history, Action::Reset),
                    Key::Char { base: 'b', .. } if !k.repeat => self.action(history, Action::Pin),
                    Key::Char { base: 'w', .. } => self.action(history, Action::Worst),
                    _ => return false,
                }
            }
            Event::Pointer(e) => {
                let point = Point::new(e.position.0, e.position.1);
                self.pointer = (e.kind != PointerKind::Left).then_some(point);
                if e.kind == PointerKind::Down && e.button == Some(Button::Left) {
                    if let Some(action) = self.hit(point) {
                        self.action(history, action);
                    } else if self.plot.contains(point) && !self.window.is_empty() {
                        self.pause();
                        self.gesture = None;
                        self.drag = Some(self.index(history, point.x));
                    }
                }
                if let Some(first) = self.drag {
                    let end = self.index(history, point.x);
                    self.selection = Some(first.min(end)..first.max(end) + 1);
                    if e.kind == PointerKind::Up {
                        self.drag = None;
                    }
                }
            }
            Event::Magnify(m) if self.plot.contains(Point::new(m.position.0, m.position.1)) => {
                self.viewport(len, m.position.0, (-m.amount * 2.).exp(), 0.);
            }
            Event::Scroll(e) if self.plot.contains(Point::new(e.position.0, e.position.1)) => {
                let scale = if e.unit == ScrollUnit::Lines { 24. } else { 1. };
                let (dx, dy) = (e.delta.0 * scale, e.delta.1 * scale);
                if dx.abs() > dy.abs() {
                    self.viewport(len, e.position.0, 1., dx);
                } else if dy != 0. {
                    self.viewport(len, e.position.0, (-dy * 0.007).exp(), 0.);
                }
            }
            Event::Focus(false) => {
                self.drag = None;
                self.pointer = None;
                return false;
            }
            _ => return false,
        }
        true
    }
}

pub fn timed<T>(ns: &mut u64, f: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let value = f();
    *ns = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
    value
}

fn us(ns: u64) -> f64 {
    ns as f64 / 1_000.
}

impl View {
    pub fn draw(
        &mut self,
        canvas: &mut Canvas,
        history: &History,
        latency: Latency,
        ns: &mut [u64],
    ) {
        self.targets.clear();
        let area = canvas.area;
        canvas.fill(area, BG, 0.);
        timed(&mut ns[Scope::Header as usize], || {
            self.header(canvas, history, latency);
        });
        let track = Rect::new(
            area.x + 20.,
            area.y + 148.,
            area.w - 40.,
            (area.h * 0.32).round(),
        );
        let top = track.max().y + 14.;
        let height = area.max().y - top - 47.;
        let left = (track.w * 0.61).round();
        let flame = Rect::new(track.x, top, left, height);
        let table = Rect::new(track.x + left + 14., top, track.w - left - 14., height);
        let start = Instant::now();
        self.timeline(canvas, history, track, &mut ns[Scope::Bars as usize]);
        ns[Scope::Timeline as usize] =
            u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
        timed(&mut ns[Scope::Flame as usize], || self.flame(canvas, flame));
        timed(&mut ns[Scope::Table as usize], || {
            self.table(canvas, table, history.scope_count());
        });
        timed(&mut ns[Scope::Footer as usize], || {
            self.footer(canvas, history);
        });
    }

    fn header(&mut self, canvas: &mut Canvas, history: &History, latency: Latency) {
        let area = canvas.area;
        let (x, y) = (area.x + 22., area.y);
        let (name, color) = match self.mode {
            Mode::Live => ("LIVE", GREEN),
            Mode::Paused => ("PAUSED", ORANGE),
            Mode::Replay => ("REPLAY", ORANGE),
        };
        canvas.fill(Rect::new(x, y + 26., 7., 7.), color, 4.);
        let pen = canvas.text(x + 13., y + 34., Small, color, name);
        let source = if history.explorer() {
            "ev-ui  /  profile explorer"
        } else {
            "ev-ui  /  self"
        };
        canvas.text(pen + 17., y + 34., Normal, MUTED, source);

        let mut end = area.max().x - 20.;
        for (action, label, width) in [
            (
                Action::Pause,
                if self.live() {
                    "Pause   Space"
                } else {
                    "Resume   Space"
                },
                126.,
            ),
            (
                Action::Pin,
                if self.baseline.is_some() {
                    "Unpin baseline  B"
                } else {
                    "Pin baseline  B"
                },
                147.,
            ),
            (Action::Worst, "Worst  W", 94.),
            (Action::Reset, "Reset  Esc", 103.),
        ] {
            if action == Action::Pause && self.mode == Mode::Replay {
                continue;
            }
            let rect = Rect::new(end - width, y + 13., width, 33.);
            let hover = self.pointer.is_some_and(|plot| rect.contains(plot));
            let (bg, fg) = if action == Action::Pause {
                (if hover { 0xffc79f } else { ORANGE }, BG)
            } else {
                (if hover { 0x343e50 } else { 0x202631 }, TEXT)
            };
            canvas.fill(rect, bg, 6.);
            canvas.text(
                rect.x + (width - canvas.width(Bold, label)) * 0.5,
                y + 34.,
                Bold,
                fg,
                label,
            );
            self.targets.push((rect, action));
            end -= width + 8.;
        }
        canvas.fill(Rect::new(x - 2., y + 59., area.w - 40., 1.), LINE, 0.);
        self.metrics(canvas, history, latency);
    }

    fn metrics(&self, canvas: &mut Canvas, history: &History, latency: Latency) {
        let mut buffer = Label::new();
        let area = canvas.area;
        let (x, y) = (area.x + 22., area.y);
        let summary = &self.stats;
        let gpu = history
            .samples
            .range(self.selected())
            .next_back()
            .and_then(|s| s.gpu_ns);
        let values = [
            ("P50  CALLBACK", Some(us(summary.p50)), "us"),
            ("P95", Some(us(summary.p95)), "us"),
            ("P99", Some(us(summary.p99)), "us"),
            ("PEAK", Some(us(summary.peak)), "us"),
            ("ALLOCATIONS", Some(summary.mean(summary.allocs)), "/ frame"),
            ("GPU  LATEST", gpu.map(us), "us"),
            if self.live() {
                (
                    "INPUT TO SCREEN",
                    (latency.samples > 0).then_some(latency.p95.as_secs_f64() * 1e3),
                    "ms p95",
                )
            } else {
                (
                    "INPUT ROUTING",
                    Some(summary.mean(summary.input_ns) / 1e3),
                    "us avg",
                )
            },
        ];
        let width = (area.w - 42.) / values.len() as f32;
        for (i, (label, value, unit)) in values.into_iter().enumerate() {
            let px = x + width * i as f32 + if i == 0 { 0. } else { 13. };
            if i > 0 {
                canvas.fill(Rect::new(px - 14., y + 78., 1., 50.), LINE, 0.);
            }
            canvas.text(px, y + 89., Small, MUTED, label);
            if let Some(n) = value {
                let text = if n >= 10000. {
                    buffer.format(format_args!("{n:.0}"))
                } else {
                    buffer.format(format_args!("{n:.1}"))
                };
                let pen = canvas.text(
                    px,
                    y + 122.,
                    Value,
                    if i == 3 { ORANGE } else { TEXT },
                    text,
                );
                canvas.text(pen + 5., y + 121., Small, MUTED, unit);
            } else {
                canvas.text(px, y + 120., Title, DIM, "--");
            }
        }
    }

    fn timeline(&mut self, canvas: &mut Canvas, history: &History, area: Rect, bars: &mut u64) {
        canvas.fill(area, PANEL, 10.);
        let mut buffer = Label::new();
        let x = area.x + 18.;
        let pen = canvas.text(x, area.y + 29., Title, TEXT, "Frame time");
        canvas.text(
            pen + 16.,
            area.y + 29.,
            Small,
            MUTED,
            buffer.format(format_args!(
                "{} {}",
                self.window.len(),
                if self.window.len() == 1 {
                    "frame"
                } else {
                    "frames"
                }
            )),
        );
        let mut pos = area.max().x - 18.;
        for &phase in Scope::Frame.children().iter().rev() {
            let label = phase.label();
            let width = canvas.width(Normal, label);
            canvas.text(pos - width, area.y + 28., Normal, MUTED, label);
            canvas.fill(
                Rect::new(pos - width - 14., area.y + 19., 8., 8.),
                phase.color(),
                2.,
            );
            pos -= width + 34.;
        }
        self.plot = Rect::new(area.x + 68., area.y + 54., area.w - 88., area.h - 89.);
        let plot = self.plot;
        if self.window.is_empty() {
            return;
        }
        let samples = &history.samples;
        let peak = self.prepare_plot(history).max(1);
        let limit = peak as f32 * 1.06;
        for i in 0..=4 {
            let t = i as f32 * 0.25;
            let y = plot.max().y - t * plot.h;
            canvas.line((plot.x, y), (plot.max().x, y), 1., LINE);
            canvas.right(
                plot.x - 10.,
                y + 4.,
                Small,
                DIM,
                buffer.format(format_args!("{:.0}", t * limit / 1000.)),
            );
        }
        let last = self.window.len() - 1;
        for i in 0..=last.min(4) {
            let t = if last == 0 {
                0.5
            } else {
                i as f32 / last.min(4) as f32
            };
            let j = self.window.start + (last as f32 * t).round() as usize;
            let tick = buffer.format(format_args!("#{}", samples[j].number));
            canvas.text(
                plot.x + (plot.w - canvas.width(Small, tick)) * t,
                plot.max().y + 20.,
                Small,
                DIM,
                tick,
            );
        }
        let stride = plot.w / self.window.len() as f32;
        if let Some(sel) = &self.selection {
            let px = plot.x + stride * (sel.start - self.window.start) as f32;
            canvas.fill(
                Rect::new(px, plot.y, (stride * sel.len() as f32).max(1.), plot.h),
                0x37465a,
                0.,
            );
        }
        timed(bars, || self.bars(canvas, history, limit));
        self.tooltip(canvas, history);
    }

    fn bars(&self, canvas: &mut Canvas, history: &History, limit: f32) {
        let plot = self.plot;
        let columns = self.columns();
        let width = plot.w / columns as f32;
        for n in 0..columns {
            let sample = &history.samples[self.peak_at(history, n)];
            let x = plot.x + n as f32 * width;
            let mut y = plot.max().y;
            for &phase in Scope::Frame.children() {
                let height = plot.h * sample.ns[phase as usize] as f32 / limit;
                y -= height;
                canvas.fill(
                    Rect::new(x, y, width - (width * 0.17).min(1.), height),
                    phase.color(),
                    0.,
                );
            }
            let top = plot.max().y - plot.h * sample.elapsed() as f32 / limit;
            canvas.fill(
                Rect::new(x, top, width - (width * 0.17).min(1.), y - top),
                Scope::Frame.color(),
                0.,
            );
            if !sample.submitted() {
                canvas.fill(Rect::new(x, top - 3., width, 3.), 0xff657d, 0.);
            }
        }
    }

    fn tooltip(&self, canvas: &mut Canvas, history: &History) {
        let plot = self.plot;
        let samples = &history.samples;
        let mut buffer = Label::new();
        if let Some(point) = self.pointer.filter(|&point| plot.contains(point)) {
            let sample = samples[self.index(history, point.x)];
            let left = (point.x + 12.).min(plot.max().x - 218.);
            canvas.line((point.x, plot.y), (point.x, plot.max().y), 1., TEXT);
            let height = if sample.interaction.is_some() {
                75.
            } else {
                55.
            };
            canvas.fill(Rect::new(left, plot.y + 3., 218., height), 0x080b11, 6.);
            canvas.text(
                left + 12.,
                plot.y + 24.,
                Bold,
                TEXT,
                buffer.format(format_args!(
                    "#{}     {:.2} us",
                    sample.number,
                    us(sample.elapsed())
                )),
            );
            canvas.text(
                left + 12.,
                plot.y + 44.,
                Small,
                MUTED,
                buffer.format(format_args!(
                    "{} allocs   {} instances",
                    sample.allocs, sample.instances
                )),
            );
            if let Some(action) = sample.interaction {
                canvas.fit(
                    left + 12.,
                    plot.y + 64.,
                    194.,
                    Small,
                    GREEN,
                    buffer.format(format_args!(
                        "{action:?} input   +{:.2} us",
                        us(sample.input_ns)
                    )),
                );
            }
        }
    }

    fn flame(&mut self, canvas: &mut Canvas, area: Rect) {
        canvas.fill(area, PANEL, 10.);
        let mut buffer = Label::new();
        let x = area.x + 18.;
        let pen = canvas.text(x, area.y + 30., Title, TEXT, "Flame graph");
        let root = self.focus;
        let pen = canvas.text(pen + 14., area.y + 29., Normal, MUTED, "/");
        canvas.text(pen + 10., area.y + 29., Bold, root.color(), root.label());
        let selected = self.selected();
        canvas.right(
            area.max().x - 18.,
            area.y + 29.,
            Small,
            MUTED,
            buffer.format(format_args!("{} selected", selected.len())),
        );
        let data = &self.stats;
        if data.count == 0 {
            return;
        }
        let height = ((area.h - 117.) * 0.25).clamp(22., 47.);
        let row = Rect::new(x, area.y + 50., area.w - 36., height);
        let start = self.targets.len();
        self.band(canvas, root, row);
        let active = self
            .pointer
            .and_then(|plot| {
                self.targets[start..].iter().find_map(|&(bar, action)| {
                    if let Action::Focus(scope) = action
                        && bar.contains(plot)
                    {
                        return Some(scope);
                    }
                    None
                })
            })
            .unwrap_or(root);
        let y = area.max().y - 54.;
        canvas.fill(Rect::new(x, y - 13., row.w, 1.), LINE, 0.);
        let pen = canvas.text(x, y + 8., Bold, active.color(), active.label());
        let summary = &self.stats;
        let total = summary.inclusive(active);
        canvas.text(
            pen + 12.,
            y + 8.,
            Small,
            TEXT,
            buffer.format(format_args!(
                "{:.2} us total    {:.2} us self    {:.1}% of frame",
                summary.mean(total) / 1e3,
                summary.mean(summary.exclusive(active)) / 1e3,
                100. * total as f64 / summary.inclusive(Scope::Frame).max(1) as f64
            )),
        );
        canvas.fit(
            x,
            y + 31.,
            row.w,
            Normal,
            MUTED,
            if root == Scope::Frame {
                "Click a scope to inspect it. Width shows mean inclusive time."
            } else {
                "Click the root bar to return to the full frame."
            },
        );
    }

    fn band(&mut self, canvas: &mut Canvas, scope: Scope, rect: Rect) {
        if rect.w < 1. {
            return;
        }
        let value = self.stats.inclusive(scope);
        let mut buffer = Label::new();
        let bar = Rect::new(rect.x, rect.y, (rect.w - 2.).max(1.), rect.h - 3.);
        let hover = self.pointer.is_some_and(|plot| bar.contains(plot));
        canvas.fill(bar, if hover { TEXT } else { scope.color() }, 4.);
        self.targets.push((bar, Action::Focus(scope)));
        if canvas.width(Bold, scope.label()) + 16. <= bar.w {
            let y = bar.y + 0.5 * bar.h + 4.;
            let end = canvas.text(bar.x + 8., y, Bold, BG, scope.label());
            let value = buffer.format(format_args!("{:.2} us", self.stats.mean(value) / 1e3));
            if end + canvas.width(Small, value) + 18. <= bar.max().x {
                canvas.right(bar.max().x - 8., y, Small, BG, value);
            }
        }
        if value == 0 {
            return;
        }
        let mut x = rect.x;
        for &child in scope.children() {
            let width = rect.w * (self.stats.inclusive(child) as f32 / value as f32);
            self.band(canvas, child, Rect::new(x, rect.y + rect.h, width, rect.h));
            x += width;
        }
    }

    fn table(&mut self, canvas: &mut Canvas, area: Rect, scopes: usize) {
        let mut buffer = Label::new();
        canvas.fill(area, PANEL, 10.);
        let x = area.x + 17.;
        let right = area.max().x - 17.;
        canvas.text(x, area.y + 30., Title, TEXT, "Hot spots");
        canvas.right(right, area.y + 29., Small, MUTED, "mean us per frame");
        let yt = area.y + 56.;
        let last = if self.baseline.is_some() {
            "DELTA"
        } else {
            "TOTAL"
        };
        canvas.text(x, yt, Small, DIM, "SCOPE");
        canvas.right(right - 77., yt, Small, DIM, "SELF");
        canvas.right(right, yt, Small, DIM, last);
        let summary = &self.stats;
        let mut rows = Scope::ALL;
        let rows = &mut rows[..scopes];
        rows.sort_unstable_by_key(|&k| std::cmp::Reverse(summary.exclusive(k)));
        let max = summary.exclusive(rows[0]).max(1);
        let count = (((area.h - 82.) / 25.).floor() as usize).clamp(1, rows.len());
        let height = (area.h - 81.) / count as f32;
        for (i, &scope) in rows[..count].iter().enumerate() {
            let top = area.y + 68. + i as f32 * height;
            let rect = Rect::new(x - 6., top, area.w - 22., height);
            let value = summary.exclusive(scope);
            let y = top + height * 0.5 + 4.;
            if self.pointer.is_some_and(|plot| rect.contains(plot)) || self.focus == scope {
                canvas.fill(rect, LINE, 4.);
            }
            self.targets.push((rect, Action::Focus(scope)));
            canvas.fill(Rect::new(x, y - 9., 4., 10.), scope.color(), 1.);
            canvas.text(x + 12., y, Normal, TEXT, scope.label());
            let width = (area.w - 291.).max(0.);
            canvas.fill(
                Rect::new(x + 99., y - 5., width * value as f32 / max as f32, 3.),
                scope.color(),
                1.,
            );
            canvas.right(
                right - 77.,
                y,
                Small,
                TEXT,
                buffer.format(format_args!("{:.2}", summary.mean(value) / 1e3)),
            );
            if let Some(b) = self.baseline {
                let delta = DeltaUs((summary.mean(value) - b.mean(b.exclusive(scope))) / 1e3);
                canvas.right(
                    right,
                    y,
                    Small,
                    if delta.rounds_to_zero() {
                        DIM
                    } else if delta.0 > 0. {
                        ORANGE
                    } else {
                        GREEN
                    },
                    buffer.format(format_args!("{delta}")),
                );
            } else {
                canvas.right(
                    right,
                    y,
                    Small,
                    MUTED,
                    buffer.format(format_args!(
                        "{:.2}",
                        summary.mean(summary.inclusive(scope)) / 1e3
                    )),
                );
            }
        }
    }

    fn footer(&self, canvas: &mut Canvas, history: &History) {
        let mut buffer = Label::new();
        let area = canvas.area;
        let y = area.max().y - 19.;
        let summary = &self.stats;
        let text = buffer.format(format_args!(
            "{} stored    {:.0} inst    {:.1} draws    {:.0} B/frame    {} over budget    {} skipped    {} failed",
            history.samples.len(),
            summary.mean(summary.instances),
            summary.mean(summary.draws),
            summary.mean(summary.bytes),
            summary.over,
            summary.skipped,
            summary.failed,
        ));
        let end = canvas.text(area.x + 22., y, Small, MUTED, text);
        let help = "Drag to select    Scroll to zoom    Arrows to step";
        if end + 20. + canvas.width(Small, help) < area.max().x - 22. {
            canvas.right(area.max().x - 22., y, Small, MUTED, help);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::Sample;
    use ev_host::Pointer;

    #[test]
    fn paused_hover_scales_with_display_width() {
        use std::hint::black_box;

        let mut history = History::new(81_920);
        for number in 1..=81_920 {
            let mut sample = Sample {
                number,
                ..Sample::default()
            };
            sample.ns[Scope::Frame as usize] = (number * 2999) % 100_003;
            history.push(sample);
        }
        let mut view = View::new(81_920);
        view.pause();
        view.window = 0..history.samples.len();
        view.plot = Rect::new(20., 0., 1200., 10.);
        for selection in [None, Some(20_000..60_000)] {
            view.selection = selection;
            let mut hover = || {
                view.update(black_box(&history));
                black_box(view.stats.p95);
                black_box(view.prepare_plot(&history));
                for column in 0..view.columns() {
                    black_box(view.peak_at(&history, column));
                }
            };
            hover();
            let ((), cost) = ev_gauge::measure(|| {
                for _ in 0..32 {
                    hover();
                }
            });
            eprintln!(
                "paused timeline ns={} instructions={} allocations={}",
                cost.nanos / 32,
                cost.instructions / 32,
                cost.allocs
            );
            assert_eq!(cost.allocs, 0);
            if !cfg!(debug_assertions) {
                assert!(cost.instructions < 1_000_000 * 32);
            }
        }
    }

    fn fixture() -> (View, History) {
        let mut history = History::new(8);
        for (i, value) in [1, 5, 3, 2, 7, 3, 4, 1].into_iter().enumerate() {
            let mut sample = Sample {
                number: i as u64 + 1,
                ..Sample::default()
            };
            sample.ns[Scope::Frame as usize] = value;
            history.push(sample);
        }
        let mut view = View::new(8);
        view.update(&history);
        view.plot = Rect::new(10., 0., 2., 10.);
        (view, history)
    }

    #[test]
    fn zoom_resize_and_ring_wrap_refresh_the_reduced_peaks() {
        let (mut view, mut history) = fixture();
        view.pause();
        view.selection = Some(1..2);
        view.update(&history);
        assert_eq!(view.stats.peak, 5);
        assert_eq!(view.prepare_plot(&history), 7);
        assert_eq!(view.peaks.indices, [1, 4]);
        view.plot.w = 4.;
        assert_eq!(view.prepare_plot(&history), 7);
        assert_eq!(view.peaks.indices, [1, 2, 4, 6]);
        view.viewport(8, 10., 0.5, 0.);
        view.update(&history);
        assert_eq!(view.prepare_plot(&history), 5);
        view.plot.w = 2.;
        assert_eq!(view.prepare_plot(&history), 5);
        assert_eq!(view.peaks.indices, [1, 2]);
        history.push(Sample {
            number: 9,
            ..Sample::default()
        });
        view.update(&history);
        assert_eq!(view.prepare_plot(&history), 7);
        assert_eq!(view.peaks.indices, [0, 3]);
        assert_eq!(view.stats.worst, 5);
    }

    #[test]
    fn selecting_a_reduced_column_inspects_its_displayed_peak() {
        let (mut view, history) = fixture();
        let pointer =
            |kind, x| Event::Pointer(Pointer::new(kind, (x, 5.)).with_button(Button::Left));
        assert_eq!(view.index(&history, 10.), 1);
        assert_eq!(view.index(&history, 12.), 4);
        assert!(view.input(&history, &pointer(PointerKind::Down, 11.5)));
        assert!(!view.live());
        assert_eq!(view.selected(), 4..5);
        assert!(view.input(&history, &pointer(PointerKind::Up, 9.)));
        assert_eq!(view.selected(), 1..5);
        view.update(&history);
        assert_eq!(view.stats.count, 4);
        assert_eq!(view.stats.worst, 5);
        view.action(&history, Action::Pin);
        view.action(&history, Action::Worst);
        view.update(&history);
        assert_eq!(view.stats.count, 1);
        assert_eq!(view.baseline.unwrap().count, 4);
        view.action(&history, Action::Reset);
        assert_eq!(view.selected(), 0..8);
    }

    #[test]
    fn zoom_and_pan_stay_inside_the_recording() {
        let (mut view, history) = fixture();
        view.viewport(8, 11., 0.5, 0.);
        assert_eq!(view.selected(), 2..6);
        view.viewport(8, 11., 1., 200.);
        assert_eq!(view.selected(), 0..4);
        view.viewport(8, 11., 1., -200.);
        assert_eq!(view.selected(), 4..8);
        view.step(8, true);
        assert_eq!(view.selected(), 7..8);
        view.step(8, false);
        assert_eq!(view.selected(), 6..7);
        view.action(&history, Action::Pause);
        assert!(view.live());
        view.update(&history);
        assert_eq!(view.selected(), 0..8);
    }

    #[test]
    fn stepping_during_a_drag_releases_the_old_anchor() {
        let (mut view, history) = fixture();
        view.window = 2..4;
        view.pause();
        let pointer =
            |kind| Event::Pointer(Pointer::new(kind, (10., 5.)).with_button(Button::Left));
        assert!(view.input(&history, &pointer(PointerKind::Down)));
        view.step(8, true);
        view.step(8, true);
        assert_eq!(view.selected(), 4..5);
        assert!(view.input(&history, &pointer(PointerKind::Up)));
        assert_eq!(view.selected(), 4..5);
    }

    #[test]
    fn small_gestures_accumulate_and_stop_at_the_boundary() {
        let (mut view, _) = fixture();
        view.plot.w = 100.;
        view.window = 2..3;
        for _ in 0..5 {
            view.viewport(8, view.plot.x, 1.1, 0.);
        }
        assert_eq!(view.selected(), 2..4);
        for _ in 0..32 {
            view.viewport(8, view.plot.x, 1., -1.);
        }
        assert_eq!(view.selected(), 3..5);
        view.viewport(8, view.plot.x, 1., -10_000.);
        view.viewport(8, view.plot.x, 1., 50.);
        assert_eq!(view.selected(), 5..7);
    }

    #[test]
    fn pin_uses_the_selection_even_before_the_next_paint() {
        let (mut view, history) = fixture();
        view.step(history.samples.len(), true);
        view.action(&history, Action::Pin);
        let baseline = view.baseline.unwrap();
        assert_eq!((baseline.count, baseline.worst), (1, 8));
    }

    #[test]
    fn a_rolling_ring_keeps_the_displayed_peak_under_the_pointer() {
        let (mut view, mut history) = fixture();
        view.window = 4..8;
        assert_eq!(history.samples[view.index(&history, 10.)].number, 5);
        view.evict_first();
        history.push(Sample {
            number: 9,
            ..Sample::default()
        });
        assert_eq!(history.samples[view.index(&history, 10.)].number, 5);
    }
}
