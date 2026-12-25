//! Export only after collection. Trace Event times are decimal microseconds.

use std::fmt;
use std::io::{self, Write};

use super::{Draw, MultiReport, Report};
use crate::Cause;
use ev_host::WindowId;

struct Micros(u128);

struct Optional(Option<u128>);

impl fmt::Display for Optional {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(n) => n.fmt(f),
            None => f.write_str("null"),
        }
    }
}

impl fmt::Display for Micros {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{:03}", self.0 / 1_000, self.0 % 1_000)
    }
}

// names are fixed labels. no input events, application text or filenames
// are interpolated into the trace: a cause is its kind without the call
// site, and annotation names are identifiers.
fn span(
    out: &mut impl Write,
    track: u8,
    name: &'static str,
    start: u128,
    end: u128,
    args: impl fmt::Display,
) -> io::Result<()> {
    if end > start {
        writeln!(
            out,
            r#",{{"ph":"X","pid":1,"tid":{track},"name":"{name}","ts":{},"dur":{}{args}}}"#,
            Micros(start),
            Micros(end - start),
        )?;
    }
    Ok(())
}

// what the render call did, as arguments of its span.
struct Counters<'a>(&'a Draw, Option<WindowId>);

impl fmt::Display for Counters<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = &self.0.render_stats;
        f.write_str(r#","args":{"#)?;
        if let Some(window) = self.1 {
            write!(f, r#""window_id":{},"#, window.0)?;
        }
        write!(
            f,
            concat!(
                r#""draw_calls":{},"instances":{},"index_bytes":{},"#,
                r#""index_list_reused":{},"slot_bytes":{},"atlas_bytes":{}}}"#,
            ),
            s.draw_calls,
            s.instances,
            s.index_bytes,
            s.index_list_reused,
            s.slot_bytes,
            s.atlas_bytes,
        )
    }
}

struct WindowArgs(Option<WindowId>);

impl fmt::Display for WindowArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(window) = self.0 {
            write!(f, r#","args":{{"window_id":{}}}"#, window.0)?;
        }
        Ok(())
    }
}

struct Kind(Option<Cause>);

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(cause) => write!(f, r#""{}""#, cause.kind),
            None => f.write_str("null"),
        }
    }
}

struct Annotations<'a>(&'a Draw);

impl fmt::Display for Annotations<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut comma = "";
        for (name, value) in self.0.annotations.iter().flatten() {
            write!(f, r#"{comma}"{name}":{value}"#)?;
            comma = ",";
        }
        Ok(())
    }
}

// the phases ran end to end from the build's begin, after the dispatch
// and before the render call. a draw whose phases do not fit there, as
// when the clock stood still or recording began mid-frame, keeps only
// its render.
fn write_phases(
    out: &mut impl Write,
    draw: &Draw,
    origin: u128,
    window: Option<WindowId>,
) -> io::Result<()> {
    let now = u128::from(draw.time.now.as_nanos());
    let build_begin = u128::from(draw.build_begin.as_nanos());
    let begin = u128::from(draw.begin.as_nanos());
    let p = draw.phases;
    let phases = [
        ("build", p.build),
        ("layout", p.layout),
        ("hash", p.hash),
        ("paint", p.paint),
    ];
    let built = build_begin + phases.iter().map(|(_, ns)| u128::from(*ns)).sum::<u128>();
    if build_begin < now || built > begin {
        return Ok(());
    }
    let end = u128::from(draw.end.as_nanos());
    span(
        out,
        1,
        "frame",
        build_begin - origin,
        end - origin,
        WindowArgs(window),
    )?;
    let mut at = build_begin - origin;
    for (name, ns) in phases {
        span(out, 1, name, at, at + u128::from(ns), WindowArgs(window))?;
        at += u128::from(ns);
    }
    Ok(())
}

