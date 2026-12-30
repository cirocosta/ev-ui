// fixture arithmetic on small counts
#![allow(clippy::cast_precision_loss)]

use super::*;

/// xorshift64*: deterministic and dependency free.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    #[allow(clippy::cast_possible_truncation)]
    fn below(&mut self, n: usize) -> usize {
        (self.next() >> 11) as usize % n.max(1)
    }
}

#[derive(Clone)]
struct M {
    id: u64,
    h: f32,
    depth: u8,
    cover: i32,
}

struct Model {
    rows: Vec<M>,
}

impl Model {
    fn total(&self) -> f64 {
        self.rows
            .iter()
            .filter(|r| r.cover == 0)
            .map(|r| f64::from(r.h))
            .sum()
    }

    fn top(&self, i: usize) -> f64 {
        self.rows[..i]
            .iter()
            .filter(|r| r.cover == 0)
            .map(|r| f64::from(r.h))
            .sum()
    }

    fn row_at(&self, y: f64) -> Option<usize> {
        let mut acc = 0.0;
        let mut last = None;
        for (i, r) in self.rows.iter().enumerate() {
            if r.cover != 0 {
                continue;
            }
            last = Some(i);
            acc += f64::from(r.h);
            if acc > y {
                return Some(i);
            }
        }
        last
    }

    fn parent(&self, i: usize) -> Option<usize> {
        let d = self.rows[i].depth;
        (0..i).rev().find(|&j| self.rows[j].depth < d)
    }

    fn next_shallow(&self, i: usize, d: u8) -> usize {
        (i + 1..self.rows.len())
            .find(|&j| self.rows[j].depth <= d)
            .unwrap_or(self.rows.len())
    }
}

fn near(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-4
}

fn check_all(index: &HeightIndex<u64>, model: &Model) {
    assert_eq!(index.len(), model.rows.len());
    assert!(near(index.total(), model.total()), "total");
    let mut cursor = (!model.rows.is_empty()).then(|| index.cursor(0));
    let mut top = 0.0;
    for (i, m) in model.rows.iter().enumerate() {
        let c = cursor.as_mut().unwrap();
        let row = index.row(c);
        assert_eq!(
            (row.id, row.depth, *row.data),
            (m.id, m.depth, m.id),
            "row {i}"
        );
        assert_eq!(row.hidden, m.cover != 0, "hidden {i}");
        assert_eq!(index.find(m.id), Some(i), "id {}", m.id);
        assert!(near(index.top_of(c), top), "top {i}");
        if m.cover == 0 {
            top += f64::from(m.h);
        }
        index.step(c);
    }
    let visible = model.rows.iter().filter(|r| r.cover == 0).count();
    assert_eq!(index.visible_len(), visible);
    assert_eq!(index.ids.len(), model.rows.len(), "forgotten ids");
}

fn fresh(rng: &mut Rng, next_id: &mut u64) -> NewRow<u64> {
    *next_id += 1;
    NewRow {
        id: *next_id,
        height: 10.0 + (rng.below(4000) as f32) / 16.0,
        depth: u8::try_from(rng.below(4)).unwrap(),
        data: *next_id,
    }
}

fn model_rows(new: &[NewRow<u64>]) -> Vec<M> {
    new.iter()
        .map(|r| M {
            id: r.id,
            h: r.height,
            depth: r.depth,
            cover: 0,
        })
        .collect()
}

