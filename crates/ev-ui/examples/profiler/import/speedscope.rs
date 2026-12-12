//! speedscope shares one frame table across weighted stacks and event streams.
//! only timed events carry coordinates on a clock.

#[cfg(test)]
mod tests;

use super::json::{Number, decode, each};
use crate::profile::{
    Builder, Kind, MAX_RECORDS, MAX_SYMBOLS, Profile, StackId, SymbolId, TrackId, Unit,
};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::{borrow::Cow, fmt::Write};

#[derive(Deserialize)]
struct Shared<'a> {
    #[serde(borrow)]
    frames: &'a RawValue,
}

#[derive(Deserialize)]
struct Frame<'a> {
    #[serde(borrow)]
    name: Cow<'a, str>,
    file: Option<String>,
    line: Option<i64>,
    col: Option<i64>,
}

impl Frame<'_> {
    fn symbol(self, builder: &mut Builder) -> Result<SymbolId, String> {
        let name = if self.name.trim().is_empty() {
            "(anonymous)"
        } else {
            &self.name
        };
        let mut detail = self.file.unwrap_or_default();
        if detail.len() > 64 * 1024 {
            return Err("speedscope source path exceeds 64 KiB".into());
        }
        if let Some(line) = self.line {
            detail.push_str(if detail.is_empty() { "line " } else { ":" });
            write!(detail, "{line}").unwrap();
        }
        if let Some(col) = self.col {
            detail.push_str(if self.line.is_some() {
                ":"
            } else if detail.is_empty() {
                "column "
            } else {
                " column "
            });
            write!(detail, "{col}").unwrap();
        }
        builder.symbol(name, &detail)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Header<'a> {
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
    #[serde(borrow)]
    name: Cow<'a, str>,
    #[serde(borrow)]
    unit: Cow<'a, str>,
    #[serde(borrow)]
    start_value: &'a RawValue,
    #[serde(borrow)]
    end_value: &'a RawValue,
    #[serde(borrow)]
    events: Option<&'a RawValue>,
    #[serde(borrow)]
    samples: Option<&'a RawValue>,
    #[serde(borrow)]
    weights: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Event<'a> {
    #[serde(rename = "type")]
    kind: char,
    frame: usize,
    #[serde(borrow)]
    at: &'a RawValue,
}

const OVERFLOW: &str = "speedscope clock range or weight overflow";
// keep sub-nanosecond digits across the entire sum, even for millions of
// fractional sample periods. a u64 nanosecond value still fits in i128.
const FRACTION: u32 = 18;

#[derive(Clone, Copy)]
struct Scale {
    unit: Unit,
    decimals: u32,
}

impl Scale {
    fn new(unit: &str) -> Result<Self, String> {
        let (unit, decimals) = match unit {
            "seconds" => (Unit::Time, 9),
            "milliseconds" => (Unit::Time, 6),
            "microseconds" => (Unit::Time, 3),
            "nanoseconds" => (Unit::Time, 0),
            "bytes" => (Unit::Bytes, 0),
            "none" => (Unit::Count, 0),
            _ => return Err("expected a speedscope time unit, bytes or none".into()),
        };
        Ok(Self { unit, decimals })
    }

    fn value(self, raw: &RawValue) -> Result<i128, String> {
        let text = raw.get();
        let magnitude = text.strip_prefix('-').unwrap_or(text);
        let value = if self.unit == Unit::Time {
            let ticks = Number::Fixed(self.decimals + FRACTION)
                .parse(magnitude)
                .ok_or("invalid or overflowing speedscope time")?;
            if ticks == 0 && Number::Integer.parse(magnitude) != Some(0) {
                return Err("speedscope time is too small to represent".into());
            }
            ticks
        } else {
            Number::Integer
                .parse(magnitude)
                .ok_or("speedscope bytes and counts must be whole numbers")?
        };
        let value = i128::try_from(value).map_err(|_| OVERFLOW)?;
        Ok(if text.starts_with('-') { -value } else { value })
    }

    fn round(self, value: u128) -> Result<u64, String> {
        const TICKS: u128 = 10_u128.pow(FRACTION);
        let value = if self.unit == Unit::Time {
            value.checked_add(TICKS / 2).ok_or(OVERFLOW)? / TICKS
        } else {
            value
        };
        u64::try_from(value).map_err(|_| OVERFLOW.into())
    }
}