// The host-clock render interval and the timed renderer stages that fit
// inside it. A renderer on another clock can only omit its stage spans.
fn write_render(
    out: &mut impl Write,
    draw: &Draw,
    origin: u128,
    window: Option<WindowId>,
) -> io::Result<()> {
    let begin = u128::from(draw.begin.as_nanos());
    let end = u128::from(draw.end.as_nanos());
    span(
        out,
        1,
        "render",
        begin - origin,
        end - origin,
        Counters(draw, window),
    )?;
    if let Some(timing) = draw.render_timing {
        for (name, stage) in [
            ("atlas upload", timing.atlas),
            ("nextDrawable", timing.drawable),
            ("command buffer", timing.command_buffer),
            ("encode", timing.encode),
            ("commit", timing.commit),
            ("waitUntilScheduled", timing.resize_wait),
        ] {
            if let Some(stage) = stage {
                let (a, b) = (stage.begin.as_nanos(), stage.end.as_nanos());
                if begin <= a && a < b && b <= end {
                    span(out, 1, name, a - origin, b - origin, WindowArgs(window))?;
                }
            }
        }
    }
    Ok(())
}

struct Shown<'a> {
    at: u128,
    order: usize,
    draw: &'a Draw,
}

fn write_age(
    out: &mut impl Write,
    budget: u32,
    previous: &[Shown<'_>],
    current: &[Shown<'_>],
) -> io::Result<()> {
    // require an unambiguous pair in both display and submission order.
    let ([a], [b]) = (previous, current) else {
        return Ok(());
    };
    let (Some(serial), Some(next)) = (a.draw.serial, b.draw.serial) else {
        return Ok(());
    };
    let interval = a.draw.time.interval;
    if interval == 0 || b.order != a.order + 1 || next <= serial {
        return Ok(());
    }
    let age = (a.draw.presented.expect("confirmed display") - a.draw.time.now).as_nanos();
    let name = if age * 1_000 >= u128::from(budget) * u128::from(interval) {
        "Over budget"
    } else {
        "Within budget"
    };
    writeln!(
        out,
        concat!(
            r#",{{"ph":"X","pid":1,"tid":3,"name":"{}","ts":{},"dur":{},"#,
            r#""args":{{"serial":{},"age_ns":{},"interval_ns":{}}}}}"#,
        ),
        name,
        Micros(a.at),
        Micros(b.at - a.at),
        serial,
        age,
        interval,
    )
}

fn write_display(
    out: &mut impl Write,
    shown: &mut [Shown<'_>],
    budget: Option<u32>,
    track: u8,
    window: Option<WindowId>,
) -> io::Result<()> {
    // repeated timestamps count once. use the slower refresh when
    // feedback straddles a display change.
    shown.sort_unstable_by_key(|s| (s.at, std::cmp::Reverse(s.draw.time.interval)));
    let mut previous: &[Shown<'_>] = &[];
    for current in shown.chunk_by(|a, b| a.at == b.at) {
        let at = current[0].at;
        if let Some(last) = previous.first() {
            let interval = u128::from(current[0].draw.time.interval.max(last.draw.time.interval));
            let name = if interval > 0 && 2 * (at - last.at) >= 3 * interval {
                "long presentation gap"
            } else {
                "presentation interval"
            };
            span(out, track, name, last.at, at, WindowArgs(window))?;
            if let Some(budget) = budget {
                write_age(out, budget, previous, current)?;
            }
        }
        writeln!(
            out,
            r#",{{"ph":"i","s":"t","pid":1,"tid":{track},"name":"presented","ts":{}{}}}"#,
            Micros(at),
            WindowArgs(window),
        )?;
        previous = current;
    }
    Ok(())
}

impl Report {
    /// Write a Chrome Trace Event file for the profiler. Use a buffered
    /// writer for files. Times are relative to the first frame's dispatch.
    ///
    /// Track 1 shows dispatch markers and, for each draw, a `frame` span
    /// holding its build, layout, hash and paint phases and the wall time
    /// of its render call, including waits. The render span carries the
    /// renderer's counters. Phases that do not fit between the frame's
    /// dispatch and the render call's begin are omitted, as under a host
    /// whose clock stands still or for a recording that began mid-frame.
    /// Stages outside the render call are omitted, as when a scripted
    /// host and a Metal renderer use different clocks.
    /// Track 2 shows confirmed presentations and the intervals between
    /// them, including idle time. These intervals do not measure GPU work.
    /// A long gap spans at least 1.5 of the slower adjacent refreshes.
    /// Dispatch arguments preserve submission identity and feedback, the
    /// kinds of this frame's cause and of its request for the next one,
    /// the input routed since the frame before, and the annotations.
    /// Target and presentation times are in nanoseconds from the same
    /// origin. Dropped and missing reports have no presentation timestamp.
    pub fn write_chrome_trace(&self, out: impl Write) -> io::Result<()> {
        self.write_trace(out, None)
    }

    /// Adds a third track for dispatch-to-display age. The budget is in
    /// thousandths of one refresh, so `2_100` requires age below 2.1 refreshes.
    /// A slice lasts until the next display. Its color labels the age at
    /// the start of the slice, using that frame's refresh interval.
    /// Ambiguous or incomplete pairs leave a gap.
    pub fn write_chrome_trace_with_budget(&self, out: impl Write, budget: u32) -> io::Result<()> {
        self.write_trace(out, Some(budget))
    }

    fn write_trace(&self, mut out: impl Write, budget: Option<u32>) -> io::Result<()> {
        out.write_all(
            br#"{"traceEvents":[
{"ph":"M","pid":1,"tid":1,"name":"process_name","args":{"name":"ev-ui"}},
{"ph":"M","pid":1,"tid":1,"name":"thread_name","args":{"name":"UI thread"}},
{"ph":"M","pid":1,"tid":2,"name":"thread_name","args":{"name":"Display"}}
"#,
        )?;
        if let Some(limit) = budget {
            writeln!(
                out,
                concat!(
                    r#",{{"ph":"M","pid":1,"tid":3,"name":"thread_name","#,
                    r#""args":{{"name":"Age at display (<{}.{:03} refreshes)"}}}}"#,
                ),
                limit / 1_000,
                limit % 1_000,
            )?;
        }
        let first = self.draws.first().map_or(0, |d| d.time.now.as_nanos());
        let origin = u128::from(first);
        let mut shown = Vec::new();
        let mut order = 0;
        for draw in &self.draws {
            let now = u128::from(draw.time.now.as_nanos());
            let begin = u128::from(draw.begin.as_nanos());
            let end = u128::from(draw.end.as_nanos());
            if now < origin || begin < now || end < begin {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "inconsistent draw clock",
                ));
            }
            let presented = draw
                .presented
                .filter(|&time| time >= draw.time.now)
                .map(|time| u128::from(time.as_nanos()) - origin);
            writeln!(
                out,
                concat!(
                    r#",{{"ph":"i","s":"t","pid":1,"tid":1,"name":"{:?} dispatch","ts":{},"#,
                    r#""args":{{"target_ns":{},"interval_ns":{},"serial":{},"#,
                    r#""presented_ns":{},"skipped":{},"dropped":{},"repeats":{},"#,
                    r#""cause":"{}","next":{},"input_ns":{},"annotations":{{{}}}}}}}"#,
                ),
                draw.time.kind,
                Micros(now - origin),
                i128::from(draw.time.target.as_nanos()) - i128::from(first),
                draw.time.interval,
                Optional(draw.serial.map(u128::from)),
                Optional(presented),
                draw.skipped,
                draw.dropped,
                draw.repeats,
                draw.cause.kind,
                Kind(draw.next),
                draw.phases.input,
                Annotations(draw),
            )?;
            write_phases(&mut out, draw, origin, None)?;
            write_render(&mut out, draw, origin, None)?;
            if let Some(at) = presented {
                shown.push(Shown { at, order, draw });
            }
            // a confirmed drop or skip cannot interrupt a visible frame.
            // a missing receipt can, so reserve its place.
            if presented.is_some() || !(draw.dropped || draw.skipped) {
                order += 1;
            }
        }
        write_display(&mut out, &mut shown, budget, 2, None)?;
        out.write_all(b"]}\n")
    }
}

// An observed work hull, not a CPU cost or a proof of causal delay.
// The phases must fit the host's clock, and a finish must have arrived.
// A scripted clock that stands still provides no work interval.
fn work_hull(draw: &Draw, origin: u128) -> Option<(u128, u128)> {
    draw.driver_ns?;
    let now = u128::from(draw.time.now.as_nanos());
    let build = u128::from(draw.build_begin.as_nanos());
    let begin = u128::from(draw.begin.as_nanos());
    let end = u128::from(draw.end.as_nanos());
    let p = draw.phases;
    let phases_end = build
        + [p.build, p.layout, p.hash, p.paint]
            .into_iter()
            .map(u128::from)
            .sum::<u128>();
    (build >= now && phases_end <= begin && end > build).then(|| (build - origin, end - origin))
}

fn validate_multi_draw(draw: &Draw) -> io::Result<()> {
    if draw.begin < draw.time.now
        || draw.end < draw.begin
        || draw.presented.is_some_and(|at| at < draw.time.now)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "inconsistent draw clock",
        ));
    }
    if draw.serial == Some(0)
        || (draw.skipped && draw.serial.is_some())
        || (draw.dropped && (draw.serial.is_none() || draw.skipped || draw.presented.is_some()))
        || (draw.presented.is_some() && (draw.serial.is_none() || draw.skipped))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "contradictory presentation report",
        ));
    }
    Ok(())
}

