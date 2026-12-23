//! Which draws of a toolkit trace reached the display, and how late.
//! The rows come from the dispatch markers of a Chrome trace written by
//! `ev_ui::selection_measure::Report::write_chrome_trace`.

use std::fmt::Write;

/// One dispatch marker. Times are in nanoseconds on the profile clock.
#[derive(Debug, Clone, Copy)]
pub struct Draw {
    pub dispatch: i64,
    pub target: i64,
    /// zero when the frame had no refresh interval, as a synchronous flush.
    pub interval: u64,
    pub serial: Option<u64>,
    pub presented: Option<i64>,
    pub render_end: Option<i64>,
    pub skipped: bool,
    /// driver reuse eligibility, not a skipped presentation; unknown in older traces.
    pub repeats: Option<bool>,
    pub dropped: bool,
    /// whether the draw asked for the next frame. unknown in traces
    /// written before the writer said.
    pub next: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    OnTime,
    /// refreshes beyond the healthy lag.
    Late(u64),
    Dropped,
    Missing,
    Unsubmitted,
    /// shown, but the frame carried no refresh interval.
    NoInterval,
}

impl Draw {
    // the host's rule: ev-host/src/mac/clock/feedback.rs treats a lag of
    // at most 1.5 refreshes as healthy. a healthy draw is shown about one
    // refresh after its target, so half a refresh is too tight. the host
    // judges clock frames only; this also judges immediate and resize
    // frames, whose target is an estimate.
    pub fn verdict(&self) -> Verdict {
        if self.serial.is_none() || self.skipped {
            return Verdict::Unsubmitted;
        }
        if self.dropped {
            return Verdict::Dropped;
        }
        let Some(presented) = self.presented else {
            return Verdict::Missing;
        };
        // the host's miss check skips frames without an interval too.
        if self.interval == 0 {
            return Verdict::NoInterval;
        }
        let lag = i128::from(presented) - i128::from(self.target);
        let interval = i128::from(self.interval);
        let slack = interval + interval / 2;
        // a negative lag is on time: there is no lower bound.
        match u128::try_from(lag - slack) {
            Ok(over) if over > 0 => Verdict::Late(
                u64::try_from(over.div_ceil(interval.unsigned_abs())).unwrap_or(u64::MAX),
            ),
            _ => Verdict::OnTime,
        }
    }
}

/// Two consecutive distinct display times that are far apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gap {
    pub start: i64,
    pub end: i64,
    /// `end - start`. display times from a file can be further apart
    /// than an i64 holds.
    pub span: u64,
    pub interval: u64,
    /// row index of the first draw shown at `end`.
    pub ended_by: usize,
    /// rows dispatched after the last draw shown at `start` and before `ended_by`.
    pub between: usize,
}

struct Shown {
    at: i64,
    interval: u64,
    first: usize,
    last: usize,
}

// repeated display times count once, as in selection_measure/chrome.rs.
fn shown(draws: &[Draw]) -> Vec<Shown> {
    let mut rows: Vec<_> = draws
        .iter()
        .enumerate()
        .filter_map(|(i, d)| Some((d.presented?, d.interval, i)))
        .collect();
    rows.sort_unstable();
    rows.chunk_by(|a, b| a.0 == b.0)
        .map(|group| Shown {
            at: group[0].0,
            interval: group.iter().map(|r| r.1).max().unwrap_or_default(),
            first: group.iter().map(|r| r.2).min().unwrap_or_default(),
            last: group.iter().map(|r| r.2).max().unwrap_or_default(),
        })
        .collect()
}

// selection_measure/chrome.rs, write_display: a gap is long at 1.5 of the
// slower adjacent refreshes, and needs one. the order is by display time.
pub fn long_gaps(draws: &[Draw]) -> Vec<Gap> {
    shown(draws)
        .windows(2)
        .filter_map(|pair| {
            let [a, b] = pair else { return None };
            let interval = a.interval.max(b.interval);
            let span = u64::try_from(i128::from(b.at) - i128::from(a.at)).ok()?;
            let long = interval > 0 && 2 * u128::from(span) >= 3 * u128::from(interval);
            long.then_some(Gap {
                start: a.at,
                end: b.at,
                span,
                interval,
                ended_by: b.first,
                between: b.first.saturating_sub(a.last + 1),
            })
        })
        .collect()
}

