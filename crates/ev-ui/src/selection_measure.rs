//! An opt-in trace of pointer input, painted selections, and reported
//! presentation times. One measurement owns the UI thread's trace: a
//! selection or draw trace for one window, or draws for two to four windows.
//! While either trace is active, each requested frame of the observed
//! window calls the presenter even for unchanged content. Tracing does
//! not request frames or override the presenter's visibility checks.

use std::cell::RefCell;
use std::collections::HashSet;

use ev_draw::render::{RenderStats, RenderTiming};
use ev_host::{FrameTime, Host, Pointer, Time, Waker, WindowId};

use crate::{Cause, Id, PhaseTimes, Presenter};

mod chrome;

/// Poll outstanding presentation times without requesting a frame.
pub const DRAIN_TIMER: u64 = u64::MAX - 1;
const PENDING: usize = 32;
const RECORDS: usize = 8192;

type Point = (u64, u32, u32);
pub(crate) type Extent = [Point; 2];

/// A pointer as received by the driver or applied by the selected surface.
#[derive(Clone, Copy, Debug)]
pub struct Input {
    pub pointer: Pointer,
    pub at: Option<Time>,
    pub changed: bool,
}

/// The update responsible for a painted selection.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Source {
    Pointer(Time),
    Edge(usize),
}

/// The effective update shown by a painted selection.
#[derive(Clone, Copy, Debug)]
pub struct Highlight {
    pub generation: usize,
    pub source: Source,
    pub applied: Option<Time>,
    pub painted: Option<Time>,
}

