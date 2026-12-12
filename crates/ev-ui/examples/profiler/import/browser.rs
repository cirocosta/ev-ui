//! Chrome Trace Event JSON and V8 CPU profiles.
mod cpu;
mod spans;
#[cfg(test)]
mod tests;
mod trace;

use super::json::{decode, each};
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
