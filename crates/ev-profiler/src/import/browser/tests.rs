use crate::import::json::parse;
use crate::profile::{Kind, MAX_DEPTH, Profile, Unit};
use serde_json::json;

fn path(profile: &Profile, track: usize, record: usize) -> Vec<&str> {
    profile
        .path(profile.tracks[track].records[record].stack)
        .into_iter()
        .map(|id| profile.symbol(id).name.as_str())
        .collect()
}

#[test]
fn sparse_cpu_ids_preserve_recursion_and_signed_sample_deltas() {
    let p = parse(br#"{
        "nodes":[
            {"id":999999999,"callFrame":{"functionName":"visit","url":"app.js","lineNumber":1,"columnNumber":0},"hitCount":1},
            {"id":30,"callFrame":{"functionName":"visit","url":"app.js","lineNumber":1,"columnNumber":0},"children":[999999999]},
            {"id":4,"callFrame":{"functionName":"(root)","lineNumber":-1,"columnNumber":-1},"children":[30]}
        ],
        "startTime":1700000000123456, "endTime":1700000000123556,
        "samples":[4,30,999999999,30], "timeDeltas":[10,25,-5,5]
    }"#).unwrap();
    let t = &p.tracks[0];
    assert_eq!((t.kind, t.unit, t.total), (Kind::Points, Unit::Samples, 4));
    assert_eq!(
        t.records.iter().map(|r| r.at).collect::<Vec<_>>(),
        [0, 20_000, 25_000, 25_000]
    );
    assert_eq!(path(&p, 0, 1), ["(root)", "visit", "visit"]);
    let ids = p.path(t.records[1].stack);
    assert_eq!(ids[1], ids[2]);
    assert_eq!(p.symbol(ids[1]).detail, "app.js:2:1");
    assert_eq!(p.symbol(ids[0]).detail, "");
}

#[test]
fn unclocked_samples_and_hit_counts_are_alternatives() {
    let mut input = json!({
        "nodes":[
            {"id":1, "callFrame":{"functionName":"A"}, "children":[2], "hitCount":2},
            {"id":2, "callFrame":{"functionName":"", "scriptId":"42"}, "hitCount":3}
        ],
        "startTime":10,"endTime":20
    });
    for expected in [[2, 3], [1, 2]] {
        let p = parse(&serde_json::to_vec(&input).unwrap()).unwrap();
        let t = &p.tracks[0];
        assert_eq!((t.kind, t.unit), (Kind::Aggregate, Unit::Samples));
        assert_eq!(
            t.records.iter().map(|r| r.weight).collect::<Vec<_>>(),
            expected
        );
        assert_eq!(path(&p, 0, 1), ["A", "(anonymous)"]);
        assert_eq!(p.symbol(p.path(t.records[1].stack)[1]).detail, "script 42");
        input["samples"] = json!([2, 2, 1]);
    }
}

#[test]
fn invalid_profiles_fail_without_echoing_input() {
    let node = json!({"id":1, "callFrame":{"functionName":"secret"}});
    for input in [
        json!({"nodes":[]}),
        json!({"nodes":[node], "samples":[]}),
        json!({"nodes":[node], "samples":[2]}),
        json!({"nodes":[node, node],"samples":[1]}),
        json!({"nodes":[node,{"id":2,"callFrame":{"functionName":"B"}}],"samples":[1]}),
        json!({"nodes":[node],"samples":[1],"timeDeltas":[]}),
        json!({"nodes":[node],"samples":[1],"timeDeltas":[1,2]}),
        json!({"nodes":[node],"samples":[1],"timeDeltas":[-5]}),
        json!({"nodes":[node],"samples":[1],"timeDeltas":[i64::MAX]}),
        json!({"nodes":[node],"samples":[1],"timeDeltas":[10],"startTime":5,"endTime":7}),
        json!({"nodes":[node],"startTime":10,"endTime":1,"samples":[1]}),
        json!({"nodes":[node],"startTime":u64::MAX,"samples":[1]}),
        json!({"nodes":[node],"samples":["secret"]}),
        json!({"nodes":[{"id":1,"parent":1,"callFrame":{"functionName":"secret"}}],"samples":[1]}),
        json!({"nodes":[{"id":1,"children":[2],"callFrame":{"functionName":"secret"}}],"samples":[1]}),
    ] {
        let error = parse(&serde_json::to_vec(&input).unwrap()).unwrap_err();
        assert!(!error.contains("secret"), "{error}");
    }
}

