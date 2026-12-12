//! Exact external coordinates use the current index, without tail-follow policy.

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crate::surface_support;
use ev_draw::geom::{Rect, Scale};
use ev_ui::surface::{Anchor, Change, Pool, Prepare, PrepareCx, Prepared, Row, RowList, Surface};

#[derive(Clone)]
struct FixedRow {
    id: u64,
    height: f32,
    depth: u8,
}

impl Row for FixedRow {
    fn id(&self) -> u64 {
        self.id
    }
    fn rev(&self) -> u32 {
        self.height.to_bits()
    }
    fn depth(&self) -> u8 {
        self.depth
    }
}

#[derive(Default)]
struct Calls {
    gets: AtomicUsize,
    estimates: AtomicUsize,
}

#[derive(Clone)]
struct Rows {
    rows: Arc<[FixedRow]>,
    calls: Arc<Calls>,
}

impl RowList for Rows {
    type Row = FixedRow;
    fn len(&self) -> usize {
        self.rows.len()
    }
    fn get(&self, index: usize) -> Option<FixedRow> {
        self.calls.gets.fetch_add(1, Ordering::Relaxed);
        self.rows.get(index).cloned()
    }
}

struct EstimateOnly(Arc<Calls>);

impl Prepare for EstimateOnly {
    type Row = FixedRow;
    fn estimate(&self, row: &FixedRow, _: f32) -> f32 {
        self.0.estimates.fetch_add(1, Ordering::Relaxed);
        row.height
    }
    fn prepare(&self, _: &FixedRow, _: &mut PrepareCx<'_>) -> Prepared {
        panic!("external coordinate tests never prepare a row");
    }
}

struct Fixture {
    surface: Surface<Rows, EstimateOnly>,
    calls: Arc<Calls>,
    _pool: Pool,
    _rig: surface_support::Rig,
}

fn fixed(n: u32, height: f32) -> Vec<FixedRow> {
    (1..=n)
        .map(|id| FixedRow {
            id: u64::from(id),
            height,
            depth: 0,
        })
        .collect()
}

impl Fixture {
    fn new(rows: Vec<FixedRow>) -> Self {
        let rig = surface_support::Rig::new();
        let pool = rig.inline_pool();
        let calls = Arc::new(Calls::default());
        let surface = Surface::new(Arc::new(EstimateOnly(Arc::clone(&calls))), &pool);
        let mut fixture = Self {
            surface,
            calls,
            _pool: pool,
            _rig: rig,
        };
        let len = rows.len();
        fixture.replace(rows, 0..0, 0..len);
        fixture
    }
    fn replace(&mut self, rows: Vec<FixedRow>, old: Range<usize>, new: Range<usize>) {
        self.surface.set_rows(
            Rows {
                rows: rows.into(),
                calls: Arc::clone(&self.calls),
            },
            &[Change { old, new }],
        );
    }
    fn layout(&mut self, height: f32) {
        self.surface.layout(
            Rect::new(0.0, 0.0, 320.0, height),
            Scale(2.0),
            Duration::ZERO,
        );
    }
}

#[test]
fn exact_queries_read_the_index_past_two_to_the_24_without_fetching_or_preparing() {
    let fixture = Fixture::new(fixed(1031, 16_384.5));
    fixture.calls.gets.store(0, Ordering::Relaxed);
    fixture.calls.estimates.store(0, Ordering::Relaxed);
    assert_eq!(fixture.surface.content_extent(), 1031.0 * 16_384.5);
    assert_eq!(
        fixture.surface.row_content_top(1028),
        Some(1027.0 * 16_384.5)
    );
    assert_eq!(fixture.surface.row_content_top(9999), None);
    assert_eq!(fixture.calls.gets.load(Ordering::Relaxed), 0);
    assert_eq!(fixture.calls.estimates.load(Ordering::Relaxed), 0);
    assert_eq!(fixture.surface.stats().prepares_inline, 0);
    assert_eq!(fixture.surface.stats().prepares_pool, 0);
}

