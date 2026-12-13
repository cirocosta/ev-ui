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
    assert!(!looks_like_perf(input));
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
    3 Thread_1
    + 1 visit  (in App (Beta)) + 40  (/src/My  App/View.mm:18)  [0x1]
    + 1 visit  (in App (Beta)) + 26  (/src/My  App/View.mm:20)  [0x2]
    + 1 visit  (in App) + 40  (/src/My  App/View.mm:18)  [0x3]",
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
            "App (Beta) · (/src/My  App/View.mm:18)",
            "App (Beta) · (/src/My  App/View.mm:20)",
            "App · (/src/My  App/View.mm:18)"
        ]
    );
}

#[test]
fn perf_reverses_callchains_and_keeps_exact_per_thread_event_clocks() {
    let input = "# perf script --header
#
pool  7 51/52 [003] 12345678.000000002: 10010 cycles:u:
    7ff1 worker::operator+(int)+0xfe (/bin/Test App (deleted))
    7ff2 run+0x5 (/bin/Test App)
    7ff3 run+0x2 (/bin/Test App)

pool  7 51/52 [002] 12345678.000000001: 20202 cycles:u:
    ffff [unknown] ([kernel.kallsyms])
pool  7 51/53 12345678.5: cycles:u:
    7ff4 run (inlined)
pool  7 51/52 [001] 12345679.000000: instructions: 7ff5 run (/bin/Test App)";
    assert!(looks_like_perf(input));
    assert!(!looks_like_sample(input));
    let p = perf(input).unwrap();
    let [a, b, c] = &p.tracks[..] else { panic!() };
    assert_eq!((a.kind, a.unit, a.total), (Kind::Points, Unit::Samples, 2));
    assert!(a.name.contains("pool  7 51/52"));
    assert!(a.name.contains("cycles:u"));
    assert!(b.name.contains("51/53"));
    assert!(c.name.contains("instructions"));
    assert!(p.notes.iter().any(|n| n.contains("period")));
    assert_eq!((a.records[0].at, a.records[1].at), (0, 1));
    assert_eq!(
        (b.records[0].at, c.records[0].at),
        (499_999_999, 999_999_999)
    );
    let stack = a.records[1].stack;
    assert_eq!(names(&p, stack), ["run", "run", "worker::operator+(int)"]);
    let path = p.path(stack);
    assert_eq!(path[0], path[1]);
    assert_eq!(p.symbol(path[2]).detail, "/bin/Test App (deleted)");
    assert_eq!(names(&p, a.records[0].stack), ["0xffff"]);
}

#[test]
fn perf_distinguishes_idle_threads_and_preserves_coincident_points() {
    let p = perf(
        "swapper 0 [000] 0.000: cpu-clock: 1 wait ([kernel.kallsyms])
swapper 0 [001] 0.000: cpu-clock: 2 wait ([kernel.kallsyms])
task 44 0.000: cpu-clock: 3 a (lib)
task 44 0.000: cpu-clock: 4 b (lib)",
    )
    .unwrap();
    assert_eq!(p.tracks.len(), 3);
    assert_ne!(p.tracks[0].name, p.tracks[1].name);
    assert_eq!(p.tracks[2].records.len(), 2);
}

#[test]
fn perf_rejects_ambiguous_records_with_export_help() {
    for bad in [
        "task 1 cycles:\n1 a (lib)",
        "task 1 0.000: cycles:\n",
        "task 1 18446744074.1: cycles:\n1 a (lib)",
        "task 1 0.0000000001: cycles:\n1 a (lib)",
        "task 1 2.0: cycles:\ninvalid stack row",
        "task 1 2.0: cycles:\n11 foo ()",
        "task 1 2.0: cycles:\n1 a (lib)\n\n2 b (lib)",
        "task 1 2.0: cycles:\n1 a (lib)\ntask 1 3.0: cycles:",
        "task 1 2.0: sched:sched_switch: prev_comm=task",
    ] {
        let error = perf(bad).unwrap_err();
        assert!(error.contains(PERF_EXPORT), "{bad}: {error}");
        assert!(!error.contains("task"));
    }
}

#[test]
fn labels_bound_temporary_formatting_and_leave_input_out_of_errors() {
    let huge = "private".repeat(50_000);
    let mac = format!("Call graph:\n    1 Thread_1\n      1 run  (in app)  ({huge}:1)");
    let linux = format!("{huge} 1 1.0: cycles:\n11 foo (binary)");
    for result in [
        sample(&mac),
        perf(&linux),
        folded(&format!("root;{huge} 4")),
    ] {
        assert!(!result.unwrap_err().contains("private"));
    }
}

#[test]
fn bounded_working_stacks_across_all_three_formats() {
    use std::fmt::Write;
    let mut graph = String::from("Call graph:\n    1 Thread_1\n");
    let mut linux = String::from("task 1 1.0: cycles:\n");
    let mut plain = String::new();
    for i in 1..=MAX_DEPTH {
        writeln!(graph, "    {}1 f", "  ".repeat(i)).unwrap();
        linux.push_str("1 f (lib)\n");
        plain.push_str("f;");
    }
    assert!(sample(&graph).is_ok());
    assert!(perf(&linux).is_ok());
    assert!(folded(&format!("{} 1", plain.trim_end_matches(';'))).is_ok());
    writeln!(graph, "    {}1 f", "  ".repeat(MAX_DEPTH + 1)).unwrap();
    linux.push_str("1 f (lib)\n");
    assert!(sample(&graph).is_err());
    assert!(perf(&linux).is_err());
    assert!(folded(&format!("{plain}f 1")).is_err());
}
