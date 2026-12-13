//! read the symbolicated time-profile table from an xctrace XML export.
//! sample weights are statistical and never set the end of an interval.

use crate::profile::{
    Builder, Kind, MAX_DEPTH, MAX_RECORDS, MAX_SYMBOLS, Profile, StackId, SymbolId, TrackId, Unit,
};
use quick_xml::{
    Reader,
    escape::unescape,
    events::{BytesStart, Event},
};
use std::{borrow::Cow, collections::HashMap};

#[cfg(target_os = "macos")]
mod export;
#[cfg(test)]
mod tests;
#[cfg(target_os = "macos")]
pub use export::bundle;

const EXPORT: &str = r#"xcrun xctrace export --input FILE.trace --xpath '/trace-toc/run[@number="1"]/data/table[@schema="time-profile"]' --output profile.xml"#;
const INVALID: &str = "invalid Instruments XML";
const LIMIT: &str = "Instruments XML exceeds the import limit";
const MAX_PATH_BYTES: usize = 64 * 1024 * 1024;

#[cfg(not(target_os = "macos"))]
pub fn bundle(_: &std::path::Path) -> Result<Profile, String> {
    Err(format!(
        "export the trace on a Mac with Xcode using {EXPORT}"
    ))
}

// each open element owns the suffix of fields produced by its children.
// resolve and discard them at the closing tag, retaining only ID definitions.
struct Element<'a> {
    tag: BytesStart<'a>,
    body: usize,
    first: usize,
}

pub fn xml(bytes: &[u8]) -> Result<Profile, String> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| "Instruments exports must be UTF-8")?
        .trim_start_matches('\u{feff}');
    let mut reader = Reader::from_str(text);
    reader.config_mut().expand_empty_elements = true;
    let mut table = Table::new();
    let mut open = Vec::new();
    let mut fields = Vec::new();
    let mut root = false;
    let mut found = false;
    let mut active = false;
    let mut row = false;
    loop {
        let end = usize::try_from(reader.buffer_position()).map_err(|_| LIMIT)?;
        match reader
            .read_event()
            .map_err(|_| format!("{INVALID} near byte {end}"))?
        {
            Event::Start(tag) => {
                if open.len() >= 32 {
                    return Err(LIMIT.into());
                }
                match (open.len(), tag.name().as_ref()) {
                    (0, b"trace-query-result") if !root => root = true,
                    (0, _) => return Err(format!("expected an xctrace XML export from {EXPORT}")),
                    (1, b"node") => active = false,
                    (2, b"schema") => {
                        active = Attributes::read(&tag)?.name == "time-profile";
                        if active && found {
                            return Err(format!(
                                "multiple Time Profiler tables, export one run with {EXPORT}"
                            ));
                        }
                        found |= active;
                    }
                    (2, b"row") => row = active,
                    (1, _) | (_, b"row" | b"schema") => return Err(INVALID.into()),
                    _ => {}
                }
                open.push(Element {
                    tag,
                    body: usize::try_from(reader.buffer_position()).map_err(|_| LIMIT)?,
                    first: fields.len(),
                });
            }
            Event::End(_) => {
                let element = open.pop().ok_or(INVALID)?;
                if row {
                    if open.len() == 2 {
                        table.record(&fields)?;
                        fields.clear();
                        row = false;
                    } else {
                        let body = text.get(element.body..end).ok_or(INVALID)?;
                        let value = table.decode(&element.tag, body, &fields[element.first..])?;
                        fields.truncate(element.first);
                        if let Some(value) = value {
                            if fields.len() > MAX_DEPTH + 32 {
                                return Err(LIMIT.into());
                            }
                            fields.push(value);
                        }
                    }
                }
            }
            Event::DocType(_) => return Err("Instruments XML cannot contain a DTD".into()),
            Event::Text(t) if open.is_empty() && !t.trim_ascii().is_empty() => {
                return Err(INVALID.into());
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if !open.is_empty() {
        return Err("truncated Instruments XML".into());
    }
    if !found {
        return Err(format!(
            "no symbolicated Time Profiler table, export with {EXPORT}"
        ));
    }
    table.finish()
}

#[derive(Default)]
struct Attributes<'a> {
    id: Option<u32>,
    reference: Option<u32>,
    name: Cow<'a, str>,
    fmt: Cow<'a, str>,
    addr: Cow<'a, str>,
    line: Option<u32>,
}

impl<'a> Attributes<'a> {
    fn read(tag: &'a BytesStart<'_>) -> Result<Self, String> {
        let mut attrs = Self::default();
        for (i, attr) in tag.attributes().enumerate() {
            let attr = attr.map_err(|_| INVALID)?;
            if i >= 32 || attr.value.len() > 65_536 {
                return Err(LIMIT.into());
            }
            if i > 0 && (attrs.reference.is_some() || attr.key.as_ref() == b"ref") {
                return Err("conflicting Instruments XML reference".into());
            }
            let value = attr
                .decode_and_unescape_value(tag.decoder())
                .map_err(|_| INVALID)?;
            match attr.key.as_ref() {
                b"id" => attrs.id = Some(value.parse().map_err(|_| INVALID)?),
                b"ref" => attrs.reference = Some(value.parse().map_err(|_| INVALID)?),
                b"name" => attrs.name = value,
                b"fmt" => attrs.fmt = value,
                b"addr" => attrs.addr = value,
                b"line" => attrs.line = Some(value.parse().map_err(|_| INVALID)?),
                _ => {}
            }
        }
        Ok(attrs)
    }
}

#[derive(Clone, Copy)]
enum Field {
    Time(u64),
    Weight(u64),
    Thread(TrackId),
    Tid(u64),
    Process(usize),
    Binary(usize),
    Path(usize),
    Source(usize, Option<u32>),
    Frame(SymbolId),
    Stack(Option<StackId>),
    Sentinel,
}

impl Field {
    fn tag(self) -> &'static [u8] {
        match self {
            Self::Time(_) => b"sample-time",
            Self::Weight(_) => b"weight",
            Self::Thread(_) => b"thread",
            Self::Tid(_) => b"tid",
            Self::Process(_) => b"process",
            Self::Binary(_) => b"binary",
            Self::Path(_) => b"path",
            Self::Source(..) => b"source",
            Self::Frame(_) => b"frame",
            Self::Stack(_) => b"tagged-backtrace",
            Self::Sentinel => b"sentinel",
        }
    }
}

