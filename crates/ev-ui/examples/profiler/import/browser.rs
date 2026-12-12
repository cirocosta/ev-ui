//! Chrome Trace Event JSON and V8 CPU profiles.
mod cpu;
mod spans;
#[cfg(test)]
mod tests;
mod trace;

use super::json::{Number, decode, each};
use crate::profile::{Builder, Profile};
use serde_json::value::RawValue;

pub(super) fn parse_trace(bytes: &[u8]) -> Result<Profile, String> {
    trace::parse(bytes)
}

pub(super) fn parse_cpu(bytes: &[u8]) -> Result<Profile, String> {
    let mut builder = Builder::new("Chrome CPU");
    let profile = decode(bytes, "CPU profile")?;
    if !cpu::standalone(&mut builder, &profile, "JavaScript", 0)? {
        return Err("CPU profile has no samples or positive hit counts".into());
    }
    builder.finish()
}

// timestamps and durations are in microseconds even with displayTimeUnit.
fn nanos(raw: &RawValue) -> Result<u64, String> {
    Number::Fixed(3)
        .parse(raw.get())
        .and_then(|value| u64::try_from(value).ok())
        .ok_or_else(|| "invalid or overflowing Chrome timestamp or duration".into())
}
