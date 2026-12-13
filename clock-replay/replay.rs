//! A test-only child module of ev-host's mac::clock, appended to an archive.
//! The host and feedback implementations run unchanged. No window is opened.
use super::*;
use std::io::{BufRead, BufReader};
mod previous;

#[derive(Default)]
struct Probe {
    checked: usize,
    queries: usize,
    claimed: usize,
    projected: usize,
    legacy: usize,
    crossing: usize,
}

#[test]
fn recorded_acquisitions() {
    let clock = Clock::new();
    let mut observed = Probe::default();
    let mut runs = [Probe::default(), Probe::default()];
    let mut buckets = vec![Vec::new(); 35];
    let file = std::fs::File::open(std::env::var_os("FRAME_ROWS").unwrap()).unwrap();
    for line in BufReader::new(file).lines() {
        let values: Vec<u64> = line
            .unwrap()
            .split_whitespace()
            .map(|v| v.parse().unwrap())
            .collect();
        let [source, index, tick, step, d, t, a, e, c, r, shown] = values[..] else {
            panic!()
        };
        let rows = &mut buckets[source as usize];
        assert_eq!(rows.len(), index as usize);
        let ns = Time::from_nanos;
        let frame = FrameTime::new(ns(d), ns(t), step);
        rows.push((frame, tick, a, e, r, shown));
        if tick != 1 {
            continue;
        }
        assert!(d <= a && a < e && e <= c && c <= r);
        let check = |start: u64| {
            let mut result = None;
            let mut queried = false;
            // Bound the timestamp after commit with both available trace marks.
            for at in [c, r] {
                let old = t > d && e - start >= (t - d) / 2 && at >= t;
                clock.submitted(frame, &(ns(start)..ns(e)), || {
                    queried = true;
                    Some(ns(at))
                });
                let current = clock.claimed.take().is_some();
                if let Some(first) = result {
                    assert_eq!(first, (old, current), "series {source}, draw {index}");
                }
                result = Some((old, current));
            }
            (result.unwrap(), queried)
        };
        let ((old, current), queried) = check(a);
        observed.checked += 1;
        observed.queries += usize::from(queried);
        observed.claimed += usize::from(current);
        assert_eq!(current, old, "series {source}, draw {index}");
        // Change acquisition start only on the two queued controls.
        if current && matches!(source, 15 | 18) {
            let run = &mut runs[usize::from(source == 18)];
            let start = a.max(d + 10_000_000);
            if start < t {
                let ((old, current), _) = check(start);
                run.projected += 1;
                run.legacy += usize::from(old);
                run.crossing += usize::from(current);
            }
        }
    }
    println!(
        "recorded clock={} queries={} claimed={} disagreements=0",
        observed.checked, observed.queries, observed.claimed
    );
    assert_eq!((observed.checked, observed.claimed), (58_034, 11_455));
    for (n, run) in runs.iter().enumerate() {
        println!(
            "10 ms model {} eligible={} half_budget={} crossing={}",
            n, run.projected, run.legacy, run.crossing
        );
        assert_eq!(run.projected, run.crossing);
    }

    // Fixed inputs only. A changed skip in a live run would change later rows.
    for (source, count) in [(1, 3), (2, 3), (3, 2), (4, 2), (11, 3)] {
        let rows = &buckets[source];
        for delay in [0, 900_000, 4_000_000] {
            let mut before = previous::Feedback::default();
            let mut after = Feedback::default();
            let mut old = Vec::new();
            let mut new = Vec::new();
            let mut reads = [0, 0];
            for (index, &(frame, tick, start, end, finish, _)) in rows.iter().enumerate() {
                let ns = Time::from_nanos;
                let serial = index as u64 + 1;
                if tick == 1 {
                    clock.submitted(frame, &(ns(start)..ns(end)), || Some(ns(finish)));
                }
                if tick == 0 || clock.claimed.take().is_some() {
                    before = previous::Feedback::default();
                    after = Feedback::default();
                    continue;
                }
                let mut receipt = |id: u64, arm: usize| {
                    reads[arm] += 1;
                    let presented = rows[id as usize - 1].5;
                    (presented + delay <= finish).then(|| ns(presented))
                };
                if before.observe(frame, serial, |id| receipt(id, 0)) {
                    old.push(serial);
                }
                let pressure = end - start >= frame.interval / 100;
                if count == 3 && after.observe(frame, serial, pressure, |id| receipt(id, 1)) {
                    new.push(serial);
                }
            }
            println!("series={source} delay_ns={delay} old={old:?} new={new:?} reads={reads:?}");
            if count == 2 {
                assert_eq!(reads[1], 0);
            }
        }
    }
}
