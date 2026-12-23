use super::*;
use crate::profile::Builder;

struct Fixture {
    profile: Profile,
    range: Range<u64>,
    analysis: Analysis,
}

impl Fixture {
    fn new(profile: Profile, range: Range<u64>) -> Self {
        let analysis = Analysis::new(&profile, &profile.tracks[0], &range);
        Self {
            profile,
            range,
            analysis,
        }
    }

    fn selection(&self) -> Selection<'_> {
        Selection {
            profile: &self.profile,
            track: 0,
            range: &self.range,
            analysis: &self.analysis,
            image: None,
            query: None,
        }
    }

    fn aggregate(rows: &[(&str, &str, u64)]) -> Self {
        let mut b = Builder::new("fixture");
        let t = b.track("heap", Kind::Aggregate, Unit::Bytes).unwrap();
        for &(name, detail, weight) in rows {
            let symbol = b.symbol(name, detail).unwrap();
            let stack = b.stack(&[symbol]).unwrap();
            b.add(t, weight, stack).unwrap();
        }
        let profile = b.finish().unwrap();
        let range = profile.domain(&profile.tracks[0]);
        Self::new(profile, range)
    }
}

#[test]
fn normalizes_weight_and_ranks_new_removed_and_tied_leaves() {
    let old = Fixture::aggregate(&[("stay", "", 60), ("gone", "", 40)]);
    let new = Fixture::aggregate(&[("stay", "", 80), ("b", "", 60), ("a", "", 60)]);
    let mut after = new.selection();
    let mut before = old.selection();
    before.image = Some("before.png");
    after.image = Some("profile.png");
    let md = stacks(after, Some(before), None).unwrap();
    assert!(md.starts_with("# Stack profile\n\n`gone` had the largest change in self share"));
    assert!(md.contains("2 stacks · 0 marks · **100 bytes**"));
    assert!(md.contains("3 stacks · 0 marks · **200 bytes**"));
    assert!(md.contains("| `stay` | 60 (60.00%) | 80 (40.00%) | -20.00 pp |"));
    assert!(md.contains("| `gone` | 40 (40.00%) | 0 (0.00%) | -40.00 pp |"));
    assert!(md.contains("| `a` | 0 (0.00%) | 60 (30.00%) | +30.00 pp |"));
    assert!(md.find("| `a`").unwrap() < md.find("| `b`").unwrap());
    assert!(md.contains("](profile.png)](profile.png)"));
    assert!(md.contains("](before.png)](before.png)"));
    assert_eq!(md, stacks(after, Some(before), None).unwrap());
}

#[test]
fn a_draw_trace_report_leads_with_the_summary_verdict() {
    let stack = Fixture::aggregate(&[("render", "", 10)]);
    let mut trace = Fixture::aggregate(&[("render", "", 10)]);
    let md = stacks(trace.selection(), None, None).unwrap();
    assert!(!md.contains("## Presentation"));
    trace.profile.draws = vec![crate::profile::Draw {
        dispatch: 0,
        target: 1000,
        interval: 1000,
        serial: Some(1),
        presented: Some(2000),
        render_end: Some(300),
        skipped: false,
        repeats: None,
        dropped: false,
        next: None,
    }];
    let summary = trace.profile.summary(0, &trace.range);
    let verdict = &summary[summary.find("Presentation  |").unwrap()..];
    // a count of zero still says what it counts.
    assert!(
        verdict
            .contains("\nLate                0   shown more than 1.5 refreshes after target_ns\n")
    );
    assert!(verdict.contains(
        "\nDisplayed           1   distinct presented_ns, long gaps 0 (next presented_ns at least 1.5 * interval_ns later, the largest nonzero interval_ns shown at either time)\n"
    ));
    let md = stacks(trace.selection(), None, None).unwrap();
    let section = format!("\n## Presentation\n\n```text\n{verdict}```\n\n## Selection");
    assert!(md.contains(&section), "{md}");
    // in a comparison, each verdict names its run.
    let md = stacks(trace.selection(), Some(stack.selection()), None).unwrap();
    assert!(md.contains(&format!(
        "\n## Presentation\n\n**After**\n\n```text\n{verdict}```"
    )));
    assert!(!md.contains("**Before**\n\n```text"));
}