#[test]
fn deep_reversed_cpu_graph_is_iterative_and_bounded() {
    let mut nodes = (1..=MAX_DEPTH)
        .rev()
        .map(|id| {
            json!({
                "id":id,"callFrame":{"functionName":"f"},"parent":(id > 1).then_some(id - 1)
            })
        })
        .collect::<Vec<_>>();
    let input = json!({"nodes":nodes, "samples":[MAX_DEPTH]});
    let p = parse(&serde_json::to_vec(&input).unwrap()).unwrap();
    assert_eq!(path(&p, 0, 0).len(), MAX_DEPTH);
    nodes.insert(
        0,
        json!({"id":MAX_DEPTH + 1,"parent":MAX_DEPTH,"callFrame":{"functionName":"f"}}),
    );
    let input = json!({"nodes":nodes, "samples":[MAX_DEPTH + 1]});
    assert!(parse(&serde_json::to_vec(&input).unwrap()).is_err());
}

#[test]
fn merge_nested_durations_per_thread_without_billing_children_twice() {
    let p = parse(
        br#"{"displayTimeUnit":"ns","traceEvents":[
        {"pid":1,"tid":2,"ph":"E","ts":109},
        {"pid":1,"tid":2,"ph":"X","name":"paint","ts":104,"dur":3,"cat":"ui"},
        {"pid":1,"tid":2,"ph":"B","name":"draw","ts":102},
        {"pid":1,"tid":2,"ph":"X","name":"frame","ts":100,"dur":10,"tdur":1},
        {"pid":2,"tid":2,"ph":"X","name":"other","ts":103,"dur":1},
        {"pid":1,"tid":2,"ph":"M","name":"thread_name","args":{"name":"Main"}},
        {"pid":1,"ph":"M","name":"process_name","args":{"name":"Renderer"}}
    ]}"#,
    )
    .unwrap();
    assert!(p.notes.is_empty());
    assert_eq!(p.tracks.len(), 2);
    let t = &p.tracks[0];
    assert!(t.name.contains("Main 2") && t.name.contains("Renderer 1"));
    assert_eq!(
        (t.kind, t.unit, t.total),
        (Kind::Intervals, Unit::Time, 10_000)
    );
    assert_eq!(
        t.records.iter().map(|r| r.weight).collect::<Vec<_>>(),
        [2000, 2000, 3000, 2000, 1000]
    );
    assert_eq!(path(&p, 0, 2), ["frame", "draw", "paint"]);
    assert_eq!(path(&p, 0, 3), ["frame", "draw"]);
    assert_eq!(path(&p, 0, 4), ["frame"]);
    assert_eq!(p.symbol(p.path(t.records[2].stack)[2]).detail, "ui");
    assert_eq!(p.tracks[1].records[0].at, 3000);
}

#[test]
fn round_absolute_endpoints_of_adjacent_chrome_events() {
    let p = parse(
        br#"[
        {"ph":"X","name":"first","ts":1.2346,"dur":1.5006},
        {"ph":"X","name":"second","ts":2.7352,"dur":1}
    ]"#,
    )
    .unwrap();
    assert_eq!(p.tracks.len(), 1);
    assert_eq!(p.origin, 1235);
    assert_eq!(p.tracks[0].records[0].weight, 1500);
    assert_eq!(p.tracks[0].records[1].at, 1500);
    assert_eq!(p.tracks[0].total, 2500);
}

#[test]
fn equal_boundaries_open_in_file_order_and_crossings_use_separate_tracks() {
    let p = parse(
        br#"[
        {"ph":"B","ts":1,"name":"outer"},
        {"ph":"B","ts":1,"name":"inner"},
        {"ph":"E","ts":11},
        {"ph":"E","ts":11},
        {"ph":"X","name":"crossing","ts":5,"dur":10},
        {"ph":"X","name":"child","ts":12,"dur":1},
        {"ph":"X","name":"later","ts":30,"dur":5}
    ]"#,
    )
    .unwrap();
    assert_eq!(p.tracks.len(), 2);
    assert_eq!(path(&p, 0, 0), ["outer", "inner"]);
    assert_eq!(path(&p, 1, 1), ["crossing", "child"]);
    assert_eq!(p.tracks[0].total, 15_000);
    assert_eq!(p.tracks[1].total, 10_000);
    assert_eq!(p.tracks[0].records[1].at, 29_000);
    assert!(p.notes[0].contains("crossing"));
}