#[test]
fn random_operations_match_a_naive_model() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut next_id = 0;
    let mut index = HeightIndex::new();
    let first: Vec<NewRow<u64>> = (0..3000).map(|_| fresh(&mut rng, &mut next_id)).collect();
    let mut model = Model {
        rows: model_rows(&first),
    };
    index.splice(0..0, first, &mut Vec::new());
    let mut removed = Vec::new();
    for step in 0..200_000usize {
        let n = model.rows.len();
        match rng.below(10) {
            0..=3 if n > 0 => {
                let i = rng.below(n);
                let h = (rng.below(8000) as f32) / 16.0;
                index.edit(&index.cursor(i), Some(h), None);
                model.rows[i].h = h;
            }
            4..=7 => {
                let start = rng.below(n + 1);
                let big = rng.below(50) == 0;
                let cut = rng.below(if big { 700 } else { 6 }).min(n - start);
                let add = rng.below(if big { 700 } else { 9 });
                let new: Vec<NewRow<u64>> =
                    (0..add).map(|_| fresh(&mut rng, &mut next_id)).collect();
                let gone: Vec<u64> = model.rows[start..start + cut]
                    .iter()
                    .map(|r| r.id)
                    .collect();
                model.rows.splice(start..start + cut, model_rows(&new));
                removed.clear();
                index.splice(start..start + cut, new, &mut removed);
                let got: Vec<u64> = removed.iter().map(|r| r.id).collect();
                assert_eq!(got, gone, "removed rows come back in order");
            }
            _ if n > 0 => {
                let start = rng.below(n);
                let span = if rng.below(10) == 0 { 2000 } else { 40 };
                let len = 1 + rng.below(span);
                let end = (start + len).min(n);
                let all_covered = model.rows[start..end].iter().all(|r| r.cover > 0);
                let delta: i8 = if all_covered { -1 } else { 1 };
                index.add_cover(start..end, delta);
                for r in &mut model.rows[start..end] {
                    r.cover += i32::from(delta);
                }
            }
            _ => {}
        }
        let n = model.rows.len();
        assert_eq!(index.len(), n);
        // the model's queries cost O(n), so check them on every 16th step
        if n > 0 && step % 16 == 0 {
            let i = rng.below(n);
            assert!(near(index.top(i), model.top(i)), "top at step {step}");
            let y = (rng.below(1_000_000) as f64) / 1_000_000.0 * model.total() * 1.05;
            assert_eq!(
                index.row_at(y),
                model.row_at(y),
                "row_at {y} at step {step}: top {} {} total {} {}",
                index.top(2521),
                model.top(2521),
                index.total(),
                model.total()
            );
            assert_eq!(index.find(model.rows[i].id), Some(i));
            assert_eq!(index.parent(i), model.parent(i));
            let d = model.rows[i].depth;
            assert_eq!(index.next_shallow(i, d), model.next_shallow(i, d));
            assert_eq!(index.cover(i), u16::try_from(model.rows[i].cover).unwrap());
        }
        if step % 2500 == 0 {
            check_all(&index, &model);
        }
    }
    check_all(&index, &model);
}

#[test]
fn a_whole_replacement_forgets_the_old_rows_and_keeps_no_spare_room() {
    let mut rng = Rng(7);
    let (mut index, mut next_id) = (HeightIndex::new(), 0);
    for rows in [5000, 3, MAX, MAX + 1, 5000, 0, 700] {
        let new: Vec<_> = (0..rows).map(|_| fresh(&mut rng, &mut next_id)).collect();
        let model = Model {
            rows: model_rows(&new),
        };
        let old = index.len();
        let mut removed = Vec::new();
        index.splice(0..old, new, &mut removed);
        assert_eq!(removed.len(), old);
        check_all(&index, &model);
        if rows > MAX {
            for chunk in &index.chunks {
                assert!((MIN..=TARGET).contains(&chunk.core.len()));
                assert!(chunk.core.capacity().max(chunk.data.capacity()) <= MAX);
            }
        }
    }
}

#[test]
fn large_positions_keep_subpixel_precision() {
    // 300,000 rows of 400.25 px: 120,075,000 px, past where f32 holds 1/4 px
    let mut index = HeightIndex::new();
    let new = (0..300_000u64).map(|id| NewRow {
        id,
        height: 400.25,
        depth: 0,
        data: (),
    });
    index.splice(0..0, new, &mut Vec::new());
    assert_eq!(index.total(), 300_000.0 * 400.25);
    for i in [0usize, 1, 77_777, 150_000, 299_999] {
        assert_eq!(index.top(i), i as f64 * 400.25, "top {i}");
    }
    let y = 100_000_000.5;
    let i = index.row_at(y).unwrap();
    assert!(index.top(i) <= y && y < index.top(i) + 400.25);
    assert_eq!(index.row_at(1e12), Some(299_999));
    assert_eq!(index.row_at(-5.0), Some(0));
    // the same value in f32 would lose the quarter pixel
    #[allow(clippy::cast_possible_truncation)]
    let squeezed = index.top(299_999) as f32;
    assert_ne!(f64::from(squeezed), index.top(299_999));
}

