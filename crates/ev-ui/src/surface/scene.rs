//! Equality proof for the selectable mapping from one paint to the next.
//! Keep numeric identities only: scene history must not retain row allocations.
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};

use ev_draw::geom::{Rect, Scale};

use super::{Prepare, RowList, Surface};

const MAX_ROWS: usize = 128;
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
pub(crate) struct SelectionScene {
    token: Option<NonZeroU64>,
    key: Option<Key>,
    index: u64,
    rows: Vec<Row>,
}

#[derive(PartialEq)]
struct Key {
    clip: Rect,
    scale: Scale,
    atlas: u64,
}

struct Row {
    id: u64,
    index: usize,
    rect: Rect,
    preparation: NonZeroU64,
}

impl SelectionScene {
    pub fn eligible<L: RowList, P: Prepare<Row = L::Row>>(
        surface: &Surface<L, P>,
        clip: Rect,
    ) -> bool {
        !clip.is_empty() && (1..=MAX_ROWS).contains(&surface.shown.len())
    }

    pub fn invalidate(&mut self) {
        self.key = None;
        self.token = None;
        self.rows.clear();
    }

    pub fn update<L: RowList, P: Prepare<Row = L::Row>>(
        &mut self,
        surface: &Surface<L, P>,
        clip: Rect,
        scale: Scale,
    ) -> Option<NonZeroU64> {
        let shown = &surface.shown;
        debug_assert!(Self::eligible(surface, clip));
        let atlas = surface.atlas_epoch();
        let key = Key { clip, scale, atlas };
        let index = surface.external.index_revision();
        let unchanged = self.key.as_ref() == Some(&key) && self.shown_matches(surface);
        if unchanged && self.index == index {
            return self.token;
        }
        if !Self::current_rows(surface, atlas) {
            self.invalidate();
            return None;
        }
        self.index = index;
        if unchanged {
            return self.token;
        }

        self.rows.clear();
        self.rows.extend(shown.iter().filter_map(|row| {
            Some(Row {
                id: row.id,
                index: row.index,
                rect: row.rect,
                preparation: row.held.as_ref()?.stamp_preparation()?,
            })
        }));
        if self.rows.len() != shown.len() {
            self.invalidate();
            return None;
        }
        self.key = Some(key);
        self.token = NEXT_TOKEN
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .ok()
            .and_then(NonZeroU64::new);
        self.token
    }

    fn shown_matches<L: RowList, P: Prepare<Row = L::Row>>(&self, surface: &Surface<L, P>) -> bool {
        self.rows.len() == surface.shown.len()
            && self.rows.iter().zip(&surface.shown).all(|(a, b)| {
                a.id == b.id
                    && a.index == b.index
                    && a.rect == b.rect
                    && b.held.as_ref().and_then(|held| held.preparation()) == Some(a.preparation)
            })
    }

    // Compare the ordered visible run, not just whether its endpoints still
    // exist. Unfolding between two shown rows changes what a copy would read.
    // A change strictly after the last shown row need not change this run.
    fn current_rows<L: RowList, P: Prepare<Row = L::Row>>(
        surface: &Surface<L, P>,
        atlas: u64,
    ) -> bool {
        let mut rows = surface.shown.iter();
        let Some(first) = rows.next().filter(|row| row.index < surface.index.len()) else {
            return false;
        };
        let mut cursor = surface.index.cursor(first.index);
        for (i, row) in std::iter::once(first).chain(rows).enumerate() {
            if i != 0 && !surface.index.next_positive(&mut cursor) {
                return false;
            }
            let current = surface.index.row(&cursor);
            let Some(held) = &row.held else { return false };
            if cursor.index() != row.index
                || current.id != row.id
                || current.hidden
                || current.data.rev != held.rev
                || held.chunk.atlas_epoch().is_some_and(|epoch| epoch != atlas)
            {
                return false;
            }
        }
        true
    }

    // App build can replace, fold or move rows before consuming input.
    // Do not let the nearest-caret search silently pick a different row.
    pub fn model_matches<L: RowList, P: Prepare<Row = L::Row>>(
        &mut self,
        token: NonZeroU64,
        anchor: Option<u64>,
        surface: &Surface<L, P>,
    ) -> bool {
        if self.token != Some(token) || !self.shown_matches(surface) {
            return false;
        }
        let atlas = surface.atlas_epoch();
        let Some(key) = self.key.as_ref().filter(|key| key.atlas == atlas) else {
            return false;
        };
        // Shift may reuse a previous anchor outside the viewport. In that
        // case we have no proof of the range preceding the visible run.
        if !anchor.is_some_and(|anchor| {
            self.rows
                .iter()
                .any(|row| row.id == anchor && !row.rect.intersect(key.clip).is_empty())
        }) {
            return false;
        }
        let index = surface.external.index_revision();
        if self.index != index {
            if !Self::current_rows(surface, atlas) {
                return false;
            }
            self.index = index;
        }
        true
    }
}
