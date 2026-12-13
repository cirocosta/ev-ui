//! Export only after collection. Trace Event times are decimal microseconds.

use std::fmt;
use std::io::{self, Write};

use super::Report;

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
// are interpolated into the trace.
fn span(
    out: &mut impl Write,
    track: u8,
    name: &'static str,
    start: u128,
    end: u128,
) -> io::Result<()> {
    if end > start {
        writeln!(
            out,
            r#",{{"ph":"X","pid":1,"tid":{track},"name":"{name}","ts":{},"dur":{}}}"#,
            Micros(start),
            Micros(end - start),
        )?;
    }
    Ok(())
}

impl Report {
    /// Write a Chrome Trace Event file for the profiler. Use a buffered
    /// writer for files. Times are relative to the first frame's dispatch.
    ///
    /// Track 1 shows dispatch markers and the wall time of each render
    /// call, including waits. Stages outside that call are omitted, as
    /// when a scripted host and a Metal renderer use different clocks.
    /// Track 2 shows confirmed presentations and the intervals between
    /// them, including idle time. These intervals do not measure GPU work.
    /// A long gap spans at least 1.5 of the slower adjacent refreshes.
    /// Dispatch arguments preserve submission identity and feedback.
    /// Target and presentation times are in nanoseconds from the same
    /// origin. Dropped and missing reports have no presentation timestamp.
    pub fn write_chrome_trace(&self, mut out: impl Write) -> io::Result<()> {
        out.write_all(
            br#"{"traceEvents":[
{"ph":"M","pid":1,"tid":1,"name":"process_name","args":{"name":"ev-ui"}},
{"ph":"M","pid":1,"tid":1,"name":"thread_name","args":{"name":"UI thread"}},
{"ph":"M","pid":1,"tid":2,"name":"thread_name","args":{"name":"Display"}}
"#,
        )?;
        let first = self.draws.first().map_or(0, |d| d.time.now.as_nanos());
        let origin = u128::from(first);
        let mut shown = Vec::new();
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
                    r#""presented_ns":{},"skipped":{},"dropped":{}}}}}"#,
                ),
                draw.time.kind,
                Micros(now - origin),
                i128::from(draw.time.target.as_nanos()) - i128::from(first),
                draw.time.interval,
                Optional(draw.serial.map(u128::from)),
                Optional(presented),
                draw.skipped,
                draw.dropped,
            )?;
            span(&mut out, 1, "render", begin - origin, end - origin)?;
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
                            span(&mut out, 1, name, a - origin, b - origin)?;
                        }
                    }
                }
            }
            if let Some(at) = presented {
                shown.push((at, draw.time.interval));
            }
        }
        // repeated timestamps count once. use the slower refresh when
        // feedback straddles a display change.
        shown.sort_unstable_by_key(|&(at, tick)| (at, std::cmp::Reverse(tick)));
        shown.dedup_by_key(|pair| pair.0);
        let mut previous = None;
        for (at, tick) in shown {
            if let Some((start, last_tick)) = previous {
                let interval = u128::from(tick.max(last_tick));
                let name = if interval > 0 && 2 * (at - start) >= 3 * interval {
                    "long presentation gap"
                } else {
                    "presentation interval"
                };
                span(&mut out, 2, name, start, at)?;
            }
            writeln!(
                out,
                r#",{{"ph":"i","s":"t","pid":1,"tid":2,"name":"presented","ts":{}}}"#,
                Micros(at),
            )?;
            previous = Some((at, tick));
        }
        out.write_all(b"]}\n")
    }
}