#[test]
fn hidden_and_missing_rows_have_no_document_top_and_hidden_heights_add_nothing() {
    let mut rows = fixed(4, 32.0);
    rows[1].depth = 1;
    rows[2].depth = 1;
    let mut fixture = Fixture::new(rows);
    fixture.surface.set_folded(1, true);
    assert_eq!(fixture.surface.content_extent(), 64.0);
    assert_eq!(fixture.surface.row_content_top(1), Some(0.0));
    assert_eq!(fixture.surface.row_content_top(2), None);
    assert_eq!(fixture.surface.row_content_top(3), None);
    assert_eq!(fixture.surface.row_content_top(4), Some(32.0));
    fixture.surface.set_folded(1, false);
    assert_eq!(fixture.surface.content_extent(), 128.0);
    assert_eq!(fixture.surface.row_content_top(3), Some(64.0));
}

#[test]
fn external_offset_selects_the_real_row_and_half_point_at_a_large_document_top() {
    let mut fixture = Fixture::new(fixed(1031, 16_384.5));
    let top = 1027.0 * 16_384.5;
    fixture.surface.set_external_offset(top + 0.5);
    assert_eq!(
        fixture.surface.anchor(),
        Anchor::Row {
            id: 1028,
            offset: -0.5
        }
    );
    fixture.layout(16.0);
    assert_eq!(fixture.surface.row_top(1028), Some(-0.5));
    assert_eq!(
        fixture.surface.row_rect(1028),
        Some(Rect::new(0.0, -0.5, 320.0, 16_384.5))
    );
}

#[test]
fn external_offset_uses_content_end_before_the_next_viewport_height_is_known() {
    let mut fixture = Fixture::new(fixed(10, 32.0));
    fixture.layout(160.0);
    fixture.surface.set_external_offset(240.0);
    assert_eq!(
        fixture.surface.anchor(),
        Anchor::Row {
            id: 8,
            offset: -16.0
        }
    );
    fixture.layout(32.0);
    assert_eq!(fixture.surface.row_top(8), Some(-16.0));
    fixture.layout(256.0); // normal layout may clamp to its actual viewport
    assert_eq!(fixture.surface.anchor(), Anchor::Row { id: 3, offset: 0.0 });
    assert_eq!(fixture.surface.row_top(3), Some(0.0));
}

#[test]
fn nonfinite_and_out_of_range_offsets_normalize_without_a_tail_anchor() {
    let mut fixture = Fixture::new(fixed(10, 32.0));
    fixture.layout(64.0);
    for offset in [f64::NAN, f64::NEG_INFINITY, -1.0, -f64::MAX] {
        fixture.surface.set_external_offset(offset);
        assert_eq!(fixture.surface.anchor(), Anchor::Row { id: 1, offset: 0.0 });
    }
    for offset in [f64::INFINITY, f64::MAX, 321.0] {
        fixture.surface.set_external_offset(offset);
        assert_eq!(
            fixture.surface.anchor(),
            Anchor::Row {
                id: 10,
                offset: -32.0
            }
        );
        fixture.layout(64.0);
        assert_eq!(fixture.surface.row_top(9), Some(0.0));
    }
}

#[test]
fn an_inventory_bottom_anchor_does_not_follow_appends() {
    let mut fixture = Fixture::new(fixed(5, 32.0));
    fixture.layout(64.0);
    fixture.surface.set_external_offset(96.0);
    assert_eq!(fixture.surface.anchor(), Anchor::Row { id: 4, offset: 0.0 });
    fixture.layout(64.0);
    fixture.replace(fixed(6, 32.0), 5..5, 5..6);
    fixture.layout(64.0);
    assert_eq!(fixture.surface.anchor(), Anchor::Row { id: 4, offset: 0.0 });
    assert_eq!(fixture.surface.row_top(4), Some(0.0));
}

