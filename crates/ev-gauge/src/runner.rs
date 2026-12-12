//! Cases, runs, and measuring.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crate::stats::{Round, Sample, Stats, median, summarize};
use crate::{alloc, cpu};

/// A named perf case. `budget` is an absolute p95 limit. A case that
/// `zero_alloc` declares must not allocate in any sample.
pub struct Case {
    pub name: &'static str,
    pub budget: Duration,
    pub run: fn(&mut Run),
    pub zero_alloc: bool,
    /// The notes are the result: nothing is checked.
    pub report_only: bool,
}

impl Case {
    /// A case with a p95 budget in microseconds.
    pub const fn new(name: &'static str, budget_micros: u64, run: fn(&mut Run)) -> Self {
        Self {
            name,
            budget: Duration::from_micros(budget_micros),
            run,
            zero_alloc: false,
            report_only: false,
        }
    }

    /// Declares the case allocation-free: any allocating sample in any
    /// timed round fails it, whatever the baseline says.
    #[must_use]
    pub const fn zero_alloc(mut self) -> Self {
        self.zero_alloc = true;
        self
    }

    /// Declares that the case only reports: its samples and notes are
    /// printed and stored, but the budget, the tail, the baseline and
    /// `zero_alloc` are not checked, and the result column says `report`.
    /// The budget given to `new` is then only a placeholder.
    #[must_use]
    pub const fn report_only(mut self) -> Self {
        self.report_only = true;
        self
    }
}

/// Handed to a case; collects its samples for one round.
pub struct Run {
    round: Round,
    warming: bool,
}

impl Run {
    fn new(warming: bool) -> Self {
        Self {
            round: Round::default(),
            warming,
        }
    }

    /// Measures `work` on the calling thread and records one `Sample`.
    /// Returns `work`'s value.
    pub fn sample<R>(&mut self, work: impl FnOnce() -> R) -> R {
        let (value, sample) = measure(work);
        self.round.samples.push(sample);
        value
    }

    /// Records a sample measured by the case itself.
    pub fn record(&mut self, sample: Sample) {
        self.round.samples.push(sample);
    }

    /// Attaches a named scalar to the case (for example
    /// `events_per_sec`); the last value per name in the best round is
    /// reported and stored.
    pub fn note(&mut self, name: &'static str, value: f64) {
        self.round.notes.insert(name, value);
    }

    /// True while the harness is in its warm-up round.
    pub fn warming(&self) -> bool {
        self.warming
    }
}

/// Measures a closure outside a case: returns the value and its `Sample`.
/// The wall time is the clock around `work` alone; the instruction count
/// has the calibrated cost of the counter reads taken off.
pub fn measure<R>(work: impl FnOnce() -> R) -> (R, Sample) {
    let (value, mut sample) = raw_measure(work);
    sample.instructions = sample.instructions.saturating_sub(instruction_overhead());
    (value, sample)
}

/// One measurement with nothing subtracted. The counter reads sit
/// outside the clock reads, so the two `proc_pidinfo` calls (about
/// 380 ns) are not timed.
fn raw_measure<R>(work: impl FnOnce() -> R) -> (R, Sample) {
    let (allocs, bytes) = alloc::thread_counts();
    let instructions = cpu::thread_instructions();
    let start = Instant::now();
    let value = work();
    let elapsed = start.elapsed();
    let instructions_after = cpu::thread_instructions();
    let (allocs_after, bytes_after) = alloc::thread_counts();
    let sample = Sample {
        nanos: u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX),
        allocs: allocs_after - allocs,
        alloc_bytes: bytes_after - bytes,
        instructions: match (instructions, instructions_after) {
            (Some(a), Some(b)) => b.saturating_sub(a),
            _ => 0,
        },
    };
    (value, sample)
}

/// Instructions the counter reads themselves add to a sample: the
/// median of 1,000 empty samples, taken once per process.
pub(crate) fn instruction_overhead() -> u64 {
    static OVERHEAD: OnceLock<u64> = OnceLock::new();
    *OVERHEAD.get_or_init(|| {
        median(
            (0..1000)
                .map(|_| raw_measure(|| ()).1.instructions)
                .collect(),
        )
    })
}

