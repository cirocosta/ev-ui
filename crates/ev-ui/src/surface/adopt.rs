//! Rows built away from the UI thread. A snapshot that changes many rows
//! (a tab shown after its session moved on while hidden, a long session
//! opening) costs `set_rows` a fetch, an estimate and an index edit per
//! changed row, on the thread that calls it. Instead, a worker fills an
//! empty surface with the whole new list ([`Surface::fill`]), and the UI
//! thread swaps the built rows in ([`Surface::adopt`]): the swap moves
//! the anchor and the chunks the reader may see again, never a row it
//! does not keep, so its cost does not depend on how many rows changed.
//!
//! What the swap keeps of the old rows: the anchor (its row, or the row
//! the changes put in its place), and the height and chunk of every
//! visible row that holds a chunk within the retention window around the
//! view, visiting at most [`CARRY`] rows of it around the view. The
//! other rows of the old index leave with it, to be dropped by the
//! caller on another thread; their measured heights give way to
//! estimates, which moves nothing on screen because the scroll position
//! is derived from the anchor.

use super::index::HeightIndex;
use super::state::{Entry, HeldBox, Surface};
use super::{Anchor, Change, Prepare, RowList};

/// The most visible rows an adoption visits to carry their chunks over,
/// with a chunk or not: about twice what the retention window holds at
/// the feed's smallest rows (21 views of 800 points over rows of 16
/// points is about 1,050). zero-height runs cost one index seek.
/// dense positive rows and very tall windows can still reach the cap.
pub const CARRY: usize = 2048;

/// A row the swap carries from the old index into the new one.
struct Carried {
    id: u64,
    height: f32,
    held: HeldBox,
}

impl<L: RowList, P: Prepare<Row = L::Row>> Surface<L, P> {
    /// Fills an empty surface with `rows` in one insert, with the rows in
    /// `folded` folded and every row estimated at `width`: what a worker
    /// runs, for [`adopt`](Self::adopt). The cost grows with the rows,
    /// which is why it belongs off the UI thread.
    pub fn fill(&mut self, rows: L, folded: impl IntoIterator<Item = u64>, width: f32) {
        debug_assert!(self.index.is_empty(), "fill starts from an empty surface");
        self.folded.extend(folded);
        // estimates are taken at the viewport's width; this surface is
        // never laid out, so its viewport only says that
        self.viewport.w = width;
        let len = rows.len();
        self.set_rows(
            rows,
            &[Change {
                old: 0..0,
                new: 0..len,
            }],
        );
    }

    /// Takes the rows `built` was filled with (see [`fill`](Self::fill))
    /// as this surface's, as `set_rows` with `changes` would have made
    /// them, and leaves this surface's old rows in `built`, for the
    /// caller to drop on another thread. The anchor holds; visible rows
    /// near the view keep their heights and chunks (see the module's
    /// note). Costs O(carried rows) index edits, whatever the length of
    /// either list.
    pub fn adopt(&mut self, built: &mut Self, changes: &[Change]) {
        self.reconcile_selection(changes);
        self.external.index_changed();
        built.external.index_changed();
        let before = match self.anchor {
            Anchor::Row { id, .. } => self.index.find(id).map(|i| (id, i)),
            Anchor::Tail => None,
        };
        let mut scroll_before = self.resolve_scroll();
        let carried = self.take_carried(scroll_before);
        // a row whose top is known in both indices: the first carried one,
        // at the top of the window, else the anchor's. The rows above the
        // window stand on estimates in the new index, so the old scroll
        // position is in other coordinates there; moved by what that
        // row's top moved, it names the same place, and the hand-over to
        // a fold that now hides the anchor (`fix_anchor`) sees the rows
        // between that row and the view as they are now
        let reference = carried
            .first()
            .and_then(|row| Some((row.id, self.index.find(row.id)?)))
            .or(before)
            .map(|(id, at)| (id, self.index.top(at)));
        std::mem::swap(&mut self.index, &mut built.index);
        std::mem::swap(&mut self.folded, &mut built.folded);
        std::mem::swap(&mut self.rows, &mut built.rows);
        // what the old index retained leaves with it: the books count
        // only what lands in the new one
        self.stats.chunks_retained = 0;
        self.stats.bytes_retained = 0;
        for row in carried {
            let Some(at) = self.index.find(row.id) else {
                self.batch.spent.push(row.held);
                continue;
            };
            let cursor = self.index.cursor(at);
            Self::retain(&mut self.stats, &row.held);
            // a row whose revision moved keeps drawing its chunk until it
            // prepares again, as after `set_rows`
            let measured = row.held.measurement(self.index.row(&cursor).data.rev);
            self.index
                .edit_measured(&cursor, Some(row.height), Some(true), measured)
                .held = Some(row.held);
        }
        if let Some((id, old_top)) = reference
            && let Some(at) = self.index.find(id)
        {
            scroll_before += self.index.top(at) - old_top;
        }
        self.bounds.clear();
        self.sweep.restart();
        self.fix_anchor(before, changes, scroll_before);
        self.retire_bulk();
        self.touch();
    }

    /// Takes the chunks of the visible rows within the retention window
    /// around the view, with their heights, visiting at most [`CARRY`]
    /// visible rows, starting no more than half of them above the view.
    fn take_carried(&mut self, scroll: f64) -> Vec<Carried> {
        let mut carried = Vec::new();
        let index = &mut self.index;
        if index.visible_len() == 0 {
            return carried;
        }
        let view_h = f64::from(self.viewport.h.max(1.0));
        let reach = f64::from(self.reach.retain) * view_h;
        let (Some(lo), Some(hi)) = (
            index.row_at(scroll - reach),
            index.row_at(scroll + view_h + reach),
        ) else {
            return carried;
        };
        // at most half the cap above the view, so the walk reaches the
        // rows in view however many rows the window holds
        let lo = index
            .row_at(scroll)
            .map_or(lo, |top| lo.max(top.saturating_sub(CARRY / 2)));
        let mut cursor = index.cursor(lo);
        // the walk is what costs: the cap counts the rows it visits, with
        // a chunk or not
        for _ in 0..CARRY {
            take_one(index, &cursor, &mut carried);
            if cursor.index() >= hi || !index.next_positive(&mut cursor) {
                break;
            }
        }
        carried
    }
}

/// Moves the chunk of the row at `cursor`, if it holds one, into
/// `carried`.
fn take_one(
    index: &mut HeightIndex<Entry>,
    cursor: &super::index::Cursor,
    carried: &mut Vec<Carried>,
) {
    let row = index.row(cursor);
    if row.data.held.is_none() {
        return;
    }
    let (id, height) = (row.id, row.height);
    // the old index is dropped whole: its books need not follow
    if let Some(held) = index.edit(cursor, None, None).held.take() {
        carried.push(Carried { id, height, held });
    }
}
