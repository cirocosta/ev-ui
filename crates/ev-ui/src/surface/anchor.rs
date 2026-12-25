//! Anchoring and scrolling. The scroll position is derived from the
//! anchor on every layout: `scroll = top(anchor row) - offset`, clamped to
//! the content. Nothing stores an absolute offset, so a height that changes
//! above the view moves the scroll position and not the anchored row.
//!
//! Re-anchoring happens in three places only: a scroll (the row at the new
//! position becomes the anchor, or `Tail` at the end), a clamp (content
//! shrank under the anchor), and the loss of the anchor row (a removal, or
//! a fold that hides it).
//!
//! Costs: O(log m + chunk size) per call.

use ev_draw::geom::Rect;

use super::index::Cursor;
use super::state::Surface;
use super::{Anchor, Change, Prepare, RowList};

/// Positions closer than this are the same position.
const EPSILON: f64 = 1e-6;

impl<L: RowList, P: Prepare<Row = L::Row>> Surface<L, P> {
    /// The current visible height index total, including estimates for
    /// unprepared rows. Hidden rows contribute zero; an empty index is zero.
    /// Reads the index without fetching, preparing or rebuilding rows.
    pub fn content_extent(&self) -> f64 {
        self.index.total()
    }

    /// The document-space top of an existing unhidden row, from the current
    /// height index. Missing and hidden rows return None. Reads no row data
    /// and does not prepare or rebuild anything.
    pub fn row_content_top(&self, id: u64) -> Option<f64> {
        let cursor = self.index.find_cursor(id)?;
        (!self.index.row(&cursor).hidden).then(|| self.index.top_of(&cursor))
    }

    /// Selects a content position through the index, without tail-follow.
    /// NaN and negative offsets mean zero; positive overflow clamps to the
    /// content end. The next layout clamps to its actual viewport, which
    /// may differ from the one before this call.
    ///
    /// With no positive visible extent there is no meaningful row anchor.
    /// The empty public anchor is nonmeaningful; origin is retained until
    /// positive content can select a real row at zero, or another placement
    /// supplies a position. This nonfollowing policy survives later empty
    /// or fully hidden snapshots and appends. Explicit scroll/reveal/top
    /// navigation restores its normal policy.
    pub fn set_external_offset(&mut self, offset: f64) {
        let extent = self.index.total();
        self.revealed = None;
        self.external_anchor = true;
        self.anchor = if extent <= 0.0 {
            Anchor::Tail
        } else {
            self.anchor_at(offset.max(0.0).min(extent))
        };
        self.touch();
    }

    /// What the surface keeps still.
    pub fn anchor(&self) -> Anchor {
        self.anchor
    }

    /// Moves the anchor.
    pub fn scroll_to(&mut self, anchor: Anchor) {
        // even to where the view is already: a later wish than the reveal
        self.revealed = None;
        self.external_anchor = false;
        self.anchor = anchor;
        self.touch();
    }

    // changing the interpretation of Tail can move a staged viewport
    // from the origin to the end even when navigation finds no target.
    fn resume_navigation(&mut self) {
        if self.external_anchor {
            self.scroll_to(self.anchor);
        }
    }

    /// Scrolls by a wheel or trackpad delta in logical pixels. Moving up
    /// leaves `Tail`; reaching the end returns to it.
    pub fn scroll_by(&mut self, dy: f32) {
        let scroll = self.resolve_scroll();
        self.set_scroll(scroll + f64::from(dy));
    }

    /// Holds the reader's position at the tail while they select text.
    pub(crate) fn hold_tail(&mut self) {
        if self.anchor == Anchor::Tail
            && let Some(row) = self
                .shown
                .iter()
                .find(|row| self.row_content_top(row.id).is_some())
        {
            // the list can have received an append since this presentation
            self.scroll_to(Anchor::Row {
                id: row.id,
                offset: row.rect.y - self.shown_view.y,
            });
        }
    }

    /// Sets how much of the viewport's top a floating bar covers (a find
    /// bar over a feed): [`Surface::reveal`] shows a row below it. Zero
    /// for none.
    pub fn set_reveal_inset(&mut self, top: f32) {
        self.reveal_inset = top.max(0.0);
    }