#[test]
fn retain_zero_time_marks_and_report_incomplete_or_unsupported_events() {
    let p = parse(
        br#"[
        {"ph":"i","ts":1700000000123456.001,"name":"first"},
        {"ph":"I","ts":1700000000123456.002,"name":"next","args":{"data":3}},
        {"ph":"X","ts":1700000000123456.003,"name":"zero","dur":0},
        {"ph":"R","ts":1.700000000123456004e15,"name":"mark"},
        {"ph":"E","ts":2},
        {"ph":"B","ts":3,"name":"unfinished"},
        {"ph":"b","ts":1},{"ph":"e","ts":2},{"ph":"C","ts":5},
        {"ph":"P","name":"ProfileChunk","id":"0x5","ts":1,"args":{"data":{}}}
    ]"#,
    )
    .unwrap();
    let t = &p.tracks[0];
    assert_eq!(t.total, 0);
    assert_eq!(
        t.marks.iter().map(|m| m.at).collect::<Vec<_>>(),
        [0, 1, 2, 3]
    );
    assert_eq!(p.symbol(t.marks[2].symbol).name, "zero");
    let notes = p.notes.join(" ");
    assert!(
        notes.contains("unsupported phases (3)")
            && notes.contains("unpaired B/E events (2)")
            && notes.contains("incomplete or empty CPU profiles (1)")
    );
}

#[test]
fn profile_header_owns_clock_and_thread_across_reordered_chunks() {
    let p = parse(br#"[
        {"ph":"X","pid":7,"tid":1,"ts":100,"dur":100,"name":"task"},
        {"ph":"M","pid":7,"tid":1,"name":"thread_name","args":{"name":"Main"}},
        {"ph":"P","pid":7,"tid":9,"id":"0x1","ts":250,"name":"ProfileChunk",
         "args":{"data":{"cpuProfile":{"samples":[5,5]},"timeDeltas":[8,-2]}}},
        {"ph":"P","pid":7,"tid":1,"id":"0x1","ts":110,"name":"Profile","args":{"data":{"startTime":90000}}},
        {"ph":"P","pid":7,"tid":8,"id":"0x1","ts":150,"name":"ProfileChunk",
         "args":{"data":{"cpuProfile":{"nodes":[
             {"id":5,"parent":1,"callFrame":{"functionName":"draw"}},
             {"id":1,"callFrame":{"functionName":"frame"}}
         ],"samples":[1]},"timeDeltas":[2]}}},
        {"ph":"P","pid":7,"tid":1,"id":"0x1","ts":260,"name":"ProfileChunk","args":{"data":{"endTime":91000}}},
        {"ph":"P","pid":8,"tid":1,"id":"0x1","ts":130,"name":"Profile"},
        {"ph":"P","pid":8,"tid":9,"id":"0x1","ts":200,"name":"ProfileChunk",
         "args":{"data":{"cpuProfile":{"nodes":[{"id":1,"callFrame":{"functionName":"worker"}}],"samples":[1]},"timeDeltas":[1]}}}
    ]"#).unwrap();
    assert_eq!(p.tracks.len(), 3);
    let t = &p.tracks[1];
    assert!(t.name.contains("Main 1") && t.name.contains("0x1"));
    assert_eq!((t.kind, t.total), (Kind::Points, 3));
    assert_eq!(
        t.records.iter().map(|r| r.at).collect::<Vec<_>>(),
        [12_000, 18_000, 20_000]
    );
    assert_eq!(path(&p, 1, 2), ["frame", "draw"]);
    assert_eq!(p.tracks[2].records[0].at, 31_000);
    assert_eq!(path(&p, 2, 0), ["worker"]);
}

#[test]
fn synthetic_cpu_profile_is_not_billed_as_a_duration() {
    let p = parse(
        br#"[
        {"ph":"I","name":"record","ts":0},
        {"ph":"X","name":"CpuProfile","ts":20,"dur":30,"args":{"data":{"cpuProfile":{
            "nodes":[{"id":1,"callFrame":{"functionName":"inner"}}],
            "startTime":20,"endTime":50,"samples":[1],"timeDeltas":[12]
        }}}}
    ]"#,
    )
    .unwrap();
    assert_eq!(p.tracks[0].total, 0);
    assert_eq!(p.tracks[1].records[0].at, 32_000);
    assert_eq!(p.tracks[1].total, 1);
}

