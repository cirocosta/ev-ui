//! The row above: a surface fetches every row with the row shown above
//! it, and prepares a row again when that row changes, in the frame that
//! shows the change.

// fixture arithmetic on a few rows
#![allow(clippy::cast_possible_truncation)]

use crate::surface_support as common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use ev_draw::geom::Scale;
use ev_ui::surface::{Change, Surface};

/// Rows nested by `depths`, ids from 1. A row's revision is what it
/// reads of the row above: that row's id and revision, so the list
/// tells when a row has to prepare again.
#[derive(Clone)]
struct Above {
    rows: Arc<Vec<R>>,
}

impl Above {
    fn new(depths: &[u8]) -> Self {
        let rows = depths
            .iter()
            .enumerate()
            .map(|(i, &d)| row(i as u64 + 1, d))
            .collect();
        Self {
            rows: Arc::new(rows),
        }
    }

    /// The same rows with row `at` at a higher revision.
    fn bump(&self, at: usize) -> Self {
        let mut rows = (*self.rows).clone();
        rows[at] = R(Arc::new(TestRow {
            rev: rows[at].rev + 1,
            id: rows[at].id,
            depth: rows[at].depth,
            words: rows[at].words,
        }));
        Self {
            rows: Arc::new(rows),
        }
    }

    /// The rows with `range` replaced by `new`, and the change.
    fn splice(&self, range: std::ops::Range<usize>, new: Vec<R>) -> (Self, Change) {
        let mut rows = (*self.rows).clone();
        let change = Change {
            old: range.clone(),
            new: range.start..range.start + new.len(),
        };
        rows.splice(range, new);
        (
            Self {
                rows: Arc::new(rows),
            },
            change,
        )
    }

    fn of(&self, index: usize, above: Option<usize>) -> Option<R> {
        let row = self.rows.get(index)?;
        let read = above.map_or(0, |a| {
            (self.rows[a].id as u32 + 1) + 1000 * self.rows[a].rev
        });
        Some(R(Arc::new(TestRow {
            id: row.id,
            rev: row.rev * 1_000_000 + read,
            depth: row.depth,
            words: row.words,
        })))
    }
}

impl RowList for Above {
    type Row = R;

    const READS_ABOVE: bool = true;

    fn len(&self) -> usize {
        self.rows.len()
    }

    fn get(&self, index: usize) -> Option<R> {
        panic!("the surface fetches rows with the row above, not get({index})");
    }

    fn get_at(&self, index: usize, above: Option<usize>) -> Option<R> {
        self.of(index, above)
    }
}

type AboveSurface = Surface<Above, TextPrepare>;

/// The revision a row of `list` has when `above` is its row above.
fn rev(list: &Above, index: usize, above: Option<usize>) -> u32 {
    list.of(index, above).unwrap().rev
}

fn setup(list: &Above) -> (Rig, ev_ui::surface::Pool, AboveSurface) {
    let rig = Rig::new();
    let pool = rig.inline_pool();
    let mut surface = Surface::new(Arc::clone(&rig.prepare), &pool);
    surface.set_rows(
        list.clone(),
        &[Change {
            old: 0..0,
            new: 0..list.len(),
        }],
    );
    (rig, pool, surface)
}

fn frame(surface: &mut AboveSurface, budget: Duration) {
    surface.layout(VIEW, Scale(2.0), budget);
}

fn settle(surface: &mut AboveSurface, pool: &ev_ui::surface::Pool) {
    for _ in 0..50 {
        frame(surface, Duration::ZERO);
        pool.run_pending(usize::MAX);
        if pool.queued() == 0 {
            frame(surface, Duration::ZERO);
            return;
        }
    }
    panic!("the surface did not settle");
}

/// What it takes for a changed row in view to draw its new chunk: the
/// layout that finds it out of date queues the prepare, the pool runs it,
/// and the next layout installs the result. A row never goes blank
/// meanwhile, so this is the frame that shows the change.
fn show(surface: &mut AboveSurface, pool: &ev_ui::surface::Pool) {
    frame(surface, BIG);
    pool.run_pending(usize::MAX);
    frame(surface, BIG);
}