#[test]
fn full_width_weights_and_disjoint_symbols_are_safe() {
    let a = Fixture::aggregate(&[("a", "", u64::MAX)]);
    let b = Fixture::aggregate(&[("b", "", u64::MAX)]);
    let md = stacks(a.selection(), Some(b.selection()), None).unwrap();
    assert!(md.contains("+100.00 pp"));
    assert!(md.contains("-100.00 pp"));
    assert!(!md.contains("!["));
}

#[test]
fn image_alias_is_explicit_exact_and_keeps_source_context() {
    let prev = Fixture::aggregate(&[("paint", "old · chart.rs:7", 1), ("draw", "old", 3)]);
    let next = Fixture::aggregate(&[("paint", "new · chart.rs:7", 1), ("draw", "new", 1)]);
    let compare = |alias| stacks(next.selection(), Some(prev.selection()), alias);
    assert!(compare(None).unwrap().contains("+50.00 pp"));
    let md = compare(Some(("old", "new"))).unwrap();
    assert!(md.contains("`old` before → `new` after"));
    assert!(md.contains("| `paint` (`new · chart.rs:7`) | 1 (25.00%) | 1 (50.00%) | +25.00 pp |"));
    assert!(compare(Some(("ol", "new"))).is_err());
    let mixed = Fixture::aggregate(&[("paint", "old", 1), ("paint", "new", 2)]);
    assert!(
        stacks(
            next.selection(),
            Some(mixed.selection()),
            Some(("old", "new"))
        )
        .is_err()
    );
    let changed = Fixture::aggregate(&[("paint", "new · chart.rs:8", 1)]);
    let md = stacks(
        changed.selection(),
        Some(prev.selection()),
        Some(("old", "new")),
    )
    .unwrap();
    assert!(md.contains("+100.00 pp"));
}

#[test]
fn aliases_follow_sample_modules_with_source_locations() {
    let fixture = |name| {
        let input = format!(
            "Call graph:\n    1 Thread_1\n    + 1 visit  (in {name}) + 40  (/src/My  App/View.mm:18)  [0x1]"
        );
        let p = crate::import::stacks::sample(&input).unwrap();
        Fixture::new(p, 0..1)
    };
    let old = fixture("App (Beta)");
    let new = fixture("App");
    let md = stacks(
        new.selection(),
        Some(old.selection()),
        Some(("App (Beta)", "App")),
    )
    .unwrap();
    assert!(md.contains("No changes among unambiguous labels."));
    let mixed = crate::import::stacks::sample(
        "Call graph:\n    1 Thread_1\n    + 1 start  (in App)\n    + ! 1 visit  (in App (Beta))",
    )
    .unwrap();
    let mixed = Fixture::new(mixed, 0..1);
    let result = stacks(
        new.selection(),
        Some(mixed.selection()),
        Some(("App (Beta)", "App")),
    );
    assert!(result.unwrap_err().contains("ambiguous image alias"));
}

#[test]
fn different_perf_events_cannot_be_compared_even_with_explicit_tracks() {
    let fixture = |event| {
        let p = crate::import::stacks::perf(&format!("app 1/1 1.0: {event}: 7ff5 run (app)\n"))
            .unwrap();
        Fixture::new(p, 0..1)
    };
    let mut old = fixture("cycles:u");
    let new = fixture("cache-misses:u");
    let track = &new.profile.tracks[0];
    // even identical display labels must not override the event identity.
    old.profile.tracks[0].name.clone_from(&track.name);
    for id in [None, Some(0)] {
        assert!(baseline(track, &new.range, &old.profile, id, None).is_err());
        assert!(baseline(track, &new.range, &new.profile, id, None).is_ok());
    }
    assert!(stacks(new.selection(), Some(old.selection()), None).is_err());
    let md = stacks(new.selection(), None, None).unwrap();
    assert!(md.contains(&literal(&track.name)));
}