fn relative_presented(draw: &Draw, origin: u128) -> Option<u128> {
    draw.presented
        .filter(|&time| time >= draw.time.now)
        .map(|time| u128::from(time.as_nanos()) - origin)
}

fn multi_dispatch(
    out: &mut impl Write,
    window: WindowId,
    draw: &Draw,
    sequence: usize,
    origin: u128,
    hull: Option<(u128, u128)>,
) -> io::Result<()> {
    // Reserved marker, intentionally NOT named "* dispatch": older
    // profiler versions must not combine receipts from different windows.
    writeln!(
        out,
        concat!(
            r#",{{"ph":"i","s":"t","pid":1,"tid":1,"name":"ev_ui.multi_frame","ts":{},"#,
            r#""args":{{"window_id":{},"frame_seq":{},"kind":"{:?}","target_ns":{},"#,
            r#""interval_ns":{},"serial":{},"presented_ns":{},"skipped":{},"dropped":{},"repeats":{},"#,
            r#""cause":{},"next":{},"input_ns":{},"annotations":{{{}}},"#,
            r#""build_begin_ns":{},"render_end_ns":{}}}}}"#,
        ),
        Micros(u128::from(draw.time.now.as_nanos()) - origin),
        window.0,
        sequence,
        draw.time.kind,
        i128::from(draw.time.target.as_nanos()) - i128::try_from(origin).expect("u64 origin"),
        draw.time.interval,
        Optional(draw.serial.map(u128::from)),
        Optional(relative_presented(draw, origin)),
        draw.skipped,
        draw.dropped,
        draw.repeats,
        Kind(Some(draw.cause).filter(|cause| !cause.kind.is_empty())),
        Kind(draw.next.filter(|cause| !cause.kind.is_empty())),
        draw.phases.input,
        Annotations(draw),
        Optional(hull.map(|pair| pair.0)),
        Optional(hull.map(|pair| pair.1)),
    )
}

