//! The rules that decide whether a case passed, against its baseline
//! entry and its budget.

use crate::stats::Stats;

/// Slower than baseline by more than this share of it ...
const SLOWER_PERCENT: u64 = 30;
/// ... and by more than this many nanoseconds.
const SLOWER_FLOOR_NS: u64 = 20_000;
/// A max this many times the baseline max ...
const MAX_FACTOR: u64 = 2;
/// ... and this much over it.
const MAX_FLOOR_NS: u64 = 1_000_000;
/// minimum timed population for both MAX and TAIL.
const TAIL_MIN_SAMPLES: u64 = 20;
/// A pooled p99 over this many times the budget is a recurring hitch
/// the p95 does not show.
const TAIL_FACTOR: u64 = 4;
/// Allocation growth beyond this percent ...
const ALLOCS_PERCENT: u64 = 1;
/// ... and this many allocations, unless the baseline median is zero.
const ALLOCS_FLOOR: u64 = 2;
/// A max allocation count this many times the baseline max ...
const ALLOCS_MAX_FACTOR: u64 = 2;
/// ... and this many over it is a new burst.
const ALLOCS_MAX_FLOOR: u64 = 8;
/// Instruction growth beyond this percent ...
const INSTR_PERCENT: u64 = 10;
/// ... and this many instructions.
const INSTR_FLOOR: u64 = 20_000;

/// What this run can measure and how busy the machine is.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Env {
    pub counting: bool,
    pub instructions: bool,
    /// Under load, baseline timing comparisons and the pooled tail only warn.
    pub loaded: bool,
}

/// One rule that tripped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Finding {
    Slower,
    Max,
    /// The p99 of every timed round is over [`TAIL_FACTOR`] times the budget.
    Tail,
    OverBudget,
    Allocs,
    /// An allocation in a case declared allocation-free.
    ZeroAlloc,
    Instr,
}

impl Finding {
    fn word(self) -> &'static str {
        match self {
            Self::Slower => "SLOWER",
            Self::Max => "MAX",
            Self::Tail => "TAIL",
            Self::OverBudget => "OVER BUDGET",
            Self::Allocs | Self::ZeroAlloc => "ALLOCS",
            Self::Instr => "INSTR",
        }
    }

    fn warning_word(self) -> &'static str {
        match self {
            Self::Slower => "warn:slower",
            Self::Tail => "warn:tail",
            _ => "warn:max",
        }
    }
}

/// The verdict on one case.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Outcome {
    pub failures: Vec<Finding>,
    pub warnings: Vec<Finding>,
    pub new: bool,
    /// The case only reports; no rule was applied.
    pub reported: bool,
    /// Extra text for the report, such as how many samples allocated.
    pub detail: Option<String>,
}

/// What a case declares and what its timed samples did, besides `Stats`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Declared {
    pub zero_alloc: bool,
    /// timed samples with a non-zero allocation count.
    pub allocating: u64,
    /// Nothing is checked: see `Case::report_only`.
    pub report_only: bool,
}

impl Outcome {
    pub fn failed(&self) -> bool {
        !self.failures.is_empty()
    }

    /// The report's result word: failures first, then warnings.
    pub fn word(&self) -> String {
        let words: Vec<&str> = if self.failed() {
            self.failures.iter().map(|f| f.word()).collect()
        } else {
            self.warnings.iter().map(|f| f.warning_word()).collect()
        };
        match (words.is_empty(), self.new) {
            _ if self.reported => "report".into(),
            (false, _) => words.join(","),
            (true, true) => "new".into(),
            (true, false) => "ok".into(),
        }
    }
}