#[test]
fn reject_malformed_trace_clocks_and_unsupported_json() {
    for input in [
        r"{}",
        r#"{"head":{}}"#,
        r#"{"traceEvents":[{"ph":"C","ts":0}]}"#,
        r#"[{"ph":"X","ts":1}]"#,
        r#"[{"ph":"I","ts":-1}]"#,
        r#"[{"ph":"I","ts":1e200}]"#,
        r#"[{"ph":"X","ts":18446744073709551,"dur":1}]"#,
        r#"[{"ph":"X","ts":10,"dur":-5}]"#,
        r#"[{"ph":"I","ts":0}] {}"#,
        r#"[{"ph":"P","name":"Profile","id":1,"ts":1},{"ph":"P","name":"Profile","id":1,"ts":2}]"#,
    ] {
        assert!(parse(input.as_bytes()).is_err(), "{input}");
    }
}

#[test]
fn every_duration_survives_partition_into_exclusive_intervals() {
    // combine equal endpoints, crossing spans and children of crossing spans.
    // the sum over every path containing a symbol must recover its duration.
    let input: Vec<_> = (0..128_u32)
        .map(|id| json!({"ph":"X","name":id.to_string(),"ts":id*19%41, "dur":(id*7%23)+1}))
        .collect();
    let p = parse(&serde_json::to_vec(&input).unwrap()).unwrap();
    let mut actual = vec![0u64; input.len()];
    for track in &p.tracks {
        for record in &track.records {
            for id in p.callers(record.stack) {
                let index = p.symbol(id).name.parse::<usize>().unwrap();
                actual[index] += record.weight;
            }
        }
    }
    for (duration, event) in actual.iter().zip(input) {
        assert_eq!(*duration, event["dur"].as_u64().unwrap() * 1000);
    }
}

#[test]
fn reject_a_chunk_whose_clock_precedes_its_header() {
    let bad = br#"[
        {"ph":"P","name":"Profile","id":1,"ts":1234},
        {"ph":"P","name":"ProfileChunk","id":1,"ts":1500,"args":{"data":{
            "cpuProfile":{"nodes":[{"id":1,"callFrame":{"functionName":"f"}}],"samples":[1]},
            "timeDeltas":[-3]
        }}}
    ]"#;
    assert!(parse(bad).unwrap_err().contains("clock range"));
}