/// The revision row `id` was last prepared with.
fn last(rig: &Rig, id: u64) -> u32 {
    let log = rig.prepare.log.lock().unwrap();
    log.iter().rev().find(|e| e.0 == id).expect("prepared").1
}

#[test]
fn rows_prepare_with_the_row_shown_above_them() {
    // 1 a, 2 b, 3 c, 4 c, 5 b, 6 a, 7 b: row 2 closed hides rows 3 and 4
    let list = Above::new(&[0, 1, 2, 2, 1, 0, 1]);
    let (rig, pool, mut surface) = setup(&list);
    surface.set_folded(2, true);
    settle(&mut surface, &pool);
    // row 5 is shown under row 2 (index 1); the rows hidden are not
    // prepared; the others follow the row before
    assert_eq!(last(&rig, 5), rev(&list, 4, Some(1)));
    assert_eq!(last(&rig, 1), rev(&list, 0, None));
    assert_eq!(last(&rig, 2), rev(&list, 1, Some(0)));
    assert_eq!(last(&rig, 6), rev(&list, 5, Some(4)));
    assert!(!rig.prepare.prepared().contains(&3));
    assert_eq!(surface.shown_above(4), Some(1));
}

#[test]
fn reversing_a_fold_before_layout_reuses_the_retained_neighbor_measurement() {
    let list = Above::new(&[0, 1, 2, 2, 1, 0, 1]);
    let (rig, pool, mut surface) = setup(&list);
    surface.set_folded(2, true);
    settle(&mut surface, &pool);
    let prepared = rig.prepare.prepared();
    surface.set_folded(2, false);
    surface.set_folded(2, true);
    for _ in 0..3 {
        let layout = surface.layout(VIEW, Scale(2.0), Duration::ZERO);
        assert_eq!(surface.shown_above(4), Some(1));
        assert_eq!(last(&rig, 5), rev(&list, 4, Some(1)));
        assert_eq!(pool.queued(), 0);
        assert!(!layout.needs_frame, "the retained neighbor already matches");
    }
    assert_eq!(rig.prepare.prepared(), prepared);
}

#[test]
fn a_fold_that_toggles_prepares_the_row_after_it_in_the_same_frame() {
    let list = Above::new(&[0, 1, 2, 2, 1, 0, 1]);
    let (rig, pool, mut surface) = setup(&list);
    settle(&mut surface, &pool);
    // open: row 5 follows row 4, the last row of the fold
    assert_eq!(last(&rig, 5), rev(&list, 4, Some(3)));
    // closing prepares row 5 again, under the fold's row, in the frame
    // that shows the fold closed
    surface.set_folded(2, true);
    show(&mut surface, &pool);
    assert_eq!(last(&rig, 5), rev(&list, 4, Some(1)), "closed");
    surface.set_folded(2, false);
    show(&mut surface, &pool);
    assert_eq!(last(&rig, 5), rev(&list, 4, Some(3)), "open again");
}

#[test]
fn an_outer_fold_does_not_change_what_is_above_the_rows_inside_it() {
    // 1 a, 2 b, 3 c, 4 d, 5 c, 6 b: row 3's fold ends at row 5, which is
    // inside row 2's, and row 6 is the first row after both
    let list = Above::new(&[0, 1, 2, 3, 2, 1]);
    let (rig, pool, mut surface) = setup(&list);
    surface.set_folded(3, true);
    settle(&mut surface, &pool);
    let before = rig.prepare.log.lock().unwrap().len();
    // folding the row that holds it hides row 5 and shows it again
    // without a prepare: what is above it stays row 3. Row 6 is shown
    // under row 2 now, and prepares again
    surface.set_folded(2, true);
    settle(&mut surface, &pool);
    surface.set_folded(2, false);
    settle(&mut surface, &pool);
    let log = rig.prepare.log.lock().unwrap();
    let again: Vec<_> = log[before..].iter().map(|e| e.0).collect();
    assert!(again.iter().all(|&id| id == 6), "prepared again: {again:?}");
}

