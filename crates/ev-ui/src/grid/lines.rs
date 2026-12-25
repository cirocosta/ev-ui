//! What a grid shows: lines of styled runs, read through a small trait.

use std::ops::Range;

/// The shape of the cursor.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CursorShape {
    /// A filled cell.
    Block,
    /// A line along the bottom of the cell.
    Underline,
    /// A line along the left of the cell.
    Bar,
}

/// Where the cursor is.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct GridCursor {
    /// The index of the line, counting from the first line of the source.
    pub line: usize,
    /// The cell.
    pub col: u16,
    pub shape: CursorShape,
}

/// The byte end (inside its run's text) and the cell width of one
/// grapheme cluster.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct GridCluster {
    pub end: u32,
    /// 1, or 2 for a wide character (CJK, emoji).
    pub width: u8,
}

/// An attribute bit of a [`GridRun`].
pub mod attr {
    pub const BOLD: u8 = 1;
    pub const ITALIC: u8 = 2;
    pub const UNDERLINE: u8 = 4;
    pub const STRIKE: u8 = 8;
    pub const INVERSE: u8 = 16;
}

/// A run of cells with one style.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GridRun {
    /// The first cell.
    pub col: u16,
    /// How many cells the run covers.
    pub cells: u16,
    /// How many bytes of [`LineBuf::text`] the run owns; runs own
    /// consecutive bytes in order.
    pub len: u32,
    /// Foreground and background as `0xRRGGBB`, already resolved.
    pub fg: u32,
    pub bg: u32,
    /// See [`attr`].
    pub attrs: u8,
    /// The clusters of the run in [`LineBuf::clusters`]. Empty means one
    /// cell per byte, which is how plain ASCII is described.
    pub clusters: Range<u32>,
}

/// One line, filled in by [`GridLines::fill`] into buffers the grid
/// keeps, so reading a line costs no allocation once they are big
/// enough.
#[derive(Clone, Debug, Default)]
pub struct LineBuf {
    /// The text of every run, in order.
    pub text: String,
    pub runs: Vec<GridRun>,
    pub clusters: Vec<GridCluster>,
    /// The width of the line in cells, at most 65,535. The `push` methods
    /// drop the first cluster that ends past that and all text after it.
    pub cells: u16,
    /// The last cell with content: copying stops there, unless the line
    /// continues (see below).
    pub copy_cells: u16,
    /// The line wraps into the next one: copying joins them with no
    /// newline.
    pub wraps: bool,
}

impl LineBuf {
    pub fn clear(&mut self) {
        self.text.clear();
        self.runs.clear();
        self.clusters.clear();
        self.cells = 0;
        self.copy_cells = 0;
        self.wraps = false;
    }

    /// Adds a run of ASCII text, one cell per byte.
    pub fn push_ascii(&mut self, col: u16, text: &str, fg: u32, bg: u32, attrs: u8) {
        debug_assert!(text.is_ascii());
        let text = text.get(..usize::from(u16::MAX - col)).unwrap_or(text);
        self.text.push_str(text);
        self.runs.push(GridRun {
            col,
            cells: u16::try_from(text.len()).unwrap_or(u16::MAX),
            len: u32::try_from(text.len()).unwrap_or(u32::MAX),
            fg,
            bg,
            attrs,
            clusters: 0..0,
        });
    }

    /// Adds a run of any text, with the width of each cluster given by
    /// `width_of`. The run's cells are the sum of the widths.
    pub fn push_text(
        &mut self,
        col: u16,
        text: &str,
        fg: u32,
        bg: u32,
        attrs: u8,
        width_of: impl Fn(&str) -> u8,
    ) {
        use unicode_segmentation::UnicodeSegmentation;
        let clusters = text.grapheme_indices(true).map(|(at, cluster)| {
            let end = u32::try_from(at + cluster.len()).unwrap_or(u32::MAX);
            (end, width_of(cluster))
        });
        self.push_clusters(col, text, fg, bg, attrs, clusters);
    }

    /// Adds a run of any text whose clusters the source already knows:
    /// `clusters` gives each one's byte end inside `text` and its width
    /// in cells (a terminal's server decides both). The run's cells are
    /// the sum of the widths. Clusters of no width take no room in the
    /// line, so it is up to the source how many of them it has.
    #[allow(clippy::too_many_arguments)] // a run is these seven facts
    pub fn push_clusters(
        &mut self,
        col: u16,
        text: &str,
        fg: u32,
        bg: u32,
        attrs: u8,
        clusters: impl Iterator<Item = (u32, u8)>,
    ) {
        let first = u32::try_from(self.clusters.len()).unwrap_or(u32::MAX);
        let (mut cells, mut kept) = (0u16, 0u32);
        let mut text = text;
        for (end, width) in clusters {
            // both fit in the line so far, so only the width can pass its end
            if u16::from(width) > u16::MAX - col - cells {
                text = text.get(..kept as usize).unwrap_or(text);
                break;
            }
            cells += u16::from(width);
            kept = end;
            self.clusters.push(GridCluster { end, width });
        }
        let last = u32::try_from(self.clusters.len()).unwrap_or(u32::MAX);
        self.text.push_str(text);
        self.runs.push(GridRun {
            col,
            cells,
            len: u32::try_from(text.len()).unwrap_or(u32::MAX),
            fg,
            bg,
            attrs,
            clusters: first..last,
        });
    }

