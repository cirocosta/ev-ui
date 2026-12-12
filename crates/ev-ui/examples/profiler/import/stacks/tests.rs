use super::*;

fn names(p: &Profile, stack: StackId) -> Vec<&str> {
    p.path(stack)
        .into_iter()
        .map(|id| p.symbol(id).name.as_str())
        .collect()
}

#[test]
fn folded_weights_have_no_clock_or_implied_unit() {
    let p = folded("# comment\r\nmain;f;f;函数  1\r\nmain;f;f;函数 3\nworker loop\t5").unwrap();
    let [t] = &p.tracks[..] else { panic!() };
    assert_eq!((t.kind, t.unit, t.total), (Kind::Aggregate, Unit::Count, 9));
    assert_eq!(names(&p, t.records[0].stack), ["main", "f", "f", "函数"]);
    assert_eq!(names(&p, t.records.last().unwrap().stack), ["worker loop"]);
}

#[test]
fn folded_rejects_malformed_counts_and_missing_frames() {
    for text in [
        "",
        "# comment",
        "a;b",
        "a; 3",
        "a;;b 3",
        "a; b -1",
        "a;b 0",
        "a;b 0.1",
        "a;b 18446744073709551616",
        "a;b 18446744073709551615\nc;d 1",
    ] {
        assert!(folded(text).is_err(), "{text}");
    }
}

#[test]
fn sample_emits_only_exclusive_counts_and_keeps_recursion() {
    let input = "Analysis of sampling demo (pid 1) every 1 millisecond
Process: demo [1]

Call graph:
    9 Thread_23   DispatchQueue_1: main (serial)
    + 8 start  (in dyld) + 3  [0x1]
    + ! 6 foo  (in demo) + 1  [0x2]
    + ! : 3 foo  (in demo) + 2  [0x3]
    + ! : | 1 -[Obj do:  more:]  (in App Kit) + 7  (App.m:27)  [0x4]
    + ! 1 ???  (in <unknown binary>)  [0x5]
    5 Thread_42: ev-arena
      5 Thread_9_start  (in libpthread)
        5 semaphore_wait_trap  (in libkernel)

Total number in stack (recursive counted multiple, when >=5):
    999 start
Sort by top of stack, same collapsed (when >= 5):
Binary Images:";
    assert!(looks_like_sample(input));
    let p = sample(input).unwrap();
    let [main, worker] = &p.tracks[..] else {
        panic!()
    };
    assert_eq!(
        (main.kind, main.unit, main.total),
        (Kind::Aggregate, Unit::Samples, 9)
    );
    assert!(main.name.contains("DispatchQueue_1"));
    assert!(worker.name.contains("ev-arena"));
    assert_eq!(worker.total, 5);
    assert_eq!(
        names(&p, worker.records[0].stack),
        ["Thread_9_start", "semaphore_wait_trap"]
    );
    let counts: Vec<_> = main
        .records
        .iter()
        .map(|r| (names(&p, r.stack), r.weight))
        .collect();
    assert_eq!(counts.len(), 6);
    assert!(counts.contains(&(vec!["start", "foo", "foo"], 2)));
    assert!(counts.contains(&(vec!["start", "foo"], 3)));
    assert!(counts.contains(&(vec!["start"], 1)));
    assert!(counts.contains(&(vec!["start", "0x5"], 1)));
    assert!(counts.contains(&(vec!["[no stack]"], 1)));
    let deepest = main
        .records
        .iter()
        .map(|r| p.path(r.stack))
        .max_by_key(Vec::len)
        .unwrap();
    assert_eq!(deepest.len(), 4);
    assert_eq!(deepest[1], deepest[2]);
    let method = p.symbol(deepest[3]);
    assert_eq!(method.name, "-[Obj do:  more:]");
    assert!(method.detail.contains("App Kit"));
    assert!(method.detail.contains("App.m:27"));
}

#[test]
fn sample_rejects_empty_trees_bad_indents_and_overdrawn_parents() {
    for graph in [
        "\nTotal number in stack (recursive counted multiple, when >=5):",
        "    2 main",
        "    2 Thread_",
        "    2 Thread_1\n    + 1 Thread_2",
        "    2 Thread_1\n    + 1 f  (in )",
        "    0 Thread_1",
        "    2 Thread_1\n    + ! 2 main",
        "    2 Thread_1\n     2 main",
        "    2 Thread_1\n    + ! 2",
        "    2 Thread_1\n    + 1 foo\n    + 2 bar",
        "    2 Thread_1\n    + 2 foo\n    + ! 3 bar",
        "    2 Thread_1\n    + 2 foo\nbroken",
    ] {
        assert!(sample(&format!("Call graph:\n{graph}")).is_err(), "{graph}");
    }
}

#[test]
fn sample_keeps_image_variants_and_source_paths_with_spaces() {
    let p = sample(
        "Call graph:
    2 Thread_1
    + 1 visit  (in App (Beta)) + 40  (/src/My  App/View.mm:18)  [0x1]
    + 1 visit  (in App (Beta)) + 26  (/src/My  App/View.mm:20)  [0x2]",
    )
    .unwrap();
    let sites: Vec<_> = p.tracks[0]
        .records
        .iter()
        .map(|r| p.symbol(p.path(r.stack)[0]).detail.as_str())
        .collect();
    assert_eq!(
        sites,
        [
            "App (Beta) (/src/My  App/View.mm:18)",
            "App (Beta) (/src/My  App/View.mm:20)"
        ]
    );
}

#[test]
fn labels_bound_temporary_formatting_and_leave_input_out_of_errors() {
    let huge = "private".repeat(50_000);
    let mac = format!("Call graph:\n    1 Thread_1\n      1 run  (in app)  ({huge}:1)");
    for result in [sample(&mac), folded(&format!("root;{huge} 4"))] {
        assert!(!result.unwrap_err().contains("private"));
    }
}

#[test]
fn bounded_working_stacks_for_aggregate_formats() {
    use std::fmt::Write;
    let mut graph = String::from("Call graph:\n    1 Thread_1\n");
    let mut plain = String::new();
    for i in 1..=MAX_DEPTH {
        writeln!(graph, "    {}1 f", "  ".repeat(i)).unwrap();
        plain.push_str("f;");
    }
    assert!(sample(&graph).is_ok());
    assert!(folded(&format!("{} 1", plain.trim_end_matches(';'))).is_ok());
    writeln!(graph, "    {}1 f", "  ".repeat(MAX_DEPTH + 1)).unwrap();
    assert!(sample(&graph).is_err());
    assert!(folded(&format!("{plain}f 1")).is_err());
}