    /// Scrolls the minimum needed to show a row below the reveal inset,
    /// unfolding its ancestors. A row that is not prepared yet is shown by
    /// its estimate, and once more by its height, unless the view moves in
    /// between.
    pub fn reveal(&mut self, id: u64) {
        self.revealed = None;
        self.resume_navigation();
        let Some(mut at) = self.index.find(id) else {
            return;
        };
        while let Some(parent) = self.index.parent(at) {
            let parent_id = self.index.get(parent).map(|r| r.id);
            if let Some(pid) = parent_id.filter(|p| self.folded.contains(p)) {
                self.set_folded(pid, false);
            }
            at = parent;
        }
        let Some(cursor) = self.index.find_cursor(id) else {
            return;
        };
        let estimated = !self.index.is_measured(&cursor, self.keys());
        self.show(&cursor, estimated);
        self.revealed = estimated.then_some((id, self.anchor));
    }

    /// Repeats a reveal that went by an estimate once its row has a height.
    fn finish_reveal(&mut self) {
        let Some((id, anchor)) = self.revealed else {
            return;
        };
        let row = self.index.find_cursor(id);
        let row = row.filter(|_| anchor == self.anchor);
        let measured = row.filter(|row| self.index.is_measured(row, self.keys()));
        if let Some(row) = &measured {
            self.show(row, false);
        }
        if row.is_none() || measured.is_some() {
            self.revealed = None;
        }
    }

    /// Scrolls the minimum that shows a row. `hold` keeps a row in place
    /// that shows already.
    fn show(&mut self, cursor: &Cursor, hold: bool) {
        let row = self.index.row(cursor);
        let (id, height) = (row.id, f64::from(row.height));
        let top = self.index.top_of(cursor);
        let (scroll, view) = (self.resolve_scroll(), f64::from(self.viewport.h));
        // the part of the viewport a float covers does not show the row
        let inset = f64::from(self.reveal_inset).min(view);
        if top < scroll + inset || height >= view - inset {
            self.set_scroll(top - inset);
        } else if top + height > scroll + view {
            self.set_scroll(top + height - view);
        } else if !hold {
            return;
        }
        // the heights between the top of the view and this row can be
        // estimates. hold the row itself, or measuring them moves it.
        if self.anchor != Anchor::Tail {
            #[allow(clippy::cast_possible_truncation)] // within the view
            let offset = (top - self.resolve_scroll()) as f32;
            self.anchor = Anchor::Row { id, offset };
        }
    }

    /// Moves the anchor to the top of the first row.
    pub fn scroll_to_top(&mut self) {
        if let Some(id) = self.index.get(0).map(|r| r.id) {
            self.scroll_to(Anchor::Row { id, offset: 0.0 });
        } else {
            self.resume_navigation();
        }
    }

    /// The window rectangle of a row as of now (it may lie outside the
    /// viewport), if the row exists.
    pub fn row_rect(&self, id: u64) -> Option<Rect> {
        let cursor = self.index.find_cursor(id)?;
        let height = self.index.row(&cursor).height;
        let top = self.row_window_top(&cursor);
        Some(Rect::new(self.viewport.x, top, self.viewport.w, height))
    }

    /// The window y of a row's top as of now, if the row exists.
    pub fn row_top(&self, id: u64) -> Option<f32> {
        let cursor = self.index.find_cursor(id)?;
        Some(self.row_window_top(&cursor))
    }

    #[allow(clippy::cast_possible_truncation)] // relative to the view: small
    fn row_window_top(&self, cursor: &Cursor) -> f32 {
        let y = self.index.top_of(cursor) - self.resolve_scroll();
        self.viewport.y + y as f32
    }

    pub(super) fn max_scroll(&self) -> f64 {
        (self.index.total() - f64::from(self.viewport.h)).max(0.0)
    }

    /// The scroll position the anchor gives, unclamped.
    fn raw_scroll(&self) -> Option<f64> {
        if self.external_anchor
            && (self.index.total() <= 0.0 || matches!(self.anchor, Anchor::Tail))
        {
            return Some(0.0);
        }
        match self.anchor {
            Anchor::Tail => Some(self.max_scroll()),
            Anchor::Row { id, offset } => {
                let cursor = self.index.find_cursor(id)?;
                Some(self.index.top_of(&cursor) - f64::from(offset))
            }
        }
    }

    /// No row can hold an empty external position. Keep the public empty
    /// anchor nonmeaningful and resolve a later positive snapshot at zero.
    fn keep_external_origin(&mut self) -> bool {
        if self.external_anchor && self.index.total() <= 0.0 {
            self.anchor = Anchor::Tail;
            true
        } else {
            false
        }
    }

