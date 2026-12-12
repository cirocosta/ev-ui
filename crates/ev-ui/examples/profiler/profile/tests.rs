use super::*;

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