struct Reader {
    builder: Builder,
    frames: Vec<SymbolId>,
    remaining: usize,
    rounded_away: usize,
}

impl Reader {
    fn row(&mut self) -> Result<(), String> {
        self.remaining = self
            .remaining
            .checked_sub(1)
            .ok_or("too many speedscope samples or events")?;
        Ok(())
    }

    fn frame(&self, index: usize) -> Result<SymbolId, String> {
        self.frames
            .get(index)
            .copied()
            .ok_or_else(|| "speedscope frame index outside shared.frames".into())
    }

    // retain only one interned path ID per sample until weights arrive.
    fn paths(&mut self, samples: &RawValue) -> Result<Vec<StackId>, String> {
        let mut paths = Vec::new();
        // reuse the last stack or a common prefix. one edge per depth is
        // enough. matching both caller and frame catches changed ancestors.
        let mut prefix = Vec::new();
        let mut previous = None;
        each(
            samples.get().as_bytes(),
            "speedscope samples",
            |sample: &RawValue| {
                self.row()?;
                if let Some((text, path)) = previous
                    && text == sample.get()
                {
                    paths.push(path);
                    return Ok(());
                }
                let mut stack = StackId::ROOT;
                let mut depth = 0;
                each(
                    sample.get().as_bytes(),
                    "speedscope frame indices",
                    |index| {
                        if let Some((frame, caller, cached)) = prefix.get_mut(depth) {
                            if *frame != index || *caller != stack {
                                *cached = self.builder.push(stack, self.frame(index)?)?;
                                *frame = index;
                                *caller = stack;
                            }
                            stack = *cached;
                        } else {
                            let path = self.builder.push(stack, self.frame(index)?)?;
                            prefix.push((index, stack, path));
                            stack = path;
                        }
                        depth += 1;
                        Ok(())
                    },
                )?;
                previous = Some((sample.get(), stack));
                paths.push(stack);
                Ok(())
            },
        )?;
        Ok(paths)
    }

    fn sampled(
        &mut self,
        track: TrackId,
        scale: Scale,
        samples: &RawValue,
        weights: &RawValue,
    ) -> Result<(), String> {
        const MISMATCH: &str = "speedscope samples and weights must have equal lengths";
        let mut paths = self.paths(samples)?.into_iter();
        let mut total = 0_u128;
        let mut emitted = 0;
        each(weights.get().as_bytes(), "speedscope weights", |weight| {
            let mut stack = paths.next().ok_or(MISMATCH)?;
            let weight = u128::try_from(scale.value(weight)?)
                .map_err(|_| "negative speedscope sample weight")?;
            total = total.checked_add(weight).ok_or(OVERFLOW)?;
            // round cumulative boundaries, never each duration independently.
            let next = scale.round(total)?;
            if next > emitted {
                if stack == StackId::ROOT {
                    let missing = self
                        .builder
                        .symbol("[no stack]", "empty speedscope sample")?;
                    stack = self.builder.push(stack, missing)?;
                }
                self.builder.add(track, next - emitted, stack)?;
                emitted = next;
            } else if weight != 0 {
                self.rounded_away += 1;
            }
            Ok(())
        })?;
        if paths.next().is_some() {
            return Err(MISMATCH.into());
        }
        Ok(())
    }
}

struct Events<'a> {
    track: TrackId,
    scale: Scale,
    start: i128,
    end: i128,
    entries: &'a RawValue,
}

struct Open {
    frame: usize,
    stack: StackId,
    at: u64,
}