#[test]
fn dense_walk_matches_individual_steps_at_chunk_edges() {
    // the large prefix puts a single row below one ulp. adding a
    // whole chunk would move the edge even if no single step can.
    for prefix in [0.75, 2.0_f32.powi(55)] {
        let mut index = HeightIndex::new();
        let rows = (0..6 * TARGET).map(|i| NewRow {
            id: i as u64,
            height: if i == 0 {
                prefix
            } else {
                0.5 + (i % 5) as f32 * 0.125
            },
            depth: 0,
            data: (),
        });
        index.splice(0..0, rows, &mut Vec::new());

        let boundary = index.top(3 * TARGET);
        for (from, to) in [(3, 5 * TARGET + 1), (5 * TARGET, 1)] {
            let up = to < from;
            for cutoff in [
                boundary.next_down(),
                boundary,
                boundary.next_up(),
                if up { 0.0 } else { f64::INFINITY },
            ] {
                let mut edge = index.top(if up { from } else { from + 1 });
                let mut expected = edge;
                let mut at = index.cursor(from);
                let mut row = at;
                if up {
                    while row.index() > to && expected > cutoff {
                        assert!(index.step_back(&mut row));
                        expected -= f64::from(index.row(&row).height);
                    }
                } else {
                    while row.index() < to && expected < cutoff {
                        assert!(index.step(&mut row));
                        expected += f64::from(index.row(&row).height);
                    }
                }
                index.walk_dense(&mut at, to, &mut edge, cutoff);
                assert_eq!(at, row);
                assert_eq!(edge.to_bits(), expected.to_bits());
            }
        }
    }
}

#[test]
fn a_folded_region_is_skipped_in_logarithmic_steps() {
    let mut index = HeightIndex::new();
    // row 0 is a parent, 100,000 children, then 1,000 siblings
    let new = (0..101_001u64).map(|id| NewRow {
        id,
        height: 20.0,
        depth: u8::from(id > 0 && id <= 100_000),
        data: (),
    });
    index.splice(0..0, new, &mut Vec::new());
    let end = index.next_shallow(0, 0);
    assert_eq!(end, 100_001);
    index.add_cover(1..end, 1);
    assert_eq!(index.visible_len(), 1001);
    assert_eq!(index.total(), 1001.0 * 20.0);

    index.reset_steps();
    let mut c = index.cursor(0);
    assert!(index.skip(&mut c));
    assert_eq!(c.index(), 100_001);
    let steps = index.steps();
    assert!(
        steps < 100,
        "skipping 100,000 hidden rows took {steps} steps"
    );
    assert!(index.skip_back(&mut c));
    assert_eq!(c.index(), 0);

    index.reset_steps();
    assert_eq!(index.row_at(20.0), Some(100_001));
    assert_eq!(index.top(100_001), 20.0);
    assert!(index.steps() < 100, "row_at and top: {}", index.steps());

    index.add_cover(1..end, -1);
    assert_eq!(index.visible_len(), 101_001);
}

#[test]
fn hiding_and_showing_restores_heights() {
    let mut index = HeightIndex::new();
    let new = (0..1000u64).map(|id| NewRow {
        id,
        height: 1.5,
        depth: 0,
        data: (),
    });
    index.splice(0..0, new, &mut Vec::new());
    index.add_cover(10..900, 1);
    index.add_cover(100..200, 1);
    index.add_cover(10..900, -1);
    assert_eq!(index.visible_len(), 900);
    assert_eq!(index.cover(150), 1);
    assert_eq!(index.cover(500), 0);
    index.add_cover(100..200, -1);
    assert_eq!(index.total(), 1500.0);
}

#[test]
fn splicing_into_a_covered_chunk_keeps_the_cover() {
    let mut index = HeightIndex::new();
    let new = (0..600u64).map(|id| NewRow {
        id,
        height: 2.0,
        depth: 0,
        data: (),
    });
    index.splice(0..0, new, &mut Vec::new());
    index.add_cover(0..600, 1);
    let new = (1000..1003u64).map(|id| NewRow {
        id,
        height: 2.0,
        depth: 0,
        data: (),
    });
    index.splice(300..300, new, &mut Vec::new());
    assert_eq!(index.cover(250), 1);
    assert_eq!(index.cover(301), 0, "the caller sets the inserted covers");
    index.rewrite_covers(300..303, |_, _, _, _| 1);
    assert_eq!(index.visible_len(), 0);
    assert_eq!(index.find(1002), Some(302));
}