#[test]
fn a_change_to_a_closed_fold_prepares_the_row_after_its_rows_again() {
    // 1 a, 2 b, 3 c, 4 c, 5 b: row 5 is shown under row 2 while it is closed
    let list = Above::new(&[0, 1, 2, 2, 1]);
    let (rig, pool, mut surface) = setup(&list);
    surface.set_folded(2, true);
    settle(&mut surface, &pool);
    let first = last(&rig, 5);
    // row 2 changes; row 5 is neither in the change nor next to it
    let next = list.bump(1);
    surface.set_rows(
        next.clone(),
        &[Change {
            old: 1..2,
            new: 1..2,
        }],
    );
    show(&mut surface, &pool);
    let now = last(&rig, 5);
    assert_ne!(now, first, "the row after the fold prepared again");
    assert_eq!(now, rev(&next, 4, Some(1)));
}

/// 1 a, 2 A (closed), 3..=8 its children, 9 B.
fn closed_block() -> (Above, Rig, ev_ui::surface::Pool, AboveSurface) {
    let list = Above::new(&[0, 1, 2, 2, 2, 2, 2, 2, 1]);
    let (rig, pool, mut surface) = setup(&list);
    surface.set_folded(2, true);
    settle(&mut surface, &pool);
    assert_eq!(last(&rig, 9), rev(&list, 8, Some(1)), "under the fold");
    (list, rig, pool, surface)
}

#[test]
fn a_row_inserted_in_a_closed_fold_that_ends_it_prepares_the_row_after_again() {
    let (list, rig, pool, mut surface) = closed_block();
    // an open row at the fold's depth, in the middle of its children: the
    // fold now ends there, the children after it show under the new row
    let (next, change) = list.splice(5..5, vec![row(100, 1)]);
    surface.set_rows(next.clone(), &[change]);
    show(&mut surface, &pool);
    assert_eq!(surface.shown_above(9), Some(8));
    assert_eq!(last(&rig, 9), rev(&next, 9, Some(8)));
}

#[test]
fn a_removal_that_merges_two_extents_under_a_closed_fold_prepares_the_row_after() {
    // 1 a, 2 A (closed), 3 c, 4 X, 5 c, 6 c, 7 B: X ends A's extent, so
    // B follows the last of X's children
    let list = Above::new(&[0, 1, 2, 1, 2, 2, 1]);
    let (rig, pool, mut surface) = setup(&list);
    surface.set_folded(2, true);
    settle(&mut surface, &pool);
    assert_eq!(last(&rig, 7), rev(&list, 6, Some(5)));
    // without X the fold takes the children after it: B follows the fold
    let (next, change) = list.splice(3..4, vec![]);
    surface.set_rows(next.clone(), &[change]);
    show(&mut surface, &pool);
    assert_eq!(surface.shown_above(5), Some(1));
    assert_eq!(last(&rig, 7), rev(&next, 5, Some(1)));
}

#[test]
fn a_shallower_row_replacing_one_in_a_closed_extent_prepares_the_row_after() {
    // 1 a, 2 A (closed), 3, 4, 5 children, 6 B
    let list = Above::new(&[0, 1, 2, 2, 2, 1]);
    let (rig, pool, mut surface) = setup(&list);
    surface.set_folded(2, true);
    settle(&mut surface, &pool);
    assert_eq!(last(&rig, 6), rev(&list, 5, Some(1)));
    let (next, change) = list.splice(3..4, vec![row(100, 1)]);
    surface.set_rows(next.clone(), &[change]);
    show(&mut surface, &pool);
    assert_eq!(surface.shown_above(5), Some(4));
    assert_eq!(last(&rig, 6), rev(&next, 5, Some(4)));
}

#[test]
fn a_depth_change_at_the_end_of_an_extent_prepares_the_row_after() {
    // 1 a, 2 A (closed), 3, 4 children, 5 B, 6 C
    let list = Above::new(&[0, 1, 2, 2, 1, 1]);
    let (rig, pool, mut surface) = setup(&list);
    surface.set_folded(2, true);
    settle(&mut surface, &pool);
    assert_eq!(last(&rig, 6), rev(&list, 5, Some(4)));
    // B becomes a child of A: it hides, and C follows the fold
    let (next, change) = list.splice(4..5, vec![row(5, 2)]);
    surface.set_rows(next.clone(), &[change]);
    show(&mut surface, &pool);
    assert_eq!(surface.shown_above(5), Some(1));
    assert_eq!(last(&rig, 6), rev(&next, 5, Some(1)));
}

