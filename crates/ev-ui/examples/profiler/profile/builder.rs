//! The only entrance for imported measurements. All formats share the same
//! expansion limits, bounds checks and clock normalization.

use super::{
    Kind, MAX_DEPTH, MAX_RECORDS, MAX_STACKS, MAX_SYMBOLS, Mark, Node, Profile, Record, StackId,
    Symbol, SymbolId, Track, TrackId, Unit,
};
use std::collections::HashMap;
use std::ops::Range;

const MAX_LABEL: usize = 64 * 1024;
const MAX_TEXT: usize = 64 * 1024 * 1024;
const MAX_TRACKS: usize = 8192;

pub struct Builder {
    profile: Profile,
    symbols: HashMap<Symbol, SymbolId>,
    scratch: Symbol,
    paths: HashMap<(StackId, SymbolId), StackId>,
    remaining: usize,
    text_left: usize,
}

impl Builder {
    pub fn new(source: &'static str) -> Self {
        Self {
            profile: Profile {
                source,
                tracks: Vec::new(),
                notes: Vec::new(),
                origin: 0,
                duration: 0,
                nodes: Vec::new(),
                symbols: Vec::new(),
            },
            symbols: HashMap::new(),
            scratch: Symbol::default(),
            paths: HashMap::new(),
            remaining: MAX_RECORDS,
            text_left: MAX_TEXT,
        }
    }

    pub fn symbol(&mut self, name: &str, detail: &str) -> Result<SymbolId, String> {
        if name.trim().is_empty() || name.len() + detail.len() > MAX_LABEL {
            return Err("empty or oversized profile symbol".into());
        }
        let key = &mut self.scratch;
        key.name.clear();
        key.detail.clear();
        key.name.push_str(name);
        key.detail.push_str(detail);
        if let Some(&id) = self.symbols.get(key) {
            return Ok(id);
        }
        if self.symbols.len() == MAX_SYMBOLS {
            return Err("too many profile symbols".into());
        }
        self.text_left = self
            .text_left
            .checked_sub(name.len() + detail.len())
            .ok_or("profile labels exceed 64 MiB")?;
        let id = SymbolId(u32::try_from(self.symbols.len()).unwrap());
        self.symbols.insert(std::mem::take(key), id);
        Ok(id)
    }

    pub fn push(&mut self, parent: StackId, symbol: SymbolId) -> Result<StackId, String> {
        if let Some(&id) = self.paths.get(&(parent, symbol)) {
            return Ok(id);
        }
        if symbol.0 as usize >= self.symbols.len() || parent.0 as usize > self.paths.len() {
            return Err("invalid call path".into());
        }
        let depth = self.profile.node(parent).map_or(1, |node| node.depth + 1);
        if usize::from(depth) > MAX_DEPTH || self.paths.len() == MAX_STACKS {
            return Err("profile exceeds the call path or depth limit".into());
        }
        self.profile.nodes.push(Node {
            parent,
            symbol,
            depth,
        });
        let id = StackId(u32::try_from(self.profile.nodes.len()).unwrap());
        self.paths.insert((parent, symbol), id);
        Ok(id)
    }

    pub fn stack(&mut self, symbols: &[SymbolId]) -> Result<StackId, String> {
        symbols
            .iter()
            .try_fold(StackId::ROOT, |p, &s| self.push(p, s))
    }

    pub fn track(&mut self, name: &str, kind: Kind, unit: Unit) -> Result<TrackId, String> {
        if kind == Kind::Intervals && unit != Unit::Time {
            return Err("intervals require a time unit".into());
        }
        let tracks = &mut self.profile.tracks;
        if tracks.len() == MAX_TRACKS || name.trim().is_empty() || name.len() > MAX_LABEL {
            return Err("too many tracks or invalid track name".into());
        }
        self.text_left = self
            .text_left
            .checked_sub(name.len())
            .ok_or("track names exceed text limit")?;
        let id = TrackId(u32::try_from(tracks.len()).unwrap());
        tracks.push(Track {
            name: name.to_owned(),
            kind,
            unit,
            total: 0,
            records: Vec::new(),
            marks: Vec::new(),
        });
        Ok(id)
    }

    fn reserve(&mut self, track: TrackId) -> Result<&mut Track, String> {
        self.remaining = self
            .remaining
            .checked_sub(1)
            .ok_or("profile exceeds 4000000 records")?;
        self.profile
            .tracks
            .get_mut(track.0 as usize)
            .ok_or_else(|| "invalid track".into())
    }