fn display_track(index: usize) -> u8 {
    u8::try_from(index + 2).expect("at most four windows")
}

impl MultiReport {
    fn write_metadata(&self, out: &mut impl Write, origin: u128) -> io::Result<()> {
        out.write_all(
            br#"{"traceEvents":[
{"ph":"M","pid":1,"tid":1,"name":"process_name","args":{"name":"ev-ui"}},
{"ph":"M","pid":1,"tid":1,"name":"thread_name","args":{"name":"UI thread"}}
"#,
        )?;
        write!(
            out,
            concat!(
                r#",{{"ph":"M","pid":1,"tid":1,"name":"ev_ui.multi_window","args":{{"#,
                r#""version":1,"clock":"shared_monotonic","origin_ns":{},"incomplete":{},"windows":["#,
            ),
            origin, self.incomplete,
        )?;
        for (index, window) in self.windows.iter().enumerate() {
            let comma = if index == 0 { "" } else { "," };
            write!(
                out,
                r#"{comma}{{"window_id":{},"draws":{},"overflow":{},"evicted":{},"incomplete":{}}}"#,
                window.window.0,
                window.report.draws.len(),
                window.report.overflow,
                window.report.evicted,
                window.incomplete,
            )?;
        }
        writeln!(out, "]}}}}")?;
        // A timed anchor also makes a zero-draw capture readable as a
        // Chrome trace without giving a legacy reader a dispatch table.
        out.write_all(
            br#"
,{"ph":"i","s":"t","pid":1,"tid":1,"name":"ev_ui.multi_capture","ts":0}
"#,
        )?;
        for (index, window) in self.windows.iter().enumerate() {
            writeln!(
                out,
                r#",{{"ph":"M","pid":1,"tid":{},"name":"thread_name","args":{{"name":"Display window {}"}}}}"#,
                display_track(index),
                window.window.0,
            )?;
        }
        Ok(())
    }

