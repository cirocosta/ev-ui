//! Only observed presentations contribute to cadence. The measurement
//! window includes the perturbation. Latency percentiles start after it.

use std::time::Duration;

use ev_ui::host::{FrameTime, Time};
use ev_ui::selection_measure::Draw;

/// Maximum dispatch-to-display age in thousandths of a refresh, exclusive.
pub(super) const AGE_BUDGET: u32 = 2_100;

fn percentile<T: Ord + Copy>(mut values: Vec<T>, percent: usize) -> Option<T> {
    let n = (values.len() * percent).div_ceil(100);
    n.checked_sub(1).map(|i| *values.select_nth_unstable(i).1)
}

pub(super) fn displayed_update(
    draws: &[Draw],
    trigger: &Draw,
    wake: Time,
    first: Option<FrameTime>,
) -> Result<(u64, Duration), &'static str> {
    let first = first.ok_or("data wake did not update a frame")?;
    if first.now < wake || first.now <= trigger.time.now {
        return Err("updated frame preceded the data wake");
    }
    let previous = trigger.serial.ok_or("trigger frame did not submit")?;
    let shown = trigger
        .presented
        .ok_or("trigger frame did not reach the display")?;
    // the new color persists if the first updated draw drops.
    draws
        .iter()
        .skip_while(|d| d.time != first)
        .filter_map(|d| {
            let (serial, at) = (d.serial?, d.presented?);
            (serial > previous && !d.skipped && !d.dropped && at > shown && at >= d.time.now)
                .then_some((serial, at - wake))
        })
        .min_by_key(|&(_, latency)| latency)
        .ok_or("data update did not reach the display")
}

#[derive(Default)]
struct Cadence {
    shown: usize,
    longest: Duration,
    settled: Duration,
    at_trigger: Duration,
}

fn cadence(mut shown: Vec<Time>, start: Time, end: Time, trigger: Option<Time>) -> Cadence {
    shown.retain(|&at| start <= at && at < end);
    shown.sort_unstable();
    shown.dedup();
    let mut result = Cadence {
        shown: shown.len(),
        ..Cadence::default()
    };
    for pair in shown.windows(2) {
        let gap = pair[1] - pair[0];
        // only the marked draw and its immediate recovery can cost a tick.
        if trigger.is_some_and(|at| pair.contains(&at)) {
            result.at_trigger = result.at_trigger.max(gap);
        } else {
            result.settled = result.settled.max(gap);
        }
    }
    // include both edges in the reported maximum, separately from the
    // complete display intervals used to detect an interior freeze.
    let first = shown.first().copied().unwrap_or(end);
    let last = shown.last().copied().unwrap_or(start);
    result.longest = result
        .settled
        .max(result.at_trigger)
        .max(first - start)
        .max(end - last);
    result
}

