//! Chrome Trace Event JSON and V8 CPU profiles.
mod cpu;
mod spans;
#[cfg(test)]
mod tests;
mod trace;

use crate::profile::{Builder, Profile};
use serde::de::{Deserialize, Deserializer, Error, SeqAccess, Visitor};
use serde_json::value::RawValue;
use std::{fmt, marker::PhantomData};

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Document<'a> {
    #[serde(borrow)]
    trace_events: Option<&'a RawValue>,
    #[serde(borrow)]
    nodes: Option<&'a RawValue>,
    #[serde(borrow)]
    head: Option<&'a RawValue>,
}

pub fn parse(bytes: &[u8]) -> Result<Profile, String> {
    let bytes = bytes.trim_ascii_start();
    if bytes.first() == Some(&b'[') {
        return trace::parse(bytes);
    }
    let document: Document = decode(bytes, "Chrome JSON")?;
    if let Some(events) = document.trace_events {
        return trace::parse(events.get().as_bytes());
    }
    if document.nodes.is_none() {
        return Err(if document.head.is_some() {
            "legacy CPU profile, export a .cpuprofile with nodes and samples"
        } else {
            "expected Chrome traceEvents, an event array or a .cpuprofile with nodes"
        }
        .into());
    }
    let mut builder = Builder::new("Chrome CPU");
    let profile = decode(bytes, "CPU profile")?;
    if !cpu::standalone(&mut builder, &profile, "JavaScript", 0)? {
        return Err("CPU profile has no samples or positive hit counts".into());
    }
    builder.finish()
}

// serde errors can contain arbitrary input strings. keep locations, not data.
fn invalid(kind: &str, error: &serde_json::Error) -> String {
    format!(
        "invalid {kind} at line {}, column {}",
        error.line(),
        error.column()
    )
}

fn decode<'a, T: Deserialize<'a>>(bytes: &'a [u8], kind: &str) -> Result<T, String> {
    serde_json::from_slice(bytes).map_err(|error| invalid(kind, &error))
}

// consume one element at a time so the caller checks its budget before
// accumulating another event, node, edge or sample. skip unknown JSON fields.
fn each<'a, T: Deserialize<'a>>(
    bytes: &'a [u8],
    kind: &str,
    accept: impl FnMut(T) -> Result<(), String>,
) -> Result<(), String> {
    struct Array<'e, T, F> {
        accept: F,
        error: &'e mut Option<String>,
        marker: PhantomData<T>,
    }

    impl<'a, T: Deserialize<'a>, F: FnMut(T) -> Result<(), String>> Visitor<'a> for Array<'_, T, F> {
        type Value = ();

        fn expecting(&self, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
            fmt.write_str("an array")
        }

        fn visit_seq<A: SeqAccess<'a>>(mut self, mut seq: A) -> Result<(), A::Error> {
            while let Some(item) = seq.next_element()? {
                if let Err(error) = (self.accept)(item) {
                    *self.error = Some(error);
                    return Err(A::Error::custom("invalid entry"));
                }
            }
            Ok(())
        }
    }

    let mut error = None;
    let mut json = serde_json::Deserializer::from_slice(bytes);
    json.deserialize_seq(Array {
        accept,
        error: &mut error,
        marker: PhantomData::<T>,
    })
    .and_then(|()| json.end())
    .map_err(|e| error.unwrap_or_else(|| invalid(kind, &e)))
}

// timestamps and durations are in microseconds even with displayTimeUnit.
// keep decimal digits through ns precision, including at epoch-sized offsets.
fn nanos(raw: &RawValue) -> Result<u64, String> {
    const INVALID: &str = "invalid or overflowing Chrome timestamp or duration";
    let text = raw.get();
    if let Ok(value) = text.parse::<u64>() {
        return value.checked_mul(1000).ok_or_else(|| INVALID.into());
    }
    let (value, power) = match text.split_once(['e', 'E']) {
        Some((value, power)) => (value, power.parse::<i32>().map_err(|_| INVALID)?),
        None => (text, 0),
    };
    let leading = value.find('.').unwrap_or(value.len());
    let mut places = i64::try_from(leading).map_err(|_| INVALID)? + i64::from(power) + 3;
    let mut result = 0_u64;
    for digit in value.bytes().filter(|&b| b != b'.') {
        if !digit.is_ascii_digit() {
            return Err(INVALID.into());
        }
        if places <= 0 {
            return result
                .checked_add(u64::from(places == 0 && digit >= b'5'))
                .ok_or_else(|| INVALID.into());
        }
        result = result
            .checked_mul(10)
            .and_then(|n| n.checked_add(u64::from(digit - b'0')))
            .ok_or(INVALID)?;
        places -= 1;
    }
    if result > 0 && places > 0 {
        let shift = u32::try_from(places).map_err(|_| INVALID)?;
        result = result
            .checked_mul(10_u64.checked_pow(shift).ok_or(INVALID)?)
            .ok_or(INVALID)?;
    }
    Ok(result)
}
