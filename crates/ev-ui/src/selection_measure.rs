//! An opt-in trace of pointer input, painted selections, and reported
//! presentation times. One native measurement owns the UI thread's trace.
//! While either trace is active, each requested frame of the observed
//! window calls the presenter even for unchanged content. Tracing does
//! not request frames or override the presenter's visibility checks.

use std::cell::RefCell;
use std::collections::HashSet;

use ev_draw::render::{RenderStats, RenderTiming};
use ev_host::{FrameTime, Pointer, Time, WindowId};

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

thread_local! {
    static ACTIVE: RefCell<Option<Probe>> = const { RefCell::new(None) };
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
        let inputs = surface.map_or(0, |_| RECORDS);
        *active = Some(Probe {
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
        });
    });
}

/// Takes the trace after the final drain, or when abandoning a run.
pub fn stop() -> Option<Report> {
    ACTIVE.with(|active| active.borrow_mut().take().map(|probe| probe.report))
}

fn with_probe(window: WindowId, f: impl FnOnce(&mut Probe)) {
    ACTIVE.with(|active| {
        if let Some(probe) = active.borrow_mut().as_mut().filter(|p| p.window == window) {
            f(probe);
        }
    });
}

pub(crate) fn observing(window: WindowId, surface: Option<Id>) -> bool {
    ACTIVE.with(|active| {
        active.borrow().as_ref().is_some_and(|probe| {
            probe.window == window && surface.is_none_or(|surface| probe.surface == Some(surface))
        })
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

pub(crate) fn frame_start(window: WindowId, now: impl FnOnce() -> Time) {
    with_probe(window, |probe| {
        probe.frame = None;
        probe.build_begin = now();
        probe.annotations = [None; 2];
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

pub(crate) fn draw(window: WindowId, mut draw: Draw) {
    with_probe(window, |probe| {
        draw.highlight = probe.frame.take();
        draw.build_begin = probe.build_begin;
        draw.annotations = probe.annotations;
        let index = probe.report.draws.len();
        if index == probe.draw_limit {
            probe.report.overflow += 1;
            return;
        }
        if draw.serial.is_some() {
            if let Some(slot) = probe.pending.iter_mut().find(|slot| slot.is_none()) {
                *slot = Some(index);
            } else if let Some(oldest) = probe.pending.iter_mut().min() {
                *oldest = Some(index);
                probe.report.evicted += 1;
            }
        }
        probe.report.draws.push(draw);
    });
}

pub(crate) fn frame_finished(
    window: WindowId,
    time: Time,
    render: u64,
    placement: u64,
    driver: u64,
    next: Option<Cause>,
) {
    with_probe(window, |probe| {
        if let Some(draw) = probe
            .report
            .draws
            .last_mut()
            .filter(|draw| draw.time.now == time && draw.driver_ns.is_none())
        {
            // the draw was recorded before the present call returned.
            draw.phases.render = render;
            draw.browser_placement_ns = Some(placement);
            draw.driver_ns = Some(driver);
            draw.next = next;
        }
    });
}

pub(crate) fn poll(window: WindowId, presenter: &impl Presenter) {
    with_probe(window, |probe| {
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