#[allow(clippy::cast_precision_loss)] // nanoseconds in a short, bounded run
pub(super) fn summarize(
    draws: &[Draw],
    start: Time,
    end: Time,
    trigger: Option<Time>,
    check: bool,
) -> Result<(), String> {
    let times = draws.iter().filter_map(|draw| draw.presented).collect();
    let stats = cadence(times, start, end, trigger);
    let shown = stats.shown;
    let mut renders = Vec::new();
    let mut waits = Vec::new();
    let mut latencies = Vec::new();
    let mut cycles = Vec::new();
    let mut drops = 0;
    let mut missing = 0;
    let mut skipped = 0;
    let mut intervals = Vec::new();
    for draw in draws
        .iter()
        .filter(|d| start < d.time.now && d.time.now < end)
    {
        let interval = draw.time.interval;
        if interval == 0 {
            return Err("unknown refresh interval".into());
        }
        intervals.push(interval);
        renders.push(draw.end - draw.begin);
        if let Some(wait) = draw.render_timing.and_then(|t| t.drawable) {
            waits.push(
                wait.end
                    .checked_sub(wait.begin)
                    .ok_or("inconsistent drawable clock")?,
            );
        }
        if let Some(at) = draw.presented {
            if at < draw.time.now {
                return Err("presentation before dispatch".into());
            }
            let latency = at - draw.time.now;
            latencies.push(latency);
            cycles.push(latency.as_nanos() * 1_000 / u128::from(interval));
        } else if draw.dropped {
            drops += 1;
        } else if draw.serial.is_some() {
            missing += 1;
        } else {
            skipped += 1;
        }
    }
    let seconds = (end - start).as_secs_f64();
    let fps = shown as f64 / seconds;
    println!(
        "{seconds:.3}s  {shown} distinct presentations  {fps:.3} Hz  longest gap {:.3?}",
        stats.longest
    );
    println!("longest interior gap outside trigger {:.3?}", stats.settled);
    println!(
        "post-trigger  shown={} dropped={drops} missing={missing} unsubmitted={skipped}",
        latencies.len()
    );
    if shown < 2 || latencies.len() < 2 || waits.is_empty() {
        return Err("insufficient drawable or display feedback".into());
    }
    let render = percentile(renders, 50).unwrap();
    let wait = percentile(waits, 50).unwrap();
    let latency = percentile(latencies, 95).unwrap();
    let cycles = percentile(cycles, 95).unwrap();
    println!("p50 render {render:.3?}  nextDrawable {wait:.3?}");
    println!(
        "p95 dispatch to screen {latency:.3?}  {:.3} refreshes",
        cycles as f64 / 1_000.
    );
    if check {
        // fixed-refresh gate. allow the injected miss and boundary rounding.
        // A single long first tick must not lower the expected count
        // for the entire recording. Use the typical display interval.
        let middle = intervals.len() / 2;
        let interval = *intervals.select_nth_unstable(middle).1;
        if intervals
            .iter()
            .any(|&t| t.abs_diff(interval) > interval / 100)
        {
            return Err("use a stable refresh rate with --check".into());
        }
        // round to the nearest refresh. the count allowance at the edges
        // must not hide a gap between consecutive presentations.
        let tick = Duration::from_nanos(interval);
        if stats.settled >= tick + tick / 2 || stats.at_trigger >= tick * 2 + tick / 2 {
            return Err("missed an interior refresh".into());
        }
        if drops + missing + skipped != 0
            || (shown + 2) as u128 * u128::from(interval) < (end - start).as_nanos()
            || render >= Duration::from_millis(1)
            || cycles >= u128::from(AGE_BUDGET)
        {
            return Err("missed the steady redraw budget".into());
        }
    }
    Ok(())
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    #[test]
    fn cadence_uses_distinct_displays_and_includes_stalls() {
        let t = Time::from_nanos;
        let run = |v: &[u64]| {
            let stats = cadence(v.iter().copied().map(t).collect(), t(3), t(100), None);
            (stats.shown, stats.longest)
        };
        assert_eq!(
            run(&[1, 3, 8, 4, 4, 100, 102]),
            (3, Duration::from_nanos(92))
        );
        assert_eq!(run(&[88, 95]), (2, Duration::from_nanos(85)));
        assert_eq!(run(&[50]), (1, Duration::from_nanos(50)));
        assert_eq!(run(&[]), (0, Duration::from_nanos(97)));
    }

    pub(crate) fn samples(interval: u64, count: u64) -> Vec<Draw> {
        use ev_ui::draw::render::{RenderInterval, RenderTiming};
        (1..=count)
            .map(|i| {
                let now = Time::from_nanos(i * interval);
                let next = Time::from_nanos((i + 1) * interval);
                let begin = Duration::from_nanos(now.as_nanos());
                Draw {
                    time: FrameTime::new(now, next, interval),
                    phases: ev_ui::PhaseTimes::default(),
                    begin: now,
                    end: now + Duration::from_micros(100),
                    serial: Some(i),
                    skipped: false,
                    repeats: false,
                    dropped: false,
                    render_timing: Some(RenderTiming {
                        drawable: Some(RenderInterval {
                            begin,
                            end: begin + Duration::from_micros(50),
                        }),
                        ..RenderTiming::default()
                    }),
                    highlight: None,
                    presented: Some(next),
                    browser_placement_ns: None,
                    driver_ns: None,
                    build_begin: now,
                    cause: ev_ui::Cause::default(),
                    next: None,
                    render_stats: ev_ui::draw::render::RenderStats::default(),
                    annotations: [None; 2],
                }
            })
            .collect()
    }

    #[test]
    fn data_update_requires_its_own_submitted_and_displayed_draw() {
        let mut draws = samples(16_666_667, 3);
        let trigger = draws[0];
        let wake = trigger.end;
        let first = draws[2].time;
        let check = |rows: &[Draw], frame| displayed_update(rows, &trigger, wake, frame);
        // the trigger and the next animation frame both reached the screen.
        assert!(check(&draws, None).is_err());
        assert!(check(&draws, Some(trigger.time)).is_err());
        assert_eq!(check(&draws, Some(first)), Ok((3, first.target - wake)));
        assert!(check(&draws[..2], Some(first)).is_err());
        draws[2].serial = trigger.serial;
        assert!(check(&draws, Some(first)).is_err());
        draws[2].serial = None;
        assert!(check(&draws, Some(first)).is_err());
        draws[2].serial = Some(3);
        draws[2].presented = Some(wake);
        assert!(check(&draws, Some(first)).is_err());
        // Two serials with a single timestamp cannot establish that the
        // trigger and the update were visible on separate refreshes.
        let mut same_tick = draws[0];
        same_tick.presented = Some(first.target);
        draws[2].presented = same_tick.presented;
        assert!(displayed_update(&draws, &same_tick, wake, Some(first)).is_err());
        draws[2].presented = None;
        assert!(check(&draws, Some(first)).is_err());
    }

    #[test]
    fn data_update_can_reach_the_display_on_a_retry() {
        let mut draws = samples(16_666_667, 4);
        let first = draws[1].time;
        let wake = draws[0].end;
        let check = |rows: &[Draw]| displayed_update(rows, &rows[0], wake, Some(first));
        assert_eq!(check(&draws), Ok((2, draws[1].presented.unwrap() - wake)));
        draws[1].presented = None;
        draws[1].dropped = true;
        assert!(check(&draws[..2]).is_err());
        assert_eq!(check(&draws), Ok((3, draws[2].presented.unwrap() - wake)));
    }

    #[test]
    fn gate_counts_refreshes_and_requires_complete_feedback() {
        for interval in [8_333_333, 16_666_667] {
            let draws = samples(interval, 20);
            let check = |rows: &[Draw]| {
                summarize(
                    rows,
                    Time::default(),
                    Time::from_nanos(21 * interval),
                    None,
                    true,
                )
            };
            check(&draws).unwrap();
            let mut bad = draws.clone();
            bad[4].presented = None;
            assert!(check(&bad).is_err());
            bad[4].dropped = true;
            assert!(check(&bad).is_err());
            bad[4].dropped = false;
            bad[4].serial = None;
            assert!(check(&bad).is_err());
            assert!(check(&draws[..14]).is_err());
            let mut slow = draws;
            for draw in &mut slow[18..] {
                draw.presented = Some(draw.time.now + Duration::from_nanos(3 * interval));
            }
            assert!(check(&slow).is_err());
        }
    }

    #[test]
    fn a_clustered_gap_without_a_dropped_draw_fails_the_gate() {
        for interval in [16_666_667, 8_333_333] {
            let mut draws = samples(interval, 20);
            for draw in &mut draws {
                draw.presented = Some(draw.time.now + Duration::from_nanos(interval / 2));
            }
            let check = |rows: &[Draw]| {
                summarize(
                    rows,
                    Time::from_nanos(interval),
                    Time::from_nanos(21 * interval),
                    None,
                    true,
                )
            };
            check(&draws).unwrap();
            draws.drain(9..11);
            assert_eq!(check(&draws), Err("missed an interior refresh".into()));
        }
    }

    #[test]
    fn only_the_perturbation_and_its_recovery_get_a_tick_of_slack() {
        let tick = 16_666_667;
        let mut draws = samples(tick, 20);
        let start = Time::from_nanos(tick);
        let end = Time::from_nanos(21 * tick);
        let check = |rows: &[Draw], mark| summarize(rows, start, end, mark, true);
        // one omitted tick fits the count allowance, wherever it happens.
        let omitted = draws.remove(1);
        let trigger = draws[0].presented;
        let failed = Err("missed an interior refresh".into());
        assert_eq!(check(&draws, None), failed);
        check(&draws, trigger).unwrap();
        check(&draws, draws[1].presented).unwrap();
        assert_eq!(check(&draws, draws[2].presented), failed);
        draws.remove(1);
        assert_eq!(check(&draws, trigger), failed);
        draws.insert(1, omitted);
        assert_eq!(check(&draws, trigger), failed);
    }

    #[test]
    fn an_unusual_first_interval_cannot_hide_a_stall() {
        let mut draws = samples(16_666_667, 3_570);
        draws[0].time.interval = 16_800_000;
        let check = |draws: &[Draw], ns| {
            summarize(draws, Time::default(), Time::from_nanos(ns), None, true)
        };
        assert_eq!(
            check(&draws, 60_000_000_000),
            Err("missed the steady redraw budget".into())
        );
        check(&draws, 59_500_000_000).unwrap();
        draws[0].time.interval = 17_000_000;
        assert_eq!(
            check(&draws, 59_500_000_000),
            Err("use a stable refresh rate with --check".into())
        );
    }

    #[test]
    fn percentiles_use_nearest_rank() {
        assert_eq!(percentile(Vec::<usize>::new(), 95), None);
        assert_eq!(percentile(vec![8, 10, 1, 1], 50), Some(1));
        assert_eq!(percentile((1..=20).rev().collect(), 95), Some(19));
    }
}
