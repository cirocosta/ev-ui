use crate::import::Recording;
use crate::profile::{Kind, MAX_DEPTH, Profile, Unit};
use serde_json::json;

fn load(input: &str) -> Result<Profile, String> {
    let Recording::Stacks(profile) = Recording::decode("capture", input.as_bytes())? else {
        panic!("expected a stack report");
    };
    Ok(profile)
}

#[test]
fn weights_have_no_clock_and_keep_empty_and_recursive_stacks() {
    let profile = load(
        r#"{
        "profiles":[
          {"type":"sampled","name":"main","unit":"seconds","startValue":42.0,"endValue":43,
           "samples":[[0],[0,1,1],[],[2]],"weights":[0.0,0.125,5e-3,0.375]},
          {"type":"sampled","name":"allocations","unit":"bytes","startValue":0,"endValue":3024,
           "weights":[1024.0,2e3],"samples":[[0,1],[0]]}
        ],
        "shared":{"frames":[{"name":"root","file":null,"line":null,"col":null},
           {"name":"λ","file":"src/ui.js","line":11,"col":0},{"name":"[idle]"}]},
        "$schema":"https://www.speedscope.app/file-format-schema.json"
    }"#,
    )
    .unwrap();
    assert_eq!(profile.source, "speedscope");
    assert!(profile.notes.is_empty());
    let [main, alloc] = profile.tracks.as_slice() else {
        panic!()
    };
    assert_eq!(main.name, "main");
    assert_eq!(
        (main.kind, main.unit, main.total),
        (Kind::Aggregate, Unit::Time, 505_000_000)
    );
    let [call, empty, idle] = main.records.as_slice() else {
        panic!()
    };
    assert_eq!(
        (call.weight, empty.weight, idle.weight),
        (125_000_000, 5_000_000, 375_000_000)
    );
    let ids = profile.path(call.stack);
    assert_eq!(ids.len(), 3);
    assert_eq!(profile.symbol(ids[0]).name, "root");
    assert_eq!(ids[1], ids[2]);
    assert_eq!(profile.symbol(ids[1]).name, "λ");
    assert_eq!(profile.symbol(ids[1]).detail, "src/ui.js:11:0");
    assert_eq!(
        profile.symbol(profile.path(empty.stack)[0]).name,
        "[no stack]"
    );
    assert_eq!(profile.symbol(profile.path(idle.stack)[0]).name, "[idle]");
    assert_eq!(
        (alloc.kind, alloc.unit, alloc.total),
        (Kind::Aggregate, Unit::Bytes, 3024)
    );
    assert_eq!(profile.path(alloc.records[0].stack), ids[..2]);
}

#[test]
fn ordered_events_preserve_shared_offsets_recursion_and_gaps() {
    let p = load(
        r#"{
        "shared":{"frames":[{"name":"visit"}]},
        "profiles":[
          {"type":"evented","name":"A","unit":"microseconds",
           "startValue":1700000000123456.001,"endValue":1700000000123456.011,
           "events":[{"type":"O","frame":0,"at":1700000000123456.001},
                     {"type":"O","frame":0,"at":1700000000123456.004},
                     {"type":"C","frame":0,"at":1700000000123456.006},
                     {"type":"C","frame":0,"at":1700000000123456.008},
                     {"type":"O","frame":0,"at":1700000000123456.010},
                     {"type":"C","frame":0,"at":1700000000123456.011}]},
          {"type":"evented","name":"B","unit":"nanoseconds",
           "startValue":1700000000123456000,"endValue":1700000000123456010,
           "events":[{"type":"O","frame":0,"at":1700000000123456002},
                     {"type":"C","frame":0,"at":1700000000123456010}]}
        ]
    }"#,
    )
    .unwrap();
    let [a, b] = p.tracks.as_slice() else {
        panic!()
    };
    assert_eq!((a.kind, a.unit, a.total), (Kind::Intervals, Unit::Time, 8));
    assert_eq!(p.origin, 1_700_000_000_123_456_001);
    assert_eq!(
        a.records
            .iter()
            .map(|r| (r.at, r.weight, p.path(r.stack).len()))
            .collect::<Vec<_>>(),
        [(0, 3, 1), (3, 2, 2), (5, 2, 1), (9, 1, 1)]
    );
    assert_eq!((b.records[0].at, b.total), (1, 8));
    assert!(p.notes.is_empty());
}