    /// The clusters of the line in order, as (first cell, width in cells,
    /// text), with the run each belongs to.
    pub fn clusters_of(&self) -> impl Iterator<Item = (u16, u8, &str, &GridRun)> + '_ {
        let mut at = 0usize;
        self.runs.iter().flat_map(move |run| {
            let text = &self.text[at..at + run.len as usize];
            at += run.len as usize;
            ClusterIter {
                run,
                text,
                clusters: &self.clusters,
                next: 0,
                col: run.col,
                byte: 0,
            }
        })
    }
}

struct ClusterIter<'a> {
    run: &'a GridRun,
    text: &'a str,
    clusters: &'a [GridCluster],
    next: u32,
    col: u16,
    byte: usize,
}

impl<'a> Iterator for ClusterIter<'a> {
    type Item = (u16, u8, &'a str, &'a GridRun);

    fn next(&mut self) -> Option<Self::Item> {
        let (end, width) = if self.run.clusters.is_empty() {
            // plain ASCII: one cell per byte
            if self.byte >= self.text.len() {
                return None;
            }
            (self.byte + 1, 1u8)
        } else {
            let i = self.run.clusters.start + self.next;
            if i >= self.run.clusters.end {
                return None;
            }
            let c = self.clusters.get(i as usize)?;
            self.next += 1;
            (c.end as usize, c.width)
        };
        let text = self.text.get(self.byte..end)?;
        let col = self.col;
        self.byte = end;
        self.col = col.saturating_add(u16::from(width));
        Some((col, width, text, self.run))
    }
}

/// Where a source's current first line falls in its scrollback generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineOrigin {
    /// Changes when the origin is reset, even if row identities survive.
    pub generation: u64,
    /// Rows dropped from the front since this generation began.
    pub dropped: u64,
}

/// The lines a grid shows. The application implements it over its
/// snapshot (a terminal's screen and scrollback, a log); the grid reads
/// only what is in view and what changed.
///
/// Contract: `id` and `revision` are cheap and are read for every
/// visible line on every frame; `fill` is read only for a line whose
/// `(id, revision)` the grid has no chunk for, and for the lines of a
/// copy. Two lines with the same id and revision have the same content.
pub trait GridLines {
    /// How many lines there are, scrollback first.
    fn len(&self) -> usize;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The identity of line `i`: it keeps it while the line moves (a
    /// terminal line scrolling into the history), so the viewport and a
    /// selection follow the line.
    fn id(&self, i: usize) -> u64;

    /// Optional position data for recovering a shifted index. A change in
    /// the origin suggests a candidate, which the grid always checks by ID.
    fn origin(&self) -> Option<LineOrigin> {
        None
    }

    /// Rises when the content of the line changes.
    fn revision(&self, i: usize) -> u64;

    /// Rises when something that changes how every line looks changes,
    /// such as the palette.
    fn style_revision(&self) -> u64 {
        0
    }

    /// Rises when the identities of the lines restart (a terminal
    /// resize that reflows): a selection by line identity is void.
    fn epoch(&self) -> u64 {
        0
    }

    /// Writes line `i` into `out`, which arrives cleared.
    fn fill(&self, i: usize, out: &mut LineBuf);

    /// The cursor, or `None` when there is none to show.
    fn cursor(&self) -> Option<GridCursor>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_keeps_the_text_that_ends_inside_the_cell_range() {
        let wide = |c: &str| match c {
            "\u{6f22}" => 2,
            "\u{200b}" => 0,
            _ => 1,
        };
        // the first cell, the text, and what is kept of it
        for (col, text, kept, cells) in [
            (65_533, "abc", "ab", 2),
            (65_533, "e\u{301}e\u{301}e\u{301}", "e\u{301}e\u{301}", 2),
            // a wide character that crosses the end is dropped whole, and
            // the narrow one after it does not take its place
            (65_532, "\u{6f22}\u{6f22}x", "\u{6f22}", 2),
            (65_533, "\u{6f22}x", "\u{6f22}", 2),
            (65_534, "\u{6f22}x", "", 0),
            // what takes no cell belongs to the cell before it
            (65_534, "x\u{200b}\u{200b}y\u{200b}", "x\u{200b}\u{200b}", 1),
            (u16::MAX, "x", "", 0),
        ] {
            let mut line = LineBuf::default();
            if text.is_ascii() {
                line.push_ascii(col, text, 0, 0, 0);
            } else {
                line.push_text(col, text, 0, 0, 0, wide);
            }
            let run = &line.runs[0];
            assert_eq!((line.text.as_str(), run.cells), (kept, cells), "{text}");
            assert_eq!(run.len as usize, kept.len());
            let drawn: String = line.clusters_of().map(|(_, _, piece, _)| piece).collect();
            assert_eq!(drawn, kept);
        }
    }
}