/// Checks `stats` against its budget and, when there is one, `base`.
pub(crate) fn compare(
    stats: &Stats,
    base: Option<&Stats>,
    budget_ns: u64,
    declared: Declared,
    env: Env,
) -> Outcome {
    let mut out = Outcome {
        new: base.is_none(),
        reported: declared.report_only,
        ..Outcome::default()
    };
    if declared.report_only {
        return out;
    }
    // keep the absolute p95 budget binding even on a busy machine.
    let timing = if env.loaded {
        &mut out.warnings
    } else {
        &mut out.failures
    };
    let enough_samples = stats.pooled_samples >= TAIL_MIN_SAMPLES;
    if let Some(base) = base {
        if stats.p95_ns * 100 > base.p95_ns * (100 + SLOWER_PERCENT)
            && stats.p95_ns > base.p95_ns + SLOWER_FLOOR_NS
        {
            timing.push(Finding::Slower);
        }
        if enough_samples
            && stats.max_ns > base.max_ns * MAX_FACTOR
            && stats.max_ns > base.max_ns + MAX_FLOOR_NS
        {
            timing.push(Finding::Max);
        }
    }
    // the budget is for p95; the tail may be 4 times it.
    if enough_samples && stats.p99_ns > budget_ns.saturating_mul(TAIL_FACTOR) {
        timing.push(Finding::Tail);
    }
    if stats.p95_ns > budget_ns {
        out.failures.push(Finding::OverBudget);
    }
    if env.counting && declared.zero_alloc && stats.allocs_max > 0 {
        out.failures.push(Finding::ZeroAlloc);
        out.detail = Some(format!(
            "zero_alloc: {} of {} samples allocated, max {}",
            declared.allocating, stats.pooled_samples, stats.allocs_max
        ));
    }
    if let Some(base) = base {
        if env.counting && allocs_grew(stats, base) && !out.failures.contains(&Finding::ZeroAlloc) {
            out.failures.push(Finding::Allocs);
        }
        if env.instructions
            && stats.instructions != 0
            && base.instructions != 0
            && stats.instructions * 100 > base.instructions * (100 + INSTR_PERCENT)
            && stats.instructions > base.instructions + INSTR_FLOOR
        {
            out.failures.push(Finding::Instr);
        }
    }
    out
}

/// The median grew, or the max shows a new burst. Any growth from a
/// zero median counts; an old baseline without a max falls back to its
/// median.
fn allocs_grew(stats: &Stats, base: &Stats) -> bool {
    let floor = if base.allocs == 0 { 0 } else { ALLOCS_FLOOR };
    let median = stats.allocs * 100 > base.allocs * (100 + ALLOCS_PERCENT)
        && stats.allocs > base.allocs + floor;
    let base_max = base.allocs_max.max(base.allocs);
    let burst = stats.allocs_max > base_max * ALLOCS_MAX_FACTOR
        && stats.allocs_max > base_max + ALLOCS_MAX_FLOOR;
    median || burst
}

