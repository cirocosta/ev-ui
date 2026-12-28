//! `GridView`: the state the application owns for one grid, its input,
//! and its painting.

use std::collections::hash_map::Entry;
use std::sync::Arc;
use std::time::Duration;

use ev_draw::arena::Arena;
use ev_draw::atlas::Atlas;
use ev_draw::chunk::Chunk;
use ev_draw::color::{Paint, Rgba};
use ev_draw::frame::Slot;
use ev_draw::geom::{Point, Rect};
use ev_draw::instance::Instance;
use ev_draw::text::{ShapeCache, Shaper};
use ev_host::{
    Button, Cursor, Event, Key, KeyEvent, KeyState, Pointer, PointerKind, Scroll, ScrollPhase,
    ScrollUnit, TextEvent, Time,
};
use rustc_hash::FxHashMap;

use super::faces::{Backend, Faces, Metrics};
use super::lines::{CursorShape, GridCursor, GridLines, LineBuf, LineOrigin};
use super::select;
use crate::context::Context;
use crate::id::Id;
use crate::input::Response;
use crate::paint::PaintCx;
use crate::style::{Role, Sizing};
use crate::ui::Ui;

/// How long the cursor is on, and off.
pub const BLINK: Duration = Duration::from_millis(530);
/// Chunks kept beyond the lines in view, per visible row.
const KEEP_ROWS: usize = 4;

/// The font and the size of a grid.
#[derive(Clone, Debug, PartialEq)]
pub struct GridStyle {
    /// A font family the text backend knows; `ui-monospace` is the system
    /// monospaced font.
    pub family: String,
    /// The font size in logical pixels.
    pub size: f32,
    /// The line height as a multiple of the font's own height.
    pub line_height: f32,
}

impl Default for GridStyle {
    fn default() -> Self {
        Self {
            family: "ui-monospace".into(),
            size: 13.0,
            line_height: 1.2,
        }
    }
}

/// The colors a grid draws with, `0xRRGGBB`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct GridColors {
    /// The default foreground.
    pub foreground: u32,
    /// The default background: the pane's color, which runs with the same
    /// background do not paint again.
    pub background: u32,
    pub cursor: u32,
    /// What the selection is tinted with.
    pub selection: u32,
}

impl Default for GridColors {
    fn default() -> Self {
        Self {
            foreground: 0xc5_c8_c6,
            background: 0x1d_1f_21,
            cursor: 0xc5_c8_c6,
            selection: 0x5a_82_c8,
        }
    }
}

/// What a focused grid asks of the application. The grid never writes to
/// a shell: the application sends these where it wants.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GridEvent {
    /// A key by name with its modifiers (xterm bits: shift 1, alt 2,
    /// control 4), and the text the press types if it types any.
    Key {
        name: String,
        text: String,
        modifiers: u8,
    },
    /// Text the input method committed.
    Text(String),
    /// The clipboard's text, for a paste.
    Paste(String),
}

/// What `declare` reports.
#[derive(Clone, Debug)]
pub struct GridResponse {
    pub response: Response,
    /// How many cells the node's rectangle holds, as of the frame on
    /// screen: what the application tells the server.
    pub cols: u16,
    pub rows: u16,
    pub focused: bool,
    /// The viewport follows the newest line.
    pub at_bottom: bool,
    pub has_selection: bool,
}

/// Counters, for tests and reports.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct GridStats {
    /// Chunks built by the last `paint`.
    pub built_last_frame: u32,
    /// Chunks built in all.
    pub built: u64,
    /// Chunks kept.
    pub kept: usize,
    /// Clusters shaped in all (misses of the glyph tables).
    pub shaped: u64,
    /// Lines in view in the last `paint`.
    pub visible: u32,
    /// The index of the first line in view in the last `paint`.
    pub top: usize,
}

struct Kept {
    revision: u64,
    used: u64,
    chunk: Chunk,
}

#[derive(Copy, Clone)]
struct Hint {
    index: usize,
    origin: Option<LineOrigin>,
}

impl Hint {
    fn new(lines: &dyn GridLines, index: usize) -> Self {
        Self {
            index,
            origin: lines.origin(),
        }
    }

