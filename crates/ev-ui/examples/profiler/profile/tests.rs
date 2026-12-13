use super::analysis::{Analysis, Cost};
use super::*;

#[test]
fn short_symbols_do_not_retain_long_probe_buffers() {
    let mut b = Builder::new("test");
    let detail = "a".repeat(8192);
    let long = b.symbol("paint", &detail).unwrap();
    assert_eq!(b.symbol("paint", &detail).unwrap(), long);
    let short = b.symbol("x", "").unwrap();
    let stack = b.stack(&[short]).unwrap();
    let t = b.track("work", Kind::Points, Unit::Samples).unwrap();
    b.point(t, 0, 1, stack).unwrap();
    let p = b.finish().unwrap();
    let name = p.symbol(short);
    assert_eq!(name.detail.capacity(), 0);
    assert_eq!(name.name.capacity(), name.name.len());
}

#[test]
fn last_representable_tick_is_a_valid_origin() {
    let mut b = Builder::new("test");
    let a = b.symbol("a", "").unwrap();
    let s = b.stack(&[a]).unwrap();
    let t = b.track("work", Kind::Points, Unit::Samples).unwrap();
    b.point(t, u64::MAX, 1, s).unwrap();
    let p = b.finish().unwrap();
    assert_eq!(p.origin, i128::from(u64::MAX));
    assert_eq!(p.domain(&p.tracks[0]), 0..1);
}

#[test]
fn self_and_inclusive_weights_handle_recursion_and_partial_selection() {
    let mut b = Builder::new("test");
    let a = b.symbol("a", "").unwrap();
    let z = b.symbol("z", "").unwrap();
    let aa = b.stack(&[a, a]).unwrap();
    let az = b.stack(&[a, z]).unwrap();
    let za = b.stack(&[z, a]).unwrap();
    let id = b.track("work", Kind::Intervals, Unit::Time).unwrap();
    b.span(id, 10..25, aa).unwrap();
    b.span(id, 25..31, az).unwrap();
    b.span(id, 41..57, za).unwrap();
    let p = b.finish().unwrap();
    let t = &p.tracks[0];
    assert_eq!(t.extent(), 0..47);
    let report = Analysis::new(&p, t, &(5..32));
    assert_eq!(report.total(), 17);
    assert_eq!(report.depth, 2);
    assert_eq!(report.records, 0..3);
    assert_eq!(report.hot(), [a, z]);
    assert_eq!(
        report.symbol(a),
        Cost {
            total: 17,
            direct: 11
        }
    );
    assert_eq!(
        report.symbol(z),
        Cost {
            total: 7,
            direct: 6
        }
    );
    let roots = report.children(StackId::ROOT);
    assert_eq!(roots.len(), 2);
    assert_eq!(report.children(roots[0]), [aa, az]);
    assert_eq!(report.children(roots[1]), [za]);
    assert_eq!(report.cost(roots[0]).total, 16);
    assert_eq!(report.cost(roots[1]).total, 1);
    assert_eq!(Analysis::new(&p, t, &(21..31)).total(), 0);
    for start in 0..=47 {
        for end in start..=47 {
            let r = Analysis::new(&p, t, &(start..end));
            let weight = |i| usize::from((start..end).contains(&i) && !(21..31).contains(&i));
            assert_eq!(r.total(), (0..47).map(weight).sum::<usize>() as u64);
            assert_eq!(
                r.hot().iter().map(|&s| r.symbol(s).direct).sum::<u64>(),
                r.total()
            );
        }
    }
}