#[cfg(feature = "perf")]
#[test]
fn the_toolkit_writer_and_this_reader_agree_on_every_draw() {
    use crate::profile::long_gaps;
    use ev_ui::draw::render::RenderStats;
    use ev_ui::host::{FrameKind, FrameTime, Time};
    use ev_ui::selection_measure::{Draw, Report};
    use ev_ui::{Cause, PhaseTimes};

    const I: u64 = 16_666_667;
    let base = 5_000_000_000;
    let at = |ns: u64| Time::from_nanos(ns);
    // serial, refreshes from dispatch to display, dropped. a drop between
    // two late draws does not end their run. draw 9 is a synchronous
    // flush, which carries no refresh interval. draws 10 and 11 share a
    // display time; the slower refresh of 10 makes the gap before it short.
    // every draw asks for the next frame, and draw 12 comes two refreshes
    // late.
    let rows = [
        (Some(1), Some(2), false),
        (Some(2), Some(2), false),
        (Some(3), Some(2), false),
        (Some(4), Some(3), false),
        (Some(5), None, true),
        (Some(6), Some(3), false),
        (None, None, false),
        (Some(7), Some(2), false),
        (Some(8), None, false),
        (Some(9), Some(1), false),
        (Some(10), Some(2), false),
        (Some(11), Some(1), false),
        (Some(12), Some(2), false),
    ];
    let draws = (0_u64..)
        .zip(rows)
        .map(|(i, (serial, shown, dropped))| {
            let now = base + if i == 12 { 14 } else { i } * I;
            let interval = match i {
                9 => 0,
                10 => 2 * I,
                _ => I,
            };
            Draw {
                time: FrameTime {
                    now: at(now),
                    target: at(now + interval),
                    interval,
                    kind: FrameKind::Clock,
                },
                phases: PhaseTimes {
                    build: 20_000,
                    layout: 10_000,
                    hash: 5_000,
                    paint: 30_000,
                    ..PhaseTimes::default()
                },
                begin: at(now + 100_000),
                // the first late draw's render ends after its target.
                end: at(now + if i == 3 { I + 1_000_000 } else { 300_000 }),
                serial,
                skipped: serial.is_none(),
                repeats: i == 1 || i == 6,
                render_timing: None,
                highlight: None,
                presented: shown.map(|n| at(now + n * I)),
                dropped,
                browser_placement_ns: None,
                driver_ns: None,
                build_begin: at(now + 10_000),
                cause: Cause::default(),
                next: Some(Cause::default()),
                render_stats: RenderStats::default(),
                annotations: [None; 2],
            }
        })
        .collect();
    let report = Report {
        received: Vec::new(),
        applied: Vec::new(),
        edge_changes: 0,
        draws,
        evicted: 0,
        overflow: 0,
    };
    let expected = r"
Presentation  |  13 draws, whole recording
On time             7   shown at most 1.5 refreshes after target_ns
Late                2   shown more than 1.5 refreshes after target_ns, longest run 2 (ended only by an on-time draw), worst 1 refresh late
Dropped             1   dropped: true
Missing             1   serial set, presented_ns null
Unsubmitted         1   serial null or skipped: true
Repeated            2   driver reuse eligible; measured draw still attempted
No interval         1   shown, interval_ns 0: no refresh to judge by
Not dispatched      2   no dispatch for target_ns at least one interval after the render end of a draw that asked
Displayed           9   distinct presented_ns, long gaps 3 (next presented_ns at least 1.5 * interval_ns later, the largest nonzero interval_ns shown at either time)
Behind target    p50 1.000   p95 2.000   max 2.000 refreshes   (presented_ns - target_ns) / interval_ns
Age at display   p50 2.000   p95 3.000   max 3.000 refreshes   (presented_ns - 1000 * ts) / interval_ns

Long gaps  |  next presented_ns at least 1.5 * interval_ns later, longest first, at most 10
    Start ms        End ms   Refreshes   Ended by
     200.000       266.667        2.00   serial 12, on time, render ended 16.367 ms before its target, 0 draws dispatched in between
      66.667       100.000        2.00   serial 4, 1 refresh late, render ended 1.000 ms after its target, 0 draws dispatched in between
     100.000       133.333        2.00   serial 6, 1 refresh late, render ended 16.367 ms before its target, 1 draw dispatched in between
";
    let mut json = Vec::new();
    report.write_chrome_trace(&mut json).unwrap();
    let p = parse(&json).unwrap();
    let json = String::from_utf8(json).unwrap();
    let writer = json.matches("long presentation gap").count();
    assert_eq!(long_gaps(&p.draws).len(), writer);
    // the phase spans nest: a crossing span would add a note after this.
    let summary = p.summary(0, &(0..1));
    assert!(summary.ends_with(expected), "{summary}");
}

#[test]
fn the_table_needs_every_dispatch_marker_to_carry_its_draw() {
    let args = r#""args":{"target_ns":17000000,"interval_ns":16666667,"serial":1,
        "presented_ns":18000000,"skipped":false,"dropped":false}"#;
    // a trace from before the arguments existed has no table and no note.
    let p = parse(br#"[{"ph":"i","ts":1,"name":"Clock dispatch"}]"#).unwrap();
    assert!(p.draws.is_empty() && p.notes.is_empty());
    assert!(!p.summary(0, &(0..1)).contains("Presentation"));
    // one marker that cannot be a row drops the whole table.
    let p = parse(
        format!(
            r#"[{{"ph":"i","ts":1,"name":"Clock dispatch",{args}}},
            {{"ph":"i","ts":2,"name":"Clock dispatch","args":{{"target_ns":1,
            "serial":1,"presented_ns":null,"skipped":false,"dropped":false}}}}]"#
        )
        .as_bytes(),
    )
    .unwrap();
    assert!(p.draws.is_empty());
    assert!(p.notes[0].contains("Skipped the presentation table"));
    // times move to the profile clock with everything else.
    let p = parse(
        format!(
            r#"[{{"ph":"i","ts":1000.000,"name":"Clock dispatch",{args}}},
            {{"ph":"X","ts":1100.000,"dur":200,"name":"render"}}]"#
        )
        .as_bytes(),
    )
    .unwrap();
    let d = p.draws[0];
    assert_eq!(p.origin, 1_000_000);
    assert_eq!(
        (d.dispatch, d.target, d.presented, d.render_end),
        (0, 16_000_000, Some(17_000_000), Some(300_000))
    );
    // a trace from before the next request cannot count undispatched refreshes.
    assert!(!p.summary(0, &(0..1)).contains("Not dispatched"));
    assert!(d.repeats.is_none());
    assert!(!p.summary(0, &(0..1)).contains("Repeated"));
}