struct Table<'a> {
    builder: Builder,
    refs: HashMap<u32, Field>,
    text: Vec<String>,
    paths: HashMap<Cow<'a, str>, usize>,
    path_bytes_left: usize,
    frames: Vec<SymbolId>,
    missing: usize,
}

impl<'a> Table<'a> {
    fn new() -> Self {
        Self {
            builder: Builder::new("Instruments"),
            refs: HashMap::new(),
            text: Vec::new(),
            paths: HashMap::new(),
            path_bytes_left: MAX_PATH_BYTES,
            frames: Vec::new(),
            missing: 0,
        }
    }

    fn text(&mut self, value: &str) -> Result<usize, String> {
        if self.text.len() >= MAX_SYMBOLS || value.len() > 4096 {
            return Err(LIMIT.into());
        }
        self.text.push(value.into());
        Ok(self.text.len() - 1)
    }

    fn path(&mut self, body: &'a str) -> Result<usize, String> {
        if body.len() > 65_536 {
            return Err(LIMIT.into());
        }
        let path = unescape(body.trim()).map_err(|_| INVALID)?;
        if let Some(&id) = self.paths.get(&path) {
            return Ok(id);
        }
        // each distinct path gets a slot in the bounded display text table.
        let remaining = self.path_bytes_left.checked_sub(path.len()).ok_or(LIMIT)?;
        let id = self.text(basename(&path))?;
        self.paths.insert(path, id);
        self.path_bytes_left = remaining;
        Ok(id)
    }

