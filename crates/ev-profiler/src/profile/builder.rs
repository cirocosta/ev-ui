//! The only entrance for imported measurements. All formats share the same
//! expansion limits, bounds checks and clock normalization.

use super::{
    Draw, Kind, MAX_DEPTH, MAX_RECORDS, MAX_STACKS, MAX_SYMBOLS, MAX_TRACKS, Mark, Node, Profile,
    Record, StackId, Symbol, SymbolId, ThreadCpu, Track, TrackId, Unit,
};
use std::collections::HashMap;
use std::ops::Range;

pub(super) const MAX_LABEL: usize = 64 * 1024;
const MAX_TEXT: usize = 64 * 1024 * 1024;

// source file IDs distinguish equal display labels within one import.
// keep them out of the finished profile and cross-recording comparisons.
type SymbolKey = (Symbol, Option<u32>);

pub struct Builder {
    profile: Profile,
    symbols: HashMap<SymbolKey, SymbolId>,
    scratch: SymbolKey,
    paths: HashMap<(StackId, SymbolId), StackId>,
    gap_ticks: Option<(u64, u64)>,
}

impl Builder {
    pub fn new(source: &'static str) -> Self {
        Self {
            profile: Profile {
                source,
                tracks: Vec::new(),
                notes: Vec::new(),
                draws: Vec::new(),
                origin: 0,
                duration: 0,
                records_left: MAX_RECORDS,
                text_left: MAX_TEXT,
                nodes: Vec::new(),
                symbols: Vec::new(),
            },
            symbols: HashMap::new(),
            scratch: SymbolKey::default(),
            paths: HashMap::new(),
            gap_ticks: None,
        }
    }

    pub fn symbol(&mut self, name: &str, detail: &str) -> Result<SymbolId, String> {
        self.symbol_at(name, detail, None)
    }

    pub fn symbol_at(
        &mut self,
        name: &str,
        detail: &str,
        source_file: Option<u32>,
    ) -> Result<SymbolId, String> {
        if name.trim().is_empty() || name.len() + detail.len() > MAX_LABEL {
            return Err("empty or oversized profile symbol".into());
        }
        let (key, file) = &mut self.scratch;
        *file = source_file;
        key.name.clear();
        key.detail.clear();
        key.name.push_str(name);
        key.detail.push_str(detail);
        if let Some(&id) = self.symbols.get(&self.scratch) {
            return Ok(id);
        }
        if self.symbols.len() == MAX_SYMBOLS {
            return Err("too many profile symbols".into());
        }
        self.profile.text_left = self
            .profile
            .text_left
            .checked_sub(name.len() + detail.len())
            .ok_or("profile labels exceed 64 MiB")?;
        let id = SymbolId(u32::try_from(self.symbols.len()).unwrap());
        // a long cache hit can leave a large spare buffer in the probe.
        // keep that buffer for lookups and charge only the interned text.
        let symbol = Symbol {
            name: name.into(),
            detail: detail.into(),
        };
        self.symbols.insert((symbol, source_file), id);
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
        self.add_track(name, kind, unit, None)
    }

    pub fn perf_track(&mut self, name: &str, event: &str) -> Result<TrackId, String> {
        self.add_track(name, Kind::Points, Unit::Samples, Some(event))
    }

    fn add_track(
        &mut self,
        name: &str,
        kind: Kind,
        unit: Unit,
        perf_event: Option<&str>,
    ) -> Result<TrackId, String> {
        if kind == Kind::Intervals && unit != Unit::Time {
            return Err("intervals require a time unit".into());
        }
        let tracks = &mut self.profile.tracks;
        if tracks.len() == MAX_TRACKS || name.trim().is_empty() || name.len() > MAX_LABEL {
            return Err("too many tracks or invalid track name".into());
        }
        self.profile.text_left = self
            .profile
            .text_left
            .checked_sub(name.len() + perf_event.map_or(0, str::len))
            .ok_or("track names exceed text limit")?;
        let id = TrackId(u32::try_from(tracks.len()).unwrap());
        tracks.push(Track {
            name: name.to_owned(),
            kind,
            unit,
            perf_event: perf_event.map(Into::into),
            total: 0,
            records: Vec::new(),
            marks: Vec::new(),
            cpu: None,
        });
        Ok(id)
    }

    /// the rows of a presentation table. they spend the same record budget.
    pub fn draws(&mut self, rows: Vec<Draw>) -> Result<(), String> {
        self.profile.records_left = self
            .profile
            .records_left
            .checked_sub(rows.len())
            .ok_or("profile exceeds 4000000 records")?;
        self.profile.draws = rows;
        Ok(())
    }

