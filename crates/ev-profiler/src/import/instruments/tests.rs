use super::*;

const ROW: &str = r#"<row>
  <sample-time id="1" fmt="00:00.000.001">9007199254740993</sample-time>
  <thread id="2" fmt="Main (0x1) (demo, pid: 6)">
    <tid id="3">1</tid><process id="4" fmt="demo (6)"><pid id="5">6</pid></process>
  </thread>
  <process ref="4"/><core id="6">0</core><thread-state id="7">Running</thread-state>
  <weight id="8" fmt="1.00 ms">1000001</weight>
  <tagged-backtrace id="9">
    <frame id="10" name="paint&lt;T&gt;" addr="0x123">
      <binary id="11" name="demo" path="/private/bin/demo"/>
      <source line="8"><path id="12">/private/src/a&amp;b.rs</path></source>
    </frame>
    <frame ref="10"/>
    <frame id="13" name="start">
      <binary ref="11"/><source line="20"><path ref="12"/></source>
    </frame>
  </tagged-backtrace>
</row>"#;

fn query(rows: &str) -> String {
    format!(
        r#"<?xml version="1.0"?>
        <trace-query-result><node xpath="//trace-toc[1]/run[1]/data[1]/table[17]">
        <schema name="time-profile"><col><name>Sample Time</name></col></schema>
        {rows}</node></trace-query-result>"#
    )
}

#[test]
fn keeps_integer_clocks_point_weights_and_recursive_frames_across_threads() {
    let rows = format!(
        r#"{ROW}
        <row><sample-time>9007199254740992</sample-time><thread ref="2"/>
          <weight ref="8"/><tagged-backtrace ref="9"/></row>
        <row><sample-time ref="1"/><thread fmt="渲染 &amp; UI"><process ref="4"/></thread>
          <weight>42</weight><tagged-backtrace ref="9"/></row>"#
    );
    let profile = xml(query(&rows).as_bytes()).unwrap();
    assert_eq!(profile.source, "Instruments");
    assert_eq!(profile.tracks.len(), 2);
    let main = &profile.tracks[0];
    let worker = &profile.tracks[1];
    assert_eq!(main.kind, Kind::Points);
    assert_eq!(main.unit, Unit::Time);
    assert_eq!(main.total, 2_000_002);
    assert_eq!(main.records[0].at, 0);
    assert_eq!(main.records[1].at, 1);
    assert_eq!(worker.name, "渲染 & UI · demo (6)");
    assert_eq!(worker.records[0].at, 1);
    assert_eq!(worker.records[0].weight, 42);
    let stack = worker.records[0].stack;
    assert!(main.records.iter().all(|r| r.stack == stack));
    let path = profile.path(stack);
    assert_eq!(path.len(), 3);
    assert_eq!(path[1], path[2]);
    assert_eq!(profile.symbol(path[0]).name, "start");
    assert_eq!(profile.symbol(path[0]).detail, "demo · a&b.rs:20");
    assert_eq!(profile.symbol(path[1]).name, "paint<T>");
    assert_eq!(profile.symbol(path[1]).detail, "demo · a&b.rs:8");
}

#[test]
fn equal_source_basenames_keep_separate_sites_without_publishing_paths() {
    use std::fmt::Write;
    let mut rows = String::new();
    for (i, path) in [
        r#"<path id="2">/a/mod.c</path>"#,
        "<path>/b/mod.c</path>",
        "<path>/&#x61;/mod.c</path>",
        r#"<path ref="2"/>"#,
    ]
    .into_iter()
    .enumerate()
    {
        let thread = if i == 0 {
            r#"<thread id="1" fmt="main"/>"#
        } else {
            r#"<thread ref="1"/>"#
        };
        writeln!(
            rows,
            r#"<row><sample-time>{i}</sample-time>{thread}<weight>1</weight>
            <tagged-backtrace><frame name="visit"><binary name="demo"/>
              <source line="12">{path}</source>
            </frame></tagged-backtrace></row>"#
        )
        .unwrap();
    }
    let p = xml(query(&rows).as_bytes()).unwrap();
    let records = &p.tracks[0].records;
    let site = |i: usize| p.node(records[i].stack).unwrap().symbol;
    let (a, b) = (site(0), site(1));
    assert_ne!(a, b);
    assert_eq!((site(2), site(3)), (a, a));
    for id in [a, b] {
        assert_eq!(p.symbol(id).name, "visit");
        assert_eq!(p.symbol(id).detail, "demo · mod.c:12");
    }
    let view = crate::explore::Explorer::new(p, "paths".into(), 0, 0..4);
    let selection = view.evidence("paths.png");
    assert_eq!(selection.analysis.symbol(a).direct, 3);
    assert_eq!(selection.analysis.symbol(b).direct, 1);
    let md = crate::evidence::stacks(selection, Some(selection), None).unwrap();
    assert!(md.contains("Ambiguous labels excluded from changes** · 1"));
    for path in ["/a/mod.c", "/b/mod.c"] {
        assert!(!format!("{:?}", selection.profile).contains(path));
        assert!(!md.contains(path));
    }
}