#[test]
fn timed_modes_choose_a_clocked_lane_over_a_busier_aggregate() {
    let p = load(
        r#"{
        "shared":{"frames":[{"name":"paint"}]},
        "profiles":[
            {"type":"sampled","name":"CPU","unit":"none","startValue":0,"endValue":2,
             "samples":[[0],[0]],"weights":[1,1]},
            {"type":"evented","name":"events","unit":"milliseconds","startValue":0,"endValue":1,
             "events":[{"type":"O","frame":0,"at":0},{"type":"C","frame":0,"at":1}]}
        ]
    }"#,
    )
    .unwrap();
    assert_eq!(p.primary(false), 0);
    assert!(p.window(&p.tracks[0], Some(0..1)).is_err());
    assert_eq!(p.primary(true), 1);
}

#[test]
fn non_time_events_use_only_exclusive_weight() {
    for (unit, expected) in [("bytes", Unit::Bytes), ("none", Unit::Count)] {
        let p = load(
            &json!({
                "shared":{"frames":[{"name":"outer"},{"name":"inner"}]},
                "profiles":[{"name":"cost","type":"evented","unit":unit,
                    "startValue":3,"endValue":80,"events":[
                        {"type":"O","frame":0,"at":4},
                        {"type":"O","frame":1,"at":6},
                        {"type":"C","frame":1,"at":10},
                        {"type":"C","frame":0,"at":10},
                        {"type":"O","frame":1,"at":50},
                        {"type":"C","frame":1,"at":53}
                    ]}]
            })
            .to_string(),
        )
        .unwrap();
        let t = &p.tracks[0];
        assert_eq!((t.kind, t.unit, t.total), (Kind::Aggregate, expected, 9));
        assert_eq!(
            t.records
                .iter()
                .map(|r| (r.at, r.weight))
                .collect::<Vec<_>>(),
            [(0, 2), (2, 4), (6, 3)]
        );
        assert_eq!(p.path(t.records[1].stack).len(), 2);
        assert!(t.marks.is_empty() && p.notes.is_empty());
    }
}

#[test]
fn round_shared_signed_clocks_and_keep_zero_width_calls_as_marks() {
    let p = load(r#"{
        "shared":{"frames":[{"name":"worker"},{"name":"notify"}]},
        "profiles":[
            {"type":"evented","unit":"milliseconds","name":"first","startValue":0,"endValue":1,
             "events":[{"type":"O","frame":0,"at":1e-6},{"type":"C","frame":0,"at":4e-6}]},
            {"type":"evented","unit":"seconds","name":"second","startValue":-1e-9,"endValue":1,
             "events":[{"type":"O","frame":0,"at":-1e-9},{"type":"C","frame":0,"at":1.5e-9},
                       {"type":"O","frame":1,"at":0.3},{"type":"C","frame":1,"at":0.30000000000000004}]}
        ]
    }"#).unwrap();
    let first = &p.tracks[0];
    let second = &p.tracks[1];
    assert_eq!(p.origin, -1);
    assert_eq!((first.records[0].at, first.total), (2, 3));
    assert_eq!((second.records[0].at, second.total), (0, 3));
    assert_eq!(second.marks.len(), 1);
    assert_eq!(second.marks[0].at, 300_000_001);
    assert_eq!(p.symbol(second.marks[0].symbol).name, "notify");
}

fn sampled(unit: &str, samples: &str, weights: &str) -> Result<Profile, String> {
    load(&format!(
        r#"{{
        "shared":{{"frames":[{{"name":"secret"}},{{"name":"b"}}]}},
        "profiles":[{{"type":"sampled","name":"secret","unit":"{unit}",
         "startValue":0,"endValue":1,"samples":[{samples}],"weights":[{weights}]}}]
    }}"#
    ))
}

#[test]
fn fractional_sample_periods_do_not_accumulate_rounding_drift() {
    let samples = "[0],[0,1],[0,1],".repeat(1000);
    let weights = "0.0003333333333333333,".repeat(3000);
    let p = sampled(
        "seconds",
        samples.trim_end_matches(','),
        weights.trim_end_matches(','),
    )
    .unwrap();
    let t = &p.tracks[0];
    assert_eq!(t.total, 1_000_000_000);
    assert_eq!(t.records.len(), 3000);
    assert_eq!(
        (t.records[0].weight, t.records[1].weight),
        (333_333, 333_334)
    );
    assert_eq!(t.records[1].stack, t.records[2].stack);
    assert!(p.notes.is_empty());
}

