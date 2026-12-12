//! CPU profiles are observations of a stack. a sample has no known duration.
use super::{decode, each, nanos};
use crate::profile::{Builder, Kind, MAX_DEPTH, MAX_RECORDS, MAX_STACKS, StackId, SymbolId, Unit};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::{borrow::Cow, collections::HashMap, fmt::Write};

const INVALID_CLOCK: &str = "CPU sample falls outside profile clock range";

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub(super) struct Cpu<'a> {
    #[serde(borrow)]
    nodes: Option<&'a RawValue>,
    #[serde(borrow)]
    samples: Option<&'a RawValue>,
    #[serde(borrow)]
    time_deltas: Option<&'a RawValue>,
    #[serde(borrow)]
    start_time: Option<&'a RawValue>,
    #[serde(borrow)]
    end_time: Option<&'a RawValue>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawNode<'a> {
    id: u32,
    parent: Option<u32>,
    #[serde(borrow)]
    children: Option<&'a RawValue>,
    #[serde(borrow)]
    call_frame: Frame<'a>,
    #[serde(default)]
    hit_count: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Frame<'a> {
    #[serde(borrow)]
    function_name: Cow<'a, str>,
    #[serde(default, borrow)]
    url: Cow<'a, str>,
    line_number: Option<i32>,
    column_number: Option<i32>,
    #[serde(borrow)]
    script_id: Option<&'a RawValue>,
}

impl Frame<'_> {
    fn symbol(self, builder: &mut Builder) -> Result<SymbolId, String> {
        let name = if self.function_name.trim().is_empty() {
            "(anonymous)"
        } else {
            &self.function_name
        };
        let mut detail = self.url.into_owned();
        if detail.is_empty()
            && let Some(id) = self.script_id
            && !matches!(id.get(), "0" | "\"0\"" | "\"\"")
        {
            write!(detail, "script {}", id.get().trim_matches('"')).unwrap();
        }
        // CDP call frames use zero-based positions. -1 means unavailable.
        if let Some(line) = self.line_number.filter(|&n| n >= 0) {
            detail.push_str(if detail.is_empty() { "line " } else { ":" });
            write!(detail, "{}", i64::from(line) + 1).unwrap();
            if let Some(column) = self.column_number.filter(|&n| n >= 0) {
                write!(detail, ":{}", i64::from(column) + 1).unwrap();
            }
        }
        builder.symbol(name, &detail)
    }
}

struct Node {
    parent: Option<u32>,
    symbol: SymbolId,
    hits: u64,
    stack: StackId,
    visiting: bool,
}

#[derive(Default)]
struct Tree {
    nodes: Vec<Node>,
    indices: HashMap<u32, usize>,
    edges: Vec<(u32, u32)>,
}

impl Tree {
    fn insert(&mut self, builder: &mut Builder, node: RawNode<'_>) -> Result<(), String> {
        if self.nodes.len() >= MAX_STACKS {
            return Err("too many CPU profile nodes".into());
        }
        if self.indices.insert(node.id, self.nodes.len()).is_some() {
            return Err("duplicate CPU node id".into());
        }
        self.nodes.push(Node {
            parent: node.parent,
            symbol: node.call_frame.symbol(builder)?,
            hits: node.hit_count,
            stack: StackId::ROOT,
            visiting: false,
        });
        if let Some(children) = node.children {
            each(children.get().as_bytes(), "CPU children", |child| {
                if self.edges.len() >= MAX_STACKS {
                    return Err("too many CPU node links".into());
                }
                self.edges.push((node.id, child));
                Ok(())
            })?;
        }
        Ok(())
    }

    fn index(&self, id: u32) -> Result<usize, String> {
        self.indices
            .get(&id)
            .copied()
            .ok_or_else(|| "missing CPU node reference".into())
    }

    // .cpuprofile declares children, ProfileChunk declares parents. nodes
    // can arrive out of order. resolve each path once, without recursion.
    fn resolve(&mut self, builder: &mut Builder) -> Result<(), String> {
        for (parent, child) in std::mem::take(&mut self.edges) {
            let index = self.index(child)?;
            if self.nodes[index]
                .parent
                .replace(parent)
                .is_some_and(|p| p != parent)
            {
                return Err("CPU node has multiple parents".into());
            }
        }
        let mut path = Vec::new();
        let mut roots = 0;
        for index in 0..self.nodes.len() {
            let mut next = Some(index);
            let mut stack = StackId::ROOT;
            while let Some(i) = next {
                let node = &mut self.nodes[i];
                if node.stack != StackId::ROOT {
                    stack = node.stack;
                    break;
                }
                if node.visiting {
                    return Err("cycle in CPU profile tree".into());
                }
                if path.len() == MAX_DEPTH {
                    return Err("CPU profile nesting too deep".into());
                }
                node.visiting = true;
                path.push(i);
                next = if let Some(id) = node.parent {
                    Some(self.index(id)?)
                } else {
                    roots += 1;
                    None
                };
            }
            while let Some(i) = path.pop() {
                let node = &mut self.nodes[i];
                stack = builder.push(stack, node.symbol)?;
                node.stack = stack;
            }
        }
        if roots > 1 {
            return Err("disconnected CPU profile nodes".into());
        }
        Ok(())
    }
}

