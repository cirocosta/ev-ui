//! Inspect a static profile. Timed tracks share the overview clock. Its brush
//! selects the observations that feed every aggregate. Zooming a flame graph
//! changes only the camera, so comparisons keep the same denominator.

#![allow(
    clippy::cast_sign_loss,
    clippy::cast_possible_truncation,
    clippy::unreadable_literal
)]

mod brush;
mod chart;
mod events;
mod input;
mod paint;
mod rows;
mod table;
#[cfg(test)]
mod tests;
mod time;
pub(crate) mod workload;

use crate::canvas::{
    Canvas,
    Face::{Bold, Normal, Small},
    Label,
};
use crate::profile::{
    Kind, Profile, StackId, SymbolId, Track, Unit,
    analysis::Analysis,
    axis::{Axis, Overview, fraction, tick},
    graph::{Bar, Graph},
    relations::Sort,
    timeline::Timeline,
};
use brush::Brush;
use ev_draw::geom::{Point, Rect};
use rows::{Entry, Rows, Tab};
use std::{ops::Range, sync::Arc};

const BG: u32 = 0x101318;
const PANEL: u32 = 0x171b22;
const RAISED: u32 = 0x222832;
const LINE: u32 = 0x2c333f;
const SUBTLE: u32 = 0x1d232c;
const TEXT: u32 = 0xf2f4f8;
const MUTED: u32 = 0xa9b4c4;
const DIM: u32 = 0x8391a5;
const ACCENT: u32 = 0xffaf72;
const MINT: u32 = 0x70dec0;
const BLUE: u32 = 0x85bcfc;
const FOCUS: u32 = 0x263b4b;
const PAD: f32 = 20.;
const BAND: f32 = 21.;
const ROW: f32 = 25.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Chart {
    Flame,
    Time,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Action {
    Tracks,
    Track(usize),
    Chart(Chart),
    UseRange,
    Step(i8),
    Observation(usize, StackId),
    Mark(usize),
    Event(events::Item),
    All,
    Fit,
    Out,
    In,
    Focus,
    Back,
    Select(Bar),
    Tab(Tab),
    Sort(Sort),
    Toggle(usize, Entry),
    Function(SymbolId),
    Caller { stack: StackId, leaf: StackId },
    Copy,
    CopyStack,
}

impl Action {
    fn site(stack: StackId) -> Self {
        Self::Caller { stack, leaf: stack }
    }
}

#[derive(Clone, Copy, Default)]
struct Layout {
    overview: Rect,
    chart: Rect,
    table: Rect,
    detail: Rect,
    menu: Rect,
}

impl Layout {
    fn new(area: Rect) -> Self {
        let width = area.w - 2. * PAD;
        let rows = ((area.h * 0.55 - 167.) / BAND).round().max(5.);
        let chart = Rect::new(PAD, 177., width - 8., rows * BAND);
        let head = chart.max().y + 10.;
        let right = (area.w * 0.32).clamp(304., 540.);
        let body = area.h - head - 28.;
        Self {
            overview: Rect::new(PAD, 67., width, 46.),
            chart,
            table: Rect::new(0., head, area.w - right, body),
            detail: Rect::new(area.w - right, head, right, body),
            menu: Rect::new(area.w - 466., 45., 446., (area.h - 90.).min(422.)),
        }
    }
    fn depth(self) -> usize {
        (self.chart.h / BAND).round() as usize
    }
    fn page(self) -> usize {
        ((self.table.h - 66.) / ROW).floor().max(1.) as usize
    }
    fn stack_page(self) -> usize {
        ((self.detail.h - 172.) / 22.).floor().max(1.) as usize
    }

    fn menu_rows(self) -> usize {
        ((self.menu.h - 52.) / 30.).floor().max(1.) as usize
    }
}

#[derive(Clone, Copy)]
struct Focus {
    bar: Bar,
    // an inverted caller can occur under several different sampled leaves.
    leaf: StackId,
}

impl From<Bar> for Focus {
    fn from(bar: Bar) -> Self {
        Self {
            bar,
            leaf: bar.stack,
        }
    }
}

struct Selection {
    range: Range<u64>,
    costs: Analysis,
    graph: Graph,
    axis: Axis,
    time: Axis,
    record: Option<usize>,
    mark: Option<usize>,
    focus: Option<Focus>,
    depth: f32,
    rows: Rows,
    stack_scroll: f32,
}

impl Selection {
    fn new(p: &Profile, t: &Track, range: Range<u64>) -> Self {
        let costs = Analysis::new(p, t, &range);
        let graph = Graph::new(p, &costs);
        Self::reset(range, costs, graph)
    }

    fn reset(range: Range<u64>, costs: Analysis, graph: Graph) -> Self {
        let focus = costs.hot().first().and_then(|&s| graph.heaviest(s));
        let axis = Axis::new(0..costs.total().max(1));
        // Keep a few common callers for context and start near the fork,
        // instead of filling the chart with identical runtime startup bars.
        let mut common = 0;
        while graph
            .row(common)
            .first()
            .is_some_and(|b| costs.cost(b.stack).total as f64 > costs.total() as f64 * 0.98)
        {
            common += 1;
        }
        let depth = common.saturating_sub(2) as f32;
        Self {
            time: Axis::new(range.clone()),
            record: None,
            mark: None,
            range,
            costs,
            graph,
            focus: focus.map(Focus::from),
            axis,
            depth,
            rows: Rows::default(),
            stack_scroll: 0.,
        }
    }

    fn focus_symbol(&self, p: &Profile) -> Option<SymbolId> {
        self.focus
            .and_then(|f| p.node(f.bar.stack))
            .map(|n| n.symbol)
    }
}

struct Camera {
    axis: Axis,
    depth: f32,
    focus: Option<Focus>,
}

pub struct Explorer {
    profile: Arc<Profile>,
    file: String,
    track: usize,
    selection: Selection,
    overview: Overview,
    chart: Chart,
    // a track can force a different table without changing the user's choice.
    preferred_tab: Tab,
    timeline: Timeline,
    history: Vec<Camera>,
    layout: Layout,
    hits: Vec<(Rect, Action)>,
    pointer: Option<Point>,
    brush: Option<Brush>,
    tracks: Option<f32>,
}

impl Explorer {
    pub fn new(profile: Profile, file: String, track: usize, range: Range<u64>) -> Self {
        let active = &profile.tracks[track];
        let overview = Overview::new(&profile, active, 660);
        let selection = Selection::new(&profile, active, range);
        let mut explorer = Self {
            profile: Arc::new(profile),
            file,
            track,
            selection,
            overview,
            chart: Chart::Flame,
            preferred_tab: Tab::Functions,
            timeline: Timeline::default(),
            history: Vec::new(),
            layout: Layout::default(),
            hits: Vec::new(),
            pointer: None,
            brush: None,
            tracks: None,
        };
        explorer.restore_tab();
        explorer
    }

    pub fn evidence(&self, image: &'static str) -> crate::evidence::Selection<'_> {
        crate::evidence::Selection {
            profile: &self.profile,
            track: self.track,
            range: &self.selection.range,
            analysis: &self.selection.costs,
            query: None,
            image: cfg!(target_os = "macos").then_some(image),
        }
    }

    pub fn show_time(&mut self) -> Result<(), String> {
        if self.active().kind == Kind::Aggregate {
            return Err("this profile contains weights without timestamps".into());
        }
        self.set_chart(Chart::Time);
        Ok(())
    }

    fn supports_chart(&self, chart: Chart) -> bool {
        match chart {
            Chart::Time => self.active().kind != Kind::Aggregate,
            Chart::Flame => !self.active().records.is_empty(),
        }
    }

    fn set_chart(&mut self, chart: Chart) {
        if !self.supports_chart(chart) {
            return;
        }
        self.chart = chart;
        self.hits.clear();
    }

    fn chart_depth(&self) -> usize {
        self.layout
            .depth()
            .saturating_sub(usize::from(self.chart == Chart::Time))
    }

    fn axis_mut(&mut self) -> &mut Axis {
        match self.chart {
            Chart::Time => &mut self.selection.time,
            Chart::Flame => &mut self.selection.axis,
        }
    }

    fn active(&self) -> &Track {
        &self.profile.tracks[self.track]
    }

    fn domain(&self) -> Range<u64> {
        self.profile.domain(self.active())
    }

    fn choose_track(&mut self, index: usize) {
        self.tracks = None;
        if self.track == index {
            return;
        }
        let shared_clock = self.active().kind != Kind::Aggregate
            && self.profile.tracks[index].kind != Kind::Aggregate;
        self.track = index;
        if self.active().kind == Kind::Aggregate {
            self.chart = Chart::Flame;
        }
        self.overview
            .rebuild(&self.profile, &self.profile.tracks[index]);
        self.select_range(if shared_clock {
            self.selection.range.clone()
        } else {
            self.domain()
        });
    }

    fn select_range(&mut self, range: Range<u64>) {
        self.brush = None;
        self.history.clear();
        self.hits.clear();
        self.timeline.invalidate();
        let s = &mut self.selection;
        let rows = &s.rows;
        let (sort, reversed) = (rows.sort, rows.reversed);
        s.costs
            .rebuild(&self.profile, &self.profile.tracks[self.track], &range);
        s.graph.rebuild(&self.profile, &s.costs);
        *s = Selection::reset(
            range,
            std::mem::take(&mut s.costs),
            std::mem::take(&mut s.graph),
        );
        s.rows.order(sort, reversed, &self.profile, &s.costs);
        self.restore_tab();
    }

    fn restore_tab(&mut self) {
        let s = &mut self.selection;
        let track = &self.profile.tracks[self.track];
        let tab = if track.records.is_empty() {
            self.chart = Chart::Time;
            Tab::Events
        } else if self.preferred_tab == Tab::Events && track.kind == Kind::Aggregate {
            Tab::Functions
        } else {
            self.preferred_tab
        };
        s.rows.select(tab, &self.profile, &s.costs);
    }

    fn zoom_into(&mut self, focus: Focus) {
        let s = &mut self.selection;
        let bar = focus.bar;
        let bounds = bar.bounds(&s.costs);
        if bounds != s.axis.shown {
            if self.history.len() == 64 {
                self.history.remove(0);
            }
            self.history.push(Camera {
                axis: s.axis.clone(),
                depth: s.depth,
                focus: s.focus,
            });
            s.axis.show(bounds);
        }
        s.focus = Some(focus);
        s.depth = f32::from(
            self.profile
                .node(bar.stack)
                .unwrap()
                .depth
                .saturating_sub(2),
        );
    }

    fn over(&self, rect: Rect) -> bool {
        self.pointer.is_some_and(|p| rect.contains(p))
    }

    fn hit(&self, p: Point) -> Option<Action> {
        self.hits
            .iter()
            .rev()
            .find_map(|&(rect, action)| rect.contains(p).then_some(action))
            .or_else(|| self.time_hit(p))
    }
}

fn percent(part: u64, total: u64) -> f64 {
    100. * part as f64 / total.max(1) as f64
}

fn amount(buffer: &mut Label, unit: Unit, n: u64) -> &str {
    let f = n as f64;
    match unit {
        Unit::Time if n >= 1_000_000_000 => buffer.format(format_args!("{:.3} s", f / 1e9)),
        Unit::Time if n >= 1_000_000 => buffer.format(format_args!("{:.2} ms", f / 1e6)),
        Unit::Time if n >= 1_000 => buffer.format(format_args!("{:.1} us", f / 1e3)),
        Unit::Time => buffer.format(format_args!("{n} ns")),
        Unit::Bytes if n >= 1_048_576 => buffer.format(format_args!("{:.2} MiB", f / 1_048_576.)),
        Unit::Bytes if n >= 1_024 => buffer.format(format_args!("{:.1} KiB", f / 1024.)),
        Unit::Bytes => buffer.format(format_args!("{n} B")),
        Unit::Count | Unit::Samples => buffer.format(format_args!("{n}")),
    }
}

fn tint(text: &str) -> u32 {
    // Group functions in a Rust crate or JS module by their leading name.
    const COLORS: [u32; 12] = [
        0x8bbcf4, 0x93dfc3, 0xf5c285, 0xb9affb, 0xf69fa5, 0x86ced9, 0xf3b496, 0x9bd0fb, 0xcedb8b,
        0xe5abdf, 0x98c9b5, 0xc3bfef,
    ];
    if text.starts_with(['[', '(']) {
        return 0x8997ac;
    }
    // bound the trim and separator search as well as the hash.
    let group = text[..text.floor_char_boundary(24)]
        .trim_start_matches('<')
        .split([':', '.', ' ', '/'])
        .next()
        .unwrap_or_default();
    let key = group
        .bytes()
        .fold(0_usize, |acc, b| acc.wrapping_mul(31) + usize::from(b));
    COLORS[key % COLORS.len()]
}

fn ratio(x: f32, area: Rect) -> f64 {
    f64::from(((x - area.x) / area.w.max(1.)).clamp(0., 1.))
}