    fn shifted(self, lines: &dyn GridLines) -> Option<usize> {
        let old = self.origin?;
        let current = lines.origin()?;
        if old.generation != current.generation || old.dropped >= current.dropped {
            return None;
        }
        let dropped = usize::try_from(current.dropped - old.dropped).ok()?;
        self.index.checked_sub(dropped)
    }
}

#[derive(Copy, Clone)]
struct Anchor {
    id: u64,
    hint: Hint,
}

#[derive(Copy, Clone)]
struct Selection {
    anchor: (u64, u16),
    head: (u64, u16),
    anchor_hint: Hint,
    head_hint: Hint,
    /// The pointer went to another cell: a click alone selects nothing.
    moved: bool,
}

/// A monospace grid over lines, with a viewport, a selection and a
/// cursor. See the module documentation.
pub struct GridView {
    id: Id,
    full: Id,
    backend: Backend,
    style: GridStyle,
    colors: GridColors,
    colors_rev: u64,
    faces: Option<Faces>,
    chunks: FxHashMap<u64, Kept>,
    /// What every kept chunk was built for.
    key: (u64, u64, u16, u32),
    frame: u64,
    buf: LineBuf,
    anchor: Option<Anchor>,
    /// Lines the top line is scrolled up by, in [0, 1).
    frac: f32,
    cols: u16,
    rows: u16,
    /// The size `declare` last reported.
    declared: (u16, u16),
    rect: Option<Rect>,
    metrics: Option<Metrics>,
    selection: Option<Selection>,
    dragging: bool,
    press_epoch: u64,
    epoch: u64,
    events: Vec<GridEvent>,
    unpress: Vec<(Key, ev_host::Modifiers, bool)>,
    blink_from: Time,
    cursor_seen: Option<(u64, u16, CursorShape)>,
    focused: bool,
    cursor_rect: Option<Rect>,
    told_input: Option<Rect>,
    stats: GridStats,
}

impl GridView {
    /// A grid with the machinery of a UI's `Context`.
    pub fn from_context(id: Id, context: &Context, style: GridStyle) -> Self {
        Self::new(
            id,
            Arc::clone(&context.shaper),
            Arc::clone(&context.shapes),
            context.atlas.clone(),
            context.arena.clone(),
            style,
        )
    }

    /// A grid that shapes with `shaper` through `shapes`, and draws from
    /// `atlas` and `arena`, which must be the ones its window's renderer
    /// uses.
    pub fn new(
        id: Id,
        shaper: Arc<dyn Shaper>,
        cache: Arc<ShapeCache>,
        atlas: Atlas,
        arena: Arena,
        style: GridStyle,
    ) -> Self {
        Self {
            id,
            full: id,
            backend: Backend {
                shaper,
                shapes: cache,
                atlas,
                arena,
            },
            style,
            colors: GridColors::default(),
            colors_rev: 0,
            faces: None,
            chunks: FxHashMap::default(),
            key: (0, 0, 0, 0),
            frame: 0,
            buf: LineBuf::default(),
            anchor: None,
            frac: 0.0,
            cols: 0,
            rows: 0,
            declared: (0, 0),
            rect: None,
            metrics: None,
            selection: None,
            dragging: false,
            press_epoch: 0,
            epoch: 0,
            events: Vec::new(),
            unpress: Vec::new(),
            blink_from: Time::from_nanos(0),
            cursor_seen: None,
            focused: false,
            cursor_rect: None,
            told_input: None,
            stats: GridStats::default(),
        }
    }

    /// The node's id as given to `new`.
    pub fn id(&self) -> Id {
        self.id
    }

    /// The grid node's full, scoped identity from its last declaration.
    pub fn presented_id(&self) -> Id {
        self.full
    }

    /// Sets the colors. A change builds the lines in view again.
    pub fn set_colors(&mut self, colors: GridColors) {
        if colors != self.colors {
            self.colors = colors;
            self.colors_rev += 1;
        }
    }

    pub fn colors(&self) -> GridColors {
        self.colors
    }

