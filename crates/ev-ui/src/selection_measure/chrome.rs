//! Export only after collection. Trace Event times are decimal microseconds.

use std::fmt;
use std::io::{self, Write};

use super::Report;

struct Micros(u128);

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
    /// Dropped and missing reports have no presentation timestamp.
    pub fn write_chrome_trace(&self, mut out: impl Write) -> io::Result<()> {
        out.write_all(
            br#"{"traceEvents":[
{"ph":"M","pid":1,"tid":1,"name":"process_name","args":{"name":"ev-ui"}},
{"ph":"M","pid":1,"tid":1,"name":"thread_name","args":{"name":"UI thread"}},
{"ph":"M","pid":1,"tid":2,"name":"thread_name","args":{"name":"Display"}}
"#,
        )?;
        let origin = self
            .draws
            .first()
            .map_or(0, |d| u128::from(d.time.now.as_nanos()));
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
            writeln!(
                out,
                r#",{{"ph":"i","s":"t","pid":1,"tid":1,"name":"{:?} dispatch","ts":{}}}"#,
                draw.time.kind,
                Micros(now - origin),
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
            if let Some(time) = draw.presented {
                let at = u128::from(time.as_nanos());
                if at >= now {
                    shown.push(at - origin);
                }
            }
        }
        shown.sort_unstable();
        shown.dedup();
        let mut previous = None;
        for at in shown {
            if let Some(start) = previous {
                span(&mut out, 2, "presentation interval", start, at)?;
            }
            writeln!(
                out,
                r#",{{"ph":"i","s":"t","pid":1,"tid":2,"name":"presented","ts":{}}}"#,
                Micros(at),
            )?;
            previous = Some(at);
        }
        out.write_all(b"]}\n")
    }
}