#[test]
fn perf_event_modifiers_survive_changes_to_the_command_and_tid() {
    let prior = crate::import::stacks::perf(
        "old 1/1 1.0: cycles:k: 7ff5 run (app)\nold 1/1 2.0: cycles:u: 7ff5 run (app)",
    )
    .unwrap();
    let next = crate::import::stacks::perf("new 9/9 1.0: cycles:u: 7ff5 run (app)").unwrap();
    let track = &next.tracks[0];
    assert_eq!(baseline(track, &(0..1), &prior, None, None).unwrap().0, 1);
    assert!(baseline(track, &(0..1), &prior, Some(0), None).is_err());
}

#[test]
fn caller_only_symbols_can_make_a_self_delta_ambiguous() {
    let a = "_ZN3foo3bar17h0123456789abcdefE";
    let b = "_ZN3foo3bar17h1234567890abcdefE";
    let fixture = |input: &str| {
        let p = crate::import::stacks::folded(input).unwrap();
        Fixture::new(p, 0..100)
    };
    let old = fixture(&format!("{a} 60\n{b};idle 40\n"));
    let new = fixture(&format!("{a};idle 90\n{b} 10\n"));
    let md = stacks(new.selection(), Some(old.selection()), None).unwrap();
    assert!(md.contains("Ambiguous labels excluded from changes** · 1"));
    assert!(md.contains("+50.00 pp"));
    assert!(!md.contains("-50.00 pp"));

    // a zero self weight on the first occurrence still counts as a match.
    let callers = fixture(&format!("{a};{b};idle 100\n"));
    let next = fixture(&format!("{a} 100\n"));
    let md = stacks(next.selection(), Some(callers.selection()), None).unwrap();
    assert!(md.contains("Ambiguous labels excluded from changes** · 1"));
    assert!(!md.contains("+100.00 pp"));
    let md = stacks(callers.selection(), Some(callers.selection()), None).unwrap();
    assert!(!md.contains("Ambiguous labels"));
}

#[test]
fn demangled_collisions_cannot_generate_deltas() {
    let old = Fixture::aggregate(&[("foo::bar", "lib", 4)]);
    let new = Fixture::aggregate(&[
        ("_ZN3foo3bar17h0123456789abcdefE", "lib", 2),
        ("_ZN3foo3bar17h1234567890abcdefE", "lib", 1),
    ]);
    let md = stacks(new.selection(), Some(old.selection()), None).unwrap();
    assert!(md.contains("Ambiguous labels excluded from changes** · 1"));
    assert!(!md.contains(" pp |"));
    assert!(md.contains("2 | 66.67%"));
    assert!(md.contains("1 | 33.33%"));
}

#[test]
fn recursion_heaviest_path_and_filtered_denominators_use_the_given_analysis() {
    let mut b = Builder::new("test");
    let t = b.track("cpu", Kind::Points, Unit::Time).unwrap();
    let a = b.symbol("a", "").unwrap();
    let z = b.symbol("z", "").unwrap();
    let aa = b.stack(&[a, a]).unwrap();
    let za = b.stack(&[z, a]).unwrap();
    let az = b.stack(&[a, z]).unwrap();
    b.point(t, 0, 3, aa).unwrap();
    b.point(t, 5, 5, za).unwrap();
    b.point(t, 7, 2, az).unwrap();
    b.mark(t, 6, z).unwrap();
    let fixture = Fixture::new(b.finish().unwrap(), 0..8);
    let mut selection = fixture.selection();
    selection.query = Some(Query {
        text: "a",
        unfiltered_records: 5,
        unfiltered_weight: 40,
    });
    let md = stacks(selection, None, None).unwrap();
    assert!(md.contains("`[0..8)` ns · 3 observations · 1 mark · **10 ns**"));
    assert!(md.contains("3 of 5 records and 10 of 40 ns (25.00%)"));
    assert!(md.contains("statistical sample weight"));
    assert!(md.contains("`a` | 8 | 80.00% | 10 | 100.00%"));
    assert!(md.contains("**5 of 8 ns** · `z` → `a`"));

    let empty = Fixture::new(fixture.profile, 6..7);
    let md = stacks(empty.selection(), Some(empty.selection()), None).unwrap();
    assert!(md.contains("0 observations · 1 mark"));
    assert!(md.contains("undefined"));
    assert!(!md.contains("NaN"));
    assert!(!md.contains("0.00%"));
}