    /// Sets the font. A change measures the cell again and builds every
    /// line in view again.
    pub fn set_style(&mut self, style: GridStyle) {
        if style != self.style {
            self.style = style;
            self.faces = None;
        }
    }

    pub fn stats(&self) -> GridStats {
        let mut s = self.stats;
        s.kept = self.chunks.len();
        s.shaped = self.faces.as_ref().map_or(0, |f| f.stats.shaped);
        s
    }

    /// The cell size in logical pixels as of the last frame.
    pub fn metrics(&self) -> Option<Metrics> {
        self.metrics
    }

    /// The grid size in cells as of the last frame.
    pub fn size_cells(&self) -> (u16, u16) {
        (self.cols, self.rows)
    }

    /// The rectangle of the last paint, in window coordinates.
    pub fn rect(&self) -> Option<Rect> {
        self.rect
    }

    /// What the application should send: keys, text and pastes, in order.
    pub fn take_events(&mut self) -> std::vec::Drain<'_, GridEvent> {
        self.events.drain(..)
    }

    // -- the viewport -----------------------------------------------------

    /// The index of `id` in `lines`, trying `hint` first.
    fn find(lines: &dyn GridLines, id: u64, hint: Hint) -> Option<usize> {
        let len = lines.len();
        if hint.index < len && lines.id(hint.index) == id {
            return Some(hint.index);
        }
        if let Some(index) = hint.shifted(lines)
            && index < len
            && lines.id(index) == id
        {
            return Some(index);
        }
        // live rows may move independently of the scrollback
        (0..len).find(|&i| lines.id(i) == id)
    }

    /// The first line in view and how far it is scrolled up, when the
    /// grid shows `rows` rows.
    fn top(&mut self, lines: &dyn GridLines, rows: usize) -> (usize, f32) {
        let total = lines.len();
        let max_top = total.saturating_sub(rows);
        let Some(anchor) = self.anchor else {
            return (max_top, 0.0);
        };
        let at = Self::find(lines, anchor.id, anchor.hint).unwrap_or_else(|| {
            // the line it showed is gone: the oldest takes over
            self.frac = 0.0;
            0
        });
        if at >= max_top {
            self.anchor = None;
            self.frac = 0.0;
            return (max_top, 0.0);
        }
        self.anchor = Some(Anchor {
            id: lines.id(at),
            hint: Hint::new(lines, at),
        });
        (at, self.frac)
    }

    /// Whether the viewport follows the newest line.
    pub fn at_bottom(&self) -> bool {
        self.anchor.is_none()
    }

    /// Follows the newest line again.
    pub fn scroll_to_bottom(&mut self) {
        self.anchor = None;
        self.frac = 0.0;
    }

    /// Moves the viewport by `delta` lines, whole or fractional: positive
    /// goes back into older lines. The viewport follows the newest line
    /// again when it reaches the bottom.
    pub fn scroll_by(&mut self, lines: &dyn GridLines, delta: f32) {
        let rows = usize::from(self.rows.max(1));
        let total = lines.len();
        let max_top = total.saturating_sub(rows);
        let (at, frac) = self.top(lines, rows);
        // in f32 a line number past a few hundred thousand leaves too few
        // bits for the small steps of a trackpad
        #[allow(clippy::cast_precision_loss)] // line counts far below 2^53
        let position = (at as f64 + f64::from(frac) - f64::from(delta)).clamp(0.0, max_top as f64);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped just above
        let whole = position.floor() as usize;
        if whole >= max_top {
            self.scroll_to_bottom();
            return;
        }
        #[allow(clippy::cast_possible_truncation)] // a fraction of a line
        let frac = (position - position.floor()) as f32;
        // rounding must not make it a whole line
        self.frac = frac.min(1.0_f32.next_down());
        self.anchor = Some(Anchor {
            id: lines.id(whole),
            hint: Hint::new(lines, whole),
        });
    }

    // -- the selection ----------------------------------------------------

    /// The cell under a window point: the line's index and the column.
    pub fn cell_at(&mut self, lines: &dyn GridLines, at: Point) -> Option<(usize, u16)> {
        let rect = self.rect?;
        let m = self.metrics?;
        let total = lines.len();
        if total == 0 {
            return None;
        }
        let (top, frac) = self.top(lines, usize::from(self.rows.max(1)));
        // a fractional scroll shows part of one more row at the bottom
        let last = usize::from(self.rows.max(1)) - usize::from(frac <= 0.0);
        let y = (at.y - rect.y) / m.line_h + frac;
        let x = (at.x - rect.x) / m.cell_w;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped
        let (line, col) = (
            (y.floor().max(0.0) as usize).min(last),
            (x.floor().max(0.0) as usize).min(usize::from(self.cols.saturating_sub(1))),
        );
        Some(((top + line).min(total - 1), u16::try_from(col).unwrap_or(0)))
    }

    /// Starts a selection at a window point (a left button press).
    pub fn begin_selection(&mut self, lines: &dyn GridLines, at: Point) {
        self.selection = self.cell_at(lines, at).map(|(i, col)| {
            let id = lines.id(i);
            let hint = Hint::new(lines, i);
            Selection {
                anchor: (id, col),
                head: (id, col),
                anchor_hint: hint,
                head_hint: hint,
                moved: false,
            }
        });
        self.dragging = self.selection.is_some();
    }

    /// Extends the selection to a window point (the pointer moved with
    /// the button down).
    pub fn extend_selection(&mut self, lines: &dyn GridLines, at: Point) {
        if !self.dragging {
            return;
        }
        let Some((i, col)) = self.cell_at(lines, at) else {
            return;
        };
        if let Some(s) = &mut self.selection {
            s.head = (lines.id(i), col);
            s.head_hint = Hint::new(lines, i);
            s.moved |= s.head != s.anchor;
        }
    }

    /// Ends the drag (the button went up).
    pub fn end_selection(&mut self) {
        self.dragging = false;
    }

    pub fn clear_selection(&mut self) {
        self.selection = None;
        self.dragging = false;
    }

    /// Whether there is something selected.
    pub fn has_selection(&self) -> bool {
        self.selection.is_some_and(|s| s.moved)
    }

    /// The selection as indices into `lines`, in order, or `None` when
    /// there is none or a line it was anchored to is gone (which clears
    /// it).
    fn selected(&mut self, lines: &dyn GridLines) -> Option<((usize, u16), (usize, u16))> {
        let sel = self.selection?;
        if !sel.moved {
            return None;
        }
        let (Some(from), Some(to)) = (
            Self::find(lines, sel.anchor.0, sel.anchor_hint),
            Self::find(lines, sel.head.0, sel.head_hint),
        ) else {
            self.clear_selection();
            return None;
        };
        if let Some(kept) = &mut self.selection {
            kept.anchor_hint = Hint::new(lines, from);
            kept.head_hint = Hint::new(lines, to);
        }
        let (first, last) = ((from, sel.anchor.1), (to, sel.head.1));
        Some(if first <= last {
            (first, last)
        } else {
            (last, first)
        })
    }

    /// The text of the selection: rows joined by newlines, except where
    /// a row wraps into the next; padding past a row's last content is
    /// not copied. `None` when nothing is selected.
    pub fn selection_text(&mut self, lines: &dyn GridLines) -> Option<String> {
        let (a, b) = self.selected(lines)?;
        select::text(lines, &mut self.buf, a, b)
    }

    // -- input ------------------------------------------------------------

    fn touch_blink(&mut self, now: Time) {
        self.blink_from = now;
    }

    fn push(&mut self, event: GridEvent, now: Time) {
        // any key, typed text or paste returns to the live screen, then
        // sends
        self.scroll_to_bottom();
        self.touch_blink(now);
        self.events.push(event);
    }

    /// Declares the node (filling its parent) and handles the frame's
    /// input. Call it from `App::build`.
    // one pass over the frame's events, then the focus and IME duties
    #[allow(clippy::too_many_lines)]
    pub fn declare(&mut self, ui: &mut Ui, lines: &dyn GridLines) -> GridResponse {
        self.full = ui.scoped(self.id);
        // the cursor shows the focus: a terminal has no ring
        let at = ui.core.table.len();
        let response = ui.reserve_with(
            self.id,
            Role::TextField,
            Sizing::GROW,
            Sizing::GROW,
            crate::FocusIndicator::Custom,
        );
        ui.core.table.decl[at].clipboard_keys = crate::node::ClipboardKeys::Grid;
        let scale = ui.input().scale.0;
        let now = ui.now();
        self.ensure_faces(scale);
        let metrics = self.metrics;
        if let (Some(rect), Some(m)) = (response.rect, metrics) {
            self.rect = Some(rect);
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped
            {
                self.cols = ((rect.w / m.cell_w).floor().max(1.0) as usize).min(500) as u16;
                self.rows = ((rect.h / m.line_h).floor().max(1.0) as usize).min(200) as u16;
            }
        }
        let epoch = lines.epoch();
        if epoch != self.epoch {
            self.epoch = epoch;
            self.clear_selection();
        }
        let focused = response.focused;
        if focused && !self.focused {
            self.touch_blink(now);
        }
        self.focused = focused;

        let line_h = metrics.map_or(16.0, |m| m.line_h);
        let mut copy = None::<(usize, String)>;
        self.unpress.clear();
        let mut pointer_events = 0;
        for e in ui.events() {
            let mine = e.target == Some(self.full);
            match &e.event {
                Event::Key(k) if k.state == KeyState::Down && focused && mine && !e.consumed() => {
                    let clipboard = crate::grid::clipboard_key(k);
                    if k.modifiers.meta() || clipboard.is_some() {
                        // Command belongs to the application, except the
                        // copy and the paste of the grid's own
                        if crate::text_field::shortcut_letter(k) == Some('c')
                            && self.has_selection()
                        {
                            if let Some(text) = self.selection_text(lines) {
                                copy = Some((e.order, text));
                            }
                            e.consume();
                        } else if clipboard == Some('v') || crate::text_field::is_paste(k) {
                            let text = copy
                                .as_ref()
                                .map(|(_, text)| text.as_str())
                                .or_else(|| ui.clipboard_sample_at(e.order));
                            if let Some(text) = text {
                                self.push(GridEvent::Paste(text.to_owned()), now);
                            }
                            e.consume();
                        }
                    } else if let Some(event) = key_event(k) {
                        self.push(event, now);
                        self.unpress.push((k.key, k.modifiers, k.repeat));
                        e.consume();
                    }
                }
                Event::Text(t, _) if focused && mine && !e.consumed() => {
                    let text = match t {
                        TextEvent::Commit(text) | TextEvent::CommitReplacing { text, .. } => {
                            Some(text.clone())
                        }
                        // the composition is not drawn in the grid
                        _ => None,
                    };
                    if let Some(text) = text.filter(|t| !t.is_empty()) {
                        self.push(GridEvent::Text(text), now);
                    }
                    e.consume();
                }
                Event::Scroll(s) if mine && !e.consumed() => {
                    let delta = scroll_lines(s, line_h);
                    if delta != 0.0 {
                        self.scroll_by(lines, delta);
                    }
                    e.consume();
                }
                Event::Pointer(p) => {
                    if self.press_epoch != e.press_epoch() || e.press_owner() != Some(self.full) {
                        self.end_selection();
                    }
                    self.press_epoch = e.press_epoch();
                    pointer_events += 1;
                    self.pointer(lines, p, mine);
                }
                _ => {}
            }
        }
        if self.press_epoch != ui.press_epoch() || ui.pressed() != Some(self.full) {
            self.end_selection();
        }
        self.press_epoch = ui.press_epoch();
        let _ = pointer_events;
        if let Some((order, text)) = copy {
            ui.clipboard_set_at(&text, order);
        }
        for (key, modifiers, repeat) in self.unpress.drain(..) {
            let keys = &mut ui.core.input.keys;
            if let Some(i) = keys
                .iter()
                .position(|p| p.key == key && p.modifiers == modifiers && p.repeat == repeat)
            {
                keys.remove(i);
            }
        }
        if focused {
            // the shell wants Tab (completion), not focus traversal
            ui.core.inter.tabs_in = Some(self.full);
            self.publish_input(ui);
        } else {
            self.told_input = None;
        }
        if response.hovered {
            ui.set_cursor(Cursor::IBeam);
        }
        if response.rect.is_none() {
            // the first frame has no rectangle to measure: the next does
            ui.request_frame();
        }
        self.declared = (self.cols, self.rows);
        GridResponse {
            response,
            cols: self.cols,
            rows: self.rows,
            focused,
            at_bottom: self.at_bottom(),
            has_selection: self.selected(lines).is_some(),
        }
    }

    /// Tells the input method where the cursor is, so its candidate
    /// window opens beside it. Option is Meta in a terminal, so while it
    /// is down the input method is told nothing and the keys arrive as
    /// keys.
    fn publish_input(&mut self, ui: &mut Ui) {
        if ui.input().modifiers.alt() {
            self.told_input = None;
            return;
        }
        let Some(rect) = self.cursor_rect.or(self.rect) else {
            return;
        };
        if self.told_input == Some(rect) {
            ui.core.text_input_keep = Some(self.full);
            return;
        }
        self.told_input = Some(rect);
        ui.set_text_input(
            self.id,
            ev_host::TextInput {
                rect: ev_host::Rect {
                    x: rect.x,
                    y: rect.y,
                    width: rect.w,
                    height: rect.h,
                },
                text: String::new(),
                selection: (0, 0),
            },
        );
    }

    fn pointer(&mut self, lines: &dyn GridLines, p: &Pointer, mine: bool) {
        let at = Point::new(p.position.0, p.position.1);
        match p.kind {
            PointerKind::Down if mine && matches!(p.button, Some(Button::Left) | None) => {
                self.begin_selection(lines, at);
            }
            PointerKind::Moved if self.dragging => self.extend_selection(lines, at),
            PointerKind::Up if self.dragging && matches!(p.button, Some(Button::Left) | None) => {
                self.extend_selection(lines, at);
                self.end_selection();
            }
            _ => {}
        }
    }

    // -- painting ---------------------------------------------------------

    fn ensure_faces(&mut self, scale: f32) {
        let outdated = self
            .faces
            .as_ref()
            .is_none_or(|f| f.metrics.scale.to_bits() != scale.to_bits());
        if outdated {
            let faces = Faces::new(&self.backend, &self.style, scale);
            self.metrics = Some(faces.metrics);
            self.faces = Some(faces);
            self.chunks.clear();
        }
    }

    /// Lays the grid out in the node's rectangle and draws it: builds the
    /// chunk of each line in view whose `(id, revision)` has none, and
    /// draws the chunks, then the selection and the cursor as transient
    /// instances that rebuild nothing. Call it from `App::paint`.
    // one frame, top to bottom
    #[allow(clippy::too_many_lines)]
    pub fn paint(&mut self, cx: &mut PaintCx, lines: &dyn GridLines) {
        let Some(rect) = cx.rect(self.full) else {
            return;
        };
        let scale = cx.scale().0;
        self.ensure_faces(scale);
        if self
            .faces
            .as_ref()
            .is_some_and(|f| f.stale(&self.backend.atlas))
        {
            self.faces = None;
            self.ensure_faces(scale);
        }
        let Some(m) = self.metrics else {
            return;
        };
        self.rect = Some(rect);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped
        {
            self.cols = ((rect.w / m.cell_w).floor().max(1.0) as usize).min(500) as u16;
            self.rows = ((rect.h / m.line_h).floor().max(1.0) as usize).min(200) as u16;
        }
        let (cols, rows) = (self.cols, usize::from(self.rows));
        if (self.cols, self.rows) != self.declared {
            // the rectangle changed since `declare` measured it: tell the
            // application the size the next frame
            cx.request_frame();
        }
        let visible = rect.intersect(cx.clip(self.full).unwrap_or_default());
        if visible.is_empty() {
            return;
        }
        self.frame += 1;
        // everything kept was built for one key: a resize, a scale, a new
        // palette build again
        let key = (
            lines.style_revision(),
            self.colors_rev,
            cols,
            scale.to_bits(),
        );
        if key != self.key {
            self.key = key;
            self.chunks.clear();
        }

        let total = lines.len();
        let (top, frac) = self.top(lines, rows);
        let shown = (rows + usize::from(frac > 0.0)).min(total.saturating_sub(top));
        let Some(faces) = self.faces.as_mut() else {
            return;
        };
        let mut built = 0u32;
        let colors = self.colors;
        for k in 0..shown {
            let i = top + k;
            let (id, revision) = (lines.id(i), lines.revision(i));
            let kept = match self.chunks.entry(id) {
                Entry::Occupied(entry)
                    if entry.get().revision == revision
                        && !entry.get().chunk.is_stale(&self.backend.atlas) =>
                {
                    let kept = entry.into_mut();
                    kept.used = self.frame;
                    kept
                }
                entry => {
                    self.buf.clear();
                    lines.fill(i, &mut self.buf);
                    let chunk = faces.build(&self.backend, &self.buf, &colors, cols);
                    built += 1;
                    entry
                        .insert_entry(Kept {
                            revision,
                            used: self.frame,
                            chunk,
                        })
                        .into_mut()
                }
            };
            // record this row before a later revision of the same id can
            // replace its chunk. grid chunks contain only glyphs and quads.
            #[allow(clippy::cast_precision_loss)] // a few hundred rows
            let y = rect.y + (k as f32 - frac) * m.line_h;
            let slot = cx
                .frame()
                .slot(Slot::new(Point::new(rect.x, y), visible, 1.0));
            debug_assert_eq!(kept.chunk.images(), []);
            cx.frame().draw_spans(&kept.chunk, slot);
        }
        self.stats.built_last_frame = built;
        self.stats.built += u64::from(built);
        self.stats.visible = u32::try_from(shown).unwrap_or(u32::MAX);
        self.stats.top = top;

        // transient: the selection and the cursor
        let clip = cx.frame().slot(Slot::new(Point::default(), visible, 1.0));
        if let Some((a, b)) = self.selected(lines) {
            let tint = Rgba::new(
                u8::try_from(colors.selection >> 16 & 0xff).unwrap_or(0),
                u8::try_from(colors.selection >> 8 & 0xff).unwrap_or(0),
                u8::try_from(colors.selection & 0xff).unwrap_or(0),
                110,
            );
            for k in 0..shown {
                let i = top + k;
                if i < a.0 || i > b.0 {
                    continue;
                }
                let first = if i == a.0 { a.1 } else { 0 };
                let last = if i == b.0 {
                    b.1
                } else {
                    cols.saturating_sub(1)
                };
                let last = last.min(cols.saturating_sub(1));
                if last < first {
                    continue;
                }
                #[allow(clippy::cast_precision_loss)] // a few hundred rows
                let y = rect.y + (k as f32 - frac) * m.line_h;
                cx.frame().mid(
                    Instance::quad(
                        Rect::new(
                            rect.x + f32::from(first) * m.cell_w,
                            y,
                            f32::from(last - first + 1) * m.cell_w,
                            m.line_h,
                        ),
                        Paint::Literal(tint),
                    ),
                    clip,
                );
            }
        }
        self.cursor_rect = None;
        let cursor = lines.cursor().filter(|_| self.anchor.is_none());
        if let Some(c) = cursor
            && c.line >= top
            && c.line < top + shown
        {
            #[allow(clippy::cast_precision_loss)] // a few hundred rows
            let y = rect.y + ((c.line - top) as f32 - frac) * m.line_h;
            let x = rect.x + f32::from(c.col) * m.cell_w;
            self.cursor_rect = Some(Rect::new(x, y, m.cell_w, m.line_h));
            self.draw_cursor(cx, clip, c, (x, y), m, colors, lines.id(c.line));
        }
        self.prune();
    }

    /// The cursor: steady while typing, blinking after
    /// [`BLINK`] of quiet; a hollow block when the grid has no focus.
    #[allow(clippy::too_many_arguments)] // one call site, each a different fact
    fn draw_cursor(
        &mut self,
        cx: &mut PaintCx,
        clip: ev_draw::frame::SlotId,
        cursor: GridCursor,
        at: (f32, f32),
        m: Metrics,
        colors: GridColors,
        line_id: u64,
    ) {
        let shape = cursor.shape;
        let now = cx.now();
        // a cursor that moved is activity: show it steady
        let seen = (line_id, cursor.col, shape);
        if self.cursor_seen != Some(seen) {
            self.cursor_seen = Some(seen);
            self.touch_blink(now);
        }
        let tint = |alpha: u8| {
            Rgba::new(
                u8::try_from(colors.cursor >> 16 & 0xff).unwrap_or(0),
                u8::try_from(colors.cursor >> 8 & 0xff).unwrap_or(0),
                u8::try_from(colors.cursor & 0xff).unwrap_or(0),
                alpha,
            )
        };
        if !self.focused {
            cx.frame().over(
                Instance::quad(
                    Rect::new(at.0, at.1, m.cell_w, m.line_h),
                    Rgba::TRANSPARENT.into(),
                )
                .border(1.0, Paint::Literal(tint(255))),
                clip,
            );
            return;
        }
        // steady for BLINK after the last activity, then on and off
        let since = now.since(self.blink_from);
        let beat = BLINK.as_nanos();
        let phase = since.as_nanos() / beat;
        let on = phase.is_multiple_of(2);
        let next = self.blink_from
            + Duration::from_nanos(u64::try_from((phase + 1) * beat).unwrap_or(u64::MAX));
        cx.request_frame_at(next);
        if !on {
            return;
        }
        let thick = (1.5_f32.max(1.0 / m.scale) * m.scale).round() / m.scale;
        match shape {
            CursorShape::Block => cx.frame().mid(
                Instance::quad(
                    Rect::new(at.0, at.1, m.cell_w, m.line_h),
                    Paint::Literal(tint(140)),
                ),
                clip,
            ),
            CursorShape::Underline => cx.frame().over(
                Instance::quad(
                    Rect::new(at.0, at.1 + m.line_h - thick, m.cell_w, thick),
                    Paint::Literal(tint(255)),
                ),
                clip,
            ),
            CursorShape::Bar => cx.frame().over(
                Instance::quad(
                    Rect::new(at.0, at.1, thick, m.line_h),
                    Paint::Literal(tint(255)),
                ),
                clip,
            ),
        }
    }

    /// Drops chunks nobody has used for a while once there are many.
    fn prune(&mut self) {
        let keep = usize::from(self.rows.max(1)) * KEEP_ROWS + 64;
        if self.chunks.len() <= keep * 2 {
            return;
        }
        let horizon = self.frame.saturating_sub(2);
        self.chunks.retain(|_, k| k.used >= horizon);
    }
}

/// The key a press stands for, or `None` for one the grid does not send:
/// modifier keys alone.
fn key_event(k: &KeyEvent) -> Option<GridEvent> {
    if matches!(
        k.key,
        Key::Shift | Key::Control | Key::Alt | Key::Meta | Key::CapsLock
    ) {
        return None;
    }
    let name = k.key.to_string();
    // text the press types, without control characters (Enter and Tab
    // carry one)
    let text = k
        .text
        .as_deref()
        .filter(|t| !t.chars().any(char::is_control))
        .unwrap_or_default()
        .to_owned();
    let modifiers = u8::from(k.modifiers.shift())
        | u8::from(k.modifiers.alt()) << 1
        | u8::from(k.modifiers.ctrl()) << 2;
    Some(GridEvent::Key {
        name,
        text,
        modifiers,
    })
}

/// How many lines a wheel event moves the content down by (positive goes
/// back into older lines).
fn scroll_lines(s: &Scroll, line_h: f32) -> f32 {
    match s.phase {
        ScrollPhase::MayBegin | ScrollPhase::Cancelled => return 0.0,
        _ => {}
    }
    match s.unit {
        ScrollUnit::Lines => s.delta.1,
        ScrollUnit::Pixels => s.delta.1 / line_h,
    }
}
