//! Samples and their statistics.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// 8.333 ms: a frame at 120 Hz.
const FRAME_120_NS: u64 = 8_333_000;
/// 16.667 ms: a frame at 60 Hz.
const FRAME_60_NS: u64 = 16_667_000;

/// One measurement of one unit of work (a frame, an applied batch).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sample {
    /// Wall time.
    pub nanos: u64,
    /// Heap allocations on the measuring thread (0 if the counting
    /// allocator is not installed).
    pub allocs: u64,
    /// Bytes requested by those allocations.
    pub alloc_bytes: u64,
    /// Retired instructions on the measuring thread (0 if unavailable).
    pub instructions: u64,
}

/// the best round supplies p50, p95, `samples` and notes. p99, max
/// and both over-threshold counts span all `pooled_samples` from the
/// timed rounds. each sample measures the case's unit of work, which
/// may be a frame or a batch.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Stats {
    pub p50_ns: u64,
    pub p95_ns: u64,
    /// The 99th percentile of every sample of every timed round.
    pub p99_ns: u64,
    /// The slowest sample of any timed round.
    pub max_ns: u64,
    /// Samples of the best round.
    pub samples: u64,
    /// samples across all timed rounds, excluding warm-up. zero means
    /// the baseline predates this count and the denominator is unknown.
    #[serde(default)]
    pub pooled_samples: u64,
    /// Samples over 8.333 ms in all timed rounds.
    pub over_8ms: u64,
    /// Samples over 16.667 ms in all timed rounds.
    pub over_16ms: u64,
    /// Median allocations per sample over all timed rounds.
    pub allocs: u64,
    /// The most allocations in one sample of any timed round.
    #[serde(default)]
    pub allocs_max: u64,
    /// Allocations summed over every sample of every timed round.
    #[serde(default)]
    pub allocs_total: u64,
    pub alloc_bytes: u64,
    pub instructions: u64,
    pub notes: BTreeMap<String, f64>,
}

/// What one round of a case recorded.
#[derive(Debug, Default)]
pub(crate) struct Round {
    pub samples: Vec<Sample>,
    pub notes: BTreeMap<&'static str, f64>,
}

/// Nearest-rank percentile of ascending `sorted`; `pct` is 1 to 100.
pub(crate) fn percentile(sorted: &[u64], pct: u64) -> u64 {
    let Some(last) = sorted.len().checked_sub(1) else {
        return 0;
    };
    let rank = (pct * sorted.len() as u64).div_ceil(100).max(1);
    let index = usize::try_from(rank - 1).unwrap_or(last);
    sorted[index.min(last)]
}

/// The middle value; the upper one for an even count.
pub(crate) fn median(mut values: Vec<u64>) -> u64 {
    values.sort_unstable();
    values.get(values.len() / 2).copied().unwrap_or(0)
}

/// Timing of one round, with the rest zero.
fn timing(samples: &[Sample]) -> Stats {
    let mut nanos: Vec<u64> = samples.iter().map(|s| s.nanos).collect();
    nanos.sort_unstable();
    Stats {
        p50_ns: percentile(&nanos, 50),
        p95_ns: percentile(&nanos, 95),
        p99_ns: percentile(&nanos, 99),
        max_ns: nanos.last().copied().unwrap_or(0),
        samples: nanos.len() as u64,
        pooled_samples: nanos.len() as u64,
        over_8ms: nanos.iter().filter(|&&n| n > FRAME_120_NS).count() as u64,
        over_16ms: nanos.iter().filter(|&&n| n > FRAME_60_NS).count() as u64,
        allocs: 0,
        allocs_max: 0,
        allocs_total: 0,
        alloc_bytes: 0,
        instructions: 0,
        notes: BTreeMap::new(),
    }
}

