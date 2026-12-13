use crate::{
    import::{Recording, read},
    profile::{Kind, MAX_DEPTH, Profile, Unit},
};
use serde_json::{Value, json};
use std::io::Write;

fn load(input: &Value) -> Result<Profile, String> {
    let Recording::Stacks(p) =
        Recording::decode("profile.json", &serde_json::to_vec(input).unwrap())?
    else {
        panic!("expected a stack report")
    };
    Ok(p)
}

fn samply() -> Value {
    json!({
        "meta":{"preprocessedProfileVersion":75,"symbolicated":false,
                "sampleUnits":{"time":"ms","threadCPUDelta":"µs"}},
        "shared":{
            "stringArray":["main","lib.so","0x2a","pulse","paint"],
            "resourceTable":{"length":1,"name":[1]},
            "funcTable":{"length":2,"name":[0,2],"resource":[0,0],"source":[0,0],"flags":[0,4]},
            "frameTable":{"length":2,"func":[0,1]},
            "stackTable":{"length":3,"prefixOffset":[0,1,1],"frame":[0,1,1]}
        },
        "threads":[
            {"name":"app","pid":"42","tid":"42",
             "samples":{"length":4,"stack":[null,2,1,0],"weightType":"samples","weight":[1,7,2,0],
                        "timeDeltas":[1,0.000_001,1.25,1],"threadCPUDelta":[1,0,0,0]}},
            {"name":"worker","processName":"app","pid":"42","tid":43,
             "samples":{"length":1,"stack":[2],"time":[0.5],"weight":null}},
            {"name":"markers","pid":"42","tid":"44.1",
             "markers":{"length":4,"phase":[0,1,2,3],"name":[3,4,4,4],
                        "startTime":[-1,1,5,0],"endTime":[null,4,0,6]}}
        ]
    })
}

#[test]
fn gzipped_shared_tables_keep_weights_recursion_and_marker_boundaries() {
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gzip.write_all(samply().to_string().as_bytes()).unwrap();
    let bytes = read(gzip.finish().unwrap().as_slice()).unwrap();
    let Recording::Stacks(p) = Recording::decode("profile.json.gz", &bytes).unwrap() else {
        panic!()
    };
    let [main, worker, markers] = p.tracks.as_slice() else {
        panic!()
    };
    assert_eq!(p.source, "Firefox / Samply");
    assert_eq!(p.origin, -1_000_000);
    assert_eq!(
        (main.kind, main.unit, main.total),
        (Kind::Points, Unit::Samples, 9)
    );
    assert_eq!(main.records.len(), 2);
    assert_eq!((main.records[0].at, main.records[0].weight), (2_000_001, 7));
    assert_eq!(main.records[1].at, 3_250_001);
    let cpu = main.cpu.as_ref().unwrap();
    assert_eq!((cpu.raw_ns, cpu.attributed_ns), (1_000, 0));
    assert_eq!(cpu.deltas_ns, [Some(0), Some(0)]);
    assert!(worker.cpu.is_none() && markers.cpu.is_none());
    let path = p.path(main.records[0].stack);
    assert_eq!(path.len(), 3);
    assert_eq!(path[1], path[2]);
    assert_eq!(p.symbol(path[0]).name, "main");
    assert!(p.symbol(path[0]).detail.is_empty());
    assert_eq!(p.symbol(path[1]).name, "0x2a");
    assert_eq!(p.symbol(path[1]).detail, "lib.so");
    assert!(
        worker.name.contains("app") && worker.name.contains("worker") && worker.name.contains("43")
    );
    assert_eq!((worker.records[0].at, worker.total), (1_500_000, 1));
    assert_eq!(worker.records[0].stack, main.records[0].stack);
    assert!(markers.records.is_empty());
    assert_eq!(
        markers
            .marks
            .iter()
            .map(|m| (m.at, p.symbol(m.symbol).name.as_str()))
            .collect::<Vec<_>>(),
        [
            (0, "pulse"),
            (2_000_000, "paint (start)"),
            (5_000_000, "paint (end)"),
            (6_000_000, "paint (start)"),
            (7_000_000, "paint (end)")
        ]
    );
    assert!(p.notes.iter().any(|n| n.contains("without a stack")));
    assert!(p.notes.iter().any(|n| n.contains("symbolicated")));
}

