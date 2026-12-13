//! diagnose expensive callbacks on the same scope tree as frame replay.

use super::{PRIVACY, screenshot};
use crate::record::{Sample, Scope};
use crate::stats::{DeltaUs, Summary};
use crate::trace::Trace;
use std::cmp::Reverse;
use std::fmt::Write;

struct Group {
    stats: Summary,
    max_allocs: u64,
    max_bytes: u64,
}

impl Group {
    fn new(samples: &[&Sample]) -> Self {
        Self {
            stats: Summary::of(samples.iter().copied(), &mut Vec::new()),
            max_allocs: samples.iter().map(|s| s.allocs).max().unwrap_or(0),
            max_bytes: samples.iter().map(|s| s.bytes).max().unwrap_or(0),
        }
    }

    fn mean_us(&self, scope: Scope) -> f64 {
        self.stats.mean(self.stats.exclusive(scope)) / 1000.
    }

    fn allocations(&self, out: &mut String, run: &str, group: &str) {
        let s = &self.stats;
        writeln!(
            out,
            "| {run} | {group} | {} | {:.2} | {} | {:.2} | {} |",
            s.count,
            s.mean(s.allocs),
            self.max_allocs,
            s.mean(s.bytes),
            self.max_bytes
        )
        .unwrap();
    }
}

struct Callbacks {
    all: Group,
    slow: Group,
    over: [usize; 2],
}

impl Callbacks {
    fn new(trace: &Trace) -> Self {
        let mut samples: Vec<_> = trace.history.samples.iter().collect();
        let all = Group::new(&samples);
        let over =
            [8_330_000, 16_670_000].map(|ns| samples.iter().filter(|s| s.elapsed() > ns).count());
        let n = samples.len().div_ceil(20);
        samples.sort_unstable_by_key(|s| (Reverse(s.elapsed()), s.number));
        Self {
            all,
            slow: Group::new(&samples[..n]),
            over,
        }
    }

    fn timings(&self, out: &mut String, run: &str, scale: f64) {
        let s = &self.all.stats;
        let [p50, p95, p99, max] = [s.p50, s.p95, s.p99, s.peak].map(|ns| ns as f64 / scale);
        let [eight, sixteen] = self.over;
        writeln!(out, "| {run} | {} | {p50:.3} | {p95:.3} | {p99:.3} | {max:.3} | {eight} | {sixteen} | {} | {} |",
            s.count, s.skipped, s.failed).unwrap();
    }
}

fn duration(ns: u64) -> String {
    match ns {
        0..1_000 => format!("{ns} ns"),
        1_000..1_000_000 => format!("{:.3} us", ns as f64 / 1e3),
        _ => format!("{:.3} ms", ns as f64 / 1e6),
    }
}

fn interactions(out: &mut String, trace: &Trace) {
    let groups: Vec<_> = crate::stats::actions(&trace.history).collect();
    let Some(slowest) = groups
        .iter()
        .max_by(|a, b| a.input_us[1].total_cmp(&b.input_us[1]))
    else {
        return;
    };
    out.push_str("\n## Explorer interactions (us)\n\n");
    writeln!(out, "**{:?}** had the highest input p95 at {:.2} us across {} events. Input runs before the frame callback. Heap columns total Rust requests and bytes while dispatching each action. A dash means coverage is incomplete.\n", slowest.kind,slowest.input_us[1],slowest.count).unwrap();
    out.push_str("| Action | Events | Input p50 | Input p95 | Frame p50 | Frame p95 | Input requests | Input bytes |\n");
    out.push_str("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n");
    for action in groups {
        let [i50, i95] = action.input_us;
        let [f50, f95] = action.callback_us;
        let [requests, bytes] = action.heap_columns();
        writeln!(
            out,
            "| {:?} | {} | {i50:.2} | {i95:.2} | {f50:.2} | {f95:.2} | {requests} | {bytes} |",
            action.kind, action.count
        )
        .unwrap();
    }
}