#[test]
fn ranges_use_one_clock_and_never_infer_a_timestamp_from_a_weight() {
    let mut b = Builder::new("fixture");
    let f = b.symbol("leaf", "").unwrap();
    let call = b.stack(&[f]).unwrap();
    let t = b.track("cpu", Kind::Points, Unit::Time).unwrap();
    let u = b.track("wall", Kind::Intervals, Unit::Time).unwrap();
    let v = b
        .track("uncounted gaps", Kind::Aggregate, Unit::Time)
        .unwrap();
    b.point(t, 112, 92, call).unwrap();
    b.span(u, 100..110, call).unwrap();
    b.mark(u, 110, f).unwrap();
    b.mark(u, 120, f).unwrap();
    b.add(v, 100_000, call).unwrap();
    let p = b.finish().unwrap();
    assert_eq!(p.origin, 100);
    assert_eq!(p.domain(&p.tracks[0]), 0..21);
    assert_eq!(p.domain(&p.tracks[1]), 0..21);
    assert_eq!(p.domain(&p.tracks[2]), 0..100_000);
    assert_eq!(p.window(&p.tracks[0], Some(11..100)).unwrap(), 11..21);
    assert!(p.window(&p.tracks[1], Some(21..30)).is_err());
    assert!(p.window(&p.tracks[2], Some(0..1)).is_err());
    assert!(
        p.summary(0, &(5..12))
            .contains("[5..12) ns   observations 0   marks 0   weight 0 ns")
    );
    assert!(
        p.summary(1, &(5..12))
            .contains("[5..12) ns   intervals 1   marks 1   weight 5 ns")
    );
    assert!(
        p.summary(0, &(12..13))
            .contains("[12..13) ns   observations 1   marks 0   weight 92 ns")
    );
}

#[test]
fn summary_shows_full_sample_extents_on_the_recording_clock() {
    let mut b = Builder::new("test");
    let symbol = b.symbol("rank", "").unwrap();
    let stack = b.stack(&[symbol]).unwrap();
    let worker = b.track("worker", Kind::Points, Unit::Time).unwrap();
    let markers = b.track("marks", Kind::Points, Unit::Count).unwrap();
    b.mark(markers, 100, symbol).unwrap();
    b.point(worker, 140, 5_000, stack).unwrap();
    b.point(worker, 120, 7_000, stack).unwrap();
    b.mark(worker, 160, symbol).unwrap();
    let p = b.finish().unwrap();
    let text = p.summary(0, &(0..21));
    assert_eq!(text.matches("sample times").count(), 1);
    assert!(text.contains("sample times [20..41) ns"), "{text}");
    assert!(text.contains("observations 1   marks 0   weight 7000 ns"));
}

#[test]
fn simultaneous_point_observations_count_once_at_the_boundary() {
    let mut b = Builder::new("test");
    let symbol = b.symbol("frame", "").unwrap();
    let stack = b.stack(&[symbol]).unwrap();
    let id = b.track("samples", Kind::Points, Unit::Time).unwrap();
    b.point(id, 100, 5000, stack).unwrap();
    b.point(id, 110, 3000, stack).unwrap();
    b.point(id, 110, 4000, stack).unwrap();
    let p = b.finish().unwrap();
    let t = &p.tracks[0];
    assert_eq!(t.extent(), 0..11);
    assert_eq!(Analysis::new(&p, t, &(0..10)).total(), 5000);
    assert_eq!(Analysis::new(&p, t, &(10..11)).total(), 7000);
    assert_eq!(Analysis::new(&p, t, &(10..10)).total(), 0);
}