#[test]
fn held_rows_are_counted_and_released() {
    let mut index = HeightIndex::new();
    let new = (0..300u64).map(|id| NewRow {
        id,
        height: 1.0,
        depth: 0,
        data: id,
    });
    index.splice(0..0, new, &mut Vec::new());
    for i in [3, 200] {
        index.edit(&index.cursor(i), None, Some(true));
    }
    let held = |index: &HeightIndex<u64>| -> u32 {
        (0..index.chunk_count()).map(|c| index.chunk_held(c)).sum()
    };
    assert_eq!(held(&index), 2);
    let mut seen = Vec::new();
    for c in 0..index.chunk_count() {
        let start = index.chunk_start(c);
        index.release_held(c, start, |i, d| {
            seen.push((i, *d));
            true
        });
    }
    assert_eq!(seen, vec![(3, 3), (200, 200)]);
    assert_eq!(held(&index), 0);
}

#[test]
fn an_empty_index_answers_nothing() {
    let mut index = HeightIndex::<()>::new();
    assert_eq!(index.len(), 0);
    assert_eq!(index.row_at(0.0), None);
    index.splice(0..0, std::iter::empty(), &mut Vec::new());
    let mut removed = Vec::new();
    let one = NewRow {
        id: 1,
        height: 3.0,
        depth: 0,
        data: (),
    };
    index.splice(0..0, [one], &mut removed);
    index.splice(0..1, std::iter::empty(), &mut removed);
    assert_eq!((index.len(), removed.len(), index.find(1)), (0, 1, None));
    assert_eq!(index.row_at(1.0), None);
}

#[test]
fn a_zero_height_index_clamps_offsets_to_its_visible_tail() {
    let mut index = HeightIndex::<()>::new();
    index.splice(
        0..0,
        (1..=129).map(|id| NewRow {
            id,
            height: 0.0,
            depth: 0,
            data: (),
        }),
        &mut Vec::new(),
    );
    assert_eq!(index.total(), 0.0);
    for y in [0.0, -0.0, -1.0, f64::NEG_INFINITY, f64::NAN, f64::INFINITY] {
        assert_eq!(index.row_at(y), Some(128), "offset {y}");
    }
}

/// The row shown above row `i` when the rows in `closed` fold, by walking
/// the rows back one at a time: the outermost closed ancestor of the row
/// before that is as deep as `i` or deeper (so it ends at `i`), else the
/// row before.
fn walked_above(depths: &[u8], closed: &[bool], i: usize) -> Option<usize> {
    let prev = i.checked_sub(1)?;
    let mut shown = prev;
    let mut level = depths[prev];
    for j in (0..prev).rev() {
        if depths[j] < level {
            level = depths[j];
            if level < depths[i] {
                break;
            }
            if closed[j] {
                shown = j;
            }
        }
    }
    Some(shown)
}

fn nested(rng: &mut Rng, n: usize, max_depth: usize) -> Vec<u8> {
    let mut depth = 0;
    (0..n)
        .map(|_| {
            // mostly one level down or back up, sometimes a jump
            depth = match rng.below(8) {
                0 => rng.below(max_depth + 1),
                1..=3 => (depth + 1).min(max_depth),
                4..=6 => depth.saturating_sub(1),
                _ => depth,
            };
            u8::try_from(depth).unwrap()
        })
        .collect()
}

/// Folds `closed` the way a surface does: a cover over each closed row's
/// rows.
fn fold_rows(index: &mut HeightIndex<u64>, depths: &[u8], closed: &[bool], on: &mut [bool]) {
    for (i, &c) in closed.iter().enumerate() {
        if c != on[i] {
            let end = index.next_shallow(i, depths[i]);
            index.add_cover(i + 1..end, if c { 1 } else { -1 });
            on[i] = c;
        }
    }
}

