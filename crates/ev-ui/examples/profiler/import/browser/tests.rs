use super::parse;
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
