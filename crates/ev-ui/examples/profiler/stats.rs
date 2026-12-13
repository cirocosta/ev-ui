//! The timeline is chronological. Flame widths sum the same frames by
//! scope, preserving the uninstrumented part of each parent.

use crate::record::{Heap, History, Interaction, Outcome, Sample, Scope};
use std::collections::BTreeMap;

pub struct Action {
    pub kind: Interaction,
    pub count: usize,
    pub input_us: [f64; 2],
    pub callback_us: [f64; 2],
    pub input_heap: Option<Heap>,
}

impl Action {
    pub fn heap_columns(&self) -> [String; 2] {
        match self.input_heap {
            Some(heap) => [heap.requests.to_string(), heap.bytes.to_string()],
            None => ["—".into(), "—".into()],
        }
    }
}

/// Keep this aggregation off the frame path. Heap totals require a
/// measurement for every occurrence, including allocation-free events.
pub fn actions(history: &History) -> impl Iterator<Item = Action> {
    let mut groups = BTreeMap::<_, Vec<&Sample>>::new();
    for sample in &history.samples {
        if let Some(kind) = sample.interaction {
            groups.entry(kind).or_default().push(sample);
        }
    }
    groups.into_iter().map(|(kind, mut samples)| {
        let count = samples.len();
        let mut ranks = |get: fn(&Sample) -> u64| {
            samples.sort_unstable_by_key(|s| get(s));
            [50, 95].map(|p| get(samples[(count * p).div_ceil(100) - 1]) as f64 / 1000.)
        };
        Action {
            kind,
            count,
            input_us: ranks(|s| s.input_ns),
            callback_us: ranks(Sample::elapsed),
            input_heap: samples.iter().try_fold(Heap::default(), |mut sum, sample| {
                let measured = sample.input_heap?;
                sum.requests += measured.requests;
                sum.bytes += measured.bytes;
                Some(sum)
            }),
        }
    })
}

/// a time difference in microseconds at the scope table's precision
pub struct DeltaUs(pub f64);

impl DeltaUs {
    pub fn rounds_to_zero(&self) -> bool {
        self.0.abs() < 0.005
    }
}

impl std::fmt::Display for DeltaUs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let width = f.width().unwrap_or(0);
        if self.rounds_to_zero() {
            write!(f, "{:>width$}", "0.00")
        } else {
            write!(f, "{:+width$.2}", self.0)
        }
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Summary {
    pub count: usize,
    pub total: [u64; Scope::ALL.len()],
    pub p50: u64,
    pub p95: u64,
    pub p99: u64,
    pub peak: u64,
    pub worst: u64,
    pub over: usize,
    pub skipped: usize,
    pub failed: usize,
    pub allocs: u64,
    pub bytes: u64,
    pub instructions: u64,
    pub instances: u64,
    pub draws: u64,
    pub input_ns: u64,
}

impl Summary {
    pub fn of<'a>(samples: impl Iterator<Item = &'a Sample>, scratch: &mut Vec<u64>) -> Self {
        scratch.clear();
        let mut stats = Self::default();
        for sample in samples {
            let ns = sample.elapsed();
            scratch.push(ns);
            if ns >= stats.peak {
                stats.peak = ns;
                stats.worst = sample.number;
            }
            for (sum, n) in stats.total.iter_mut().zip(sample.ns) {
                *sum += n;
            }
            stats.over += usize::from(sample.interval_ns > 0 && ns > sample.interval_ns);
            if sample.presentation == Outcome::Failed {
                stats.failed += 1;
            } else if !sample.submitted() {
                stats.skipped += 1;
            }
            stats.allocs += sample.allocs;
            stats.bytes += sample.bytes;
            stats.instructions += sample.instructions;
            stats.instances += u64::from(sample.instances);
            stats.draws += u64::from(sample.draws);
            stats.input_ns += sample.input_ns;
        }
        stats.count = scratch.len();
        if !scratch.is_empty() {
            scratch.sort_unstable();
            let rank = |pct: usize| scratch[(stats.count * pct).div_ceil(100) - 1];
            stats.p50 = rank(50);
            stats.p95 = rank(95);
            stats.p99 = rank(99);
        }
        stats
    }

    pub fn inclusive(&self, scope: Scope) -> u64 {
        self.total[scope as usize]
    }

    pub fn exclusive(&self, scope: Scope) -> u64 {
        let children = scope.children().iter().map(|&c| self.inclusive(c)).sum();
        self.inclusive(scope).saturating_sub(children)
    }

    pub fn mean(&self, ns: u64) -> f64 {
        ns as f64 / self.count.max(1) as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_deltas_show_a_sign_only_when_visible() {
        for value in [0., 0.0049, -0.0049] {
            assert_eq!(DeltaUs(value).to_string(), "0.00");
        }
        assert_eq!(format!("{:8}", DeltaUs(-0.004)), "    0.00");
        assert_eq!(format!("{:8}", DeltaUs(0.005)), "   +0.01");
        assert_eq!(DeltaUs(-0.005).to_string(), "-0.01");
    }

    #[test]
    fn measured_input_heap_distinguishes_zero_from_missing() {
        let mut history = History::new(4);
        for requests in [0, 1, 3] {
            history.push(Sample {
                interaction: Some(Interaction::Hover),
                input_heap: Some(Heap {
                    requests,
                    bytes: requests * 16,
                }),
                ..Sample::default()
            });
        }
        let group = actions(&history).next().unwrap();
        assert_eq!(group.heap_columns(), ["4", "64"]);
        history.push(Sample {
            interaction: Some(Interaction::Hover),
            ..Sample::default()
        });
        assert_eq!(actions(&history).next().unwrap().input_heap, None);
        assert_eq!(Heap::during(|| {}), Heap::default());
        let cost = Heap::during(|| drop(std::hint::black_box(Box::new(0u64))));
        assert_eq!(
            cost,
            Heap {
                requests: 1,
                bytes: 8
            }
        );
    }

    #[test]
    fn ranks_and_residuals_use_only_the_selected_samples() {
        let mut scratch = Vec::with_capacity(100);
        let samples: Vec<_> = (1..=101)
            .rev()
            .map(|number| Sample {
                number,
                ns: {
                    let mut ns = [0; Scope::ALL.len()];
                    ns[Scope::Frame as usize] = number * 10;
                    ns[Scope::Build as usize] = number;
                    ns[Scope::Paint as usize] = number * 6;
                    ns[Scope::Present as usize] = number;
                    ns[Scope::Timeline as usize] = number * 4;
                    ns
                },
                interval_ns: 950,
                ..Sample::default()
            })
            .collect();
        ev_gauge::alloc::arm_trap();
        let stats = Summary::of(samples[1..].iter(), &mut scratch);
        assert_eq!(ev_gauge::alloc::take_trap(), None);
        assert_eq!(
            [stats.p50, stats.p95, stats.p99, stats.peak],
            [500, 950, 990, 1000]
        );
        assert_eq!(stats.worst, 100);
        assert_eq!(stats.over, 5);
        assert_eq!(stats.exclusive(Scope::Paint), 10100);
        assert_eq!(stats.exclusive(Scope::Frame), 10100);
        assert_eq!(
            Scope::ALL.map(|s| stats.exclusive(s)).iter().sum::<u64>(),
            stats.inclusive(Scope::Frame)
        );
        assert_eq!(Summary::of(samples[..1].iter(), &mut scratch).p95, 1010);
        assert_eq!(Summary::of([].iter(), &mut scratch).count, 0);
    }
}
