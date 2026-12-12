//! shared lines with a sparse caret index for editable text.

use std::ops::{Deref, Range};
use std::sync::Arc;

use super::{Affinity, LineIndex, Lines, Shaped, WrapCursor};
use crate::geom::{Point, Rect};

/// a completed wrap and its optional line-relative pen positions.
/// short lines have no table. as for [`Lines`], use the same [`Shaped`]
/// for input and wrapping. cloning shares both the lines and their index.
#[derive(Clone, Default)]
pub struct IndexedLines {
    layout: Arc<Lines>,
    positions: LineIndex,
}

impl Deref for IndexedLines {
    type Target = Lines;

    fn deref(&self) -> &Lines {
        &self.layout
    }
}

impl IndexedLines {
    /// wrap and prepare for repeated caret or hit queries.
    pub fn new(shaped: &Shaped, width: Option<f32>) -> Self {
        let mut layout = Lines::default();
        let positions = Self::measure(shaped, width, &mut layout);
        Self {
            layout: Arc::new(layout),
            positions,
        }
    }

    /// reuse the line buffer unless a retained frame still owns it.
    pub fn wrap(&mut self, shaped: &Shaped, width: Option<f32>) {
        let Some(lines) = Arc::get_mut(&mut self.layout) else {
            *self = Self::new(shaped, width);
            return;
        };
        self.positions = Self::measure(shaped, width, lines);
    }

    fn measure(shaped: &Shaped, width: Option<f32>, lines: &mut Lines) -> LineIndex {
        let mut index = LineIndex::default();
        if LineIndex::long(shaped.glyphs().len()) {
            shaped.wrap_with(width, lines, Some(&mut index));
        } else {
            shaped.wrap(width, lines);
        }
        // release a narrow window's high-water mark, with enough
        // slack that nearby widths continue to reuse the buffer.
        let used = lines.lines.len();
        if lines.lines.capacity() > used.saturating_mul(8).max(16) {
            lines.lines.shrink_to((2 * used).max(4));
        }
        index
    }

    /// the same layout, ready to share with a retained frame.
    pub fn shared(&self) -> &Arc<Lines> {
        &self.layout
    }

    /// [`Lines::caret`] using the checkpoints for this wrap.
    pub fn caret(&self, shaped: &Shaped, byte: u32, side: Affinity) -> Rect {
        self.layout.caret_with(shaped, byte, side, &self.positions)
    }

    /// [`Lines::index_at`] using the checkpoints for this wrap.
    pub fn index_at(&self, shaped: &Shaped, point: Point) -> (u32, Affinity) {
        self.layout.index_at_with(shaped, point, &self.positions)
    }

    /// the selection rectangle for one visual line, if it is selected.
    pub fn line_selection(
        &self,
        shaped: &Shaped,
        number: usize,
        range: Range<u32>,
    ) -> Option<Rect> {
        let line = self.lines.get(number)?;
        line.selection_with(shaped, range, self.positions.lookup(line))
    }
}

/// an incremental [`IndexedLines::wrap`]. checkpoints are recorded during
/// line measurement and become available with the completed layout.
pub struct IndexedWrapCursor {
    cursor: WrapCursor,
    positions: LineIndex,
}

impl IndexedWrapCursor {
    pub fn new(shaped: Arc<Shaped>, width: Option<f32>) -> Self {
        Self {
            cursor: WrapCursor::new(shaped, width),
            positions: LineIndex::default(),
        }
    }

    /// visit at most `budget` glyphs as in [`WrapCursor::advance`].
    pub fn advance(&mut self, budget: usize) -> Option<IndexedLines> {
        let lines = self
            .cursor
            .advance_with(budget, Some(&mut self.positions))?;
        Some(IndexedLines {
            layout: Arc::new(lines),
            positions: std::mem::take(&mut self.positions),
        })
    }
}