#[test]
fn removed_external_anchors_repair_to_the_following_then_preceding_row() {
    let mut fixture = Fixture::new(fixed(8, 32.0));
    fixture.surface.set_external_offset(80.0);
    let mut rows = fixed(8, 32.0);
    rows.remove(2);
    fixture.replace(rows, 2..3, 2..2);
    fixture.layout(32.0);
    assert_eq!(
        fixture.surface.anchor(),
        Anchor::Row {
            id: 4,
            offset: -16.0
        }
    );
    assert_eq!(fixture.surface.row_content_top(3), None);

    let mut fixture = Fixture::new(fixed(5, 32.0));
    fixture.surface.set_external_offset(136.0);
    fixture.replace(fixed(4, 32.0), 4..5, 4..4);
    fixture.layout(16.0);
    assert_eq!(
        fixture.surface.anchor(),
        Anchor::Row {
            id: 4,
            offset: -16.0
        }
    );
    assert_eq!(fixture.surface.row_top(4), Some(-16.0));
}

#[test]
fn repeated_empty_placement_then_append_starts_at_origin_until_placed_again() {
    let mut fixture = Fixture::new(vec![]);
    for offset in [0.0, f64::INFINITY, 42.0, f64::NAN] {
        fixture.surface.set_external_offset(offset);
        fixture.layout(32.0);
        assert_eq!(fixture.surface.content_extent(), 0.0);
        assert_eq!(fixture.surface.row_content_top(1), None);
    }
    fixture.replace(fixed(8, 32.0), 0..0, 0..8);
    fixture.layout(32.0);
    assert_eq!(fixture.surface.anchor(), Anchor::Row { id: 1, offset: 0.0 });
    assert_eq!(fixture.surface.row_top(1), Some(0.0));
    fixture.surface.set_external_offset(96.0);
    fixture.layout(32.0);
    assert_eq!(fixture.surface.row_top(4), Some(0.0));
}

#[test]
fn zero_total_and_fully_hidden_content_choose_a_positive_row_when_it_appears() {
    let mut fixture = Fixture::new(fixed(2, 0.0));
    fixture.surface.set_external_offset(10.0);
    assert_eq!(fixture.surface.content_extent(), 0.0);
    assert_eq!(fixture.surface.row_content_top(2), Some(0.0));
    let mut rows = fixed(4, 32.0);
    rows[0].height = 0.0;
    rows[1].height = 0.0;
    fixture.replace(rows, 0..2, 0..4);
    fixture.layout(16.0);
    assert_eq!(fixture.surface.anchor(), Anchor::Row { id: 3, offset: 0.0 });

    let mut rows = fixed(3, 32.0);
    rows[0].height = 0.0;
    rows[1].depth = 1;
    rows[2].depth = 1;
    let mut fixture = Fixture::new(rows);
    fixture.surface.set_folded(1, true);
    fixture.surface.set_external_offset(f64::INFINITY);
    assert_eq!(fixture.surface.content_extent(), 0.0);
    assert_eq!(fixture.surface.row_content_top(2), None);
    fixture.surface.set_folded(1, false);
    fixture.layout(16.0);
    assert_eq!(fixture.surface.anchor(), Anchor::Row { id: 2, offset: 0.0 });
}

#[test]
fn existing_navigation_can_restore_its_normal_tail_and_origin_semantics() {
    let mut fixture = Fixture::new(vec![]);
    fixture.surface.set_external_offset(0.0);
    fixture.surface.scroll_to(Anchor::Tail);
    fixture.replace(fixed(4, 32.0), 0..0, 0..4);
    fixture.layout(32.0);
    assert_eq!(fixture.surface.anchor(), Anchor::Tail);
    assert_eq!(fixture.surface.row_top(4), Some(0.0));
    fixture.replace(fixed(5, 32.0), 4..4, 4..5);
    fixture.layout(32.0);
    assert_eq!(fixture.surface.row_top(5), Some(0.0));
    fixture.surface.scroll_to_top();
    fixture.layout(32.0);
    assert_eq!(fixture.surface.row_top(1), Some(0.0));
}