/// A case's stats and how many of its timed samples allocated.
#[derive(Debug)]
pub(crate) struct Measured {
    pub stats: Stats,
    pub allocating: u64,
}

/// Runs one warm-up round, then `rounds` timed ones, and summarizes.
/// An error names a case that recorded nothing.
pub(crate) fn run_case(case: &Case, rounds: usize) -> Result<Measured, String> {
    let mut warm = Run::new(true);
    (case.run)(&mut warm);
    let timed: Vec<Round> = (0..rounds)
        .map(|_| {
            let mut run = Run::new(false);
            (case.run)(&mut run);
            run.round
        })
        .collect();
    let allocating = timed
        .iter()
        .flat_map(|r| &r.samples)
        .filter(|s| s.allocs > 0)
        .count() as u64;
    let stats =
        summarize(&timed).ok_or_else(|| format!("case {} recorded no samples", case.name))?;
    Ok(Measured { stats, allocating })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed(run: &mut Run) {
        run.record(Sample {
            nanos: if run.warming() { 20_000_000 } else { 10 },
            ..Sample::default()
        });
        run.note("n", if run.warming() { 1.0 } else { 2.0 });
    }

    #[test]
    fn warm_up_is_discarded() {
        let case = Case::new("c", 100, fixed);
        let stats = run_case(&case, 3).unwrap().stats;
        assert_eq!(stats.samples, 1);
        assert_eq!(stats.pooled_samples, 3);
        assert_eq!(stats.over_8ms, 0);
        assert_eq!(stats.max_ns, 10);
        assert_eq!(stats.notes["n"], 2.0);
    }

    #[test]
    fn empty_case_is_an_error_naming_it() {
        let case = Case::new("silent", 100, |_| {});
        assert!(run_case(&case, 2).unwrap_err().contains("silent"));
    }

    #[test]
    fn sample_returns_the_value() {
        let mut run = Run::new(false);
        assert_eq!(run.sample(|| 7), 7);
        assert_eq!(run.round.samples.len(), 1);
    }

    fn some(run: &mut Run) {
        for allocs in [0, 3, 0, 1] {
            run.record(Sample {
                allocs,
                ..Sample::default()
            });
        }
    }

    #[test]
    fn zero_alloc_is_declared_and_counted() {
        const CASE: Case = Case::new("c", 100, some).zero_alloc();
        let plain = Case::new("c", 100, some);
        assert!(std::hint::black_box(CASE).zero_alloc);
        assert!(!plain.zero_alloc);
        let measured = run_case(&Case::new("c", 100, some), 2).unwrap();
        assert_eq!(measured.allocating, 4);
        assert_eq!(measured.stats.allocs_max, 3);
    }

    #[test]
    fn report_only_is_declared_and_still_measures() {
        const CASE: Case = Case::new("c", 1, some).report_only();
        let case = std::hint::black_box(CASE);
        assert!(case.report_only);
        assert!(!Case::new("c", 1, some).report_only);
        let measured = run_case(&case, 2).unwrap();
        assert_eq!(measured.stats.samples, 4);
        assert_eq!(measured.stats.allocs_max, 3);
    }

    #[test]
    fn an_empty_closure_costs_almost_nothing() {
        let samples: Vec<Sample> = (0..200).map(|_| measure(|| ()).1).collect();
        let nanos = median(samples.iter().map(|s| s.nanos).collect());
        let instructions = median(samples.iter().map(|s| s.instructions).collect());
        println!(
            "empty closure: {nanos} ns, {instructions} instructions, overhead {}",
            instruction_overhead()
        );
        assert!(nanos < 150, "{nanos} ns");
        if cpu::thread_instructions().is_some() {
            assert!(instructions < 500, "{instructions} instructions");
        }
    }

    #[test]
    fn case_budget_is_in_microseconds() {
        assert_eq!(
            Case::new("c", 1500, |_| {}).budget,
            Duration::from_micros(1500)
        );
    }
}
