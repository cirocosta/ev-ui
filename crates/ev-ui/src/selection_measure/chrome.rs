//! Export only after collection. Trace Event times are decimal microseconds.

use std::fmt;
use std::io::{self, Write};

use super::{Draw, Report};
use crate::Cause;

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
struct Counters<'a>(&'a Draw);

impl fmt::Display for Counters<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = &self.0.render_stats;
        write!(
            f,
            concat!(
                r#","args":{{"draw_calls":{},"instances":{},"index_bytes":{},"#,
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
fn write_phases(out: &mut impl Write, draw: &Draw, origin: u128) -> io::Result<()> {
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
    span(out, 1, "frame", build_begin - origin, end - origin, "")?;
    let mut at = build_begin - origin;
    for (name, ns) in phases {
        span(out, 1, name, at, at + u128::from(ns), "")?;
        at += u128::from(ns);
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
            span(out, 2, name, last.at, at, "")?;
            if let Some(budget) = budget {
                write_age(out, budget, previous, current)?;
            }
        }
        writeln!(
            out,
            r#",{{"ph":"i","s":"t","pid":1,"tid":2,"name":"presented","ts":{}}}"#,
            Micros(at),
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
            write_phases(&mut out, draw, origin)?;
            span(
                &mut out,
                1,
                "render",
                begin - origin,
                end - origin,
                Counters(draw),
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
                            span(&mut out, 1, name, a - origin, b - origin, "")?;
                        }
                    }
                }
            }
            if let Some(at) = presented {
                shown.push(Shown { at, order, draw });
            }
            // a confirmed drop or skip cannot interrupt a visible frame.
            // a missing receipt can, so reserve its place.
            if presented.is_some() || !(draw.dropped || draw.skipped) {
                order += 1;
            }
        }
        write_display(&mut out, &mut shown, budget)?;
        out.write_all(b"]}\n")
    }
}