#[test]
fn rebases_clocks_together_without_converting_counts_to_time() {
    let mut b = Builder::new("test");
    let top = b.symbol("entry", "main.rs:7").unwrap();
    let inner = b.symbol("visit", "tree.rs:19").unwrap();
    let stack = b.stack(&[top, inner, inner]).unwrap();
    assert_eq!(b.symbol("visit", "tree.rs:19").unwrap(), inner);
    assert_ne!(b.symbol("visit", "other.rs:19").unwrap(), inner);
    assert_eq!(b.stack(&[top, inner, inner]).unwrap(), stack);
    let t = b.track("cpu", Kind::Points, Unit::Samples).unwrap();
    let u = b.track("work", Kind::Intervals, Unit::Time).unwrap();
    let v = b.track("bytes", Kind::Aggregate, Unit::Bytes).unwrap();
    let w = b.track("marks", Kind::Points, Unit::Samples).unwrap();
    let base = u64::MAX - 42;
    b.point(t, base + 7, 2, stack).unwrap();
    b.point(t, base + 3, 1, stack).unwrap();
    b.span(u, base + 6..base + 20, stack).unwrap();
    b.span(u, base + 1..base + 6, stack).unwrap();
    b.add(v, 8, stack).unwrap();
    b.add(v, 5, stack).unwrap();
    b.mark(w, base, inner).unwrap();
    let p = b.finish().unwrap();
    assert_eq!(p.path(stack), [top, inner, inner]);
    assert_eq!(p.tracks[0].records[0].at, 3);
    assert_eq!(p.tracks[0].total, 3);
    assert_eq!(p.tracks[1].total, 19);
    assert_eq!(p.tracks[1].records[0].at, 1);
    assert_eq!(p.tracks[2].records[1].at, 8);
    assert_eq!(p.tracks[2].total, 13);
    assert_eq!(p.tracks[3].marks[0].at, 0);
}

#[test]
fn rejects_impossible_totals_overlaps_and_excessive_depth() {
    let mut b = Builder::new("test");
    let f = b.symbol("frame", "").unwrap();
    let stack = b.stack(&[f; MAX_DEPTH]).unwrap();
    assert!(b.push(stack, f).is_err());
    let count = b.track("n", Kind::Aggregate, Unit::Count).unwrap();
    b.add(count, u64::MAX, stack).unwrap();
    assert!(b.add(count, 1, stack).is_err());
    let span = b.track("t", Kind::Intervals, Unit::Time).unwrap();
    assert!(b.span(count, 0..1, stack).is_err());
    assert!(b.span(span, 0..1, StackId::ROOT).is_err());
    assert!(b.span(span, 1..1, stack).is_err());
    b.span(span, 4..12, stack).unwrap();
    b.span(span, 11..13, stack).unwrap();
    assert!(b.finish().unwrap_err().contains("overlap"));
}

#[test]
fn combined_tracks_keep_the_clock_and_the_weight_of_each_sample() {
    let mut b = Builder::new("test");
    let root = b.symbol("run", "").unwrap();
    let leaf = b.symbol("rank", "").unwrap();
    let stack = b.stack(&[root, leaf]).unwrap();
    let later = b.track("second", Kind::Points, Unit::Time).unwrap();
    let early = b.track("first", Kind::Points, Unit::Time).unwrap();
    b.gap(100);
    b.point(early, 103, 500, stack).unwrap();
    b.point(early, 110, 7, stack).unwrap();
    b.point(later, 111, 19, stack).unwrap();
    b.point(later, 140, 300, stack).unwrap();
    let mut p = b.finish().unwrap();
    assert_eq!(p.select_tracks(Some(&[1]), "--track").unwrap(), Some(1));
    assert_eq!(p.tracks.len(), 2);
    let id = p.select_tracks(Some(&[1, 0]), "--track").unwrap().unwrap();
    let group = &p.tracks[id];
    assert_eq!(id, 2);
    assert_eq!(group.total, 826);
    assert_eq!(&group.records[..2], &p.tracks[1].records);
    assert_eq!(&group.records[2..], &p.tracks[0].records);
    assert_eq!(p.origin, 100);
    assert_eq!(p.domain(group), 0..41);
    let summary = p.summary(id, &(10..40));
    assert!(summary.contains("Combined tracks 2,1"));
    assert!(summary.contains("observations 2   marks 0   weight 26 ns"));
    let viewer = crate::explore::Explorer::new(p, "sample".into(), id, 10..40);
    let selection = viewer.evidence("profile.png");
    assert_eq!(selection.analysis.symbol(root).total, 26);
    assert_eq!(selection.analysis.symbol(leaf).direct, 26);
    let md = crate::evidence::stacks(selection, None, None).unwrap();
    assert!(md.contains("Combined tracks 2,1"));
    assert!(md.contains("2 observations · 0 marks · **26 ns**"));
}

