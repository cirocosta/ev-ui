//! Aggregate call graphs and discrete observations from text exports.

mod linux;
#[cfg(test)]
mod tests;

use crate::profile::{Builder, Kind, MAX_DEPTH, Profile, StackId, SymbolId, TrackId, Unit};
pub use linux::{PERF_EXPORT, looks_like_perf, perf};

// bound scratch formatting before the builder applies its own label limits.
const MAX_FIELD: usize = 128 * 1024;

fn decimal(text: &str) -> Option<u64> {
    if !text.as_bytes().first()?.is_ascii_digit() {
        return None;
    }
    text.parse().ok()
}

fn count(text: &str) -> Option<u64> {
    decimal(text).filter(|n| *n != 0)
}

// both exporters enclose the image in parentheses. nested parentheses in
// the image are ordinary text. sample scans from "(in ", perf from the end.
fn matching_paren(chars: impl Iterator<Item = (usize, char)>, target: char) -> Option<usize> {
    let mut depth = 0;
    for (i, ch) in chars {
        match ch {
            '(' | ')' if ch != target => depth += 1,
            '(' | ')' if depth == 0 => return Some(i),
            '(' | ')' => depth -= 1,
            _ => {}
        }
    }
    None
}

pub fn folded(text: &str) -> Result<Profile, String> {
    let mut builder = Builder::new("Folded stacks");
    // collapsed input has no metadata that identifies what the weight measures.
    let track = builder.track("All stacks", Kind::Aggregate, Unit::Count)?;
    for (i, row) in text.lines().enumerate() {
        let row = row.trim();
        if row.is_empty() || row.starts_with('#') {
            continue;
        }
        let line = i + 1;
        let (path, weight) = row
            .rsplit_once(char::is_whitespace)
            .and_then(|(path, value)| Some((path, count(value)?)))
            .ok_or_else(|| {
                format!("folded line {line} needs a stack and positive integer weight")
            })?;
        let mut stack = StackId::ROOT;
        for name in path.split(';').map(str::trim) {
            if name.is_empty() {
                return Err(format!("empty frame on folded line {line}"));
            }
            let symbol = builder.symbol(name, "")?;
            stack = builder.push(stack, symbol)?;
        }
        builder.add(track, weight, stack)?;
    }
    builder.finish()
}

fn call_graph(row: &str) -> bool {
    row.trim() == "Call graph:"
}

fn thread_header(label: &str) -> bool {
    let Some(id) = label
        .strip_prefix("Thread_")
        .or_else(|| label.strip_prefix("Thread "))
        .and_then(|s| s.split([' ', ':']).next())
    else {
        return false;
    };
    !label.contains(" (in ")
        && (decimal(id).is_some()
            || id
                .strip_prefix("0x")
                .is_some_and(|hex| u64::from_str_radix(hex, 16).is_ok()))
}

pub fn looks_like_sample(text: &str) -> bool {
    text.trim_start().starts_with("Analysis of sampling ")
        || (text.contains("Call graph:") && text.lines().any(call_graph))
}

struct Node {
    track: TrackId,
    stack: StackId,
    remaining: u64,
}

// sample gives inclusive counts. each child debits its parent once, so a
// parent can also be the leaf for the samples left after its last child.
fn unwind(builder: &mut Builder, path: &mut Vec<Node>, depth: usize) -> Result<(), String> {
    while path.len() > depth {
        let node = path.pop().unwrap();
        if node.remaining == 0 {
            continue;
        }
        let mut stack = node.stack;
        if stack == StackId::ROOT {
            let missing = builder.symbol("[no stack]", "")?;
            stack = builder.push(stack, missing)?;
        }
        builder.add(node.track, node.remaining, stack)?;
    }
    Ok(())
}

pub fn sample(text: &str) -> Result<Profile, String> {
    let mut builder = Builder::new("macOS sample");
    let mut rows = text.lines().enumerate();
    if !rows.any(|(_, row)| call_graph(row)) {
        return Err("missing macOS sample call graph".into());
    }
    let mut path = Vec::new();
    let mut margin = None;
    for (i, row) in rows {
        let line = i + 1;
        let row = row.trim_end();
        if row.is_empty() {
            continue;
        }
        if row.starts_with("Total number in stack")
            || row.starts_with("Sort by top of stack")
            || row.starts_with("Binary Images:")
        {
            break;
        }
        // only the column of the count matters. the guides vary with branching.
        let body = row.trim_start_matches([' ', '+', '|', ':', '!']);
        let column = row.len() - body.len();
        let indent = column.checked_sub(*margin.get_or_insert(column));
        let Some(depth) = indent
            .filter(|n| n % 2 == 0)
            .map(|n| n / 2)
            .filter(|&d| d <= path.len() && d <= MAX_DEPTH)
        else {
            return Err(format!("invalid sample stack depth on line {line}"));
        };
        let (weight, label) = body
            .split_once(char::is_whitespace)
            .and_then(|(n, label)| Some((count(n)?, label.trim_start())))
            .ok_or_else(|| format!("expected a count and frame on sample line {line}"))?;
        if thread_header(label) != (depth == 0) {
            return Err(format!(
                "invalid sample thread or indentation on line {line}"
            ));
        }
        unwind(&mut builder, &mut path, depth)?;
        let (track, stack) = if let Some(parent) = path.last_mut() {
            parent.remaining = parent.remaining.checked_sub(weight).ok_or_else(|| {
                format!("children exceed their parent's count on sample line {line}")
            })?;
            let symbol = sample_symbol(&mut builder, label)?;
            (parent.track, builder.push(parent.stack, symbol)?)
        } else {
            let track = builder.track(label, Kind::Aggregate, Unit::Samples)?;
            (track, StackId::ROOT)
        };
        path.push(Node {
            track,
            stack,
            remaining: weight,
        });
    }
    if path.is_empty() {
        return Err("empty macOS sample call graph. Capture while the process is running".into());
    }
    unwind(&mut builder, &mut path, 0)?;
    builder.note("Samples include waiting threads. Each thread is counted independently.".into());
    builder.finish()
}

fn sample_symbol(builder: &mut Builder, label: &str) -> Result<SymbolId, String> {
    let Some((name, suffix)) = label.rsplit_once(" (in ") else {
        return builder.symbol(label, "");
    };
    let end = matching_paren(suffix.char_indices(), ')').ok_or("unclosed sample image name")?;
    let image = &suffix[..end];
    if image.trim().is_empty() || suffix.len() > MAX_FIELD {
        return Err("empty or oversized sample image details".into());
    }
    let mut name = name.trim_end();
    let mut site = &suffix[end + 1..];
    if let Some((before, address)) = site.rsplit_once('[')
        && let Some((address, after)) = address.split_once(']')
    {
        if name == "???" {
            name = address;
        }
        site = if after.contains(':') { after } else { before };
    }
    // source locations distinguish sites. offsets and sampled instruction
    // addresses within a known function would fragment its counts.
    if site.contains(':') {
        let site = site.trim().trim_start_matches(|c: char| {
            c == '+' || c == ',' || c.is_ascii_digit() || c.is_whitespace()
        });
        builder.symbol(name, &format!("{image} · {site}"))
    } else {
        builder.symbol(name, image)
    }
}