struct Dice(u64);

impl Dice {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as usize % n
    }
}

/// The row above row `i` by walking back one row at a time, with the rows
/// whose ids `folded` says closed: the outermost closed row that ends at
/// `i`, else the row before.
fn walked(list: &Above, folded: impl Fn(u64) -> bool, i: usize) -> Option<usize> {
    let prev = i.checked_sub(1)?;
    let depth = list.rows[i].depth;
    let (mut shown, mut level) = (prev, list.rows[prev].depth);
    for j in (0..prev).rev() {
        if list.rows[j].depth < level {
            level = list.rows[j].depth;
            if level < depth {
                break;
            }
            if folded(list.rows[j].id) {
                shown = j;
            }
        }
    }
    Some(shown)
}

/// Whether the row at `i` sits under a closed row.
fn hidden(list: &Above, folded: impl Fn(u64) -> bool, i: usize) -> bool {
    let mut level = list.rows[i].depth;
    for j in (0..i).rev() {
        if list.rows[j].depth < level {
            level = list.rows[j].depth;
            if folded(list.rows[j].id) {
                return true;
            }
        }
    }
    false
}

#[test]
fn random_splices_and_folds_leave_every_shown_row_prepared_with_its_row_above() {
    const SEEDS: u64 = 40;
    const STEPS: usize = 60;
    let tall = ev_draw::geom::Rect::new(0.0, 0.0, 400.0, 100_000.0);
    let (mut checked, mut moved) = (0usize, 0usize);
    for seed in 1..=SEEDS {
        let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut next_id = 0u64;
        let mut fresh = |dice: &mut Dice| {
            next_id += 1;
            row(next_id, dice.below(4) as u8)
        };
        let first: Vec<R> = (0..40 + dice.below(120))
            .map(|_| fresh(&mut dice))
            .collect();
        let list = Above {
            rows: Arc::new(first),
        };
        let (rig, pool, mut surface) = setup(&list);
        let mut list = list;
        for r in list.rows.iter() {
            if dice.below(4) == 0 {
                surface.set_folded(r.id, true);
            }
        }
        for step in 0..STEPS {
            let n = list.rows.len();
            let at = dice.below(n + 1);
            let cut = dice.below(4).min(n - at);
            let add = match dice.below(3) {
                0 => 0,
                _ => 1 + dice.below(3),
            };
            let new: Vec<R> = (0..add).map(|_| fresh(&mut dice)).collect();
            let ids: Vec<u64> = new.iter().map(|r| r.id).collect();
            let (next, change) = list.splice(at..at + cut, new);
            list = next;
            surface.set_rows(list.clone(), &[change]);
            for id in ids {
                if dice.below(4) == 0 {
                    surface.set_folded(id, true);
                }
            }
            if dice.below(3) == 0 && !list.rows.is_empty() {
                let id = list.rows[dice.below(list.rows.len())].id;
                surface.set_folded(id, !surface.is_folded(id));
            }
            frame(&mut surface, BIG);
            for _ in 0..4 {
                pool.run_pending(usize::MAX);
                surface.layout(tall, Scale(2.0), BIG);
            }
            let folded = |id: u64| surface.is_folded(id);
            let log = rig.prepare.log.lock().unwrap();
            let mut prepared = std::collections::HashMap::new();
            for e in log.iter() {
                prepared.insert(e.0, e.1);
            }
            for i in 0..list.rows.len() {
                if hidden(&list, folded, i) {
                    continue;
                }
                let above = walked(&list, folded, i);
                let id = list.rows[i].id;
                assert_eq!(
                    prepared.get(&id).copied(),
                    Some(rev(&list, i, above)),
                    "seed {seed} step {step} row {i} (id {id}) above {above:?}"
                );
                checked += 1;
                moved += usize::from(above.is_some_and(|a| a + 1 != i));
            }
        }
    }
    eprintln!("{SEEDS} seeds x {STEPS} steps: {checked} rows checked, {moved} after a closed fold");
    assert!(moved > 1000);
}