#[test]
fn removing_all_content_cannot_revive_tail_on_a_later_append() {
    let mut fixture = Fixture::new(fixed(4, 32.0));
    fixture.surface.set_external_offset(32.0);
    fixture.layout(32.0);
    fixture.replace(vec![], 0..4, 0..0);
    fixture.layout(32.0);
    fixture.replace(fixed(4, 32.0), 0..0, 0..4);
    fixture.layout(32.0);
    assert_eq!(fixture.surface.anchor(), Anchor::Row { id: 1, offset: 0.0 });
    assert_eq!(fixture.surface.row_top(1), Some(0.0));
}

#[test]
fn folding_all_positive_height_then_appending_keeps_the_external_origin_policy() {
    let mut rows = fixed(4, 32.0);
    rows[0].height = 0.0;
    rows[1].depth = 1;
    rows[2].depth = 1;
    rows[3].depth = 1;
    let mut fixture = Fixture::new(rows.clone());
    fixture.surface.set_external_offset(32.0);
    fixture.layout(16.0);
    fixture.surface.set_folded(1, true);
    fixture.layout(16.0);
    assert_eq!(fixture.surface.content_extent(), 0.0);
    rows.extend(fixed(6, 32.0).into_iter().skip(4));
    fixture.replace(rows, 4..4, 4..6);
    fixture.layout(16.0);
    assert_eq!(fixture.surface.anchor(), Anchor::Row { id: 5, offset: 0.0 });
    assert_eq!(fixture.surface.row_top(5), Some(0.0));
}

#[test]
fn explicit_wheel_and_reveal_restore_their_normal_navigation_after_empty_placement() {
    let mut fixture = Fixture::new(vec![]);
    fixture.surface.set_external_offset(0.0);
    fixture.surface.scroll_by(0.0);
    fixture.replace(fixed(4, 32.0), 0..0, 0..4);
    fixture.layout(32.0);
    assert_eq!(fixture.surface.anchor(), Anchor::Tail);
    assert_eq!(fixture.surface.row_top(4), Some(0.0));

    fixture.replace(vec![], 0..4, 0..0);
    fixture.surface.set_external_offset(0.0);
    fixture.replace(fixed(4, 32.0), 0..0, 0..4);
    fixture.surface.reveal(3);
    fixture.layout(32.0);
    assert_eq!(fixture.surface.anchor(), Anchor::Row { id: 3, offset: 0.0 });
    assert_eq!(fixture.surface.row_top(3), Some(0.0));
}

#[test]
fn exact_queries_read_retained_then_replaced_index_heights_without_preparation() {
    let mut fixture = Fixture::new(fixed(4, 32.0));
    let mut rows = fixed(4, 32.0);
    rows[1].height = 64.5;
    fixture.replace(rows.clone(), 1..2, 1..2);
    fixture.calls.gets.store(0, Ordering::Relaxed);
    fixture.calls.estimates.store(0, Ordering::Relaxed);
    // a surviving id keeps its indexed height until prepare replaces it
    assert_eq!(fixture.surface.content_extent(), 128.0);
    assert_eq!(fixture.surface.row_content_top(3), Some(64.0));
    assert_eq!(fixture.calls.gets.load(Ordering::Relaxed), 0);
    assert_eq!(fixture.calls.estimates.load(Ordering::Relaxed), 0);

    rows[1].id = 20; // a fresh row installs its estimate immediately
    fixture.replace(rows, 1..2, 1..2);
    fixture.calls.gets.store(0, Ordering::Relaxed);
    fixture.calls.estimates.store(0, Ordering::Relaxed);
    assert_eq!(fixture.surface.content_extent(), 160.5);
    assert_eq!(fixture.surface.row_content_top(3), Some(96.5));
    assert_eq!(fixture.surface.row_content_top(2), None);
    assert_eq!(fixture.calls.gets.load(Ordering::Relaxed), 0);
    assert_eq!(fixture.calls.estimates.load(Ordering::Relaxed), 0);
}
