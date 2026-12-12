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
}