    fn decode(
        &mut self,
        tag: &BytesStart<'_>,
        body: &'a str,
        children: &[Field],
    ) -> Result<Option<Field>, String> {
        let attrs = Attributes::read(tag)?;
        let name = tag.name();
        let name = name.as_ref();
        if matches!(name, b"core" | b"thread-state" | b"device-session" | b"pid") {
            return Ok(None);
        }
        if let Some(id) = attrs.reference {
            if !body.trim().is_empty() {
                return Err("conflicting Instruments XML reference".into());
            }
            let value = self
                .refs
                .get(&id)
                .filter(|v| v.tag() == name)
                .ok_or("unresolved or mismatched Instruments XML reference")?;
            return Ok(Some(*value));
        }
        let number = || {
            body.trim()
                .parse::<u64>()
                .map_err(|_| "invalid Instruments numeric field")
        };
        let field = match name {
            b"sample-time" => Field::Time(number()?),
            b"weight" => Field::Weight(number()?),
            b"tid" => Field::Tid(number()?),
            b"process" => Field::Process(self.text(&attrs.fmt)?),
            b"thread" => Field::Thread(self.thread(&attrs.fmt, children)?),
            b"binary" => Field::Binary(self.text(basename(&attrs.name))?),
            b"path" => Field::Path(self.path(body)?),
            b"source" => {
                let [Field::Path(path)] = children else {
                    return Err("Instruments source needs a path".into());
                };
                Field::Source(*path, attrs.line)
            }
            b"frame" => {
                let name = if attrs.name.is_empty() {
                    &attrs.addr
                } else {
                    &attrs.name
                };
                Field::Frame(self.frame(name, children)?)
            }
            b"tagged-backtrace" => {
                self.frames.clear();
                for child in children.iter().rev() {
                    if let Field::Frame(symbol) = child {
                        self.frames.push(*symbol);
                    }
                }
                Field::Stack(if self.frames.is_empty() {
                    None
                } else {
                    Some(self.builder.stack(&self.frames)?)
                })
            }
            b"sentinel" => Field::Sentinel,
            _ => return Ok(None),
        };
        if let Some(id) = attrs.id {
            if self.refs.len() >= MAX_RECORDS {
                return Err(LIMIT.into());
            }
            if self.refs.insert(id, field).is_some() {
                return Err("duplicate Instruments XML id".into());
            }
        }
        Ok(Some(field))
    }

    fn thread(&mut self, fmt: &str, children: &[Field]) -> Result<TrackId, String> {
        let (mut tid, mut process) = (None, None);
        for child in children {
            let duplicate = match *child {
                Field::Tid(v) => tid.replace(v).is_some(),
                Field::Process(i) => process.replace(&self.text[i]).is_some(),
                _ => false,
            };
            if duplicate {
                return Err("duplicate Instruments thread identity".into());
            }
        }
        let mut name = if fmt.is_empty() {
            let id = tid.ok_or("Instruments thread needs a name or ID")?;
            format!("Thread {id}")
        } else {
            fmt.to_owned()
        };
        if let Some(owner) = process.filter(|p| !p.is_empty() && !fmt.contains("pid:")) {
            name.push_str(" · ");
            name.push_str(owner);
        }
        self.builder.track(&name, Kind::Points, Unit::Time)
    }

    fn frame(&mut self, name: &str, children: &[Field]) -> Result<SymbolId, String> {
        let mut image = "";
        let mut source = String::new();
        let mut source_file = None;
        for child in children {
            match *child {
                Field::Binary(i) => image = &self.text[i],
                Field::Source(i, line) => {
                    source_file = Some(u32::try_from(i).unwrap());
                    source = match line {
                        Some(n) => format!("{}:{n}", self.text[i]),
                        None => self.text[i].clone(),
                    }
                }
                _ => {}
            }
        }
        let detail = match (image.is_empty(), source.is_empty()) {
            (false, false) => format!("{image} · {source}"),
            (true, _) => source,
            _ => image.into(),
        };
        self.builder.symbol_at(name, &detail, source_file)
    }

    fn record(&mut self, fields: &[Field]) -> Result<(), String> {
        let (mut time, mut weight, mut thread, mut stack) = (None, None, None, None);
        for field in fields {
            let duplicate = match *field {
                Field::Time(v) => time.replace(v).is_some(),
                Field::Weight(v) => weight.replace(v).is_some(),
                Field::Thread(v) => thread.replace(v).is_some(),
                Field::Stack(v) => stack.replace(v).is_some(),
                _ => false,
            };
            if duplicate {
                return Err("duplicate field in Instruments sample".into());
            }
        }
        let (Some(time), Some(weight), Some(thread)) = (time, weight, thread) else {
            return Err("Instruments sample needs a time, weight and thread".into());
        };
        let stack = match stack {
            Some(Some(stack)) => stack,
            None if !matches!(fields.last(), Some(Field::Sentinel)) => {
                return Err("Instruments sample needs a tagged-backtrace".into());
            }
            _ => {
                self.missing += 1;
                let symbol = self.builder.symbol("[no stack]", "")?;
                self.builder.stack(&[symbol])?
            }
        };
        self.builder.point(thread, time, weight, stack)
    }

    fn finish(mut self) -> Result<Profile, String> {
        self.builder
            .note("Time Profiler assigns a statistical weight to each point sample.".into());
        if self.missing > 0 {
            self.builder.note(format!(
                "Samples without a backtrace appear as [no stack] ({}).",
                self.missing
            ));
        }
        drop(self.paths);
        self.builder.finish()
    }
}

fn basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or_default()
}
