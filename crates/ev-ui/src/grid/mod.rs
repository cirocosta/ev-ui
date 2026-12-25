//! A monospace grid: lines of styled runs on a grid of cells, with a
//! viewport over scrollback, a selection, and a cursor. It does not know
//! terminals; a terminal, a log or a diff can feed it through
//! [`GridLines`]. Like the editor, the grid is not a surface: the
//! application owns one [`GridView`], and the UI thread edits it.
//!
//! # Drawing
//!
//! One retained chunk per visible line, keyed by the line's id and
//! revision, the width in cells, the scale and the palette: a frame in
//! which nothing changed builds nothing, one changed line builds one
//! chunk, and scrolling moves slots only. Cells sit at
//! `col * cell_width` with the font's advance rounded to a whole device
//! pixel, so box-drawing joins and wide characters (CJK, emoji) take two
//! cells whatever the font's own advance is. Glyphs are shaped once per
//! cluster and face (regular, bold, italic, bold italic) through the
//! shared `ShapeCache`, and then found in a table: plain ASCII shapes
//! nothing after the first line. Run backgrounds, underline,
//! strikethrough and inverse are part of the chunk. The selection and the
//! cursor are transient instances (`mid` and `over`), so moving them
//! rebuilds no line.
//!
//! Cost: a full redraw of 200 x 60 cells where every line changed builds
//! 60 chunks on the UI thread; `ui.grid.redraw` measures it. It fits in
//! well under a frame, so lines are not prepared on the pool: a line the
//! pool had not finished would be a stale screen in a place where the
//! reader expects the newest output.
//!
//! # Viewport
//!
//! The viewport is anchored to a line by id, never to an index: while the
//! reader is scrolled back, lines that arrive or drop off the front do
//! not move it. At the bottom it follows the newest line. Scrolling is
//! by fractional lines. Any key, typed text or paste returns to the
//! bottom.
//!
//! # Input
//!
//! A focused grid takes every key as a named key with modifiers unless
//! it uses Command (the application's); Option is Meta. Text and input
//! method commits are text; Command-C copies the selection and Command-V
//! pastes the clipboard (through the toolkit's clipboard seam). What the
//! grid takes shows up as [`GridEvent`]s for the application to send; it
//! tells the application its size in cells through [`GridResponse`].
//! A left-button drag selects by cell; the selection is anchored to lines
//! by id, so it survives scrolling, and is void when a line it was
//! anchored to is gone or the source's epoch changes.
//!
//! Limits: left-to-right text; a cluster has at most four glyphs; the
//! composition of an input method is not drawn.

/// Linux terminals reserve plain Ctrl keys for the application.
pub(crate) fn clipboard_key(key: &ev_host::KeyEvent) -> Option<char> {
    use ev_host::{KeyState, Modifiers};
    if cfg!(all(target_os = "linux", feature = "linux-preview"))
        && key.state == KeyState::Down
        && key.modifiers == Modifiers::CTRL | Modifiers::SHIFT
    {
        crate::text_field::shortcut_letter(key).filter(|ch| matches!(ch, 'c' | 'v'))
    } else {
        None
    }
}

mod faces;
mod lines;
mod select;
mod view;

pub use faces::{BuildStats, Metrics};
pub use lines::{
    CursorShape, GridCluster, GridCursor, GridLines, GridRun, LineBuf, LineOrigin, attr,
};
pub use view::{BLINK, GridColors, GridEvent, GridResponse, GridStats, GridStyle, GridView};