/// Stats of a case: p50 and p95 from the round with the lowest p95 (the
/// first on a tie), and its notes. The tail is not the best round's: p99,
/// max, threshold counts and allocation extremes span every timed
/// round, so a hitch in a discarded round still shows (a clean round
/// must not hide a recurring one from the gate). Allocation counts are
/// medians over every sample of every round.
/// `None` when no round recorded a sample.
pub(crate) fn summarize(rounds: &[Round]) -> Option<Stats> {
    let best = rounds
        .iter()
        .filter(|r| !r.samples.is_empty())
        .map(|r| (timing(&r.samples), r))
        .reduce(|best, next| {
            if next.0.p95_ns < best.0.p95_ns {
                next
            } else {
                best
            }
        })?;
    let (mut stats, round) = best;
    let all = || rounds.iter().flat_map(|r| &r.samples);
    let mut pooled: Vec<u64> = all().map(|s| s.nanos).collect();
    pooled.sort_unstable();
    stats.pooled_samples = pooled.len() as u64;
    stats.p99_ns = percentile(&pooled, 99);
    stats.max_ns = pooled.last().copied().unwrap_or(0);
    stats.over_8ms = all().filter(|s| s.nanos > FRAME_120_NS).count() as u64;
    stats.over_16ms = all().filter(|s| s.nanos > FRAME_60_NS).count() as u64;
    stats.allocs = median(all().map(|s| s.allocs).collect());
    stats.allocs_max = all().map(|s| s.allocs).max().unwrap_or(0);
    stats.allocs_total = all().map(|s| s.allocs).sum();
    stats.alloc_bytes = median(all().map(|s| s.alloc_bytes).collect());
    stats.instructions = median(all().map(|s| s.instructions).collect());
    stats.notes = round
        .notes
        .iter()
        .map(|(name, value)| ((*name).to_string(), *value))
        .collect();
    Some(stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(nanos: u64, allocs: u64) -> Sample {
        Sample {
            nanos,
            allocs,
            ..Sample::default()
        }
    }

    fn round(nanos: &[u64]) -> Round {
        Round {
            samples: nanos.iter().map(|&n| sample(n, 0)).collect(),
            ..Round::default()
        }
    }

    #[test]
    fn percentile_is_nearest_rank() {
        let v: Vec<u64> = (1..=100).collect();
        assert_eq!(percentile(&v, 50), 50);
        assert_eq!(percentile(&v, 95), 95);
        assert_eq!(percentile(&v, 99), 99);
        assert_eq!(percentile(&[7], 95), 7);
        assert_eq!(percentile(&[1, 2, 3, 4], 50), 2);
        assert_eq!(percentile(&[1, 2, 3, 4], 95), 4);
        assert_eq!(percentile(&[], 95), 0);
    }

    #[test]
    fn median_takes_upper_middle() {
        assert_eq!(median(vec![5, 1, 3]), 3);
        assert_eq!(median(vec![4, 1, 3, 2]), 3);
        assert_eq!(median(vec![]), 0);
    }

    #[test]
    fn best_round_has_lowest_p95() {
        let slow = round(&[100, 100, 900]);
        let fast = round(&[100, 100, 200]);
        let stats = summarize(&[slow, fast]).unwrap();
        assert_eq!(stats.p95_ns, 200);
        assert_eq!(stats.samples, 3);
    }

    #[test]
    fn max_and_frame_counts_span_all_rounds() {
        let slow = round(&[100, 100, 20_000_000]);
        let fast = round(&[100, 100, 9_000_000]);
        let stats = summarize(&[slow, fast]).unwrap();
        // p95 comes from the fast round, the hitch from the slow one.
        assert_eq!(stats.p95_ns, 9_000_000);
        assert_eq!(stats.max_ns, 20_000_000);
        assert_eq!(stats.over_8ms, 2);
        assert_eq!(stats.over_16ms, 1);
    }

    #[test]
    fn the_tail_spans_all_rounds_and_the_best_round_keeps_p50_and_p95() {
        // 200 samples a round. The hitch round has 6 samples of 30 ms (3%
        // of its samples, 1.5% of the pool), so the pool's p99 is a hitch;
        // the clean round has the lowest p95.
        let mut hitchy = vec![1_000_000; 194];
        hitchy.extend([30_000_000; 6]);
        let mut clean = vec![900_000; 199];
        clean.push(1_100_000);
        // the hitch round goes first and is discarded as not the best.
        let stats = summarize(&[round(&hitchy), round(&clean)]).unwrap();
        assert_eq!(stats.p50_ns, 900_000, "p50 from the best round");
        assert_eq!(stats.p95_ns, 900_000, "p95 from the best round");
        assert_eq!(stats.samples, 200);
        assert_eq!(stats.max_ns, 30_000_000, "max from every round");
        assert_eq!(stats.p99_ns, 30_000_000, "p99 from every round");
        // the best round alone would say otherwise.
        assert_eq!(timing(&round(&clean).samples).p99_ns, 900_000);
        assert_eq!(stats.over_16ms, 6);
    }

    #[test]
    fn allocation_extremes_span_all_rounds() {
        let a = Round {
            samples: vec![sample(1, 0), sample(1, 0)],
            ..Round::default()
        };
        let b = Round {
            samples: vec![sample(9, 7), sample(9, 0), sample(9, 2)],
            ..Round::default()
        };
        let stats = summarize(&[a, b]).unwrap();
        assert_eq!(stats.allocs, 0);
        assert_eq!(stats.allocs_max, 7);
        assert_eq!(stats.allocs_total, 9);
    }

    #[test]
    fn frame_counts_use_strict_thresholds() {
        let r = round(&[8_333_000, 8_333_001, 16_667_000, 16_667_001]);
        let stats = summarize(&[r]).unwrap();
        assert_eq!(stats.over_8ms, 3);
        assert_eq!(stats.over_16ms, 1);
    }

    #[test]
    fn counts_are_medians_over_all_rounds() {
        let a = Round {
            samples: vec![sample(1, 10), sample(1, 10)],
            ..Round::default()
        };
        let b = Round {
            samples: vec![sample(9, 500), sample(9, 10)],
            ..Round::default()
        };
        // allocs 10, 10, 10, 500: the median ignores the outlier.
        assert_eq!(summarize(&[a, b]).unwrap().allocs, 10);
    }

    #[test]
    fn notes_come_from_the_best_round() {
        let mut slow = round(&[900]);
        slow.notes.insert("rate", 1.0);
        let mut fast = round(&[100]);
        fast.notes.insert("rate", 2.0);
        let stats = summarize(&[slow, fast]).unwrap();
        assert_eq!(stats.notes["rate"], 2.0);
    }

    #[test]
    fn no_samples_is_none() {
        assert!(summarize(&[]).is_none());
        assert!(summarize(&[Round::default()]).is_none());
    }
}
