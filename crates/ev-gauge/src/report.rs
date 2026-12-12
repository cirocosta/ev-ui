//! The text report.

use std::time::Duration;

use crate::compare::{Env, Outcome, percent_change};
use crate::stats::Stats;

/// Column titles; `ROW` cells follow the same order.
const HEADER: [&str; 17] = [
    "case", "p50", "p95", "p99", "max", "n_best", "n_pool", ">8ms", ">16ms", "base p95", "chg",
    "allocs", "d", "kinstr", "chg", "notes", "result",
];
/// printed under the table to identify each sample population.
pub(crate) const LEGEND: &str = "p50 and p95 use the best round (n_best). \
    p99, max and both threshold counts use all timed samples (n_pool). \
    TAIL means p99 exceeds 4x the budget.";

const NOTES: usize = HEADER.len() - 2;
const RESULT: usize = HEADER.len() - 1;
/// columns that read better left-aligned.
const LEFT: [usize; 3] = [0, NOTES, RESULT];

#[allow(clippy::cast_precision_loss)] // nanosecond counts here are far below 2^52
/// A duration with three significant digits in ns, us or ms.
pub(crate) fn duration(ns: u64) -> String {
    if ns < 1000 {
        return format!("{ns}ns");
    }
    let us = ns as f64 / 1e3;
    if sig3(us).1 < 1000.0 {
        return format!("{}us", sig3(us).0);
    }
    format!("{}ms", sig3(ns as f64 / 1e6).0)
}

/// `v` rounded to three significant digits, as text and as a number.
fn sig3(v: f64) -> (String, f64) {
    let decimals = |v: f64| -> usize { if v < 10.0 { 2 } else { usize::from(v < 100.0) } };
    let scale = 10f64.powi(i32::try_from(decimals(v)).unwrap_or(0));
    let rounded = (v * scale).round() / scale;
    // rounding 9.996 up to 10.00 would show four digits.
    let d = decimals(rounded);
    (format!("{rounded:.d$}"), rounded)
}

/// A signed percentage, or "-" when there is nothing to compare.
fn percent(now: u64, base: u64) -> String {
    percent_change(now, base).map_or_else(|| "-".into(), |p| format!("{p:+.1}%"))
}

fn signed(now: u64, base: u64) -> String {
    format!("{:+}", i128::from(now) - i128::from(base))
}

/// Cells of one case's report line.
pub(crate) fn row(
    name: &str,
    stats: &Stats,
    base: Option<&Stats>,
    outcome: &Outcome,
    env: Env,
) -> Vec<String> {
    let dash = || "-".to_string();
    let notes: Vec<String> = stats
        .notes
        .iter()
        .map(|(k, v)| format!("{k}={}", note_value(*v)))
        .chain(outcome.detail.clone())
        .collect();
    let (base_p95, p95_chg) = base.map_or((dash(), dash()), |b| {
        (duration(b.p95_ns), percent(stats.p95_ns, b.p95_ns))
    });
    let (allocs, allocs_chg) = if env.counting {
        (
            allocs_text(stats),
            base.map_or_else(dash, |b| signed(stats.allocs, b.allocs)),
        )
    } else {
        (dash(), dash())
    };
    let (instr, instr_chg) = if env.instructions {
        let chg = base
            .filter(|b| b.instructions != 0)
            .map_or_else(dash, |b| percent(stats.instructions, b.instructions));
        ((stats.instructions / 1000).to_string(), chg)
    } else {
        (dash(), dash())
    };
    vec![
        name.to_string(),
        duration(stats.p50_ns),
        duration(stats.p95_ns),
        duration(stats.p99_ns),
        duration(stats.max_ns),
        stats.samples.to_string(),
        stats.pooled_samples.to_string(),
        stats.over_8ms.to_string(),
        stats.over_16ms.to_string(),
        base_p95,
        p95_chg,
        allocs,
        allocs_chg,
        instr,
        instr_chg,
        notes.join(" "),
        outcome.word(),
    ]
}

/// The median allocations, with the max beside it when they differ.
fn allocs_text(stats: &Stats) -> String {
    if stats.allocs_max > stats.allocs {
        format!("{} (max {})", stats.allocs, stats.allocs_max)
    } else {
        stats.allocs.to_string()
    }
}

/// A row for a case that failed to produce stats.
pub(crate) fn error_row(name: &str, message: &str) -> Vec<String> {
    let mut cells = vec!["-".to_string(); HEADER.len()];
    cells[0] = name.to_string();
    cells[NOTES] = message.to_string();
    cells[RESULT] = "ERROR".into();
    cells
}

/// Short text for a note: integers plain, others three significant digits.
fn note_value(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{v:.0}")
    } else {
        format!("{v:.3}")
    }
}

