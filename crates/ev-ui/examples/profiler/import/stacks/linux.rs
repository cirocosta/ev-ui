//! perf script prints each call chain leaf first after a timestamped header.
use std::collections::HashMap;
use std::collections::hash_map::Entry;

use super::{MAX_FIELD, decimal, matching_paren};
use crate::profile::{Builder, Kind, MAX_DEPTH, Profile, SymbolId, Unit};

pub const PERF_EXPORT: &str =
    "perf script --ns -i perf.data -F comm,pid,tid,cpu,time,event,ip,sym,dso > perf.txt";

struct Header<'a> {
    command: &'a str,
    id: &'a str,
    idle_cpu: Option<u64>,
    at: u64,
    has_period: bool,
    event: &'a str,
    leaf: &'a str,
}

fn token(text: &str) -> (&str, &str) {
    text.split_once(char::is_whitespace)
        .map_or((text, ""), |(word, rest)| (word, rest.trim_start()))
}

fn nanoseconds(stamp: &str) -> Option<u64> {
    let (seconds, fraction) = stamp.strip_suffix(':')?.split_once('.')?;
    let places = u32::try_from(fraction.len()).ok()?;
    let ns = decimal(fraction)? * 10_u64.pow(9_u32.checked_sub(places)?);
    decimal(seconds)?
        .checked_mul(1_000_000_000)?
        .checked_add(ns)
}

fn header(line: &str) -> Option<Header<'_>> {
    // command names can contain spaces and punctuation. read the thread
    // fields backwards from the clock instead of splitting the command.
    let mut cursor = line;
    let (mut before, at, after) = loop {
        let (field, rest) = token(cursor);
        if let Some(at) = nanoseconds(field) {
            break (line[..line.len() - cursor.len()].trim_end(), at, rest);
        }
        if rest.is_empty() {
            return None;
        }
        cursor = rest;
    };
    let mut cpu = None;
    if let Some(prefix) = before.strip_suffix(']') {
        let (left, n) = prefix.rsplit_once('[')?;
        cpu = Some(decimal(n.trim())?);
        before = left.trim_end();
    }
    let (command, id) = before.rsplit_once(char::is_whitespace)?;
    let tid = if let Some((pid, tid)) = id.split_once('/') {
        decimal(pid)?;
        tid
    } else {
        id
    };
    // normal threads migrate between CPUs. each idle thread has TID 0.
    let idle_cpu = if decimal(tid)? == 0 { cpu } else { None };
    let (first, rest) = token(after);
    let has_period = decimal(first).is_some();
    let (event, leaf) = if has_period {
        token(rest)
    } else {
        (first, rest)
    };
    let event = event.strip_suffix(':')?;
    if event.is_empty() || command.len() + id.len() + event.len() > MAX_FIELD {
        return None;
    }
    Some(Header {
        command: command.trim_end(),
        id,
        idle_cpu,
        at,
        has_period,
        event,
        leaf,
    })
}

pub fn looks_like_perf(text: &str) -> bool {
    text.lines()
        .map(str::trim)
        .find(|s| !s.is_empty() && !s.starts_with('#'))
        .is_some_and(|s| header(s).is_some())
}

fn frame(row: &str) -> Option<(&str, &str, &str)> {
    let (pc, rest) = token(row);
    let pc = pc.strip_prefix("0x").unwrap_or(pc);
    if pc.is_empty() || pc.len() > 16 || !pc.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    // the final parentheses enclose the image. the symbol can have arguments
    // and the image can itself end with a nested "(deleted)".
    let rest = rest.strip_suffix(')')?;
    let i = matching_paren(rest.char_indices().rev(), '(')?;
    let name = rest[..i].strip_suffix(char::is_whitespace)?.trim_end();
    let image = &rest[i + 1..];
    (!name.is_empty() && !image.trim().is_empty()).then_some((pc, name, image))
}

fn malformed(line: usize) -> String {
    format!(
        "expected a timestamped perf event and IP, symbol, image on line {line}. Export with {PERF_EXPORT}"
    )
}

fn symbol(builder: &mut Builder, row: &str, line: usize) -> Result<SymbolId, String> {
    let (pc, name, image) = frame(row).ok_or_else(|| malformed(line))?;
    let name = name
        .rsplit_once("+0x")
        .filter(|(_, offset)| !offset.is_empty() && offset.bytes().all(|b| b.is_ascii_hexdigit()))
        .map_or(name, |(symbol, _)| symbol.trim_end());
    if matches!(name, "[unknown]" | "??" | "???") {
        builder.symbol(&format!("0x{pc}"), image)
    } else {
        builder.symbol(name, image)
    }
}

pub fn perf(text: &str) -> Result<Profile, String> {
    let mut builder = Builder::new("Linux perf");
    let mut tracks = HashMap::new();
    let mut periods = false;
    let mut frames = Vec::new();
    let mut rows = text.lines().map(str::trim).enumerate().peekable();
    while let Some((i, row)) = rows.next() {
        if row.is_empty() || row.starts_with('#') {
            continue;
        }
        let h = header(row).ok_or_else(|| malformed(i + 1))?;
        periods |= h.has_period;
        let key = (h.command, h.id, h.idle_cpu, h.event);
        let track = match tracks.entry(key) {
            Entry::Occupied(e) => *e.get(),
            Entry::Vacant(e) => {
                let cpu = h
                    .idle_cpu
                    .map(|n| format!(" [CPU {n}]"))
                    .unwrap_or_default();
                let label = format!("{} {}{}  {}", h.command, h.id, cpu, h.event);
                *e.insert(builder.track(&label, Kind::Points, Unit::Samples)?)
            }
        };
        frames.clear();
        if !h.leaf.is_empty() {
            frames.push(symbol(&mut builder, h.leaf, i + 1)?);
        }
        while let Some(&(j, next)) = rows.peek() {
            if next.is_empty() || next.starts_with('#') || header(next).is_some() {
                break;
            }
            if frames.len() == MAX_DEPTH {
                return Err(format!("perf stack too deep on line {}", j + 1));
            }
            frames.push(symbol(&mut builder, next, j + 1)?);
            rows.next();
        }
        if frames.is_empty() {
            return Err(malformed(i + 1));
        }
        frames.reverse();
        let stack = builder.stack(&frames)?;
        builder.point(track, h.at, 1, stack)?;
    }
    if tracks.is_empty() {
        return Err(format!("no perf samples. Export with {PERF_EXPORT}"));
    }
    if periods {
        builder.note("Each perf observation counts once. Event periods are ignored.".into());
    }
    builder.finish()
}