    /// The scroll position, clamped to the content.
    pub(super) fn resolve_scroll(&self) -> f64 {
        self.raw_scroll()
            .map_or(0.0, |y| y.clamp(0.0, self.max_scroll()))
    }

    /// Like `resolve_scroll`, and re-anchors when the anchor lies outside
    /// the content (the content shrank) or its row is gone.
    pub(super) fn settle(&mut self) -> f64 {
        self.finish_reveal();
        if self.keep_external_origin() {
            return 0.0;
        }
        if self.external_anchor && matches!(self.anchor, Anchor::Tail) {
            self.anchor = self.anchor_at(0.0);
        }
        let max = self.max_scroll();
        match self.raw_scroll() {
            Some(y) if (-EPSILON..=max + EPSILON).contains(&y) => y.clamp(0.0, max),
            raw => {
                let y = raw.map_or(0.0, |y| y.clamp(0.0, max));
                self.anchor = self.anchor_at(y);
                y
            }
        }
    }

    /// The anchor that holds the row at `y` where it is.
    fn anchor_at(&self, y: f64) -> Anchor {
        let Some(cursor) = self.index.cursor_at(y) else {
            return Anchor::Tail;
        };
        #[allow(clippy::cast_possible_truncation)] // within one row of the view
        let offset = (self.index.top_of(&cursor) - y) as f32;
        Anchor::Row {
            id: self.index.row(&cursor).id,
            offset,
        }
    }

    fn set_scroll(&mut self, y: f64) {
        let max = self.max_scroll();
        let y = y.clamp(0.0, max);
        self.scroll_to(if y >= max - EPSILON {
            Anchor::Tail
        } else {
            self.anchor_at(y)
        });
    }

    /// Repairs the anchor after a snapshot: when its row is gone the
    /// nearest surviving row takes over at the same screen position (the
    /// following row first, then the preceding one), and a row that a fold
    /// now hides gives way to the fold. `before` is the anchor row's id and
    /// its index in the previous snapshot.
    pub(super) fn fix_anchor(
        &mut self,
        before: Option<(u64, usize)>,
        changes: &[Change],
        scroll_before: f64,
    ) {
        if self.keep_external_origin() {
            return;
        }
        let Anchor::Row { id, offset } = self.anchor else {
            return;
        };
        if self.index.find(id).is_none() {
            let len = self.index.len();
            let Some((_, old)) = before.filter(|_| len > 0) else {
                self.anchor = Anchor::Tail;
                return;
            };
            let mut delta = 0isize;
            let mut next = None;
            for change in changes {
                if old < change.old.start {
                    break;
                }
                if old < change.old.end {
                    next = Some(change.new.end);
                    break;
                }
                delta += change.new.len().cast_signed() - change.old.len().cast_signed();
            }
            let at = next.unwrap_or_else(|| old.saturating_add_signed(delta));
            self.anchor = match self.index.get(at) {
                Some(row) => Anchor::Row { id: row.id, offset },
                None => match self.index.get(len - 1) {
                    Some(prev) => Anchor::Row {
                        id: prev.id,
                        offset: offset - prev.height,
                    },
                    None => Anchor::Tail,
                },
            };
        }
        self.hand_over_to_fold(scroll_before);
    }

    /// When the anchor row is hidden, the folded ancestor that hides it
    /// becomes the anchor, at the screen position the ancestor had.
    pub(super) fn hand_over_to_fold(&mut self, scroll_before: f64) {
        if self.keep_external_origin() {
            return;
        }
        let Anchor::Row { id, .. } = self.anchor else {
            return;
        };
        let Some(mut at) = self.index.find(id) else {
            return;
        };
        if !self.index.get(at).is_some_and(|r| r.hidden) {
            return;
        }
        // the first visible ancestor is the outermost fold that hides the row
        while self.index.get(at).is_some_and(|r| r.hidden) {
            match self.index.parent(at) {
                Some(parent) => at = parent,
                None => break,
            }
        }
        let Some(row) = self.index.get(at) else {
            return;
        };
        #[allow(clippy::cast_possible_truncation)] // within a screen of the view
        let offset = (self.index.top(at) - scroll_before) as f32;
        self.anchor = Anchor::Row { id: row.id, offset };
    }
}
