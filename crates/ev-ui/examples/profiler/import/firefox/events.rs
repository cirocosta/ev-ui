//! samples and markers use the same relative millisecond clock on all threads.
//! neither the wall-clock meta.startTime nor threadCPUDelta belongs on it.
use super::{Number, Reader, StackId, column, decode, stacks::Strings, values};
use crate::profile::{Kind, ThreadCpu, TrackId, Unit};
use serde::Deserialize;
use serde_json::value::RawValue;

// keep fractional nanoseconds through delta accumulation. bias signed
// timestamps into the builder's u64 clock and remove it from the origin.
pub(super) const BIAS: i128 = 1 << 63;
const FRACTION: i128 = 1_000_000_000;
const CLOCK: &str = "invalid or overflowing Firefox timestamp";

fn ticks(value: &str) -> Result<i128, String> {
    let magnitude = Number::Fixed(15)
        .parse(value.strip_prefix('-').unwrap_or(value))
        .and_then(|n| i128::try_from(n).ok())
        .ok_or(CLOCK)?;
    Ok(if value.starts_with('-') {
        -magnitude
    } else {
        magnitude
    })
}

fn timestamp(value: i128) -> Result<u64, String> {
    let rounded = value / FRACTION
        + if (value % FRACTION).abs() >= FRACTION / 2 {
            value.signum()
        } else {
            0
        };
    u64::try_from(rounded + BIAS).map_err(|_| CLOCK.into())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Thread<'a> {
    name: String,
    process_name: Option<String>,
    #[serde(borrow)]
    pid: Option<&'a RawValue>,
    #[serde(borrow)]
    tid: Option<&'a RawValue>,
    #[serde(borrow)]
    samples: Option<Samples<'a>>,
    #[serde(borrow)]
    markers: Option<Markers<'a>>,
}

impl Thread<'_> {
    pub fn emit(
        self,
        reader: &mut Reader,
        strings: &Strings,
        paths: &[StackId],
    ) -> Result<(), String> {
        let mut name = self.name;
        if let Some(process) = self.process_name.filter(|p| !p.is_empty() && *p != name) {
            name = format!("{process} / {name}");
        }
        if self.pid.is_some() || self.tid.is_some() {
            fn id(raw: Option<&RawValue>) -> Result<String, String> {
                let Some(raw) = raw else {
                    return Ok("?".into());
                };
                let bytes = raw.get().as_bytes();
                if bytes.starts_with(b"\"") {
                    decode(bytes, "Firefox thread ID")
                } else {
                    Ok(decode::<i64>(bytes, "Firefox thread ID")?.to_string())
                }
            }
            name = format!("{name} [{}:{}]", id(self.pid)?, id(self.tid)?);
        }
        let unit = match self.samples.as_ref().and_then(|s| s.weight_type.as_deref()) {
            Some("samples") | None => Unit::Samples,
            Some("tracing-ms") => Unit::Time,
            Some("bytes") => Unit::Bytes,
            _ => return Err("unknown Firefox sample weight type".into()),
        };
        let kind = if unit == Unit::Time {
            Kind::Intervals
        } else {
            Kind::Points
        };
        let track = reader.builder.track(&name, kind, unit)?;
        if let Some(samples) = self.samples {
            samples.emit(reader, track, unit, paths)?;
        }
        if let Some(markers) = self.markers {
            markers.emit(reader, track, strings)?;
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Samples<'a> {
    length: usize,
    #[serde(borrow)]
    stack: &'a RawValue,
    #[serde(borrow)]
    time: Option<&'a RawValue>,
    #[serde(borrow)]
    time_deltas: Option<&'a RawValue>,
    #[serde(borrow)]
    weight: Option<&'a RawValue>,
    weight_type: Option<String>,
    #[serde(rename = "threadCPUDelta", borrow)]
    cpu: Option<&'a RawValue>,
}

impl Samples<'_> {
    fn emit(
        self,
        reader: &mut Reader,
        track: TrackId,
        unit: Unit,
        paths: &[StackId],
    ) -> Result<(), String> {
        reader.reserve(self.length)?;
        let times = self
            .time
            .xor(self.time_deltas)
            .ok_or("expected Firefox time or timeDeltas")?;
        let mut indices = values::<Option<u32>>(self.stack, self.length)?;
        let weights = self
            .weight
            .map(|raw| values::<&RawValue>(raw, self.length))
            .transpose()?;
        let mut time = 0_i128;
        column(times, self.length, |i, raw: &RawValue| {
            let value = ticks(raw.get())?;
            time = if self.time.is_some() {
                value
            } else {
                time.checked_add(value).ok_or(CLOCK)?
            };
            let at = timestamp(time)?;
            let weight = weights.as_ref().map_or("1", |column| column[i].get());
            if weight.starts_with('-') {
                return Err("negative Firefox comparison weights are unsupported".into());
            }
            let path = indices[i]
                .map(|index| {
                    paths
                        .get(index as usize)
                        .copied()
                        .ok_or("invalid Firefox sample stack")
                })
                .transpose()?;
            if path.is_none() {
                reader.missing += 1;
            }
            if unit == Unit::Time {
                let weight = ticks(weight)?;
                let end = timestamp(time.checked_add(weight).ok_or(CLOCK)?)?;
                if let Some(path) = path
                    && end > at
                {
                    reader.builder.span(track, at..end, path)?;
                } else {
                    reader.builder.gap(at);
                    if end > at {
                        reader.builder.gap(end - 1);
                    } else if path.is_some() && weight != 0 {
                        reader.rounded += 1;
                    }
                    indices[i] = None;
                }
            } else {
                let weight = Number::Integer
                    .parse(weight)
                    .and_then(|v| u64::try_from(v).ok())
                    .ok_or("expected whole Firefox sample or byte weight")?;
                if let Some(path) = path
                    && weight > 0
                {
                    reader.builder.point(track, at, weight, path)?;
                } else {
                    reader.builder.gap(at);
                    indices[i] = None;
                }
            }
            Ok(())
        })?;
        drop(weights);
        // reuse the stack indices as a mask for rows retained by the builder.
        if let Some(raw) = self.cpu {
            if let Some(scale) = reader.cpu_scale {
                let cpu = thread_cpu(raw, scale, &indices)?;
                if self.length != 0 {
                    reader.builder.thread_cpu(track, cpu)?;
                }
            } else if self.length != 0 {
                reader.ignored_cpu = true;
            }
        }
        Ok(())
    }
}