/// One completed render call and its presentation report, if it arrived.
#[derive(Clone, Copy, Debug)]
pub struct Draw {
    pub time: FrameTime,
    pub phases: PhaseTimes,
    pub begin: Time,
    pub end: Time,
    pub serial: Option<u64>,
    pub skipped: bool,
    /// The driver would have tried to reuse the previous submission.
    /// The presenter is not consulted for reuse while tracing.
    pub repeats: bool,
    pub render_timing: Option<RenderTiming>,
    pub highlight: Option<Highlight>,
    pub presented: Option<Time>,
    /// the display explicitly dropped this serial. missing feedback and
    /// skipped draws leave this false.
    pub dropped: bool,
    pub browser_placement_ns: Option<u64>,
    pub driver_ns: Option<u64>,
    /// when the frame's build began. the phases ran end to end from here.
    pub build_begin: Time,
    /// what asked for this frame.
    pub cause: Cause,
    /// what this frame asked for the following one, if anything.
    pub next: Option<Cause>,
    /// what the renderer reported for this call.
    pub render_stats: RenderStats,
    /// values the application attached with [`annotate`] during the frame.
    pub annotations: [Option<(&'static str, u64)>; 2],
}

/// Raw records from one measurement. Missing reports remain visible.
pub struct Report {
    pub received: Vec<Input>,
    pub applied: Vec<Input>,
    pub edge_changes: usize,
    pub draws: Vec<Draw>,
    pub evicted: usize,
    pub overflow: usize,
}

impl Report {
    /// Finds the earliest actual presentation for each reported generation.
    pub fn first_presentations(&self) -> Vec<&Draw> {
        let mut draws: Vec<_> = self
            .draws
            .iter()
            .filter(|draw| draw.highlight.is_some() && draw.presented.is_some())
            .collect();
        draws.sort_unstable_by_key(|draw| draw.presented);
        let mut seen = HashSet::new();
        draws.retain(|draw| seen.insert(draw.highlight.expect("filtered").generation));
        draws
    }
}

struct Probe {
    window: WindowId,
    surface: Option<Id>,
    report: Report,
    pending: [Option<usize>; PENDING],
    effective: Option<(Extent, Source, Option<Time>)>,
    last_painted: Option<(Extent, Highlight)>,
    generation: usize,
    frame: Option<Highlight>,
    build_begin: Time,
    annotations: [Option<(&'static str, u64)>; 2],
    draw_limit: usize,
}

impl Probe {
    fn new(window: WindowId, surface: Option<Id>, draw_limit: usize) -> Self {
        let inputs = surface.map_or(0, |_| RECORDS);
        Self {
            window,
            surface,
            report: Report {
                received: Vec::with_capacity(inputs),
                applied: Vec::with_capacity(inputs),
                edge_changes: 0,
                draws: Vec::with_capacity(draw_limit),
                evicted: 0,
                overflow: 0,
            },
            pending: [None; PENDING],
            effective: None,
            last_painted: None,
            generation: 0,
            frame: None,
            build_begin: Time::default(),
            annotations: [None; 2],
            draw_limit,
        }
    }

    fn begin(&mut self, now: Time) {
        self.frame = None;
        self.build_begin = now;
        self.annotations = [None; 2];
    }

    fn record(&mut self, mut draw: Draw) -> Option<usize> {
        draw.highlight = self.frame.take();
        draw.build_begin = self.build_begin;
        draw.annotations = self.annotations;
        let index = self.report.draws.len();
        if index == self.draw_limit {
            self.report.overflow += 1;
            return None;
        }
        if draw.serial.is_some() {
            if let Some(slot) = self.pending.iter_mut().find(|slot| slot.is_none()) {
                *slot = Some(index);
            } else if let Some(oldest) = self.pending.iter_mut().min() {
                *oldest = Some(index);
                self.report.evicted += 1;
            }
        }
        self.report.draws.push(draw);
        Some(index)
    }
}

/// The records for one explicitly selected window. Serial numbers and
/// pending receipts belong only to this window.
pub struct WindowReport {
    pub window: WindowId,
    pub report: Report,
    pub incomplete: bool,
}

/// Draws of two to four windows on a single UI thread, in one common
/// monotonic timebase. The order is retained separately from per-window
/// storage, so coincident timestamps never collapse independent frames.
pub struct MultiReport {
    windows: Vec<WindowReport>,
    order: Vec<(usize, usize)>,
    incomplete: bool,
    mixed_clock: bool,
}

impl MultiReport {
    /// The windows, in the requested order, including those with no draws.
    pub fn windows(&self) -> &[WindowReport] {
        &self.windows
    }

    /// Whether frame nesting or ambiguous global ordering was observed.
    pub fn incomplete(&self) -> bool {
        self.incomplete
    }
}

#[derive(Default)]
struct OpenFrame {
    drew: bool,
    row: Option<usize>,
}

struct WindowProbe {
    probe: Probe,
    active: bool,
    incomplete: bool,
    open: Option<OpenFrame>,
    last_serial: Option<u64>,
}

impl WindowProbe {
    fn invalid_serial(&mut self) {
        // A presenter serial reset cannot be joined to the earlier epoch.
        // Freeze only this window; any receipt still pending is unknown.
        self.active = false;
        self.incomplete = true;
        self.open = None;
        self.probe.pending.fill(None);
    }
}

struct MultiProbe {
    windows: Box<[WindowProbe]>,
    order: Vec<(usize, usize)>,
    incomplete: bool,
    mixed_clock: bool,
    last_dispatch: Option<Time>,
    clock: Waker,
}

impl MultiProbe {
    fn index(&self, window: WindowId) -> Option<usize> {
        if self.mixed_clock {
            return None;
        }
        self.windows
            .iter()
            .position(|w| w.active && w.probe.window == window)
    }

    fn clock_matches(&mut self, clock: impl FnOnce() -> Waker) -> bool {
        // IDs and serials are local to their host/presenter; equal numbers
        // or timestamps do not prove that two hosts share an epoch.
        if self.clock.same_source(&clock()) {
            true
        } else {
            self.mixed_clock = true;
            self.incomplete = true;
            false
        }
    }

    fn begin(
        &mut self,
        window: WindowId,
        now: impl FnOnce() -> Time,
        clock: impl FnOnce() -> Waker,
    ) {
        // An unobserved window can also enter while selected work is in flight.
        // Preserve the records, but do not present nested intervals as causal.
        if self.windows.iter().any(|w| w.open.is_some()) {
            self.incomplete = true;
        }
        let Some(at) = self.index(window) else { return };
        if !self.clock_matches(clock) {
            return;
        }
        let entry = &mut self.windows[at];
        if entry.open.is_some() {
            entry.incomplete = true;
        }
        entry.open = Some(OpenFrame::default());
        entry.probe.begin(now());
    }

    fn draw(&mut self, window: WindowId, draw: &Draw) {
        let Some(at) = self.index(window) else { return };
        if self.last_dispatch.is_some_and(|last| draw.time.now < last) {
            self.incomplete = true;
        }
        self.last_dispatch = Some(draw.time.now);
        let entry = &mut self.windows[at];
        if let Some(serial) = draw.serial {
            if entry.last_serial.is_some_and(|last| serial <= last) {
                entry.invalid_serial();
                return;
            }
            entry.last_serial = Some(serial);
        }
        let row = entry.probe.record(*draw);
        if let Some(index) = row {
            self.order.push((at, index));
        }
        if let Some(open) = &mut entry.open {
            entry.incomplete |= open.drew;
            open.drew = true;
            open.row = row;
        } else {
            entry.incomplete = true;
        }
    }

    fn finish(
        &mut self,
        window: WindowId,
        time: Time,
        render: u64,
        placement: u64,
        driver: u64,
        next: Option<Cause>,
    ) {
        let Some(at) = self.index(window) else { return };
        let entry = &mut self.windows[at];
        let Some(open) = entry.open.take() else {
            entry.incomplete = true;
            return;
        };
        if !open.drew {
            entry.incomplete = true;
        }
        if let Some(row) = open.row {
            let draw = &mut entry.probe.report.draws[row];
            if draw.time.now == time && draw.driver_ns.is_none() {
                finish_draw(draw, render, placement, driver, next);
            } else {
                entry.incomplete = true;
            }
        }
        // A draw that overflowed has no row. In particular, it must
        // never finish an earlier draw with the same dispatch timestamp.
    }

    fn freeze(&mut self, window: WindowId) -> bool {
        let Some(at) = self.index(window) else {
            return false;
        };
        let entry = &mut self.windows[at];
        entry.active = false;
        entry.incomplete |= entry.open.take().is_some();
        true
    }

    fn report(self) -> MultiReport {
        MultiReport {
            windows: self
                .windows
                .into_vec()
                .into_iter()
                .map(|entry| WindowReport {
                    window: entry.probe.window,
                    report: entry.probe.report,
                    incomplete: entry.incomplete || entry.open.is_some(),
                })
                .collect(),
            order: self.order,
            incomplete: self.incomplete,
            mixed_clock: self.mixed_clock,
        }
    }
}

// Keep the ordinary single probe inline. Multi-window storage is all
// reserved on start; disabled and single paths need no second TLS lookup.
#[allow(
    clippy::large_enum_variant,
    reason = "do not add an allocation to single-window capture"
)]
enum Active {
    Single(Probe),
    Multi(MultiProbe),
}

impl Active {
    fn probe(&self, window: WindowId) -> Option<&Probe> {
        match self {
            Self::Single(probe) => (probe.window == window).then_some(probe),
            Self::Multi(multi) => Some(&multi.windows[multi.index(window)?].probe),
        }
    }

    fn probe_mut(&mut self, window: WindowId) -> Option<&mut Probe> {
        match self {
            Self::Single(probe) => (probe.window == window).then_some(probe),
            Self::Multi(multi) => Some(&mut multi.windows[multi.index(window)?].probe),
        }
    }
}

thread_local! {
    static ACTIVE: RefCell<Option<Active>> = const { RefCell::new(None) };
}

/// Starts recording one surface of one window on the current UI thread.
pub fn start(window: WindowId, surface: Id) {
    start_probe(window, Some(surface), RECORDS);
}

/// Records up to 8,192 draws and their presentation reports for one window.
pub fn start_draws(window: WindowId) {
    start_draws_with_capacity(window, RECORDS);
}

/// Records up to `limit` draws, reserving the storage before the first frame.
///
/// Further draws increment [`Report::overflow`] without replacing earlier
/// samples. A zero limit counts all draws as overflow. At most 32 submissions
/// can await feedback at once. Check [`Report::evicted`] after [`stop`].
pub fn start_draws_with_capacity(window: WindowId, limit: usize) {
    start_probe(window, None, limit);
}

fn start_probe(window: WindowId, surface: Option<Id>, draw_limit: usize) {
    ACTIVE.with(|active| {
        let mut active = active.borrow_mut();
        assert!(active.is_none(), "one window can be measured at a time");
        *active = Some(Active::Single(Probe::new(window, surface, draw_limit)));
    });
}

/// Starts a draw-only trace of two to four distinct windows on the
/// current UI thread, with one shared host clock. Window IDs must be open
/// in `host`; its waker identity fences independent clock domains. Each window holds at
/// most `limit` draw records and 32 pending presentation receipts. All
/// storage is reserved before collection. A zero limit counts overflow.
/// Finish the capture before replacing a window's presenter; a detected
/// reset freezes that window as incomplete.
/// Panics on an active capture or an invalid window list.
pub fn start_draws_for_windows(host: &mut dyn Host, windows: &[WindowId], limit: usize) {
    assert!(
        (2..=4).contains(&windows.len()),
        "select two to four windows"
    );
    for (at, window) in windows.iter().enumerate() {
        assert!(!windows[..at].contains(window), "select each window once");
        assert!(
            host.window(*window).is_some(),
            "selected window must be open"
        );
    }
    ACTIVE.with(|active| {
        let mut active = active.borrow_mut();
        assert!(active.is_none(), "one measurement can be active at a time");
        let order_limit = limit.checked_mul(windows.len()).expect("draw capacity");
        *active = Some(Active::Multi(MultiProbe {
            windows: windows
                .iter()
                .map(|&window| WindowProbe {
                    probe: Probe::new(window, None, limit),
                    active: true,
                    incomplete: false,
                    open: None,
                    last_serial: None,
                })
                .collect(),
            order: Vec::with_capacity(order_limit),
            incomplete: false,
            mixed_clock: false,
            last_dispatch: None,
            clock: host.waker(),
        }));
    });
}

/// Freezes one window after its final drain, without stopping other
/// windows or losing the frozen window's records. Returns whether that
/// window was still collecting. A single-window capture is unaffected.
pub fn stop_window(window: WindowId) -> bool {
    ACTIVE.with(|active| match active.borrow_mut().as_mut() {
        Some(Active::Multi(multi)) => multi.freeze(window),
        _ => false,
    })
}

/// Takes the multi-window trace after the final drain, or on abandonment.
/// Does not stop a single-window capture.
pub fn stop_windows() -> Option<MultiReport> {
    ACTIVE.with(|active| {
        let mut active = active.borrow_mut();
        if !matches!(*active, Some(Active::Multi(_))) {
            return None;
        }
        match active.take() {
            Some(Active::Multi(multi)) => Some(multi.report()),
            _ => None,
        }
    })
}

/// Takes the single-window trace after the final drain, or when
/// abandoning a run. Does not stop a multi-window capture.
pub fn stop() -> Option<Report> {
    ACTIVE.with(|active| {
        let mut active = active.borrow_mut();
        if !matches!(*active, Some(Active::Single(_))) {
            return None;
        }
        match active.take() {
            Some(Active::Single(probe)) => Some(probe.report),
            _ => None,
        }
    })
}

fn with_probe(window: WindowId, f: impl FnOnce(&mut Probe)) {
    ACTIVE.with(|active| {
        if let Some(probe) = active
            .borrow_mut()
            .as_mut()
            .and_then(|a| a.probe_mut(window))
        {
            f(probe);
        }
    });
}

pub(crate) fn observing(window: WindowId, surface: Option<Id>) -> bool {
    ACTIVE.with(|active| {
        active
            .borrow()
            .as_ref()
            .and_then(|a| a.probe(window))
            .is_some_and(|probe| surface.is_none_or(|surface| probe.surface == Some(surface)))
    })
}

#[allow(clippy::unnecessary_wraps)] // only macOS provides the measurement clock
fn clock() -> Option<Time> {
    #[cfg(target_os = "macos")]
    return Some(ev_host::mac::measurement_now());
    #[cfg(not(target_os = "macos"))]
    None
}

fn push<T>(buffer: &mut Vec<T>, record: T, overflow: &mut usize) {
    if buffer.len() < RECORDS {
        buffer.push(record);
    } else {
        *overflow += 1;
    }
}

pub(crate) fn received(window: WindowId, pointer: Pointer, now: impl FnOnce() -> Time) {
    with_probe(window, |probe| {
        if probe.surface.is_none() {
            return;
        }
        let record = Input {
            pointer,
            at: Some(now()),
            changed: false,
        };
        push(
            &mut probe.report.received,
            record,
            &mut probe.report.overflow,
        );
    });
}

pub(crate) fn applied(
    window: WindowId,
    pointer: Pointer,
    before: Option<Extent>,
    after: Option<Extent>,
) {
    with_probe(window, |probe| {
        let record = Input {
            pointer,
            at: clock(),
            changed: before != after,
        };
        if record.changed {
            probe.effective =
                after.map(|extent| (extent, Source::Pointer(pointer.time), record.at));
        }
        push(
            &mut probe.report.applied,
            record,
            &mut probe.report.overflow,
        );
    });
}

pub(crate) fn edge(window: WindowId, before: Option<Extent>, after: Option<Extent>) {
    if before != after {
        with_probe(window, |probe| {
            probe.report.edge_changes += 1;
            let source = Source::Edge(probe.report.edge_changes);
            probe.effective = after.map(|extent| (extent, source, clock()));
        });
    }
}

pub(crate) fn frame_start(
    window: WindowId,
    now: impl FnOnce() -> Time,
    clock: impl FnOnce() -> Waker,
) {
    ACTIVE.with(|active| match active.borrow_mut().as_mut() {
        Some(Active::Single(probe)) if probe.window == window => probe.begin(now()),
        Some(Active::Multi(multi)) => multi.begin(window, now, clock),
        _ => {}
    });
}

/// Attaches a value to the draw of the frame being built, such as the
/// version of the data it shows. It does nothing unless this thread is
/// recording draws of `window`. A call outside a frame, such as from an
/// event handler, is cleared when the next frame starts. A frame keeps
/// its first two names; a repeated name replaces its value.
///
/// # Panics
///
/// Panics if `name` is not an ASCII identifier, whether or not anything
/// records, because a trace carries names as they are.
pub fn annotate(window: WindowId, name: &'static str, value: u64) {
    assert!(
        !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "an annotation name is an ascii identifier: {name:?}"
    );
    with_probe(window, |probe| {
        let slot = probe
            .annotations
            .iter_mut()
            .find(|s| s.is_none_or(|(n, _)| n == name));
        if let Some(slot) = slot {
            *slot = Some((name, value));
        }
    });
}

pub(crate) fn cleared(window: WindowId) {
    with_probe(window, |probe| {
        probe.last_painted = None;
        probe.effective = None;
    });
}

pub(crate) fn painted(window: WindowId, extent: Extent) {
    with_probe(window, |probe| {
        let highlight = if let Some((_, highlight)) = probe.last_painted.filter(|p| p.0 == extent) {
            highlight
        } else {
            let Some((_, source, applied)) = probe.effective.filter(|p| p.0 == extent) else {
                return;
            };
            probe.generation += 1;
            Highlight {
                generation: probe.generation,
                source,
                applied,
                painted: clock(),
            }
        };
        probe.last_painted = Some((extent, highlight));
        probe.frame = Some(highlight);
    });
}

#[cfg(test)]
#[path = "selection_measure_tests.rs"]
mod tests;

pub(crate) fn draw(window: WindowId, draw: &Draw) {
    ACTIVE.with(|active| match active.borrow_mut().as_mut() {
        Some(Active::Single(probe)) if probe.window == window => {
            probe.record(*draw);
        }
        Some(Active::Multi(multi)) => multi.draw(window, draw),
        _ => {}
    });
}

fn finish_draw(draw: &mut Draw, render: u64, placement: u64, driver: u64, next: Option<Cause>) {
    // the draw was recorded before the present call returned.
    draw.phases.render = render;
    draw.browser_placement_ns = Some(placement);
    draw.driver_ns = Some(driver);
    draw.next = next;
}

pub(crate) fn frame_finished(
    window: WindowId,
    time: Time,
    render: u64,
    placement: u64,
    driver: u64,
    next: Option<Cause>,
) {
    ACTIVE.with(|active| match active.borrow_mut().as_mut() {
        Some(Active::Single(probe)) if probe.window == window => {
            if let Some(draw) = probe
                .report
                .draws
                .last_mut()
                .filter(|draw| draw.time.now == time && draw.driver_ns.is_none())
            {
                finish_draw(draw, render, placement, driver, next);
            }
        }
        Some(Active::Multi(multi)) => multi.finish(window, time, render, placement, driver, next),
        _ => {}
    });
}

/// Polls outstanding receipts for only `window`, without a draw or
/// another window's presenter. Pass its owning host and presenter,
/// and call before freezing that window.
pub fn drain_window(host: &dyn Host, window: WindowId, presenter: &impl Presenter) {
    poll(window, presenter, || host.waker());
}

pub(crate) fn poll(window: WindowId, presenter: &impl Presenter, clock: impl FnOnce() -> Waker) {
    ACTIVE.with(|active| {
        let mut active = active.borrow_mut();
        let probe = match active.as_mut() {
            Some(Active::Single(probe)) if probe.window == window => probe,
            Some(Active::Multi(multi)) => {
                let Some(at) = multi.index(window) else {
                    return;
                };
                if !multi.clock_matches(clock) {
                    return;
                }
                let entry = &mut multi.windows[at];
                if entry
                    .last_serial
                    .is_some_and(|last| presenter.serial() < last)
                {
                    entry.invalid_serial();
                    return;
                }
                &mut entry.probe
            }
            _ => return,
        };
        for slot in &mut probe.pending {
            let Some(index) = *slot else { continue };
            let draw = &mut probe.report.draws[index];
            let serial = draw.serial.expect("only submissions await presentation");
            if let Some(at) = presenter.presented_at(serial) {
                draw.presented = Some(at);
                *slot = None;
            } else if presenter.was_dropped(serial) {
                draw.dropped = true;
                *slot = None;
            }
        }
    });
}