    /// Writes one shared UI timeline and a separate display track for
    /// each requested window. All dispatch, target and presentation times
    /// are relative to the earliest captured dispatch on the common host
    /// clock. Serial values are meaningful only within their window.
    ///
    /// Work hulls are paired nullable timing arguments, not CPU samples:
    /// incomplete, nested, or clockless observations cannot prove that
    /// another window was the cause of a late dispatch. The metadata
    /// preserves selected windows and any evictions, overflow or missing
    /// completion so a reader can report unknown instead of inventing data.
    /// A clock-domain mismatch makes the export invalid.
    pub fn write_chrome_trace(&self, mut out: impl Write) -> io::Result<()> {
        if self.mixed_clock {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "mixed host clocks",
            ));
        }
        let records = || {
            self.order
                .iter()
                .map(|&(window, row)| (window, &self.windows[window].report.draws[row]))
        };
        let origin = records()
            .map(|(_, draw)| u128::from(draw.time.now.as_nanos()))
            .min()
            .unwrap_or_default();
        for (_, draw) in records() {
            validate_multi_draw(draw)?;
        }
        self.write_metadata(&mut out, origin)?;
        let mut shown: Vec<Vec<Shown<'_>>> = self.windows.iter().map(|_| Vec::new()).collect();
        let mut order = [0; 4];
        for (sequence, (window, draw)) in records().enumerate() {
            let id = self.windows[window].window;
            let hull = work_hull(draw, origin);
            multi_dispatch(&mut out, id, draw, sequence + 1, origin, hull)?;
            if hull.is_some() {
                write_phases(&mut out, draw, origin, Some(id))?;
            }
            write_render(&mut out, draw, origin, Some(id))?;
            let presented = relative_presented(draw, origin);
            if let Some(at) = presented {
                shown[window].push(Shown {
                    at,
                    order: order[window],
                    draw,
                });
            }
            if presented.is_some() || !(draw.dropped || draw.skipped) {
                order[window] += 1;
            }
        }
        for (index, shown) in shown.iter_mut().enumerate() {
            write_display(
                &mut out,
                shown,
                None,
                display_track(index),
                Some(self.windows[index].window),
            )?;
        }
        out.write_all(b"]}\n")
    }
}