#[test]
fn repeated_paths_reuse_their_slot_at_the_import_limit() {
    let mut t = Table::new();
    t.path_bytes_left = "/a/mod.c".len();
    assert_eq!(t.path("/a/mod.c").unwrap(), 0);
    assert_eq!(t.path_bytes_left, 0);
    assert_eq!(t.path("/&#x61;/mod.c").unwrap(), 0);
    assert_eq!(t.path("/b/mod.c").unwrap_err(), LIMIT);

    t.path_bytes_left = MAX_PATH_BYTES;
    t.text.resize_with(MAX_SYMBOLS, String::new);
    assert_eq!(t.path("/a/mod.c").unwrap(), 0);
    assert_eq!(t.path("/b/mod.c").unwrap_err(), LIMIT);
}

#[test]
fn preserves_unsymbolicated_and_missing_stacks() {
    let rows = r#"
        <row><sample-time>2</sample-time><thread id="23"><process fmt="demo"/><tid>5</tid></thread>
          <sentinel/><weight>2</weight>
          <tagged-backtrace><frame addr="0x123"/></tagged-backtrace></row>
        <row><sample-time>4</sample-time><thread ref="23"/>
          <weight>3</weight><sentinel/></row>"#;
    let profile = xml(query(rows).as_bytes()).unwrap();
    let track = &profile.tracks[0];
    assert_eq!(track.name, "Thread 5 · demo");
    assert_eq!(track.total, 5);
    let names = track
        .records
        .iter()
        .map(|r| profile.symbol(profile.path(r.stack)[0]).name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(names, ["0x123", "[no stack]"]);
    assert!(profile.notes.iter().any(|note| note.contains("[no stack]")));
}

#[test]
fn rejects_bad_references_conflicting_fields_and_malformed_xml() {
    let good = query(ROW);
    for bad in [
        good.replace(r#"<frame ref="10"/>"#, r#"<frame ref="11"/>"#),
        good.replace(r#"<frame ref="10"/>"#, r#"<frame ref="20"/>"#),
        good.replace(r#"<frame ref="10"/>"#, r#"<frame ref="10" id="14"/>"#),
        good.replace(r#"<frame ref="10"/>"#, r#"<frame ref="10" name="other"/>"#),
        good.replace("</thread>", r#"<process ref="4"/></thread>"#),
        good.replace(r#"frame id="13""#, r#"frame id="10""#),
        good.replace("</row>", "<weight>10</weight></row>"),
        good.replace("1000001", "0"),
        good.replace("9007199254740993", "18446744073709551616"),
        good.replace("</node>", ""),
        good.replace("&amp;", "&unknown;"),
        good.replace("</trace-query-result>", ""),
        format!("<!DOCTYPE example>{good}"),
    ] {
        assert!(xml(bad.as_bytes()).is_err(), "{bad}");
    }
}

#[test]
fn suggests_a_symbolicated_export_for_raw_tables_or_multiple_runs() {
    let good = query(ROW);
    for unsupported in [
        good.replace("time-profile", "time-sample"),
        good.replace(
            "</node>",
            r#"</node><node><schema name="time-profile"/></node>"#,
        ),
        "<trace-toc/>".to_string(),
    ] {
        let error = xml(unsupported.as_bytes()).unwrap_err();
        assert!(error.contains("xcrun xctrace export"));
        assert!(error.contains("time-profile"));
    }
}

#[test]
fn bounds_xml_nesting_and_stack_width_independently_of_ids() {
    let bad = query(&"<x>".repeat(40));
    assert_eq!(xml(bad.as_bytes()).unwrap_err(), LIMIT);
    let stack = query(ROW).replace(
        r#"<frame ref="10"/>"#,
        &r#"<frame ref="10"/>"#.repeat(MAX_DEPTH),
    );
    assert!(xml(stack.as_bytes()).is_err());
    let sparse = query(ROW).replace(r#"id="13""#, r#"id="4294967295""#);
    assert!(xml(sparse.as_bytes()).is_ok());
}

#[cfg(target_os = "macos")]
#[test]
fn refuses_to_export_an_ordinary_directory() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    assert!(bundle(path).unwrap_err().contains(".trace bundle"));
}