/// the caller checks any baseline with `Trace::baseline` before rendering.
pub fn frames(after: &Trace, before: Option<&Trace>, image: Option<&str>) -> String {
    let mut out = format!("# Frame profile · {:?}\n\n", after.backend);
    let current = Callbacks::new(after);
    let prior = before.map(Callbacks::new);
    let now = if prior.is_some() { "After" } else { "Profile" };
    let mut scopes = Scope::ALL;
    scopes.sort_by_key(|&scope| Reverse(current.slow.stats.exclusive(scope)));
    let top = scopes[0];
    let p95 = current.all.stats.p95;
    write!(out, "The p95 callback took **{}**", duration(p95)).unwrap();
    if let Some(old) = &prior {
        let previous = old.all.stats.p95;
        if p95 == previous {
            out.push_str(" (unchanged)");
        } else {
            let sign = if p95 > previous { '+' } else { '-' };
            let delta = duration(p95.abs_diff(previous));
            write!(out, " ({sign}{delta} vs before)").unwrap();
        }
    }
    out.push_str(".\n");
    if current.slow.stats.exclusive(top) > 0 {
        writeln!(out, "**{top:?}** had the highest mean self time in the slowest 5% ({:.2} us per callback vs {:.2} us overall).",
            current.slow.mean_us(top), current.all.mean_us(top)).unwrap();
    }

    // Use one scale for both rows, even across the millisecond boundary.
    let (unit, scale) = if current.all.stats.p50 < 1_000_000
        || prior
            .as_ref()
            .is_some_and(|old| old.all.stats.p50 < 1_000_000)
    {
        ("us", 1e3)
    } else {
        ("ms", 1e6)
    };
    writeln!(out, "\n## Callback duration ({unit})\n").unwrap();
    out.push_str(
        "| Run | Callbacks | p50 | p95 | p99 | Max | >8.33 ms | >16.67 ms | Skipped | Failed |\n",
    );
    out.push_str("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n");
    if let Some(old) = &prior {
        old.timings(&mut out, "Before", scale);
    }
    current.timings(&mut out, now, scale);
    out.push_str("\nPercentiles use nearest ranks across all callbacks, including skipped and failed presentations. \
        Threshold columns count callbacks strictly over each duration. \
        Callback time alone cannot establish display FPS or GPU time.\n");

    if after.backend.explorer() {
        interactions(&mut out, after);
    }
    out.push_str("\n## Self time per callback (us)\n\n");
    writeln!(out, "Each run uses its slowest 5% of callbacks, rounded up. Ties favor the earlier frame number. \
        The current slow group includes **{} of {}** callbacks. Self time excludes measured children.\n",
        current.slow.stats.count, current.all.stats.count).unwrap();
    if prior.is_some() {
        out.push_str(
            "| Scope | Before all | Before slow | After all | After slow | Slow change |\n",
        );
        out.push_str("| --- | ---: | ---: | ---: | ---: | ---: |\n");
    } else {
        out.push_str("| Scope | All | Slow | Slow minus all |\n| --- | ---: | ---: | ---: |\n");
    }
    for scope in scopes {
        if after.backend.explorer() && scope as usize >= Scope::Analyze as usize {
            continue;
        }
        let all = current.all.mean_us(scope);
        let slow = current.slow.mean_us(scope);
        if let Some(old) = &prior {
            let previous = old.slow.mean_us(scope);
            writeln!(
                out,
                "| {scope:?} | {:.2} | {previous:.2} | {all:.2} | {slow:.2} | {} |",
                old.all.mean_us(scope),
                DeltaUs(slow - previous)
            )
            .unwrap();
        } else {
            writeln!(
                out,
                "| {scope:?} | {all:.2} | {slow:.2} | {} |",
                DeltaUs(slow - all)
            )
            .unwrap();
        }
    }

    out.push_str("\n## Rust heap per callback\n\n");
    out.push_str(
        "| Run | Set | Callbacks | Mean requests | Max requests | Mean bytes | Max bytes |\n",
    );
    out.push_str("| --- | --- | ---: | ---: | ---: | ---: | ---: |\n");
    if let Some(old) = &prior {
        old.all.allocations(&mut out, "Before", "All");
        old.slow.allocations(&mut out, "Before", "Slow");
    }
    current.all.allocations(&mut out, now, "All");
    current.slow.allocations(&mut out, now, "Slow");
    screenshot(&mut out, image, "Frame replay");
    out.push_str(PRIVACY);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::{History, Outcome};
    use crate::trace::Backend;

    #[test]
    fn explorer_reports_input_separately_and_keeps_unknown_heap_cost() {
        use crate::record::Interaction;
        let mut history = History::new(3);
        for (action, input_ns) in [
            (Interaction::Range, 217_000),
            (Interaction::Hover, 0),
            (Interaction::Range, 39_000),
        ] {
            let mut sample = Sample {
                interaction: Some(action),
                input_ns,
                ..Sample::default()
            };
            sample.ns[Scope::Frame as usize] = 7_000;
            history.push(sample);
        }
        let after = Trace {
            backend: Backend::ExplorerNull,
            history,
        };
        let md = frames(&after, None, None);
        assert!(md.contains("| Range | 2 | 39.00 | 217.00 | 7.00 | 7.00 | — | — |"));
        assert!(md.contains("| Hover | 1 | 0.00 | 0.00 | 7.00 | 7.00 | — | — |"));
        assert!(md.contains("**Range**"));
        assert!(!md.contains("| Analyze |"));
    }

    #[test]
    fn frame_report_preserves_sub_microsecond_p95_changes() {
        let trace = |ns| {
            let mut sample = Sample::default();
            sample.ns[Scope::Frame as usize] = ns;
            let mut history = History::new(1);
            history.push(sample);
            Trace {
                backend: Backend::Null,
                history,
            }
        };
        let before = trace(15_375);
        let after = trace(15_167);
        let md = frames(&after, Some(&before), None);
        assert!(md.contains("**15.167 us** (-208 ns vs before)"));
        assert!(md.contains("Callback duration (us)"));
        assert!(md.contains("| Before | 1 | 15.375 | 15.375 |"));
        assert!(md.contains("| After | 1 | 15.167 | 15.167 |"));
        assert!(md.contains("| >8.33 ms | >16.67 ms |"));
        let md = frames(&before, Some(&after), None);
        assert!(md.contains("+208 ns vs before"));
        assert!(frames(&before, Some(&before), None).contains("unchanged"));
        assert!(frames(&trace(999), None, None).contains("**999 ns**"));

        let md = frames(&trace(1_000_000), Some(&trace(999_999)), None);
        assert!(md.contains("**1.000 ms** (+1 ns vs before)"));
        assert!(md.contains("| Before | 1 | 999.999 |"));
        assert!(md.contains("| After | 1 | 1000.000 |"));
        // the scope table rounds to hundredths of a microsecond
        assert!(!md.contains("| +0.00 |"));
        assert!(!frames(&trace(999_999), Some(&trace(1_000_000)), None).contains("| -0.00 |"));
        assert!(!frames(&before, None, None).contains("| +0.00 |"));
    }

    #[test]
    fn frame_thresholds_use_all_callbacks_and_ties_choose_earlier_frames() {
        let mut history = History::new(21);
        for number in 1..=21 {
            let mut s = Sample {
                number,
                allocs: number,
                bytes: number * 100,
                viewport: [1320., 820., 2.],
                presentation: match number {
                    1 => Outcome::Covered,
                    2 => Outcome::Failed,
                    _ => Outcome::Submitted,
                },
                ..Sample::default()
            };
            s.ns[Scope::Frame as usize] = match number {
                1..=15 => 1_000_000,
                16 => 8_330_000,
                17 => 8_330_001,
                18 => 16_670_000,
                _ => 17_000_000,
            };
            if matches!(number, 19 | 20) {
                s.ns[Scope::Layout as usize] = 12_000_000;
            }
            history.push(s);
        }
        let after = Trace {
            backend: Backend::AppKit,
            history,
        };
        let md = frames(&after, None, None);
        assert!(md.contains("| Profile | 21 | 1.000 | 17.000 | 17.000 | 17.000 | 5 | 3 | 1 | 1 |"));
        assert!(md.contains("| Layout | 1142.86 | 12000.00 | +10857.14 |"));
        assert!(md.contains("| Profile | All | 21 | 11.00 | 21 | 1100.00 | 2100 |"));
        assert!(md.contains("| Profile | Slow | 2 | 19.50 | 20 | 1950.00 | 2000 |"));
        assert!(!md.contains("!["));

        let mut history = History::new(1);
        let mut s = after.history.samples[3];
        s.ns[Scope::Frame as usize] = 2_000_000;
        s.ns[Scope::Layout as usize] = 1_000_000;
        history.push(s);
        let before = Trace {
            backend: Backend::AppKit,
            history,
        };
        before.baseline(after.backend, &after.history).unwrap();
        let md = frames(&after, Some(&before), Some("profile.png"));
        assert!(md.contains("+15.000 ms vs before"));
        assert!(md.contains("| Layout | 1000.00 | 1000.00 | 1142.86 | 12000.00 | +11000.00 |"));
        assert!(md.contains("](profile.png)](profile.png)"));
    }
}