#[test]
fn per_thread_tables_and_shared_strings_keep_source_locations_separate() {
    for version in [49, 58] {
        let mut p = json!({
            "meta":{"preprocessedProfileVersion":version,"symbolicated":true},
            "threads":[{"name":"main","pid":13,"tid":2,
                "stackTable":{"length":2,"frame":[0,1],"prefix":[null,0]},
                "frameTable":{"length":2,"func":[0,1]},
                "funcTable":{"length":2,"name":[0,1],"resource":[-1,-1],"lineNumber":[null,8],"columnNumber":[null,3]},
                "samples":{"length":1,"stack":[1],"time":[4.123_456],"weight":[0.125],"weightType":"tracing-ms"} }]
        });
        let strings = json!(["root", "draw", "index.js"]);
        if version == 49 {
            p["threads"][0]["stringArray"] = strings;
            p["threads"][0]["funcTable"]["fileName"] = json!([null, 2]);
        } else {
            p["shared"] = json!({"stringArray":strings,"sources":{"length":1,"filename":[2]}});
            p["threads"][0]["funcTable"]["source"] = json!([null, 0]);
        }
        let out = load(&p).unwrap();
        let t = &out.tracks[0];
        assert_eq!(
            (out.origin, t.kind, t.total, t.unit),
            (4_123_456, Kind::Intervals, 125_000, Unit::Time)
        );
        let ids = out.path(t.records[0].stack);
        assert_eq!(out.symbol(ids[0]).name, "root");
        assert_eq!(out.symbol(ids[1]).detail, "index.js:8:3");
    }
}

#[test]
fn missing_samples_still_define_the_shared_clock() {
    let mut input = samply();
    input["threads"] = json!([{"name":"app","samples":{
        "length":4, "time":[0,100,120,130], "stack":[null,0,0,0], "weight":[1,1,1,0]
    }}]);
    let p = load(&input).unwrap();
    assert_eq!(p.origin, 0);
    let t = &p.tracks[0];
    assert_eq!(p.domain(t), 0..130_000_001);
    assert!(t.inside(&(0..10_000_000)).is_empty());
    assert_eq!(t.inside(&(100_000_000..121_000_000)), 0..2);
    input["threads"][0]["samples"]["weightType"] = json!("tracing-ms");
    input["threads"][0]["samples"]["weight"] = json!([20, 10, 1, 4]);
    input["threads"][0]["samples"]["stack"][3] = Value::Null;
    let p = load(&input).unwrap();
    assert_eq!(p.origin, 0);
    assert_eq!(p.domain(&p.tracks[0]), 0..134_000_000);
    assert_eq!(p.tracks[0].total, 11_000_000);
}

#[test]
fn sourced_functions_in_different_resources_stay_distinct() {
    let mut input = samply();
    input["shared"]["stringArray"] = json!(["draw", "libA", "libB", "frame.rs"]);
    input["shared"]["resourceTable"] = json!({"length":2,"name":[1,2]});
    input["shared"]["sources"] = json!({"length":1,"filename":[3]});
    input["shared"]["funcTable"] = json!({
        "length":2,"name":[0,0],"resource":[0,1],"source":[0,0],"lineNumber":[8,8],"flags":[28,28]
    });
    input["threads"] = json!([{"name":"app","samples":{"length":1,"time":[0],"stack":[1]}}]);
    let p = load(&input).unwrap();
    let path = p.path(p.tracks[0].records[0].stack);
    assert_ne!(path[0], path[1]);
    assert_eq!(p.symbol(path[0]).detail, "libA · frame.rs:8");
    assert_eq!(p.symbol(path[1]).detail, "libB · frame.rs:8");
}

#[test]
fn byte_weights_keep_the_clock_and_fractional_deltas_accumulate() {
    let mut p = samply();
    p["threads"] = json!([{"name":"memory","samples":{
        "length":4, "weightType":"bytes", "stack":[0,null,0,2],
        "timeDeltas":[0,4e-7,4e-7,4e-7],"weight":[512,128,64,8]
    }}]);
    let profile = load(&p).unwrap();
    let track = &profile.tracks[0];
    assert_eq!(
        (track.kind, track.unit, track.total),
        (Kind::Points, Unit::Bytes, 584)
    );
    assert_eq!(
        track.records.iter().map(|r| r.at).collect::<Vec<_>>(),
        [0, 1, 1]
    );
}

#[test]
fn missing_stacks_do_not_hide_invalid_weights() {
    let mut p = samply();
    p["threads"][0]["samples"]["weight"][0] = json!("secret");
    assert!(load(&p).is_err());
}

