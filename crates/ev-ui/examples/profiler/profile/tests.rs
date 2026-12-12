use super::analysis::{Analysis, Cost};
use super::*;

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
    assert_eq!(report.hot, [a, z]);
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
                r.hot.iter().map(|&s| r.symbol(s).direct).sum::<u64>(),
                r.total()
            );
        }
    }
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