/// Lays the header and `rows` out in aligned columns.
pub(crate) fn table(rows: &[Vec<String>]) -> String {
    let header: Vec<String> = HEADER.iter().map(|h| (*h).to_string()).collect();
    let all = std::iter::once(&header).chain(rows);
    let widths: Vec<usize> = (0..HEADER.len())
        .map(|c| all.clone().map(|r| r[c].chars().count()).max().unwrap_or(0))
        .collect();
    let mut out = String::new();
    for r in std::iter::once(&header).chain(rows) {
        let cells: Vec<String> = r
            .iter()
            .enumerate()
            .map(|(c, cell)| {
                if LEFT.contains(&c) {
                    format!("{cell:<w$}", w = widths[c])
                } else {
                    format!("{cell:>w$}", w = widths[c])
                }
            })
            .collect();
        out.push_str(cells.join("  ").trim_end());
        out.push('\n');
    }
    out
}

/// The one-line summary that ends the report.
pub(crate) fn summary(
    ran: usize,
    failures: usize,
    wall: Duration,
    machine: &str,
    load: Option<f64>,
) -> String {
    let load = load.map_or_else(|| "unknown".into(), |l| format!("{l:.2}"));
    format!(
        "{ran} cases, {failures} failed, {:.1}s, {machine}, load {load}",
        wall.as_secs_f64()
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn durations_have_three_significant_digits() {
        assert_eq!(duration(0), "0ns");
        assert_eq!(duration(999), "999ns");
        assert_eq!(duration(1000), "1.00us");
        assert_eq!(duration(12_345), "12.3us");
        assert_eq!(duration(123_456), "123us");
        assert_eq!(duration(999_600), "1.00ms");
        assert_eq!(duration(8_333_000), "8.33ms");
        assert_eq!(duration(16_700_000), "16.7ms");
        assert_eq!(duration(250_000_000), "250ms");
    }

    #[test]
    fn percent_is_signed() {
        assert_eq!(percent(110, 100), "+10.0%");
        assert_eq!(percent(90, 100), "-10.0%");
        assert_eq!(percent(1, 0), "-");
        assert_eq!(signed(5, 7), "-2");
        assert_eq!(signed(7, 5), "+2");
    }

    fn stats() -> Stats {
        Stats {
            p50_ns: 1000,
            p95_ns: 2000,
            p99_ns: 20_000_000,
            max_ns: 20_000_000,
            samples: 10,
            pooled_samples: 50,
            over_8ms: 4,
            over_16ms: 2,
            allocs: 3,
            allocs_max: 3,
            allocs_total: 0,
            alloc_bytes: 30,
            instructions: 5000,
            notes: BTreeMap::from([("rate".to_string(), 12.5), ("n".to_string(), 4.0)]),
        }
    }

    const ENV: Env = Env {
        counting: true,
        instructions: true,
        loaded: false,
    };

    #[test]
    fn row_shows_changes_and_notes() {
        let mut base = stats();
        base.p95_ns = 4000;
        base.allocs = 3;
        base.instructions = 10_000;
        let cells = row("a", &stats(), Some(&base), &Outcome::default(), ENV);
        assert_eq!(&HEADER[5..9], ["n_best", "n_pool", ">8ms", ">16ms"]);
        assert_eq!(&cells[5..9], ["10", "50", "4", "2"]);
        assert_eq!(cells[9], "4.00us");
        assert_eq!(cells[10], "-50.0%");
        assert_eq!(cells[11], "3");
        assert_eq!(cells[12], "+0");
        assert_eq!(cells[13], "5");
        assert_eq!(cells[14], "-50.0%");
        assert_eq!(cells[NOTES], "n=4 rate=12.500");
        assert_eq!(cells[RESULT], "ok");
    }

    #[test]
    fn row_shows_the_max_when_it_differs() {
        let mut s = stats();
        s.allocs = 0;
        s.allocs_max = 3;
        let out = Outcome {
            detail: Some("zero_alloc: 1 of 9 samples allocated, max 3".into()),
            ..Outcome::default()
        };
        let cells = row("a", &s, None, &out, ENV);
        assert_eq!(cells[11], "0 (max 3)");
        assert!(cells[NOTES].contains("1 of 9"));
    }

    #[test]
    fn row_hides_unavailable_counters() {
        let env = Env {
            counting: false,
            instructions: false,
            loaded: false,
        };
        let cells = row("a", &stats(), None, &Outcome::default(), env);
        assert_eq!((cells[11].as_str(), cells[13].as_str()), ("-", "-"));
        assert_eq!(cells[9], "-");
    }

    #[test]
    fn table_aligns_columns() {
        let rows = vec![
            error_row("silent", "no samples"),
            row("short", &stats(), None, &Outcome::default(), ENV),
            row(
                "a.much.longer.name",
                &stats(),
                None,
                &Outcome::default(),
                ENV,
            ),
        ];
        let text = table(&rows);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 4);
        assert!(lines[1].contains("no samples"));
        assert!(lines[1].ends_with("ERROR"));
        // the left-aligned result column starts at the same offset on every line.
        let offsets: Vec<usize> = lines.iter().map(|l| l.rfind("  ").unwrap() + 2).collect();
        assert!(offsets.windows(2).all(|w| w[0] == w[1]), "{text}");
    }

    #[test]
    fn summary_line() {
        let s = summary(2, 1, Duration::from_millis(1500), "M1", Some(1.234));
        assert_eq!(s, "2 cases, 1 failed, 1.5s, M1, load 1.23");
    }
}
