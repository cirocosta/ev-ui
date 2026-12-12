//! Firefox processed profiles, including Samply. v56 moved strings to
//! profile.shared, v58 added shared sources and v60 moved the call paths.
mod events;
mod stacks;
#[cfg(test)]
mod tests;

use super::json::{Number, decode, each};
use crate::profile::{Builder, MAX_RECORDS, Profile, StackId, SymbolId};
use serde::Deserialize;
use serde_json::value::RawValue;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Meta {
    preprocessed_profile_version: Option<u32>,
    symbolicated: Option<bool>,
    sample_units: Option<Units>,
}

#[derive(Deserialize, Default)]
struct Units {
    time: Option<String>,
    #[serde(rename = "threadCPUDelta")]
    thread_cpu_delta: Option<String>,
}

// borrow columns until the declared row count has passed the budget
// check. never reserve memory based on a declaration alone.
fn column<'a, T: Deserialize<'a>>(
    raw: &'a RawValue,
    length: usize,
    mut row: impl FnMut(usize, T) -> Result<(), String>,
) -> Result<(), String> {
    const MISMATCH: &str = "Firefox table column has the wrong length";
    let mut index = 0;
    each(raw.get().as_bytes(), "Firefox column", |value| {
        if index >= length {
            return Err(MISMATCH.into());
        }
        row(index, value)?;
        index += 1;
        Ok(())
    })?;
    if index != length {
        return Err(MISMATCH.into());
    }
    Ok(())
}

fn values<'a, T: Deserialize<'a>>(raw: &'a RawValue, length: usize) -> Result<Vec<T>, String> {
    let mut values = Vec::new();
    column(raw, length, |_, value| {
        values.push(value);
        Ok(())
    })?;
    Ok(values)
}

struct Reader {
    builder: Builder,
    rows_left: usize,
    text_left: usize,
    missing: usize,
    rounded: usize,
    unresolved: bool,
    cpu_scale: Option<u64>,
    ignored_cpu: bool,
}

impl Reader {
    fn reserve(&mut self, rows: usize) -> Result<(), String> {
        self.rows_left = self
            .rows_left
            .checked_sub(rows)
            .ok_or("too many Firefox samples or markers")?;
        Ok(())
    }

    // repeated indices can expand a small file into gigabytes of hashing
    // even if every symbol interns to the same ID.
    fn symbol(&mut self, name: &str, suffix: &str, detail: &str) -> Result<SymbolId, String> {
        self.text_left = self
            .text_left
            .checked_sub(name.len() + detail.len() + suffix.len())
            .ok_or("Firefox label expansion exceeds the input limit")?;
        let name = if name.trim().is_empty() {
            "(unnamed)"
        } else {
            name
        };
        if suffix.is_empty() {
            self.builder.symbol(name, detail)
        } else {
            self.builder.symbol(&format!("{name}{suffix}"), detail)
        }
    }
}

pub(super) fn parse(
    meta: &RawValue,
    shared: Option<&RawValue>,
    threads: &RawValue,
) -> Result<Profile, String> {
    let meta: Meta = decode(meta.get().as_bytes(), "Firefox metadata")?;
    if meta.preprocessed_profile_version.is_none() {
        return Err(
            "expected a processed Firefox profile. Save the profile from Firefox Profiler first"
                .into(),
        );
    }
    let units = meta.sample_units.unwrap_or_default();
    if let Some(unit) = units.time
        && unit != "ms"
    {
        return Err("Firefox timeline must use milliseconds".into());
    }
    let mut reader = Reader {
        builder: Builder::new("Firefox / Samply"),
        rows_left: MAX_RECORDS,
        text_left: super::MAX_BYTES,
        missing: 0,
        rounded: 0,
        unresolved: meta.symbolicated == Some(false),
        cpu_scale: match units.thread_cpu_delta.as_deref() {
            Some("ns") => Some(1),
            Some("µs") => Some(1_000),
            _ => None,
        },
        ignored_cpu: false,
    };
    let shared: stacks::Tables = shared
        .map(|v| decode(v.get().as_bytes(), "Firefox shared tables"))
        .transpose()?
        .unwrap_or_default();
    let strings = shared.strings()?;
    let stacks = shared.resolve(&strings, &mut reader)?;
    each(
        threads.get().as_bytes(),
        "Firefox threads",
        |raw: &RawValue| {
            let thread: events::Thread = decode(raw.get().as_bytes(), "Firefox thread")?;
            if let Some(stacks) = &stacks {
                return thread.emit(&mut reader, &strings, stacks);
            }
            let local: stacks::Tables = decode(raw.get().as_bytes(), "Firefox thread tables")?;
            let local_strings;
            let strings = if shared.string_array.is_some() {
                &strings
            } else {
                local_strings = local.strings()?;
                &local_strings
            };
            let paths = local.resolve(strings, &mut reader)?.unwrap_or_default();
            thread.emit(&mut reader, strings, &paths)
        },
    )?;
    if reader.missing > 0 {
        reader.builder.note(format!(
            "Skipped samples without a stack ({})",
            reader.missing
        ));
    }
    if reader.unresolved {
        reader
            .builder
            .note("Some frames may be unsymbolicated. Only embedded names are available.".into());
    }
    if reader.rounded > 0 {
        reader.builder.note(format!(
            "Tracing intervals rounded to zero nanoseconds ({})",
            reader.rounded
        ));
    }
    if reader.ignored_cpu {
        reader
            .builder
            .note("Skipped thread CPU deltas without nanosecond or microsecond units.".into());
    }
    let mut p = reader.builder.finish()?;
    p.origin -= events::BIAS;
    Ok(p)
}
