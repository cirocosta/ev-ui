//! What the surfaces painted in a frame, for the layout dump and the
//! guides. A virtual list draws its rows from retained chunks, so their
//! texts and shapes are not nodes of the frame's table; with tracing on
//! (`Ui::set_trace`), each surface reports its rows here as it paints.
//! With tracing off nothing is collected: a surface makes one test per
//! frame, not one per row.

use ev_draw::chunk::MarkKind;
use ev_draw::geom::Rect;

use crate::id::Id;

/// One line of text painted in a row, in window coordinates.
pub(crate) struct TraceText {
    pub rect: Rect,
    pub baseline: f32,
    pub size: f32,
    pub line_height: f32,
}

/// A box, icon or picture painted in a row, in window coordinates.
pub(crate) struct TraceMark {
    pub kind: MarkKind,
    pub rect: Rect,
}

/// A row in view.
pub(crate) struct TraceRow {
    pub id: u64,
    pub name: String,
    pub rect: Rect,
    pub texts: Vec<TraceText>,
    pub marks: Vec<TraceMark>,
}

/// The rows one surface showed.
pub(crate) struct TraceSurface {
    /// The id of the node the surface fills.
    pub node: Id,
    pub viewport: Rect,
    pub rows: Vec<TraceRow>,
}

/// The tracing switch and what the frame being painted collected.
#[derive(Default)]
pub(crate) struct Trace {
    pub on: bool,
    pub surfaces: Vec<TraceSurface>,
}

/// Collects what `surface` showed in its last layout. `describe` names a
/// row (its kind and the start of its text); without it a row is named
/// by its index.
pub(crate) fn report<L, P>(
    surface: &crate::surface::Surface<L, P>,
    node: Id,
    describe: Option<fn(&L::Row) -> String>,
) -> TraceSurface
where
    L: crate::surface::RowList,
    P: crate::surface::Prepare<Row = L::Row>,
{
    let mut rows = Vec::new();
    for shown in surface.shown_rows() {
        let name = match (describe, surface.row_at(shown.index)) {
            (Some(describe), Some(row)) => describe(&row),
            _ => format!("row {}", shown.index),
        };
        let (mut texts, mut marks) = (Vec::new(), Vec::new());
        if let Some(chunk) = shown.chunk {
            let at = shown.rect;
            for placed in chunk.texts() {
                for line in &placed.lines.lines {
                    let style = placed
                        .shaped
                        .glyphs()
                        .get(line.glyphs.start as usize)
                        .map(|g| placed.shaped.style(g.run));
                    texts.push(TraceText {
                        rect: Rect::new(
                            at.x + placed.origin.x + line.left,
                            at.y + placed.origin.y + line.top,
                            line.width,
                            line.height,
                        ),
                        baseline: at.y + placed.origin.y + line.baseline,
                        size: style.map_or(0.0, |s| s.size),
                        line_height: style.map_or(line.height, |s| s.line_height),
                    });
                }
            }
            for mark in chunk.marks() {
                marks.push(TraceMark {
                    kind: mark.kind,
                    rect: mark.rect.translate(at.x, at.y),
                });
            }
        }
        rows.push(TraceRow {
            id: shown.id,
            name,
            rect: shown.rect,
            texts,
            marks,
        });
    }
    TraceSurface {
        node,
        viewport: surface.shown_viewport(),
        rows,
    }
}