fn thread_cpu(raw: &RawValue, scale: u64, indices: &[Option<u32>]) -> Result<ThreadCpu, String> {
    const OVERFLOW: &str = "Firefox thread CPU time overflow";
    let mut cpu = ThreadCpu {
        deltas_ns: Vec::with_capacity(indices.iter().flatten().count()),
        ..ThreadCpu::default()
    };
    column(raw, indices.len(), |i, value: Option<u64>| {
        let delta = if let Some(value) = value {
            let ns = value.checked_mul(scale).ok_or(OVERFLOW)?;
            cpu.raw_ns = cpu.raw_ns.checked_add(ns).ok_or(OVERFLOW)?;
            Some(ns)
        } else {
            cpu.missing += 1;
            None
        };
        if indices[i].is_some() {
            // Firefox ignores the first delta because it has no preceding sample.
            // keep it in the raw sum, but never charge it to a stack.
            let measured = if i == 0 { None } else { delta };
            cpu.attributed_ns += measured.unwrap_or_default();
            cpu.deltas_ns.push(measured);
        }
        Ok(())
    })?;
    Ok(cpu)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Markers<'a> {
    length: usize,
    #[serde(borrow)]
    name: &'a RawValue,
    #[serde(borrow)]
    phase: Option<&'a RawValue>,
    #[serde(borrow)]
    start_time: Option<&'a RawValue>,
    #[serde(borrow)]
    end_time: Option<&'a RawValue>,
    #[serde(borrow)]
    time: Option<&'a RawValue>,
}

impl Markers<'_> {
    fn emit(self, reader: &mut Reader, track: TrackId, strings: &Strings) -> Result<(), String> {
        reader.reserve(self.length)?;
        let phase = self
            .phase
            .map(|raw| values::<u8>(raw, self.length))
            .transpose()?;
        let start = self
            .start_time
            .or(self.time)
            .ok_or("missing Firefox marker times")?;
        let starts = values::<&RawValue>(start, self.length)?;
        let ends = self
            .end_time
            .map(|raw| values::<&RawValue>(raw, self.length))
            .transpose()?;
        column(self.name, self.length, |i, id| {
            let name = strings.get(id)?;
            let mut mark = |at, suffix| {
                let symbol = reader.symbol(name, suffix, "")?;
                reader.builder.mark(track, at, symbol)
            };
            let phase = phase.as_ref().map_or(0, |v| v[i]);
            // only the endpoints selected by phase are meaningful. other
            // entries may be null, zero or an unrelated timestamp.
            let mut start = None;
            if matches!(phase, 0..=2) {
                let at = timestamp(ticks(starts[i].get())?)?;
                start = Some(at);
                mark(at, if phase == 0 { "" } else { " (start)" })?;
            }
            if matches!(phase, 1 | 3) {
                let at = timestamp(ticks(
                    ends.as_ref().ok_or("missing Firefox marker end")?[i].get(),
                )?)?;
                if start.is_some_and(|s| s > at) {
                    return Err("reversed Firefox marker interval".into());
                }
                mark(at, " (end)")?;
            }
            if phase > 3 {
                return Err("invalid Firefox marker phase".into());
            }
            Ok(())
        })
    }
}