#[test]
fn report_positive_samples_that_disappear_at_nanosecond_resolution() {
    let p = sampled("nanoseconds", "[0],[1],[1],[1]", "0.25,0.5,0.25,0").unwrap();
    assert_eq!(p.tracks[0].total, 1);
    assert_eq!(p.tracks[0].records.len(), 1);
    assert_eq!(
        p.notes,
        ["Positive sample weights rounded to zero nanoseconds (2)"]
    );
}

#[test]
fn changing_callers_do_not_reuse_stale_sample_prefixes() {
    let p = sampled("none", "[0,1],[0],[0,1],[1,1],[0,1],[0,0]", "1,1,1,1,1,1").unwrap();
    let ids: Vec<_> = p.tracks[0].records.iter().map(|r| r.stack).collect();
    assert_eq!(ids[0], ids[2]);
    assert_eq!(ids[0], ids[4]);
    assert_ne!(ids[0], ids[1]);
    assert_ne!(ids[0], ids[3]);
    assert_ne!(ids[0], ids[5]);
}

#[test]
fn reject_unrepresentable_or_unpaired_sample_weights_without_echoing_input() {
    let p = sampled("bytes", "[0]", "18446744073709551615").unwrap();
    assert_eq!(p.tracks[0].total, u64::MAX);
    for (unit, samples, weights) in [
        ("bytes", "[0]", "1.00001"),
        ("none", "[0]", "1e-200"),
        ("none", "[0]", "18446744073709551616"),
        ("bytes", "[0],[0]", "18446744073709551615,1"),
        ("none", "[0],[0]", "1"),
        ("none", "[0]", "1,2"),
        ("none", "[0]", "0"),
        ("none", "[0]", "-1"),
        ("none", "[2]", "1"),
        ("none", "[0],[2]", "1,0"),
        ("none", r#"["secret"]"#, "1"),
        ("seconds", "[0]", "1e200"),
        ("seconds", "[0],[0]", "1,-1e-80"),
        ("seconds", "[0]", r#""secret""#),
        ("secret", "[0]", "1"),
    ] {
        let message = sampled(unit, samples, weights).unwrap_err();
        assert!(!message.contains("secret"), "{message}");
    }
}

fn evented(events: &str) -> Result<Profile, String> {
    load(&format!(
        r#"{{
        "shared":{{"frames":[{{"name":"secret"}},{{"name":"secret"}}]}},
        "profiles":[{{"type":"evented","name":"secret","unit":"nanoseconds",
            "startValue":0,"endValue":10,"events":[{events}]}}]
    }}"#
    ))
}

#[test]
fn reject_invalid_order_ranges_and_unbalanced_frame_indices() {
    for events in [
        r#"{"type":"O","frame":0,"at":0}"#,
        r#"{"type":"C","frame":0,"at":0}"#,
        r#"{"type":"O","frame":0,"at":1},{"type":"C","frame":1,"at":2}"#,
        r#"{"type":"O","frame":0,"at":1.2},{"type":"C","frame":0,"at":1.1}"#,
        r#"{"type":"O","frame":0,"at":-1},{"type":"C","frame":0,"at":4}"#,
        r#"{"type":"O","frame":0,"at":0},{"type":"C","frame":0,"at":11}"#,
        r#"{"type":"O","frame":2,"at":0},{"type":"C","frame":2,"at":1}"#,
        r#"{"type":"X","frame":0,"at":1}"#,
        r#"{"type":"O","frame":0,"at":"secret"}"#,
    ] {
        let message = evented(events).unwrap_err();
        assert!(
            message.contains("speedscope") && !message.contains("secret"),
            "{message}"
        );
    }
}

#[test]
fn repeated_frames_obey_the_same_depth_limit_for_both_encodings() {
    for depth in [MAX_DEPTH, MAX_DEPTH + 1] {
        let stack = format!("[{}0]", "0,".repeat(depth - 1));
        let opens = r#"{"type":"O","frame":0,"at":0},"#.repeat(depth);
        let closes = r#"{"type":"C","frame":0,"at":1},"#.repeat(depth);
        let events = opens + closes.trim_end_matches(',');
        for result in [sampled("none", &stack, "1"), evented(&events)] {
            if depth > MAX_DEPTH {
                assert!(result.unwrap_err().contains("depth"));
            } else {
                let p = result.unwrap();
                assert_eq!(p.path(p.tracks[0].records[0].stack).len(), depth);
            }
        }
    }
}