#[test]
fn dynamic_text_stays_inside_code_spans_and_image_links_are_fixed() {
    let hostile = "end`\n## ![remote](secret)\\|\r\t\u{202e}";
    let mut b = Builder::new(hostile);
    let t = b.track(hostile, Kind::Intervals, Unit::Time).unwrap();
    let symbol = b.symbol(hostile, hostile).unwrap();
    let stack = b.stack(&[symbol]).unwrap();
    b.span(t, 0..10, stack).unwrap();
    b.note(hostile.into());
    let fixture = Fixture::new(b.finish().unwrap(), 1..9);
    let mut selection = fixture.selection();
    selection.image = Some("image.png](remote)");
    selection.query = Some(Query {
        text: hostile,
        unfiltered_records: 1,
        unfiltered_weight: 8,
    });
    let md = stacks(selection, None, None).unwrap();
    assert!(md.contains(&format!("track 1 · {} · ", literal(hostile))));
    assert!(md.contains("`[1..9)` ns · 1 interval · 0 marks · **8 ns**"));
    assert!(md.contains("Import note · `end\\x60\\n##"));
    assert!(md.contains("\\\\\\|\\r\\t\\u{202e}`"));
    assert!(!md.contains("\n## !"));
    assert!(!md.contains('\u{202e}'));
    assert!(!md.contains("image.png"));
}

#[test]
fn match_tracks_by_kind_unit_then_name_and_require_equal_explicit_clipping() {
    let mut b = Builder::new("test");
    let symbol = b.symbol("work", "").unwrap();
    let stack = b.stack(&[symbol]).unwrap();
    for (name, unit) in [("ui", Unit::Time), ("cpu", Unit::Time), ("ui", Unit::Count)] {
        let t = b.track(name, Kind::Points, unit).unwrap();
        b.point(t, 0, 5, stack).unwrap();
        b.point(t, 99, 5, stack).unwrap();
    }
    let t = b.track("ui", Kind::Intervals, Unit::Time).unwrap();
    b.span(t, 0..90, stack).unwrap();
    let before = b.finish().unwrap();
    let ui = &before.tracks[0];
    assert_eq!(
        baseline(ui, &(0..50), &before, None, None).unwrap(),
        (0, 0..100)
    );
    assert_eq!(
        baseline(ui, &(5..100), &before, None, Some(5..200)).unwrap(),
        (0, 5..100)
    );
    assert!(baseline(ui, &(5..50), &before, None, Some(5..200)).is_err());
    for invalid in [2, 3, 4] {
        assert!(baseline(ui, &(0..100), &before, Some(invalid), None).is_err());
    }
    let mut other = Fixture::aggregate(&[("a", "", 2)]);
    let unknown = &mut other.profile.tracks[0];
    assert!(baseline(unknown, &(0..2), &before, None, None).is_err());
    unknown.kind = Kind::Points;
    unknown.unit = Unit::Time;
    assert!(
        baseline(unknown, &(0..2), &before, None, None)
            .unwrap_err()
            .contains("--baseline-track")
    );
    assert_eq!(
        baseline(unknown, &(0..2), &before, Some(1), None)
            .unwrap()
            .0,
        1
    );
    let fixture = Fixture::new(before, 0..100);
    let current = fixture.selection();
    for track in [2, 3] {
        let prior_track = &current.profile.tracks[track];
        let analysis = Analysis::new(current.profile, prior_track, current.range);
        let prior = Selection {
            track,
            analysis: &analysis,
            ..current
        };
        assert!(stacks(current, Some(prior), None).is_err());
    }
}
