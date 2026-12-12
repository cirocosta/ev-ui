//! identify JSON exports by the outer object without loading a full value tree.
use super::browser;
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
    if document.nodes.is_none() {
        return Err(if document.head.is_some() {
            "legacy CPU profile, export a .cpuprofile with nodes and samples"
        } else {
            "expected Chrome traceEvents, an event array or a .cpuprofile with nodes"
        }
        .into());
    }
    browser::parse_cpu(bytes)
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