// refreshes the host let pass while the application waited. after a draw
// that asked for the next frame, the targets a.target + k * interval for
// 0 < k < steps went without a dispatch. the driver asks once the render
// call has ended, so only targets one interval or more after that end
// could have been served: a refresh the draw ran past is its own.
fn undispatched(draws: &[Draw]) -> Option<u64> {
    draws.first()?.next?;
    let skipped = draws.windows(2).filter_map(|pair| {
        let [a, b] = pair else { return None };
        let interval = i128::from(a.interval);
        if a.next != Some(true) || interval == 0 {
            return None;
        }
        let target = i128::from(a.target);
        let steps = (i128::from(b.target) - target + interval / 2).div_euclid(interval);
        let idle = i128::from(a.render_end?) + interval - target;
        let first = (idle + interval - 1).div_euclid(interval).max(1);
        u64::try_from(steps - first).ok()
    });
    Some(skipped.sum())
}

fn plural(n: u64, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

// nearest rank.
fn percentile(sorted: &[f64], p: usize) -> f64 {
    sorted[(sorted.len() * p).div_ceil(100) - 1]
}

fn refreshes(draws: &[Draw], from: impl Fn(&Draw) -> i64) -> Vec<f64> {
    let mut values: Vec<_> = draws
        .iter()
        .filter(|d| d.interval > 0)
        .filter_map(|d| {
            let shown = i128::from(d.presented?) - i128::from(from(d));
            Some(shown as f64 / d.interval as f64)
        })
        .collect();
    values.sort_by(f64::total_cmp);
    values
}

fn distribution(out: &mut String, label: &str, sorted: &[f64], formula: &str) {
    // the shown draws may all lack an interval.
    let Some(max) = sorted.last() else { return };
    writeln!(
        out,
        "{label:<17}p50 {:.3}   p95 {:.3}   max {max:.3} refreshes   {formula}",
        percentile(sorted, 50),
        percentile(sorted, 95),
    )
    .unwrap();
}

fn ms(ns: i64) -> f64 {
    ns as f64 / 1e6
}

fn ended_by(draw: &Draw, gap: &Gap) -> String {
    let mut text = match draw.serial {
        Some(serial) => format!("serial {serial}"),
        None => "no serial".into(),
    };
    text.push_str(
        match draw.verdict() {
            Verdict::OnTime => ", on time".into(),
            Verdict::Late(n) => format!(", {} late", plural(n, "refresh", "refreshes")),
            Verdict::Dropped => ", dropped".into(),
            Verdict::Missing => ", missing".into(),
            Verdict::Unsubmitted => ", unsubmitted".into(),
            Verdict::NoInterval => ", no interval".into(),
        }
        .as_str(),
    );
    // a flush's target is its dispatch: its render always ends after it.
    if let Some(end) = draw.render_end.filter(|_| draw.interval > 0) {
        let after = i128::from(end) - i128::from(draw.target);
        write!(
            text,
            ", render ended {:.3} ms {} its target",
            after.unsigned_abs() as f64 / 1e6,
            if after > 0 { "after" } else { "before" },
        )
        .unwrap();
    }
    write!(
        text,
        ", {} dispatched in between",
        plural(gap.between as u64, "draw", "draws")
    )
    .unwrap();
    text
}

const GAPS: usize = 10;

pub(super) fn summary(out: &mut String, draws: &[Draw]) {
    let mut count = [0_u64; 6];
    let (mut run, mut longest, mut worst) = (0, 0, 0);
    for draw in draws {
        let verdict = draw.verdict();
        let slot = match verdict {
            Verdict::OnTime => 0,
            Verdict::Late(_) => 1,
            Verdict::Dropped => 2,
            Verdict::Missing => 3,
            Verdict::Unsubmitted => 4,
            Verdict::NoInterval => 5,
        };
        count[slot] += 1;
        // only an on-time draw shows that the display caught up. a draw
        // that was not judged neither ends a run nor lengthens it.
        match verdict {
            Verdict::Late(n) => {
                run += 1;
                longest = longest.max(run);
                worst = worst.max(n);
            }
            Verdict::OnTime => run = 0,
            _ => {}
        }
    }
    let gaps = long_gaps(draws);
    writeln!(
        out,
        "Presentation  |  {}, whole recording",
        plural(draws.len() as u64, "draw", "draws")
    )
    .unwrap();
    // every count carries its definition.
    let row = |out: &mut String, label: &str, n: u64, note: &str| {
        writeln!(out, "{label:<14}{n:>7}   {note}").unwrap();
    };
    row(
        out,
        "On time",
        count[0],
        "shown at most 1.5 refreshes after target_ns",
    );
    let mut late = String::from("shown more than 1.5 refreshes after target_ns");
    if count[1] > 0 {
        write!(
            late,
            ", longest run {longest} (ended only by an on-time draw), worst {} late",
            plural(worst, "refresh", "refreshes")
        )
        .unwrap();
    }
    row(out, "Late", count[1], &late);
    row(out, "Dropped", count[2], "dropped: true");
    row(out, "Missing", count[3], "serial set, presented_ns null");
    row(out, "Unsubmitted", count[4], "serial null or skipped: true");
    if let Some(repeats) = draws
        .iter()
        .try_fold(0, |n, draw| Some(n + u64::from(draw.repeats?)))
    {
        row(
            out,
            "Repeated",
            repeats,
            "driver reuse eligible; measured draw still attempted",
        );
    }
    // a synchronous flush draws with interval 0. rare, so only when present.
    if count[5] > 0 {
        let note = "shown, interval_ns 0: no refresh to judge by";
        row(out, "No interval", count[5], note);
    }
    if let Some(n) = undispatched(draws) {
        let note = "no dispatch for target_ns at least one interval after the render end of a draw that asked";
        row(out, "Not dispatched", n, note);
    }
    let displayed = shown(draws).len() as u64;
    row(
        out,
        "Displayed",
        displayed,
        &format!(
            "distinct presented_ns, long gaps {} (next presented_ns at least 1.5 * interval_ns later, the largest nonzero interval_ns shown at either time)",
            gaps.len()
        ),
    );
    if displayed == 0 {
        writeln!(out, "No draw reached the display.").unwrap();
    } else {
        distribution(
            out,
            "Behind target",
            &refreshes(draws, |d| d.target),
            "(presented_ns - target_ns) / interval_ns",
        );
        distribution(
            out,
            "Age at display",
            &refreshes(draws, |d| d.dispatch),
            "(presented_ns - 1000 * ts) / interval_ns",
        );
    }
    gap_table(out, draws, gaps);
}

fn gap_table(out: &mut String, draws: &[Draw], mut gaps: Vec<Gap>) {
    if gaps.is_empty() {
        return;
    }
    // longest first, then earliest. the list is for finding the cause.
    gaps.sort_by_key(|g| (std::cmp::Reverse(g.span), g.start));
    writeln!(
        out,
        "\nLong gaps  |  next presented_ns at least 1.5 * interval_ns later, longest first, at most {GAPS}"
    )
    .unwrap();
    writeln!(
        out,
        "{:>12}  {:>12}  {:>10}   Ended by",
        "Start ms", "End ms", "Refreshes"
    )
    .unwrap();
    for gap in gaps.iter().take(GAPS) {
        writeln!(
            out,
            "{:>12.3}  {:>12.3}  {:>10.2}   {}",
            ms(gap.start),
            ms(gap.end),
            gap.span as f64 / gap.interval as f64,
            ended_by(&draws[gap.ended_by], gap),
        )
        .unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draw(target: i64, interval: u64, presented: Option<i64>) -> Draw {
        Draw {
            dispatch: target - interval.cast_signed(),
            target,
            interval,
            serial: Some(1),
            presented,
            render_end: None,
            skipped: false,
            repeats: None,
            dropped: false,
            next: None,
        }
    }

    #[test]
    fn rules_hold_at_their_boundaries() {
        for (lag, expected) in [
            (1500, Verdict::OnTime),
            (1501, Verdict::Late(1)),
            (2500, Verdict::Late(1)),
            (2501, Verdict::Late(2)),
            (-10, Verdict::OnTime),
        ] {
            let d = draw(10_000, 1000, Some(10_000 + lag));
            assert_eq!(d.verdict(), expected, "lag {lag}");
        }
        let gaps = |times: &[(i64, u64)]| {
            let draws: Vec<_> = times.iter().map(|&(at, i)| draw(0, i, Some(at))).collect();
            long_gaps(&draws)
        };
        assert!(gaps(&[(0, 1000), (1499, 1000)]).is_empty());
        assert_eq!(gaps(&[(0, 1000), (1500, 1000)]).len(), 1);
        // equal times count once, and the first of them ends the gap.
        let g = gaps(&[(0, 1000), (3000, 1000), (3000, 1000)]);
        assert_eq!((g.len(), g[0].ended_by), (1, 1));
        // the slower adjacent refresh sets the threshold: 2100 > 2000.
        assert!(gaps(&[(0, 1000), (2000, 1400)]).is_empty());
        // without a refresh interval no gap is long, as in the writer.
        assert!(gaps(&[(0, 0), (5000, 0)]).is_empty());
    }

    #[test]
    fn not_dispatched_counts_only_refreshes_the_application_waited_for() {
        // a draw targets 1000; the next targets 3000, so 2000 passed.
        for (asked, render_end, expected) in [
            (true, 1000, 1),
            // the draw ran past 2000's dispatch at 1000 itself.
            (true, 1001, 0),
            (false, 300, 0),
        ] {
            let a = Draw {
                render_end: Some(render_end),
                next: Some(asked),
                ..draw(1000, 1000, Some(2000))
            };
            let b = draw(3000, 1000, Some(4000));
            assert_eq!(
                undispatched(&[a, b]),
                Some(expected),
                "{asked} {render_end}"
            );
        }
    }
}
