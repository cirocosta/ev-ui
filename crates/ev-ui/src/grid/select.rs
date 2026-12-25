//! The text of a selection.
//!
//! A selection runs from a first cell to a last cell, both inclusive.
//! Each row contributes the cells in range; a wide character is copied
//! whole when any of its cells is in range. Cells past a row's last
//! content are padding and are not copied, except where the row wraps into
//! the next, where the row is whole. Rows are joined with a newline,
//! except a row that wraps: it continues in the next, so nothing is put
//! between them.

use super::lines::{GridLines, LineBuf};

/// The text between `a` and `b` (in order), `None` when it is empty.
pub(super) fn text(
    lines: &dyn GridLines,
    buf: &mut LineBuf,
    a: (usize, u16),
    b: (usize, u16),
) -> Option<String> {
    let mut out = String::new();
    for i in a.0..=b.0.min(lines.len().saturating_sub(1)) {
        buf.clear();
        lines.fill(i, buf);
        let begin = if i == a.0 { a.1 } else { 0 };
        let mut end = if i == b.0 {
            b.1.saturating_add(1)
        } else {
            buf.cells
        };
        end = end.min(buf.cells.max(1));
        if !buf.wraps {
            end = end.min(buf.copy_cells);
        }
        let mut at = begin;
        for (col, width, piece, _) in buf.clusters_of() {
            let last = col.saturating_add(u16::from(width));
            if col >= end || last <= begin {
                continue;
            }
            let start = col.max(begin);
            for _ in at..start {
                out.push(' ');
            }
            out.push_str(piece);
            at = last.min(end).max(at);
        }
        for _ in at..end {
            out.push(' ');
        }
        if i < b.0 && !buf.wraps {
            out.push('\n');
        }
    }
    (!out.is_empty()).then_some(out)
}