#[allow(clippy::cast_precision_loss)] // counts are far below 2^52
/// Percent change from `base` to `now`; `None` when `base` is zero.
pub(crate) fn percent_change(now: u64, base: u64) -> Option<f64> {
    (base != 0).then(|| (now as f64 - base as f64) * 100.0 / base as f64)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn stats() -> Stats {
        Stats {
            p50_ns: 100_000,
            p95_ns: 200_000,
            p99_ns: 250_000,
            max_ns: 300_000,
            samples: 100,
            pooled_samples: 300,
            over_8ms: 0,
            over_16ms: 0,
            allocs: 100,
            allocs_max: 100,
            allocs_total: 0,
            alloc_bytes: 1000,
            instructions: 1_000_000,
            notes: BTreeMap::new(),
        }
    }

    const CALM: Env = Env {
        counting: true,
        instructions: true,
        loaded: false,
    };
    const BUDGET: u64 = 10_000_000;

    fn run(edit: impl FnOnce(&mut Stats), env: Env) -> Outcome {
        let base = stats();
        let mut now = stats();
        edit(&mut now);
        compare(&now, Some(&base), BUDGET, Declared::default(), env)
    }

    #[test]
    fn report_only_skips_every_threshold() {
        let base = stats();
        let mut now = stats();
        now.p95_ns = BUDGET * 10;
        now.p99_ns = BUDGET * 10;
        now.max_ns = BUDGET * 20;
        now.allocs = 1000;
        now.allocs_max = 2000;
        now.instructions = 9_000_000;
        let declared = Declared {
            report_only: true,
            zero_alloc: true,
            allocating: 1,
        };
        for base in [Some(&base), None] {
            let out = compare(&now, base, BUDGET, declared, CALM);
            assert!(!out.failed());
            assert_eq!(out.warnings.len(), 0);
            assert_eq!(out.word(), "report");
        }
        // the same numbers fail when the case is not report-only.
        let out = compare(&now, Some(&base), BUDGET, Declared::default(), CALM);
        assert!(out.failed());
    }

    #[test]
    fn unchanged_is_ok() {
        let out = run(|_| {}, CALM);
        assert_eq!(out.word(), "ok");
    }

    #[test]
    fn slower_needs_percent_and_floor() {
        // +30% exactly: not more than 30%.
        assert!(!run(|s| s.p95_ns = 260_000, CALM).failed());
        assert!(run(|s| s.p95_ns = 260_001, CALM).failed());
        // +100% but under the 20 us floor.
        let tiny = |s: &mut Stats| s.p95_ns = 30_000;
        let mut base = stats();
        base.p95_ns = 15_000;
        let mut now = stats();
        tiny(&mut now);
        assert!(!compare(&now, Some(&base), BUDGET, Declared::default(), CALM).failed());
    }

    fn hitch_run(sizes: &[usize], env: Env) -> Outcome {
        use crate::stats::{Round, Sample, summarize};

        let clean = Sample {
            nanos: 100_000,
            ..Sample::default()
        };
        let mut rounds: Vec<_> = sizes
            .iter()
            .map(|&size| Round {
                samples: vec![clean; size],
                ..Round::default()
            })
            .collect();
        // leave the first round clean and inject one 20 ms hitch per later round.
        for round in &mut rounds[1..] {
            round.samples[0].nanos = 20_000_000;
        }
        let mut base = summarize(&rounds[..1]).unwrap();
        base.pooled_samples = 0; // a legacy baseline still supplies a usable max.
        let now = summarize(&rounds).unwrap();
        assert_eq!(now.samples, sizes[0] as u64);
        assert_eq!(now.pooled_samples, sizes.iter().sum::<usize>() as u64);
        assert_eq!(now.p95_ns, 100_000);
        assert_eq!(now.p99_ns, 20_000_000);
        assert_eq!(now.max_ns, 20_000_000);
        assert_eq!(now.over_8ms, sizes.len() as u64 - 1);
        assert_eq!(now.over_16ms, sizes.len() as u64 - 1);
        compare(&now, Some(&base), 200_000, Declared::default(), env)
    }

    #[test]
    fn a_short_clean_round_cannot_hide_pooled_hitches() {
        assert_eq!(hitch_run(&[19; 5], CALM).word(), "MAX,TAIL");
        let mut loaded = CALM;
        loaded.loaded = true;
        let busy = hitch_run(&[19; 5], loaded);
        assert!(!busy.failed());
        assert_eq!(busy.word(), "warn:max,warn:tail");
    }

    #[test]
    fn max_and_tail_need_twenty_pooled_samples() {
        assert_eq!(hitch_run(&[9, 10], CALM).word(), "ok");
        assert_eq!(hitch_run(&[9, 11], CALM).word(), "MAX,TAIL");
    }

    #[test]
    fn max_needs_samples_factor_and_floor() {
        assert_eq!(run(|s| s.max_ns = 2_000_000, CALM).word(), "MAX");
        assert!(!run(|s| s.max_ns = 1_300_000, CALM).failed());
        assert!(
            !run(
                |s| {
                    s.max_ns = 2_000_000;
                    s.samples = 19;
                    s.pooled_samples = 19;
                },
                CALM
            )
            .failed()
        );
    }

    #[test]
    fn a_tail_over_four_budgets_fails_as_tail_and_only_warns_under_load() {
        let tail = |s: &mut Stats| s.p99_ns = 4_000_001;
        let over = |env| {
            let mut now = stats();
            tail(&mut now);
            compare(&now, None, 1_000_000, Declared::default(), env)
        };
        let out = over(CALM);
        assert_eq!(out.word(), "TAIL");
        assert!(out.failed());
        let mut busy = CALM;
        busy.loaded = true;
        let out = over(busy);
        assert!(!out.failed());
        assert_eq!(out.word(), "warn:tail");
        // exactly four budgets passes; so does a tail with few samples.
        let mut now = stats();
        now.p99_ns = 4_000_000;
        assert!(!compare(&now, None, 1_000_000, Declared::default(), CALM).failed());
        now.p99_ns = 9_000_000;
        now.samples = 19;
        now.pooled_samples = 19;
        assert!(!compare(&now, None, 1_000_000, Declared::default(), CALM).failed());
    }

    #[test]
    fn budget_applies_without_baseline() {
        let out = compare(&stats(), None, 100_000, Declared::default(), CALM);
        assert_eq!(out.word(), "OVER BUDGET");
        assert_eq!(
            compare(&stats(), None, BUDGET, Declared::default(), CALM).word(),
            "new"
        );
    }

    #[test]
    fn allocs_need_percent_and_floor() {
        assert!(!run(|s| s.allocs = 101, CALM).failed());
        assert!(!run(|s| s.allocs = 102, CALM).failed());
        assert_eq!(run(|s| s.allocs = 103, CALM).word(), "ALLOCS");
    }

    fn quiet_base() -> Stats {
        let mut base = stats();
        base.allocs = 0;
        base.allocs_max = 0;
        base
    }

    fn against(base: &Stats, edit: impl FnOnce(&mut Stats), declared: Declared) -> Outcome {
        let mut now = base.clone();
        edit(&mut now);
        compare(&now, Some(base), BUDGET, declared, CALM)
    }

    #[test]
    fn growth_from_a_zero_median_fails() {
        let base = quiet_base();
        assert!(!against(&base, |_| {}, Declared::default()).failed());
        let out = against(&base, |s| s.allocs = 1, Declared::default());
        assert_eq!(out.word(), "ALLOCS");
    }

    #[test]
    fn burst_is_caught_by_the_max() {
        let mut base = stats();
        base.allocs = 2;
        base.allocs_max = 10;
        // twice the base max but not 8 over it, and 8 over but not twice.
        assert!(!against(&base, |s| s.allocs_max = 19, Declared::default()).failed());
        base.allocs_max = 100;
        assert!(!against(&base, |s| s.allocs_max = 200, Declared::default()).failed());
        // more than twice and more than 8 over.
        base.allocs_max = 10;
        let out = against(&base, |s| s.allocs_max = 40, Declared::default());
        assert_eq!(out.word(), "ALLOCS");
        // a burst against a zero max.
        let quiet = quiet_base();
        assert!(!against(&quiet, |s| s.allocs_max = 8, Declared::default()).failed());
        assert!(against(&quiet, |s| s.allocs_max = 9, Declared::default()).failed());
    }

    #[test]
    fn old_baseline_max_falls_back_to_its_median() {
        let mut base = stats();
        base.allocs_max = 0;
        assert!(!against(&base, |s| s.allocs_max = 150, Declared::default()).failed());
        assert!(against(&base, |s| s.allocs_max = 209, Declared::default()).failed());
    }

    #[test]
    fn zero_alloc_fails_on_one_allocating_sample_of_300() {
        let declared = Declared {
            zero_alloc: true,
            allocating: 1,
            ..Declared::default()
        };
        let base = quiet_base();
        let out = against(&base, |s| s.allocs_max = 1, declared);
        assert_eq!(out.word(), "ALLOCS");
        assert!(out.detail.unwrap().contains("1 of 300 samples"));
        // regardless of a baseline, and with a baseline that allows it.
        let mut noisy = stats();
        noisy.allocs_max = 5;
        let mut now = noisy.clone();
        now.allocs_max = 5;
        assert!(compare(&now, Some(&noisy), BUDGET, declared, CALM).failed());
        assert!(compare(&now, None, BUDGET, declared, CALM).failed());
        // under load too.
        let loaded = Env {
            loaded: true,
            ..CALM
        };
        assert!(compare(&now, None, BUDGET, declared, loaded).failed());
        // quiet samples pass.
        assert!(!against(&base, |_| {}, declared).failed());
        // without the declaration the same stats are not a failure.
        assert_eq!(
            compare(&now, None, BUDGET, Declared::default(), CALM).word(),
            "new"
        );
    }

    #[test]
    fn instructions_need_both_nonzero() {
        assert_eq!(run(|s| s.instructions = 1_200_000, CALM).word(), "INSTR");
        assert!(!run(|s| s.instructions = 1_100_000, CALM).failed());
        assert!(!run(|s| s.instructions = 0, CALM).failed());
    }

    #[test]
    fn missing_counters_skip_comparisons() {
        let env = Env {
            counting: false,
            instructions: false,
            loaded: false,
        };
        let out = run(
            |s| {
                s.allocs = 5000;
                s.instructions = 9_000_000;
            },
            env,
        );
        assert!(!out.failed());
    }

    #[test]
    fn load_relaxes_timing_comparisons_but_keeps_the_p95_budget() {
        let env = Env {
            loaded: true,
            ..CALM
        };
        let out = run(
            |s| {
                s.p95_ns = 400_000;
                s.max_ns = 5_000_000;
            },
            env,
        );
        assert!(!out.failed());
        assert_eq!(out.word(), "warn:slower,warn:max");
        // counts and budget still fail under load.
        assert!(run(|s| s.allocs = 500, env).failed());
        let over = compare(&stats(), None, 1, Declared::default(), env);
        assert_eq!(over.failures, [Finding::OverBudget]);
        assert_eq!(over.word(), "OVER BUDGET");
    }

    #[test]
    fn change_is_relative_to_baseline() {
        assert_eq!(percent_change(150, 100), Some(50.0));
        assert_eq!(percent_change(50, 100), Some(-50.0));
        assert_eq!(percent_change(5, 0), None);
    }
}