#[test]
fn the_row_above_matches_a_walk_over_random_nested_folds() {
    let mut rng = Rng(0xD1B5_4A32_D192_ED03);
    let mut moved = 0;
    for round in 0..40 {
        // lists past a few chunks, with shallow and deep nesting
        let n = 1 + rng.below(1500);
        let max = 1 + rng.below(6);
        let depths = nested(&mut rng, n, max);
        let mut index = HeightIndex::new();
        let new = depths.iter().enumerate().map(|(i, &depth)| NewRow {
            id: i as u64,
            height: 10.0,
            depth,
            data: i as u64,
        });
        index.splice(0..0, new, &mut Vec::new());
        let mut on = vec![false; n];
        // the folds change several times, so covers are added and removed
        for step in 0..6 {
            let closed: Vec<bool> = (0..n).map(|_| rng.below(4) == 0).collect();
            fold_rows(&mut index, &depths, &closed, &mut on);
            for i in 0..n {
                let above = index.above(i);
                assert_eq!(
                    above,
                    walked_above(&depths, &closed, i),
                    "round {round} step {step} row {i} depth {}",
                    depths[i]
                );
                moved += usize::from(above.is_some_and(|a| a + 1 != i));
            }
        }
        assert_eq!(index.above(n), None, "past the end");
    }
    assert!(moved > 1000, "the folds moved the row above {moved} times");
}

#[test]
fn the_row_above_after_a_folded_block_costs_no_walk_of_the_block() {
    let mut index = HeightIndex::new();
    // row 0 and the 100,000 rows under it, one row after
    let new = (0..100_002u64).map(|id| NewRow {
        id,
        height: 20.0,
        depth: u8::from((1..=100_000).contains(&id)),
        data: (),
    });
    index.splice(0..0, new, &mut Vec::new());
    index.add_cover(1..100_001, 1);
    index.reset_steps();
    assert_eq!(index.above(100_001), Some(0), "the fold's row");
    let closed = index.steps();
    index.add_cover(1..100_001, -1);
    index.reset_steps();
    assert_eq!(
        index.above(100_001),
        Some(100_000),
        "the last row of the fold"
    );
    let open = index.steps();
    assert!(closed < 200 && open < 200, "{closed} {open} steps");
}

#[test]
fn nearby_cursor_matches_exact_descent_with_uneven_and_hidden_chunks() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut next_id = 0;
    let mut index = HeightIndex::new();
    let first: Vec<_> = (0..2048).map(|_| fresh(&mut rng, &mut next_id)).collect();
    index.splice(0..0, first, &mut Vec::new());
    // Split and shrink/merge chunks to invalidate uniform-size assumptions.
    let extra: Vec<_> = (0..130).map(|_| fresh(&mut rng, &mut next_id)).collect();
    index.splice(17..17, extra, &mut Vec::new());
    index.splice(313..430, std::iter::empty(), &mut Vec::new());
    assert!(
        index
            .chunks
            .windows(2)
            .any(|c| c[0].core.len() != c[1].core.len())
    );
    index.add_cover(35..600, 1);
    // Keep hints on the current shape; sample every target from each
    // chunk's start/end, including large forward and backward jumps.
    for chunk in 0..index.chunk_count() {
        let start = index.chunk_start(chunk);
        let end = start + index.chunk_len(chunk) - 1;
        for previous in [start, end] {
            let hint = index.cursor(previous);
            for target in 0..index.len() {
                assert_eq!(
                    index.cursor_near(target, Some(hint)),
                    index.cursor(target),
                    "hint {previous}, target {target}"
                );
            }
        }
    }
    assert_eq!(index.cursor_near(0, None), index.cursor(0));
    assert!(index.chunks.iter().any(|chunk| chunk.tag > 0));
    let mut hint = index.cursor(100);
    assert!(index.step(&mut hint));
    let target = 102;
    let expected = index.cursor(target);
    index.reset_steps();
    assert_eq!(index.cursor_near(target, Some(hint)), expected);
    assert_eq!(index.steps(), 0, "a near hit must skip tree descent");
    index.reset_steps();
    assert_eq!(index.cursor_near(0, Some(hint)).index, 0);
    assert!(index.steps() > 0, "a backward lookup must descend");
}