impl Events<'_> {
    fn emit(self, reader: &mut Reader, origin: i128) -> Result<(), String> {
        let timed = self.scale.unit == Unit::Time;
        let origin = if timed { origin } else { self.start };
        let mut open: Vec<Open> = Vec::new();
        let mut previous = self.start;
        let mut cursor = 0;
        each(
            self.entries.get().as_bytes(),
            "speedscope events",
            |event: Event| {
                reader.row()?;
                let symbol = reader.frame(event.frame)?;
                let value = self.scale.value(event.at)?;
                if value < previous || value > self.end {
                    return Err(
                        "speedscope events must be ordered between startValue and endValue".into(),
                    );
                }
                previous = value;
                let at = self.scale.round(value.abs_diff(origin))?;
                // bill only the innermost open call. leave gaps unoccupied.
                if let Some(top) = open.last()
                    && cursor < at
                {
                    if timed {
                        reader.builder.span(self.track, cursor..at, top.stack)?;
                    } else {
                        reader.builder.add(self.track, at - cursor, top.stack)?;
                    }
                }
                cursor = at;
                match event.kind {
                    'O' => {
                        let parent = open.last().map_or(StackId::ROOT, |top| top.stack);
                        let stack = reader.builder.push(parent, symbol)?;
                        open.push(Open {
                            frame: event.frame,
                            stack,
                            at,
                        });
                    }
                    'C' => {
                        let call = open
                            .pop()
                            .filter(|top| top.frame == event.frame)
                            .ok_or("speedscope close must match the last open frame")?;
                        if timed && call.at == at {
                            reader.builder.mark(self.track, at, symbol)?;
                        }
                    }
                    _ => return Err("speedscope event type must be O or C".into()),
                }
                Ok(())
            },
        )?;
        if !open.is_empty() {
            return Err("speedscope profile ends with open frames".into());
        }
        Ok(())
    }
}

pub(super) fn parse(shared: &RawValue, profiles: &RawValue) -> Result<Profile, String> {
    let shared: Shared = decode(shared.get().as_bytes(), "speedscope shared.frames")?;
    let mut reader = Reader {
        builder: Builder::new("speedscope"),
        frames: Vec::new(),
        remaining: MAX_RECORDS,
        rounded_away: 0,
    };
    each(
        shared.frames.get().as_bytes(),
        "speedscope frames",
        |frame: Frame| {
            if reader.frames.len() >= MAX_SYMBOLS {
                return Err("too many speedscope frames".into());
            }
            reader.frames.push(frame.symbol(&mut reader.builder)?);
            Ok(())
        },
    )?;

    // keep event arrays borrowed until we have a common origin for signed
    // timestamps. creating the tracks now preserves file order and caps headers.
    let mut events = Vec::new();
    each(
        profiles.get().as_bytes(),
        "speedscope profiles",
        |data: Header| {
            let scale = Scale::new(&data.unit)?;
            let start = scale.value(data.start_value)?;
            let end = scale.value(data.end_value)?;
            if start > end {
                return Err("speedscope endValue precedes startValue".into());
            }
            let name = if data.name.trim().is_empty() {
                "(unnamed)"
            } else {
                &data.name
            };
            match data.kind.as_ref() {
                "sampled" => {
                    let track = reader.builder.track(name, Kind::Aggregate, scale.unit)?;
                    reader.sampled(
                        track,
                        scale,
                        data.samples
                            .ok_or("speedscope sampled profile needs samples")?,
                        data.weights
                            .ok_or("speedscope sampled profile needs weights")?,
                    )?;
                }
                "evented" => {
                    let kind = if scale.unit == Unit::Time {
                        Kind::Intervals
                    } else {
                        Kind::Aggregate
                    };
                    let track = reader.builder.track(name, kind, scale.unit)?;
                    events.push(Events {
                        track,
                        scale,
                        start,
                        end,
                        entries: data
                            .events
                            .ok_or("speedscope evented profile needs events")?,
                    });
                }
                _ => return Err("speedscope profile type must be sampled or evented".into()),
            }
            Ok(())
        },
    )?;
    let origin = events
        .iter()
        .filter(|e| e.scale.unit == Unit::Time)
        .map(|e| e.start)
        .min()
        .unwrap_or(0);
    for track in events {
        track.emit(&mut reader, origin)?;
    }
    if reader.rounded_away != 0 {
        reader.builder.note(format!(
            "Positive sample weights rounded to zero nanoseconds ({})",
            reader.rounded_away
        ));
    }
    // records share a relative u64 clock. restore the signed epoch, including
    // the leading idle time removed by the builder, for source correlation.
    let mut profile = reader.builder.finish()?;
    let ticks = 10_i128.pow(FRACTION);
    let whole = origin / ticks;
    let remainder = origin % ticks;
    profile.origin += whole
        + if remainder.abs() >= ticks / 2 {
            remainder.signum()
        } else {
            0
        };
    Ok(profile)
}