    fn record(&mut self, track: TrackId, kind: Kind, mut rec: Record) -> Result<(), String> {
        if rec.stack == StackId::ROOT || rec.stack.0 as usize > self.paths.len() || rec.weight == 0
        {
            return Err("a record requires a stack and a positive weight".into());
        }
        let t = self.reserve(track)?;
        if t.kind != kind {
            return Err("incompatible profile track kind".into());
        }
        if kind == Kind::Aggregate {
            rec.at = t.total;
        }
        t.total = t
            .total
            .checked_add(rec.weight)
            .ok_or("track total overflow")?;
        t.records.push(rec);
        Ok(())
    }

    pub fn span(
        &mut self,
        track: TrackId,
        range: Range<u64>,
        stack: StackId,
    ) -> Result<(), String> {
        let weight = range
            .end
            .checked_sub(range.start)
            .ok_or("reversed interval")?;
        self.record(
            track,
            Kind::Intervals,
            Record {
                at: range.start,
                weight,
                stack,
            },
        )
    }

    pub fn point(
        &mut self,
        track: TrackId,
        at: u64,
        weight: u64,
        stack: StackId,
    ) -> Result<(), String> {
        self.record(track, Kind::Points, Record { at, weight, stack })
    }

    pub fn add(&mut self, track: TrackId, weight: u64, stack: StackId) -> Result<(), String> {
        self.record(
            track,
            Kind::Aggregate,
            Record {
                at: 0,
                weight,
                stack,
            },
        )
    }

    pub fn mark(&mut self, track: TrackId, at: u64, symbol: SymbolId) -> Result<(), String> {
        if symbol.0 as usize >= self.symbols.len() {
            return Err("invalid mark symbol".into());
        }
        let t = self.reserve(track)?;
        if t.kind == Kind::Aggregate {
            return Err("unclocked tracks cannot contain markers".into());
        }
        t.marks.push(Mark { at, symbol });
        Ok(())
    }

    pub fn note(&mut self, message: String) {
        if self.profile.notes.len() < 32 && message.len() <= 4096 {
            self.profile.notes.push(message);
        }
    }

    pub fn finish(self) -> Result<Profile, String> {
        let Self {
            mut profile,
            symbols,
            paths,
            mut text_left,
            ..
        } = self;
        drop(paths);
        profile
            .tracks
            .retain(|t| !t.records.is_empty() || !t.marks.is_empty());
        if profile.tracks.is_empty() {
            return Err("no supported samples, intervals or markers in this profile".into());
        }
        profile.origin = i128::from(normalize(&mut profile.tracks)?);
        profile.duration = profile
            .tracks
            .iter()
            .filter(|t| t.kind != Kind::Aggregate)
            .map(|t| t.extent().end)
            .max()
            .unwrap_or_default();
        profile.symbols.resize_with(symbols.len(), Symbol::default);
        for (mut symbol, id) in symbols {
            // Mangled Rust hashes remain part of identity. Hide them in labels.
            if let Ok(decoded) = rustc_demangle::try_demangle(&symbol.name) {
                let label = format!("{decoded:#}");
                let extra = label.len().saturating_sub(symbol.name.len());
                if label.len() <= MAX_LABEL && extra <= text_left {
                    text_left -= extra;
                    symbol.name = label;
                }
            }
            profile.symbols[id.0 as usize] = symbol;
        }
        Ok(profile)
    }
}

fn normalize(tracks: &mut [Track]) -> Result<u64, String> {
    let mut base = u64::MAX;
    for t in tracks.iter_mut().filter(|t| t.kind != Kind::Aggregate) {
        t.records.sort_by_key(|r| r.at);
        t.marks.sort_by_key(|m| m.at);
        if let Some(r) = t.records.first() {
            base = base.min(r.at);
        }
        if let Some(m) = t.marks.first() {
            base = base.min(m.at);
        }
    }
    for t in tracks.iter_mut().filter(|t| t.kind != Kind::Aggregate) {
        let mut end = 0;
        for r in &mut t.records {
            r.at -= base;
            if t.kind == Kind::Intervals {
                if r.at < end {
                    return Err("overlapping exclusive intervals on one track".into());
                }
                end = r.at + r.weight;
            } else if r.at == u64::MAX {
                return Err("sample clock range overflow".into());
            }
        }
        for m in &mut t.marks {
            m.at -= base;
            if m.at == u64::MAX {
                return Err("marker clock range overflow".into());
            }
        }
    }
    Ok(if base == u64::MAX { 0 } else { base })
}