#[derive(Default)]
struct Samples {
    tree: Tree,
    elapsed: u64,
    timed: Option<bool>,
    points: Vec<(u32, u64)>,
}

impl Samples {
    fn append(&mut self, builder: &mut Builder, cpu: &Cpu<'_>) -> Result<(), String> {
        const MISMATCH: &str = "CPU timeDeltas do not match samples";
        if let Some(nodes) = cpu.nodes {
            each(nodes.get().as_bytes(), "CPU nodes", |node| {
                self.tree.insert(builder, node)
            })?;
        }
        let offset = self.points.len();
        if let Some(samples) = cpu.samples {
            each(samples.get().as_bytes(), "CPU samples", |id| {
                if self.points.len() >= MAX_RECORDS {
                    return Err("too many CPU profile samples".into());
                }
                self.points.push((id, 0));
                Ok(())
            })?;
        }
        if self.points.len() != offset {
            let timed = cpu.time_deltas.is_some();
            if self.timed.replace(timed).is_some_and(|v| v != timed) {
                return Err(MISMATCH.into());
            }
        }
        if let Some(deltas) = cpu.time_deltas {
            let mut pending = self.points[offset..].iter_mut();
            each(deltas.get().as_bytes(), "CPU timeDeltas", |us: i64| {
                // real V8 samples can arrive slightly out of order. preserve
                // the signed delta and let the builder sort the observations.
                self.elapsed = us
                    .checked_mul(1000)
                    .and_then(|dt| self.elapsed.checked_add_signed(dt))
                    .ok_or(INVALID_CLOCK)?;
                pending.next().ok_or(MISMATCH)?.1 = self.elapsed;
                Ok(())
            })?;
            if pending.next().is_some() {
                return Err(MISMATCH.into());
            }
        }
        Ok(())
    }

    fn emit(
        mut self,
        builder: &mut Builder,
        label: &str,
        start: u64,
        end: Option<u64>,
    ) -> Result<bool, String> {
        self.tree.resolve(builder)?;
        if self.timed == Some(true) {
            let track = builder.track(label, Kind::Points, Unit::Samples)?;
            for (id, elapsed) in self.points {
                let at = start
                    .checked_add(elapsed)
                    .filter(|&at| end.is_none_or(|limit| at <= limit))
                    .ok_or(INVALID_CLOCK)?;
                let node = &self.tree.nodes[self.tree.index(id)?];
                builder.point(track, at, 1, node.stack)?;
            }
            return Ok(true);
        }
        // count the samples themselves if present. the optional hit counts
        // describe the same observations and must never be added to them.
        if !self.points.is_empty() {
            for node in &mut self.tree.nodes {
                node.hits = 0;
            }
            for (id, _) in self.points {
                let index = self.tree.index(id)?;
                self.tree.nodes[index].hits += 1;
            }
        }
        if self.tree.nodes.iter().all(|node| node.hits == 0) {
            return Ok(false);
        }
        let track = builder.track(label, Kind::Aggregate, Unit::Samples)?;
        for node in self.tree.nodes {
            if node.hits != 0 {
                builder.add(track, node.hits, node.stack)?;
            }
        }
        Ok(true)
    }
}

pub(super) fn standalone(
    builder: &mut Builder,
    cpu: &Cpu<'_>,
    label: &str,
    fallback: u64,
) -> Result<bool, String> {
    let start = cpu.start_time.map(nanos).transpose()?.unwrap_or(fallback);
    let end = cpu.end_time.map(nanos).transpose()?;
    if end.is_some_and(|end| end < start) {
        return Err("CPU profile endTime precedes startTime".into());
    }
    let mut profile = Samples::default();
    profile.append(builder, cpu)?;
    profile.emit(builder, label, start, end)
}

#[derive(Deserialize)]
struct Args<'a> {
    #[serde(borrow)]
    data: Data<'a>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Data<'a> {
    #[serde(borrow)]
    cpu_profile: Option<Cpu<'a>>,
    #[serde(borrow)]
    time_deltas: Option<&'a RawValue>,
}

pub(super) fn embedded(args: &RawValue) -> Result<Cpu<'_>, String> {
    let Args { data } = decode(args.get().as_bytes(), "CPU profile chunk")?;
    let mut cpu = data.cpu_profile.unwrap_or_default();
    cpu.time_deltas = data.time_deltas.or(cpu.time_deltas);
    Ok(cpu)
}

// V8 records chunks from the profiler's own thread. their timestamps order
// the batches. only the Profile header supplies the owner and start time
// in the trace clock (args.data.startTime may use a different clock).
pub(super) fn chunks(
    builder: &mut Builder,
    label: &str,
    start: u64,
    mut chunks: Vec<(u64, &RawValue)>,
) -> Result<bool, String> {
    let mut profile = Samples::default();
    chunks.sort_by_key(|(ts, _)| *ts);
    for (_, args) in chunks {
        profile.append(builder, &embedded(args)?)?;
    }
    profile.emit(builder, label, start, None)
}