#[test]
fn track_lists_reject_overlap_mixed_measures_and_overflow_without_mutation() {
    let mut b = Builder::new("test");
    let f = b.symbol("run", "").unwrap();
    let stack = b.stack(&[f]).unwrap();
    let first = b.perf_track("a", "cycles:u").unwrap();
    b.point(first, 0, 1, stack).unwrap();
    b.point(first, 10, 1, stack).unwrap();
    for (at, weight, event) in [
        (9, 1, "cycles:u"),
        (10, 1, "cycles:u"),
        (11, 1, "cycles:k"),
        (12, u64::MAX, "cycles:u"),
    ] {
        let t = b.perf_track("b", event).unwrap();
        b.point(t, at, weight, stack).unwrap();
    }
    let bytes = b.track("heap", Kind::Points, Unit::Bytes).unwrap();
    b.point(bytes, 15, 1, stack).unwrap();
    let span = b.track("wall", Kind::Intervals, Unit::Time).unwrap();
    b.span(span, 17..18, stack).unwrap();
    let folded = b.track("folded", Kind::Aggregate, Unit::Samples).unwrap();
    b.add(folded, 1, stack).unwrap();
    let marks = b.perf_track("marks", "cycles:u").unwrap();
    b.mark(marks, 20, f).unwrap();
    let cpu = b.perf_track("cpu", "cycles:u").unwrap();
    b.point(cpu, 21, 1, stack).unwrap();
    b.thread_cpu(
        cpu,
        ThreadCpu {
            deltas_ns: vec![None],
            ..ThreadCpu::default()
        },
    )
    .unwrap();
    let mut p = b.finish().unwrap();
    let count = p.tracks.len();
    for other in 0..=count {
        let error = p.select_tracks(Some(&[0, other]), "--track").unwrap_err();
        if other == 4 {
            assert!(error.contains("overflow"), "{error}");
        }
    }
    assert!(p.select_tracks(Some(&[4, 0]), "--track").is_err());
    assert_eq!(p.tracks.len(), count);
}

#[test]
fn combined_tracks_spend_the_remaining_import_budget() {
    let mut p = crate::import::stacks::perf(
        "a 1/1 1.0: cycles:u: 10 run (app)\nb 1/2 2.0: cycles:u: 10 run (app)",
    )
    .unwrap();
    let combine = |p: &mut Profile| p.select_tracks(Some(&[0, 1]), "--track");
    assert_eq!(p.records_left, MAX_RECORDS - 2);
    p.records_left = 1;
    assert!(combine(&mut p).is_err());
    p.records_left = 2;
    let room = std::mem::take(&mut p.text_left);
    assert!(combine(&mut p).is_err());
    p.text_left = room;
    assert_eq!(combine(&mut p).unwrap(), Some(2));
    assert_eq!(p.records_left, 0);
    assert!(p.text_left < room);
    assert_eq!(p.tracks[2].perf_event.as_deref(), Some("cycles:u"));
}

#[test]
fn demangles_and_preserves_source_context() {
    let mut b = Builder::new("test");
    let symbol = b
        .symbol("_ZN3foo3bar17h0123456789abcdefE", "foo.rs:1")
        .unwrap();
    let t = b.track("n", Kind::Aggregate, Unit::Count).unwrap();
    let s = b.push(StackId::ROOT, symbol).unwrap();
    b.add(t, 1, s).unwrap();
    let p = b.finish().unwrap();
    assert_eq!(p.symbol(symbol).name, "foo::bar");
    assert_eq!(p.symbol(symbol).detail, "foo.rs:1");
}