    fn reserve(&mut self, track: TrackId) -> Result<&mut Track, String> {
        self.profile.records_left = self
            .profile
            .records_left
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

    pub fn thread_cpu(&mut self, track: TrackId, cpu: ThreadCpu) -> Result<(), String> {
        let t = self
            .profile
            .tracks
            .get_mut(track.0 as usize)
            .ok_or("invalid track")?;
        if t.kind == Kind::Aggregate || t.cpu.is_some() {
            return Err("invalid thread CPU column".into());
        }
        t.cpu = Some(cpu);
        Ok(())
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

    /// preserve the shared clock for observations with no attributable cost.
    pub fn gap(&mut self, tick: u64) {
        let (first, last) = self.gap_ticks.get_or_insert((tick, tick));
        *first = (*first).min(tick);
        *last = (*last).max(tick);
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
            gap_ticks,
            ..
        } = self;
        drop(paths);
        profile
            .tracks
            .retain(|t| !t.records.is_empty() || !t.marks.is_empty());
        if profile.tracks.is_empty() {
            return Err("no supported samples, intervals or markers in this profile".into());
        }
        let origin = normalize(&mut profile.tracks, gap_ticks.map(|(first, _)| first))?;
        profile.origin = i128::from(origin);
        if !profile.draws.is_empty() {
            shift(&mut profile.draws, origin)?;
        }
        let gap_end = gap_ticks
            .map(|(_, last)| {
                (last - origin)
                    .checked_add(1)
                    .ok_or("sample clock range overflow")
            })
            .transpose()?;
        profile.duration = profile
            .tracks
            .iter()
            .filter(|t| t.kind != Kind::Aggregate)
            .map(|t| t.extent().end)
            .chain(gap_end)
            .max()
            .unwrap_or_default();
        profile.symbols.resize_with(symbols.len(), Symbol::default);
        for ((symbol, _), id) in symbols {
            profile.symbols[id.0 as usize] = symbol;
        }
        // hide Rust hashes only after interning. spend the remaining text
        // budget in recording order, independent of the hash map seed.
        for symbol in &mut profile.symbols {
            if let Ok(decoded) = rustc_demangle::try_demangle(&symbol.name) {
                let label = format!("{decoded:#}");
                let extra = label.len().saturating_sub(symbol.name.len());
                if label.len() <= MAX_LABEL && extra <= profile.text_left {
                    profile.text_left -= extra;
                    symbol.name = label;
                }
            }
        }
        Ok(profile)
    }
}

fn shift(draws: &mut [Draw], origin: u64) -> Result<(), String> {
    const OVERFLOW: &str = "presentation clock range overflow";
    let origin = i64::try_from(origin).map_err(|_| OVERFLOW)?;
    let back = |time: i64| time.checked_sub(origin).ok_or(OVERFLOW);
    for d in draws {
        d.dispatch = back(d.dispatch)?;
        d.target = back(d.target)?;
        d.presented = d.presented.map(back).transpose()?;
        d.render_end = d.render_end.map(back).transpose()?;
    }
    Ok(())
}

fn sort_records(t: &mut Track) -> Result<(), String> {
    let Some(cpu) = &mut t.cpu else {
        t.records.sort_by_key(|r| r.at);
        return Ok(());
    };
    if t.records.len() != cpu.deltas_ns.len() {
        return Err("thread CPU deltas do not match records".into());
    }
    if t.records.is_sorted_by_key(|r| r.at) {
        return Ok(());
    }
    // keep ties in input order. apply each permutation cycle in place so
    // even an out-of-order profile only needs one temporary index per row.
    let mut source: Vec<_> = (0..t.records.len()).collect();
    source.sort_unstable_by_key(|&i| (t.records[i].at, i));
    for start in 0..source.len() {
        let mut to = start;
        loop {
            let from = std::mem::replace(&mut source[to], to);
            if from == start {
                break;
            }
            t.records.swap(to, from);
            cpu.deltas_ns.swap(to, from);
            to = from;
        }
    }
    Ok(())
}

fn normalize(tracks: &mut [Track], mut earliest: Option<u64>) -> Result<u64, String> {
    for t in tracks.iter_mut().filter(|t| t.kind != Kind::Aggregate) {
        sort_records(t)?;
        t.marks.sort_by_key(|m| m.at);
        earliest = [
            earliest,
            t.records.first().map(|r| r.at),
            t.marks.first().map(|m| m.at),
        ]
        .into_iter()
        .flatten()
        .min();
    }
    let base = earliest.unwrap_or_default();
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
    Ok(base)
}

#[test]
fn demangling_spends_remaining_bytes_in_symbol_order() {
    // each ten-component name grows by four bytes. vary the map seed
    // while keeping the order in the recording fixed.
    let first = "_ZN1a1b1c1d1e1f1g1h1i1jE";
    let second = "_ZN1k1l1m1n1o1p1q1r1s1tE";
    for _ in 0..16 {
        let mut b = Builder::new("test");
        let a = b.symbol(first, "").unwrap();
        let z = b.symbol(second, "").unwrap();
        let stack = b.stack(&[a, z]).unwrap();
        let track = b.track("work", Kind::Aggregate, Unit::Count).unwrap();
        b.add(track, 1, stack).unwrap();
        b.profile.text_left = 4;
        let profile = b.finish().unwrap();
        assert_eq!(profile.symbol(a).name, "a::b::c::d::e::f::g::h::i::j");
        assert_eq!(profile.symbol(z).name, second);
    }
}
