//! Immutable, track-local measurements. A point carries statistical weight,
//! never a promise that the sampled leaf ran until the next observation.
//! Call paths are interned. Recursion keeps each distinct caller edge.

pub mod analysis;
pub mod axis;
mod builder;
pub mod graph;
mod presentation;
pub mod relations;
mod report;
#[cfg(test)]
mod tests;
pub mod timeline;

pub use builder::Builder;
pub use presentation::{Draw, Gap, Verdict, long_gaps};

pub const MAX_DEPTH: usize = 1024;
pub const MAX_SYMBOLS: usize = 500_000;
pub const MAX_STACKS: usize = 2_000_000;
pub const MAX_RECORDS: usize = 4_000_000;
pub(crate) const MAX_TRACKS: usize = 8192;

#[derive(Clone, Copy, Debug, Hash, Eq, PartialEq, Ord, PartialOrd)]
pub struct SymbolId(u32);

#[derive(Clone, Copy, Debug, Hash, Eq, PartialEq, Ord, PartialOrd)]
pub struct StackId(u32);

#[derive(Clone, Copy, Debug, Hash, Eq, PartialEq, Ord, PartialOrd)]
pub struct TrackId(u32);

impl StackId {
    pub const ROOT: Self = Self(0);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    /// Each record is the exclusive portion of the innermost span.
    Intervals,
    /// Sampled at an instant on the trace clock.
    Points,
    /// No clock. Position is cumulative weight in file order.
    Aggregate,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unit {
    Time,
    Samples,
    Bytes,
    Count,
}

#[derive(Default, Debug, Eq, PartialEq, Hash)]
pub struct Symbol {
    pub name: String,
    pub detail: String,
}

#[derive(Debug, Clone, Copy)]
pub struct Node {
    pub parent: StackId,
    pub symbol: SymbolId,
    pub depth: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Record {
    pub at: u64,
    pub weight: u64,
    pub stack: StackId,
}

#[derive(Debug, Clone, Copy)]
pub struct Mark {
    pub at: u64,
    pub symbol: SymbolId,
}

/// thread CPU time since the previous input sample, independent of sample
/// weight. each delta is an observation at the current sample.
#[derive(Debug, Default)]
pub struct ThreadCpu {
    /// one per retained record, in record order. `Some(0)` means measured zero.
    /// `None` means missing, or no preceding sample to establish a baseline.
    pub deltas_ns: Vec<Option<u64>>,
    /// all reported values, including the first and rows without a usable stack.
    pub raw_ns: u64,
    /// sum of `deltas_ns`. only this time can be charged to sampled stacks.
    pub attributed_ns: u64,
    /// number of nulls in the original CPU column, including omitted rows.
    pub missing: usize,
}

#[derive(Debug)]
pub struct Track {
    pub name: String,
    pub kind: Kind,
    pub unit: Unit,
    /// perf counts observations of a specific event, including its modifiers.
    pub perf_event: Option<Box<str>>,
    pub total: u64,
    pub records: Vec<Record>,
    pub marks: Vec<Mark>,
    pub cpu: Option<ThreadCpu>,
}

#[derive(Debug)]
pub struct Profile {
    pub source: &'static str,
    pub tracks: Vec<Track>,
    pub notes: Vec<String>,
    /// toolkit draws, when the trace carries them. empty otherwise.
    pub draws: Vec<Draw>,
    /// Input tick subtracted from all clocked records, in nanoseconds.
    pub origin: i128,
    duration: u64,
    // adding a temporary track spends the remaining import budget.
    records_left: usize,
    text_left: usize,
    symbols: Vec<Symbol>,
    nodes: Vec<Node>,
}

impl Profile {
    pub fn symbol(&self, id: SymbolId) -> &Symbol {
        &self.symbols[id.0 as usize]
    }

    pub fn node(&self, id: StackId) -> Option<&Node> {
        id.0.checked_sub(1).map(|i| &self.nodes[i as usize])
    }

    /// Walk a sampled call chain from leaf to root, without recursion.
    pub fn callers(&self, mut stack: StackId) -> impl Iterator<Item = SymbolId> + '_ {
        std::iter::from_fn(move || {
            let node = self.node(stack)?;
            stack = node.parent;
            Some(node.symbol)
        })
    }

    #[cfg(test)]
    pub fn path(&self, stack: StackId) -> Vec<SymbolId> {
        let mut path: Vec<_> = self.callers(stack).collect();
        path.reverse();
        path
    }
}