#[test]
fn thread_cpu_follows_sorted_rows_and_keeps_raw_totals() {
    for (unit, scale) in [("ns", 1), ("µs", 1_000)] {
        let mut p = samply();
        p["meta"]["sampleUnits"]["threadCPUDelta"] = json!(unit);
        p["threads"][0]["samples"] = json!({
            "length":8,"stack":[0,2,1,null,0,1,2,0],"weight":[1,2,3,4,0,6,7,8],
            "time":[3,1,1,2,3,4,2,1],"threadCPUDelta":[50,11,0,13,9,null,16,17]
        });
        let profile = load(&p).unwrap();
        let t = &profile.tracks[0];
        let cpu = t.cpu.as_ref().unwrap();
        assert_eq!((t.unit, t.total), (Unit::Samples, 27));
        assert_eq!(
            t.records.iter().map(|r| r.weight).collect::<Vec<_>>(),
            [2, 3, 8, 7, 1, 6]
        );
        assert_eq!(
            cpu.deltas_ns,
            [
                Some(11 * scale),
                Some(0),
                Some(17 * scale),
                Some(16 * scale),
                None,
                None
            ]
        );
        assert_eq!(cpu.missing, 1);
        assert_eq!((cpu.raw_ns, cpu.attributed_ns), (116 * scale, 44 * scale));
    }
}

#[test]
fn cpu_with_unknown_units_does_not_invent_time() {
    for unit in [json!("variable CPU cycles"), Value::Null] {
        let mut p = samply();
        p["meta"]["sampleUnits"]["threadCPUDelta"] = unit;
        let profile = load(&p).unwrap();
        let thread = &profile.tracks[0];
        assert!(thread.cpu.is_none());
        assert_eq!(thread.total, 9);
        assert!(profile.notes.iter().any(|note| note.contains("CPU deltas")));
    }
}

#[test]
fn an_empty_cpu_column_does_not_make_a_marker_thread_look_measured() {
    let mut p = samply();
    p["threads"][2]["samples"] = json!({
        "length":0, "timeDeltas":[], "stack":[], "threadCPUDelta":[]
    });
    let profile = load(&p).unwrap();
    let markers = &profile.tracks[2];
    assert!(markers.cpu.is_none());
    assert_eq!(markers.marks.len(), 5);
}

#[test]
fn rejects_misaligned_negative_and_overflowing_cpu_deltas() {
    for cpu in [
        json!([1, 2, 3]),
        json!([1, 2, 3, 4, 5]),
        json!([1, 2, -1, 0]),
        json!([1, "secret", 3, 4]),
        json!([u64::MAX, 0, 0, 0]),
        json!([u64::MAX / 1000, 1, 0, 0]),
    ] {
        let mut p = samply();
        p["threads"][0]["samples"]["threadCPUDelta"] = cpu;
        let message = load(&p).unwrap_err();
        assert!(!message.contains("secret"));
    }
}

#[test]
fn rejects_corrupt_tables_and_non_measurements() {
    for (path, bad) in [
        ("/shared/stackTable/prefixOffset", json!([0, 2, 1])),
        ("/shared/stackTable/frame", json!([1, 1, 2])),
        ("/shared/frameTable/func", json!([0, 2])),
        ("/shared/funcTable/name", json!([0, 50])),
        ("/shared/funcTable/resource", json!([0, 3])),
        ("/threads/0/samples/length", json!(4_000_001)),
        ("/threads/0/tid", json!({"value":"secret"})),
        ("/threads/0/samples/stack", json!([0, 1, 2, 4])),
        ("/threads/0/samples/timeDeltas", json!([0, 1, 2])),
        ("/threads/0/samples/timeDeltas", json!([0, 1, 2, 1e25])),
        ("/threads/0/samples/weight", json!([1, -1, 1, 1])),
        ("/threads/0/samples/weight", json!([1, 1.25, 1, 1])),
        ("/threads/0/samples/weightType", json!("secret")),
        ("/threads/2/markers/name", json!([3, 4, 4, 4, 4])),
        ("/threads/2/markers/endTime", json!([0, 0, 0, 4])),
        ("/threads/2/markers/phase", json!([0, 0, 2, 7])),
        ("/meta/sampleUnits/time", json!("bytes")),
        ("/meta/preprocessedProfileVersion", Value::Null),
    ] {
        let mut data = samply();
        *data.pointer_mut(path).unwrap() = bad;
        let message = load(&data).unwrap_err();
        assert!(!message.contains("secret"), "{path} {message}");
    }
    let mut p = samply();
    let mut offsets = vec![1; MAX_DEPTH + 1];
    offsets[0] = 0;
    p["shared"]["stackTable"] =
        json!({"length":offsets.len(),"frame":vec![0;offsets.len()],"prefixOffset":offsets});
    assert!(load(&p).unwrap_err().contains("depth"));
}
