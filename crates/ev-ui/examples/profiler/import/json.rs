//! identify JSON exports by the outer object without loading a full value tree.
use super::{browser, firefox, speedscope};
use crate::profile::Profile;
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
    #[serde(borrow)]
    profiles: Option<&'a RawValue>,
    #[serde(borrow)]
    shared: Option<&'a RawValue>,
    #[serde(borrow)]
    meta: Option<&'a RawValue>,
    #[serde(borrow)]
    threads: Option<&'a RawValue>,
}

pub(super) fn parse(bytes: &[u8]) -> Result<Profile, String> {
    let bytes = bytes.trim_ascii_start();
    if bytes.first() == Some(&b'[') {
        return browser::parse_trace(bytes);
    }
    let document: Document = decode(bytes, "profile JSON")?;
    if let Some(events) = document.trace_events {
        return browser::parse_trace(events.get().as_bytes());
    }
    if document.nodes.is_some() {
        return browser::parse_cpu(bytes);
    }
    // newer processed Firefox profiles also have a top-level shared object.
    if let (Some(meta), Some(threads)) = (document.meta, document.threads) {
        return firefox::parse(meta, document.shared, threads);
    }
    if document.profiles.is_some() || document.shared.is_some() {
        return speedscope::parse(
            document.shared.ok_or("speedscope needs shared.frames")?,
            document.profiles.ok_or("speedscope needs profiles")?,
        );
    }
    Err(if document.head.is_some() {
        "legacy CPU profile, export a .cpuprofile with nodes and samples"
    } else {
        "expected Chrome traceEvents, an event array, a .cpuprofile with nodes, speedscope or processed Firefox JSON"
    }
    .into())
}

// serde errors can contain arbitrary input strings. keep locations, not data.
fn invalid(kind: &str, error: &serde_json::Error) -> String {
    format!(
        "invalid {kind} at line {}, column {}",
        error.line(),
        error.column()
    )
}

pub(super) fn decode<'a, T: Deserialize<'a>>(bytes: &'a [u8], kind: &str) -> Result<T, String> {
    serde_json::from_slice(bytes).map_err(|error| invalid(kind, &error))
}

// consume one element at a time so the caller checks its budget before
// accumulating another event, node, edge or sample. skip unknown JSON fields.
pub(super) fn each<'a, T: Deserialize<'a>>(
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

// convert the magnitude of a validated JSON number without an f64 round trip.
// epoch-sized timestamps can have nanoseconds in the last few decimal places.
pub(super) enum Number {
    Integer,
    Fixed(u32),
}

impl Number {
    pub(super) fn parse(self, text: &str) -> Option<u128> {
        let decimals = match self {
            Self::Integer => 0,
            Self::Fixed(n) => n,
        };
        if let Ok(value) = text.parse::<u64>() {
            return u128::from(value).checked_mul(10_u128.checked_pow(decimals)?);
        }
        let (value, power) = match text.split_once(['e', 'E']) {
            Some((value, power)) => (value, power.parse::<i32>().ok()?),
            None => (text, 0),
        };
        let leading = value.find('.').unwrap_or(value.len());
        let mut places = i64::try_from(leading).ok()? + i64::from(power) + i64::from(decimals);
        let mut digits = value.bytes().filter(|&b| b != b'.');
        let mut result = 0_u128;
        while let Some(digit) = digits.next() {
            if !digit.is_ascii_digit() {
                return None;
            }
            if places <= 0 {
                return match self {
                    Self::Integer => (digit == b'0' && digits.all(|d| d == b'0')).then_some(result),
                    Self::Fixed(_) => result.checked_add(u128::from(places == 0 && digit >= b'5')),
                };
            }
            result = result
                .checked_mul(10)?
                .checked_add(u128::from(digit - b'0'))?;
            places -= 1;
        }
        if result > 0 && places > 0 {
            let shift = u32::try_from(places).ok()?;
            result = result.checked_mul(10_u128.checked_pow(shift)?)?;
        }
        Some(result)
    }
}
