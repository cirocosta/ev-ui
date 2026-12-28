//! The editable text field: [`Ui::text_field`] over a retained
//! [`TextFieldState`].
//!
//! The application owns the state (a composer draft outlives its tab being
//! hidden) and calls `text_field` every frame. The call handles the events
//! of the frame that target the field, in order, edits the state, and
//! declares the field's nodes.
//!
//! # Structure
//!
//! A field is a node with `Role::TextField` (padding, fill, border), with
//! one clipping, scrolling viewport inside it. The viewport holds the
//! paragraphs that are in view, each a label whose glyphs and lines the
//! field made itself (see `view`), between two spacers that stand for the
//! paragraphs out of view. short paragraphs share one retained chunk.
//! for long paragraphs only the line blocks near the clip are painted.
//! all the chunks share the viewport's slot and move with it.
//!
//! The selection is `mid` rectangles under the text and the caret is an
//! `over` rectangle, both in the viewport's coordinates: moving the caret
//! or changing the selection shapes nothing and rebuilds no chunk. The
//! field records them in the interaction state during the build and the
//! painter draws them (`Painter::fields`).
//!
//! # Events
//!
//! Typing usually arrives as `Event::Text`. Before the field has published
//! input method geometry, a key may carry text itself. A key the field
//! handles is consumed and removed from `Input::keys`. The rest goes on
//! to the application. Enter
//! and Space do not click a focused field, and Tab moves focus unless the
//! field wants tabs.
//!
//! # Layout
//!
//! A field fills its parent. In columns sized independently of their
//! contents, the field can wrap to this frame's snapped viewport before
//! declaring its height and paragraphs. Where the width depends on later
//! layout, the field uses the previous viewport and `Interaction::refresh`
//! requests another frame if needed. Input always targets the last drawn
//! lines. The height grows between `min_lines` and `max_lines`.
//!
//! in a scrolled plain draft, an edit above the viewport keeps the
//! first visible byte in place for later hits in that frame. inserting
//! at that byte starts on the same row. replacing the entire draft
//! discards the old position.
//!
//! on restore, a large plain draft uses its hard lines as the initial
//! height estimate when those lines already fill the capped field.
//! the viewport, selection and any input targets are measured before
//! use. a distant scroll can land on an estimated paragraph. subsequent
//! height changes keep the visible text anchored. single-line and secret
//! fields, small drafts and uncapped fields measure the whole text.
//! native windows queue up to 64 KiB of offscreen text per worker job.
//! each hard line shapes as a unit. a line over that limit runs on the
//! UI thread in a later frame even if it is still offscreen. a custom
//! driver without that pool measures all paragraphs on the UI thread.
//!
//! Long drafts rewrap the viewport and selection first. Offscreen
//! paragraphs retain their previous heights until later frames update
//! them. Once a paragraph has a wrap width, a change of width for
//! more than 65,536 glyphs takes several frames. Painting, input and
//! the input method use the same previous lines until the new ones are
//! complete. The scroll offset tracks a visible text position through
//! the change. Initial layout and edits still shape and wrap the whole
//! affected paragraph.
//!
//! # Input method
//!
//! While focused, the field describes itself to the host after each frame
//! that changed it (`TextInput`: the caret rectangle in window
//! coordinates, the text around the selection, the selection in UTF-16
//! units). A steady frame builds nothing for it. A caret move builds one
//! `TextInput` and the host takes it by value; that is the one allocation
//! of such a frame.
//!
//! named replacements use the last description accepted for this field.
//! earlier disjoint edits in the batch move the range with its text. if
//! the owner or text changed under it, or a boundary is invalid, the
//! field rejects the replacement and asks the host to end its mark.
//!
//! # Masked mode
//!
//! [`TextFieldState::set_secret`] makes a field for a secret. Where the
//! text could leave the process, a secret field gives bullets or nothing:
//! the shaped glyphs and the layout dump (one bullet per grapheme
//! cluster), the input method's surrounding text and marked text
//! (bullets, see `ime`), the clipboard (Copy and Cut do nothing), the
//! accessibility tree (it carries labels only: the paragraph label of a
//! masked field is its bullets, and a value exposed in the future must
//! be bullets too). The owner keeps the text and the undo history in the
//! state until it calls [`TextFieldState::clear`].
//!
//! Limits: left-to-right text; a single paragraph of tens of kilobytes is
//! shaped whole on each keystroke (see `view`); the inside of a
//! composition may select inside a grapheme cluster, as the input method
//! asks.

mod buffer;
mod edit;
mod ime;
mod keys;
mod view;

use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use ev_draw::color::Paint;
use ev_draw::geom::{Point, Rect};
use ev_draw::text::{Affinity, Line, Shaper, TextStyle};
use ev_host::{
    Button, Cursor, Event, KeyEvent, KeyState, PointerKind, ScrollUnit, TextEvent, Time,
};

use crate::core::Spec;
use crate::id::Id;
use crate::input::{ImeBinding, KeyPress, Response, UiEvent};
use crate::node::{Label, NONE, UnitKind, flag};
use crate::style::{Direction, Edges, Role, Sizing, Style};
use crate::surface::Pool;
use crate::theme::{Theme, slot};
use crate::ui::Ui;

use buffer::Buffer;
use edit::History;
pub(crate) use ime::{ImeBatch, ime_binding, opens_mark};
pub(crate) use view::{Caret, FieldOverlay, FieldRects};
use view::{Layout, Mask, Source};

/// the lines retained together when a field needs more than one chunk.
pub(crate) const BLOCK_LINES: usize = 8;

/// a wrapped line can also contain a long tail of hanging spaces.
pub(crate) const BLOCK_GLYPHS: usize = 128;

/// include both partial lines and a neighbor on either side for glyphs
/// that overhang the line box and for device pixel rounding.
pub(crate) fn nearby_lines(lines: &[Line], view: Range<f32>) -> Range<usize> {
    let first = lines.partition_point(|line| line.top + line.height <= view.start);
    let end = lines.partition_point(|line| line.top < view.end);
    if first >= end {
        return 0..0;
    }
    first.saturating_sub(1)..(end + 1).min(lines.len())
}

/// How long the caret is on, and off.
pub(crate) const BLINK: Duration = Duration::from_millis(500);
/// The caret's width as drawn. At a line's start the caret stands this
/// far before its insertion point, in the field's padding, so it is clear
/// of the first glyph (a placeholder's included); elsewhere it starts at
/// the insertion point, clear of the glyph it follows.
pub(crate) const CARET: f32 = 1.5;

/// Whether a caret at `x` (in the text's coordinates) is at a line's
/// start, where it stands before its insertion point.
pub(crate) fn starts_line(x: f32) -> bool {
    x < 0.5
}

/// The room after the text of a single-line field, for the caret, and
/// what the caret keeps to the edge of a wrapped line.
const CARET_ROOM: f32 = 2.0;

const VIEWPORT: Id = Id::new("v");
const TOP: Id = Id::new("top");
const BOTTOM: Id = Id::new("bottom");
const PARA: Id = Id::new("p");
const PLACEHOLDER: Id = Id::new("ph");

/// What submits a field.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Submit {
    /// Enter submits; Shift-Enter and Alt-Enter insert a newline.
    #[default]
    Enter,
    /// Cmd-Enter submits; Enter inserts a newline.
    CmdEnter,
    /// Nothing submits; Enter inserts a newline.
    Never,
}

/// How a field looks and what its keys do.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct TextFieldStyle {
    /// The text. A nonfinite font size is treated as zero.
    /// A nonpositive or nonfinite line height defaults to
    /// 1.2 times the font size, or one pixel if that is also invalid.
    pub text: TextStyle,
    /// The placeholder, shown while the field is empty.
    pub placeholder: TextStyle,
    /// The fewest lines the field shows.
    pub min_lines: u32,
    /// The most lines: the field grows with its content between `min_lines`
    /// and this, then scrolls.
    pub max_lines: u32,
    /// Space between the border and the text.
    pub padding: Edges,
    /// Background.
    pub fill: Option<Paint>,
    /// Border width and paint, drawn inside the edge.
    pub border: Option<(f32, Paint)>,
    /// Corner radius.
    pub radius: f32,
    /// The border while the field has focus, in place of `border` and of
    /// the toolkit's focus ring: a field that shows focus in its own
    /// border (width and paint) draws no ring around it.
    pub focus_border: Option<(f32, Paint)>,
    /// What selected text is drawn on.
    pub selection: Paint,
    /// The caret.
    pub caret: Paint,
    /// One line that scrolls sideways; newlines are turned into spaces.
    pub single_line: bool,
    /// What submits the field.
    pub submit: Submit,
    /// Tab inserts a tab instead of moving focus.
    pub wants_tabs: bool,
}

impl TextFieldStyle {
    /// A field that looks like the theme's: body text, a dim placeholder,
    /// the accent for the selection, a border, one to eight lines.
    pub fn from_theme(theme: &Theme) -> Self {
        let selection = match theme.accent {
            Paint::Indexed { index, .. } => Paint::Indexed { index, alpha: 90 },
            other @ Paint::Literal(_) => other,
        };
        Self {
            text: theme.body,
            placeholder: theme.body.with_paint(Paint::indexed(slot::TEXT_DIM)),
            min_lines: 1,
            max_lines: 8,
            padding: Edges::xy(theme.padding, theme.padding * 0.75),
            fill: Some(theme.surface),
            border: Some((1.0, theme.border)),
            radius: theme.radius,
            focus_border: None,
            selection,
            caret: theme.body.paint,
            single_line: false,
            submit: Submit::Enter,
            wants_tabs: false,
        }
    }

    /// The same, for one line.
    #[must_use]
    pub fn single_line(self) -> Self {
        Self {
            single_line: true,
            min_lines: 1,
            max_lines: 1,
            ..self
        }
    }

    fn outer(&self, focused: bool) -> Style {
        // the text does not move when focus changes the border
        let border = self.border.map_or(0.0, |(w, _)| w);
        Style {
            width: Sizing::GROW,
            direction: Direction::Column,
            padding: Edges {
                left: self.padding.left + border,
                top: self.padding.top + border,
                right: self.padding.right + border,
                bottom: self.padding.bottom + border,
            },
            fill: self.fill,
            radius: self.radius,
            border: match self.focus_border {
                Some(own) if focused => Some(own),
                _ => self.border,
            },
            cursor: Some(Cursor::IBeam),
            ..Style::default()
        }
    }
}

/// What `text_field` reports for a frame.
#[derive(Copy, Clone, Debug, PartialEq)]
// independent facts about one frame, not a state machine.
#[allow(clippy::struct_excessive_bools)]
pub struct TextFieldResponse {
    /// The node's response: hover, press, rectangle.
    pub response: Response,
    /// The content changed during this frame's events.
    pub changed: bool,
    /// The submit key was pressed.
    pub submitted: bool,
    /// The field holds keyboard focus.
    pub focused: bool,
    /// Escape was pressed.
    pub escaped: bool,
}

/// How a press started a drag, and so what its extension snaps to.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Snap {
    Char,
    Word,
    Line,
}

#[derive(Clone, Debug)]
struct Drag {
    snap: Snap,
    /// The characters, word or paragraph the press selected.
    origin: Range<usize>,
}

/// Text and selection last published to the input method.
#[derive(Clone, Debug, PartialEq)]
struct Published {
    base: usize,
    end: usize,
    anchor: usize,
    head: usize,
    revision: u64,
    /// unique even when the application swaps states under the same id.
    generation: u64,
}

/// The retained state of one field: text, selection, composition, undo
/// history, scroll offset and layout. The application owns it and passes
/// it to [`Ui::text_field`] every frame.
// independent facts of one field, not a state machine
#[allow(clippy::struct_excessive_bools)]
#[derive(Default)]
pub struct TextFieldState {
    buf: Buffer,
    max_bytes: Option<usize>,
    limit_hit: bool,
    history: History,
    revision: u64,
    /// The revision the last redo made.
    redone_at: Option<u64>,
    /// The revision the last undo made.
    undone_at: Option<u64>,
    affinity: Affinity,
    preferred_x: Option<f32>,
    scroll: f32,
    /// The last width of a single-line viewport.
    room: f32,
    /// rows in the last declared viewport, for queued page keys
    page_lines: usize,
    layout: Layout,
    /// The caret moved or the text changed: scroll to show it.
    reveal: bool,
    /// When the caret last moved or the text last changed: the blink
    /// restarts solid from here.
    epoch: Time,
    /// The time of the frame last built.
    clock: Time,
    focused: bool,
    drag: Option<Drag>,
    press_epoch: u64,
    /// When the last frame scrolled for a drag past the edge.
    edge_at: Option<Time>,
    composition: Option<ime::Origin>,
    published: Option<Published>,
    /// Newlines were turned into spaces up to this revision.
    clean_at: u64,
    work: view::Work,
    /// The field holds a secret: see [`TextFieldState::set_secret`].
    secret: bool,
    /// A secret's real glyphs are drawn: see [`TextFieldState::set_revealed`].
    revealed: bool,
    /// Byte ranges drawn as rounded fills under their text: the owner's
    /// inline references. Kept by the owner across edits.
    marks: Vec<(std::ops::Range<usize>, Paint)>,
    /// The marks' corner radius.
    mark_radius: f32,
}

impl TextFieldState {
    /// Sets the ranges drawn as rounded fills of corner `radius` under
    /// their text, each in its paint, replacing the previous ones. The
    /// field does not move them as the text changes; the owner sets them
    /// again.
    pub fn set_marks(&mut self, marks: &[(std::ops::Range<usize>, Paint)], radius: f32) {
        self.marks.clear();
        self.marks.extend_from_slice(marks);
        self.mark_radius = radius;
    }

    /// An empty field state.
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty field that rejects insertions beyond `max_bytes` UTF-8 bytes,
    /// including pasted and marked text.
    pub fn bounded(max_bytes: usize) -> Self {
        Self {
            max_bytes: Some(max_bytes),
            ..Self::default()
        }
    }

    pub(super) fn fits(&mut self, removed: usize, added: usize) -> bool {
        let fits = self
            .max_bytes
            .is_none_or(|max| self.buf.len().saturating_sub(removed).saturating_add(added) <= max);
        self.limit_hit |= !fits;
        fits
    }

    /// Like `fits`, for `text` as `edit::clean` leaves it: one byte for
    /// each `"\r\n"`. A refusal copies nothing, and reads no more than
    /// twice the bytes the field has room for.
    pub(super) fn fits_cleaned(&mut self, removed: usize, text: &str) -> bool {
        let kept = self.buf.len().saturating_sub(removed);
        let room = self.max_bytes.map_or(usize::MAX, |max| max - kept);
        let over = text.len().saturating_sub(room);
        let fits =
            over == 0 || (over <= text.len() / 2 && text.matches("\r\n").nth(over - 1).is_some());
        self.limit_hit |= !fits;
        fits
    }

    /// Whether the field has rejected input at its byte limit since this
    /// was last read. The owner can show an appropriate error in context.
    pub fn take_limit_hit(&mut self) -> bool {
        std::mem::take(&mut self.limit_hit)
    }

    /// The text, marked text of an input method included.
    pub fn text(&self) -> &str {
        &self.buf.text
    }

    /// Replaces the text, ends any drag and forgets the undo history.
    /// The caret goes to the end.
    pub fn set_text(&mut self, text: &str) {
        if !self.fits(self.buf.len(), text.len()) {
            return;
        }
        // when loading a large draft already requires an allocation,
        // leave space for typing so the first edit needn't grow it again.
        if text.len() >= 64 * 1024 && text.len() > self.buf.text.capacity() {
            let room = self.max_bytes.unwrap_or(usize::MAX) - text.len();
            let extra = text.len() - self.buf.len() + room.min(4096);
            self.buf.text.reserve(extra);
        }
        self.drag = None;
        self.edge_at = None;
        self.published = None;
        self.buf.replacements.clear();
        self.buf.splice(0..self.buf.len(), text);
        self.buf.comp = None;
        self.composition = None;
        self.buf.anchor = self.buf.len();
        self.buf.head = self.buf.len();
        self.history.clear();
        self.affinity = Affinity::Downstream;
        self.bump(self.clock);
    }

    /// The selection as (anchor, head) byte offsets; the head is the end
    /// that moves, so it may come first.
    pub fn selection(&self) -> (usize, usize) {
        (self.buf.anchor, self.buf.head)
    }

    /// Selects from `anchor` to `head`. An offset inside a grapheme
    /// cluster moves to the start of the cluster, and one past the end to
    /// the end.
    pub fn select(&mut self, anchor: usize, head: usize) {
        self.layout.forget_anchor();
        self.buf.anchor = anchor;
        self.buf.head = head;
        self.buf.snap_selection();
        self.affinity = Affinity::Downstream;
        self.preferred_x = None;
        self.history.broken = true;
        self.reveal = true;
        self.epoch = self.clock;
    }

    /// The selected text.
    pub fn selected_text(&self) -> &str {
        self.buf.slice(self.buf.range())
    }

    /// Replaces the selection with `text`, as typing does.
    pub fn insert(&mut self, text: &str) {
        let range = self.buf.range();
        if !self.fits_cleaned(range.len(), text) {
            return;
        }
        let text = edit::clean(text, false);
        self.replace(range, &text, edit::Kind::Typing, self.clock);
    }

    /// Whether the text is empty.
    pub fn is_empty(&self) -> bool {
        self.buf.text.is_empty()
    }

    /// Empties the field and forgets the undo history, so that undo and
    /// redo bring nothing back. The owner of a secret calls it when the
    /// field is dismissed and after the secret was used. It drops the
    /// text and the history; it does not overwrite their memory, and
    /// nothing here claims that it does.
    pub fn clear(&mut self) {
        self.set_text("");
    }

    /// Turns the secret mode on or off. A secret field is for a secret
    /// such as an API key, and what it does for the secret is policy that
    /// [`TextFieldState::set_revealed`] does not change:
    ///
    /// - it paints one bullet per grapheme cluster, shapes only bullets
    ///   (so the glyphs, the layout dump and the labels never hold the
    ///   text), and keeps the map from each bullet to its cluster, so the
    ///   caret, the selection, pointer hits and every motion and deletion
    ///   work on the real text and land on cluster boundaries of it;
    /// - Copy and Cut do nothing: the clipboard is not written, and Cut
    ///   does not delete either. Paste, typing and the other edits work;
    ///   the toolkit does not keep a pasted text either;
    /// - the input method is told one bullet per cluster as the
    ///   surrounding text, never the text, and the offsets it sends back
    ///   are read as bullets (see `ime`);
    /// - word motions, Option-Backspace and a double click go to the
    ///   edges of the line, so that they do not show where the spaces and
    ///   punctuation of the text are;
    /// - the node's role is [`Role::SecureTextField`], which a screen
    ///   reader hears only once the host has an accessibility bridge (the
    ///   macOS host exposes one group with no children today);
    /// - the host is asked for secure event input while the field has the
    ///   keyboard.
    ///
    /// Switching the mode accepts any marked text as typed and shapes
    /// the field again. The text and the undo history are kept.
    /// [`TextFieldState::text`], `selected_text` and
    /// the undo steps stay reachable by the owner, which must not log
    /// them. A slicing bug in this field must never panic with the text
    /// in the message (Rust's char-boundary panic prints up to 256 bytes
    /// of the string and the panic hook writes it to the log): index
    /// arithmetic goes through the snapping helpers of `buffer` only.
    pub fn set_secret(&mut self, secret: bool) {
        if self.secret != secret {
            // native offsets change between UTF-16 units and bullets.
            // close the mark before invalidating its publication.
            self.end_composition(self.clock);
            self.secret = secret;
            // a field that is no secret has nothing to reveal
            self.revealed &= secret;
            self.published = None;
            self.buf.replacements.clear();
            self.reveal = true;
        }
    }

    /// Whether the field holds a secret.
    pub fn is_secret(&self) -> bool {
        self.secret
    }

    /// Draws the real glyphs of a secret instead of its bullets, and
    /// nothing else: Copy and Cut stay off, the input method still hears
    /// bullets, the role and the labels stay those of a secret. It has no
    /// effect on a field that is no secret.
    pub fn set_revealed(&mut self, revealed: bool) {
        let revealed = revealed && self.secret;
        if self.revealed != revealed {
            self.revealed = revealed;
            self.reveal = true;
        }
    }

    /// Whether the real glyphs of the secret are drawn.
    pub fn is_revealed(&self) -> bool {
        self.revealed
    }

    fn mask(&self) -> Mask {
        match (self.secret, self.revealed) {
            (false, _) => Mask::Plain,
            (true, false) => Mask::Bullets,
            (true, true) => Mask::Revealed,
        }
    }

    /// A number that rises on every change of the content, the marked
    /// text of an input method included.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Whether the text is what a redo made: the last change was a step
    /// of the field's own history done again, not an edit that looks
    /// like one. An owner that keeps facts beside the text, like inline
    /// references, restores them only then.
    pub fn redone(&self) -> bool {
        self.redone_at == Some(self.revision)
    }

    /// Whether the text is what an undo made, as [`Self::redone`] is for a
    /// redo: an owner can tell a step taken back from an edit like it.
    pub fn undone(&self) -> bool {
        self.undone_at == Some(self.revision)
    }

    /// The marked text of an input method, as byte offsets in `text`.
    pub fn composition(&self) -> Option<(usize, usize)> {
        self.buf.comp.as_ref().map(|c| (c.start, c.end))
    }

    /// Distance scrolled in pixels, down for a multiline field or left for
    /// a single line. during a resize or a large draft restore, offscreen
    /// heights can be provisional. this offset can change as the paragraphs
    /// above the visible lines settle, even when those lines stay in place.
    pub fn scroll_offset(&self) -> f32 {
        self.scroll
    }

    /// How many steps the undo history holds.
    pub fn undo_steps(&self) -> usize {
        self.history.steps()
    }

    /// Takes the last step back, as Cmd-Z does in the field.
    pub fn undo_step(&mut self) {
        self.undo(self.clock);
    }

    /// Does the step taken back last again, as Shift-Cmd-Z does.
    pub fn redo_step(&mut self) {
        self.redo(self.clock);
    }
}

/// What the handlers of one frame need.
struct Cx<'a> {
    shaper: &'a dyn Shaper,
    pool: Option<&'a Arc<Pool>>,
    style: &'a TextFieldStyle,
    /// The width to wrap to; `None` when not known or not wrapping.
    width: Option<f32>,
    now: Time,
    /// The height of the viewport, for paging.
    page: f32,
    /// The clipboard's text.
    clipboard: Option<&'a str>,
}

impl Cx<'_> {
    fn source<'a>(&'a self, buf: &'a Buffer) -> Source<'a> {
        Source {
            buf,
            shaper: self.shaper,
        }
    }
}

/// What the handlers of one frame report.
#[derive(Default)]
struct Out {
    submitted: bool,
    escaped: bool,
    /// Text a copy or a cut took.
    copy: Option<String>,
}

const DEFAULT_KEY_RULES: keys::Rules = keys::Rules {
    submit: Submit::Never,
    single_line: false,
    wants_tabs: false,
};

/// The Latin letter a shortcut key stands for on any keyboard layout.
pub(crate) fn shortcut_letter(key: &KeyEvent) -> Option<char> {
    keys::letter(key)
}

/// Whether a key press resolves to the standard text-field Copy command.
pub(crate) fn is_copy(key: &KeyEvent) -> bool {
    key.state == KeyState::Down && keys::resolve(key, DEFAULT_KEY_RULES) == Some(keys::Cmd::Copy)
}

/// Whether `key` is the paste shortcut, which the driver answers by
/// reading the clipboard before the frame is built.
pub(crate) fn is_paste(key: &KeyEvent) -> bool {
    key.state == KeyState::Down && keys::resolve(key, DEFAULT_KEY_RULES) == Some(keys::Cmd::Paste)
}

/// Only style-independent editor commands can replay across an overlay opening.
/// Enter may submit, Tab may change focus, and Escape may dismiss a surface.
pub(crate) fn is_replayable_edit(key: &KeyEvent) -> bool {
    use keys::Cmd;

    key.state == KeyState::Down
        && matches!(
            keys::resolve(key, DEFAULT_KEY_RULES),
            Some(
                Cmd::Move { .. }
                    | Cmd::DeleteBack(_)
                    | Cmd::DeleteForward(_)
                    | Cmd::Kill
                    | Cmd::SelectAll
                    | Cmd::Copy
                    | Cmd::Cut
                    | Cmd::Paste
                    | Cmd::Undo
                    | Cmd::Redo
            )
        )
}

/// Whether an event of a field that then lost focus still runs in it. None
/// has no bearing on the text. After the first `false`, a later command
/// could act on text the field does not have, so none of them run.
fn runs_before_blur(event: &UiEvent) -> Option<bool> {
    use ev_host::Key;

    match &event.event {
        Event::Key(k) if k.state == KeyState::Down && !event.consumed() => match k.key {
            Key::Shift | Key::Control | Key::Alt | Key::Meta | Key::CapsLock => None,
            _ => Some(is_replayable_edit(k)),
        },
        // unbound text at a blurred target goes to the application
        Event::Text(..) => Some(false),
        _ => None,
    }
}

/// Identifies a deferred copy in the window that requested it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClipboardRequest(u64);

/// Commands of the application inside a field, in the order of the events.
pub trait TextFieldHook {
    /// A key press or [`TextEvent::Commit`] at `at` in [`Ui::events`], before the
    /// field sees it. True takes it from the field. Replacing the state,
    /// resetting its text or changing its mask invalidates pending edits
    /// tied to the old input description, even when returning false.
    /// Taking a mark's commit leaves the marked text as typed.
    ///
    /// The field handles [`TextEvent::CommitReplacing`] directly, including
    /// a native commit that names the published mark's range. Composition
    /// updates and cancellations also bypass this hook.
    fn event(&mut self, at: usize, event: &Event, state: &mut TextFieldState) -> bool;

    /// Supplies text for Copy when this field is empty, unmarked and
    /// not secret. Runs at the Copy event's arrival order, not at frame start/end.
    /// An earlier accepted image paste also makes the field ineligible.
    /// A field that supports both this hook and images must call
    /// [`Ui::accept_pasted_image`] before declaring its text field.
    /// Normal field copy, cut and paste are unchanged. If the source is
    /// another widget, supply its candidate for this exact input order.
    fn copy_when_empty(&mut self, _order: usize) -> Option<String> {
        None
    }

    /// Whether the field takes the next Tab press, asked after the frame's
    /// events. `style` is the claim the style made before them.
    fn wants_tabs(&mut self, state: &TextFieldState, style: bool) -> bool {
        let _ = state;
        style
    }
}

struct NoHook;

impl TextFieldHook for NoHook {
    fn event(&mut self, _: usize, _: &Event, _: &mut TextFieldState) -> bool {
        false
    }
}

struct KeyHook<F> {
    at: usize,
    on_key: Option<F>,
}

impl<F: FnOnce(&mut TextFieldState) -> bool> TextFieldHook for KeyHook<F> {
    fn event(&mut self, at: usize, event: &Event, state: &mut TextFieldState) -> bool {
        at == self.at
            && matches!(event, Event::Key(_))
            && self.on_key.take().is_some_and(|on_key| on_key(state))
    }
}

impl Ui<'_> {
    /// The text of the system clipboard as of the newest paste shortcut
    /// (or copy) the driver saw, since the host cannot be reached while a
    /// frame is built.
    pub fn clipboard_get(&self) -> Option<&str> {
        let clipboard = &self.core.clipboard;
        clipboard
            .pending
            .as_deref()
            .or_else(|| clipboard.sample_at(usize::MAX))
    }

    /// The host text sampled for this input or the most recent earlier paste.
    /// Widgets replay in declaration order, so a frame's staged copies do
    /// not change this sample. A widget can replay its own preceding copies.
    pub fn clipboard_sample_at(&self, order: usize) -> Option<&str> {
        self.core.clipboard.sample_at(order)
    }

    /// Says that the widget `id` takes a pasted image: the driver reads the
    /// clipboard's image at a paste shortcut only while this widget holds
    /// the keyboard. Declare it every frame the widget is on screen.
    pub fn accept_pasted_image(&mut self, id: Id) {
        let accepting = &mut self.core.clipboard.accepting;
        if !accepting.contains(&id) {
            accepting.push(id);
        }
    }

    /// takes the first available image for the focused field. use
    /// [`Ui::drain_pasted_images_for`] to handle a burst in one build.
    pub fn take_pasted_image(&mut self) -> Option<ev_host::ClipboardImage> {
        let focus = self.core.inter.focus?;
        self.take_pasted_image_for(focus)
    }

    /// takes one image from [`Ui::drain_pasted_images_for`] in input order.
    pub fn take_pasted_image_for(&mut self, field: Id) -> Option<ev_host::ClipboardImage> {
        self.drain_pasted_images_for(field).next()
    }

    /// yields each encoded image for `field` once, in paste order. draining
    /// is empty until this build declares the widget and registers its scoped
    /// id with [`Ui::accept_pasted_image`]. the field must still have focus,
    /// except for its own edits replayed by
    /// [`Ui::without_input_replaying_edits`] when an overlay opens.
    ///
    /// a custom widget drains before consuming its paste keys. for a text
    /// field, drain after [`Ui::text_field`] replays its edits. a shortcut
    /// consumed by the app or a field hook yields no image. the field's
    /// own image paste remains available even though it consumed the key.
    ///
    /// text takes precedence for each shortcut. a window holds up to 16
    /// images and 128 MiB of encoded bytes. an image that would exceed
    /// either limit is skipped. stopping early leaves later images available
    /// until their event is evicted or the frame ends. send the handles to
    /// a worker to copy and decode the bytes.
    pub fn drain_pasted_images_for(
        &mut self,
        field: Id,
    ) -> impl Iterator<Item = ev_host::ClipboardImage> + '_ {
        let clipboard = &mut self.core.clipboard;
        let replay = self.core.input_suppressed;
        let eligible = !clipboard.images.is_empty()
            && (replay || self.core.inter.focus == Some(field))
            && clipboard.accepting.contains(&field)
            && self.core.table.find(field).is_some();
        let events = &self.core.events;
        clipboard
            .images
            .extract_if(.., move |paste| {
                eligible
                    && paste.owner == field
                    && events
                        .binary_search_by_key(&paste.order, |event| event.order)
                        .is_ok_and(|i| {
                            let event = &events[i];
                            event.target == Some(field)
                                && (!replay || event.forwarded)
                                && (!event.consumed() || paste.handled_by_field)
                        })
            })
            .map(|paste| paste.image)
    }

    /// Puts `text` on the system clipboard. The driver hands it to the
    /// host at the end of the frame.
    pub fn clipboard_set(&mut self, text: &str) {
        self.advance_clipboard_request();
        self.core.clipboard.pending = Some(text.to_owned());
    }

    /// Puts text on the clipboard if `order` is the newest accepted input.
    /// Returns whether this copy won the frame's ordering.
    pub fn clipboard_set_at(&mut self, text: &str, order: usize) -> bool {
        if self.clipboard_request_at(order).is_none() {
            return false;
        }
        self.core.clipboard.pending = Some(text.to_owned());
        true
    }

    /// Starts a copy whose text will arrive later, using [`crate::UiEvent::order`]
    /// or [`Ui::last_click_order`]. A newer input may already have been handled.
    pub fn clipboard_request_at(&mut self, order: usize) -> Option<ClipboardRequest> {
        if self
            .core
            .clipboard
            .order
            .is_some_and(|latest| order < latest)
        {
            return None;
        }
        self.core.clipboard.order = Some(order);
        self.core.clipboard.pending = None;
        Some(self.advance_clipboard_request())
    }

    fn advance_clipboard_request(&mut self) -> ClipboardRequest {
        self.core.clipboard.generation += 1;
        ClipboardRequest(self.core.clipboard.generation)
    }

    /// Whether a newer copy has superseded this request.
    pub fn clipboard_request_current(&self, request: ClipboardRequest) -> bool {
        request.0 == self.core.clipboard.generation
    }

    /// An editable text field, a single line or several. See the module
    /// documentation for what it handles. `placeholder` is shown while
    /// the field is empty, and is the node's label.
    pub fn text_field(
        &mut self,
        id: Id,
        state: &mut TextFieldState,
        placeholder: &str,
        style: &TextFieldStyle,
    ) -> TextFieldResponse {
        self.text_field_inner(id, state, placeholder, style, &mut NoHook)
    }

    /// A field with a command at one key press in [`Ui::events`]. Earlier
    /// edits are visible to `on_key`. If it handles the press, later edits
    /// continue on the field it leaves behind.
    pub fn text_field_with_key(
        &mut self,
        id: Id,
        state: &mut TextFieldState,
        placeholder: &str,
        style: &TextFieldStyle,
        at: usize,
        on_key: impl FnOnce(&mut TextFieldState) -> bool,
    ) -> TextFieldResponse {
        let mut hook = KeyHook {
            at,
            on_key: Some(on_key),
        };
        self.text_field_inner(id, state, placeholder, style, &mut hook)
    }

    /// A field whose key presses and [`TextEvent::Commit`] callbacks pass
    /// through [`TextFieldHook::event`] first, in order, each against the
    /// text the earlier events left behind.
    pub fn text_field_with_hook(
        &mut self,
        id: Id,
        state: &mut TextFieldState,
        placeholder: &str,
        style: &TextFieldStyle,
        hook: &mut impl TextFieldHook,
    ) -> TextFieldResponse {
        self.text_field_inner(id, state, placeholder, style, hook)
    }

    // the steps of one frame of a field, in order
    #[allow(clippy::too_many_lines)]
    fn text_field_inner(
        &mut self,
        id: Id,
        state: &mut TextFieldState,
        placeholder: &str,
        style: &TextFieldStyle,
        hook: &mut impl TextFieldHook,
    ) -> TextFieldResponse {
        let full = self.core.scoped(id);
        let viewport = Id::within(full, VIEWPORT);
        let pool = self.draft_pool.map(|(pool, _)| pool);
        let now = self.core.input.time;
        state.clock = now;
        let previous_view = self.core.prev.find(viewport);
        let rect = previous_view.map(|i| self.core.prev.rect(i));
        let single = style.single_line;
        let focused = self.core.inter.focus == Some(full);
        // use the same positive height for sizing, wrapping and paging.
        // zero-height paragraphs could never fill a viewport on resize.
        let mut fallback;
        let valid_height = style.text.line_height.is_finite() && style.text.line_height > 0.0;
        let style = if valid_height && style.text.size.is_finite() {
            style
        } else {
            fallback = *style;
            // a NaN in the layout key would restart every deferred pass.
            if !fallback.text.size.is_finite() {
                fallback.text.size = 0.0;
            }
            if !valid_height {
                let natural = fallback.text.size * 1.2;
                fallback.text.line_height = if natural.is_finite() && natural > 0.0 {
                    natural
                } else {
                    1.0
                };
            }
            &fallback
        };
        let lh = style.text.line_height;
        let previous = rect.map(|r| r.w.max(0.0));

        // focus in and out
        if focused && !state.focused {
            state.epoch = now;
        }
        let lost_focus = !focused && state.focused;
        // On the overlay's opening frame, replay admitted edits before
        // finalizing the old mark on focus loss.
        let replay_before_blur = lost_focus
            && self.core.input_suppressed
            && self
                .core
                .events
                .iter()
                .any(|event| event.forwarded && event.target == Some(full));
        if lost_focus {
            if !replay_before_blur {
                state.end_composition(now);
            }
            state.drag = None;
        }
        state.focused = focused;

        // the frame's events
        let revision = state.revision;
        // compare logical heights. rounding the previous page to pixels
        // can make an unchanged line limit look like a shorter viewport.
        let page = previous_view.map_or(lh, |i| self.core.prev.xsize[i][1]);
        let mut out = Out::default();
        let mut earlier_copy: Option<String> = None;
        let mut pasted_image = false;
        let mut events = std::mem::take(&mut self.core.events);
        let snapshot = self
            .core
            .text_snapshot
            .filter(|(owner, _)| *owner == full)
            .map(|(_, snapshot)| snapshot);
        let generation = snapshot.map(|s| s.generation);
        let owns_snapshot = state.bind_replacements(&events, full, focused, generation);
        // a programmatic edit or mask change may have finished a mark
        // the host still holds, even when this frame received no input.
        let mut ended_composition = !owns_snapshot && snapshot.is_some_and(|s| s.mark.is_some());
        // a newly focused field can start at its selection before its
        // first publication. named ranges still need a bound snapshot.
        let mut accepts_ime = owns_snapshot || generation.is_none();
        // a state swapped out while focused never saw its blur. keep
        // its text as typed, but never publish its mark over a different
        // native composition, even on a frame without input.
        if state.composition.is_some() && (!owns_snapshot || self.core.ime.retire_evicted) {
            state.end_composition(now);
            ended_composition = true;
        }
        let input_width = if single {
            None
        } else {
            state.layout.input_width(previous)
        };
        let rules = keys::Rules {
            submit: style.submit,
            single_line: single,
            wants_tabs: style.wants_tabs,
        };
        // commands that arrived before focus left in the same batch belong
        // to the text they were aimed at. marks and secrets end at the blur.
        let mut before_blur = lost_focus
            && owns_snapshot
            && !self.core.input_suppressed
            && !state.secret
            && snapshot.is_some_and(|s| s.mark.is_none());
        for (at, e) in events.iter_mut().filter(|e| e.is_public()).enumerate() {
            if e.claimed_mark.is_some() {
                state.end_composition(now);
                before_blur = false;
            }
            let mine = e.target == Some(full);
            let command = mine && before_blur && {
                let runs = runs_before_blur(e);
                before_blur = runs != Some(false);
                runs == Some(true)
            };
            let keyboard = mine && (focused || e.forwarded || command);
            if let Some(binding) = e.ime {
                if !mine {
                    continue;
                }
                if e.consumed() {
                    // the application may have taken a named opener over
                    // an older mark. its continuation cannot use that mark.
                    state.end_composition(now);
                    ended_composition |= keyboard;
                    continue;
                }
                // a rewritten state or rejected opener cannot supply a
                // mark. a subsequent selection starts a new transaction.
                let missing = binding == ImeBinding::Continuation && state.buf.comp.is_none();
                if !keyboard || !accepts_ime || missing {
                    ended_composition |= keyboard;
                    e.consume();
                    continue;
                }
            }
            if keyboard
                && !e.consumed()
                && !self.core.input_suppressed
                && (matches!(&e.event, Event::Key(k) if k.state == KeyState::Down)
                    || matches!(&e.event, Event::Text(TextEvent::Commit(_), _)))
            {
                let had_mark = state.composition.is_some();
                let before_hook = state.published.as_ref().map(|p| p.generation);
                let handled = hook.event(at, &e.event, state);
                // a hook can replace the state even when it passes this
                // event through. an ordinary splice keeps the generation
                // and has already adjusted any pending named ranges.
                if state.published.as_ref().map(|p| p.generation) != before_hook {
                    accepts_ime = false;
                    // the commands behind this one were for the old text
                    before_blur = false;
                    if state.composition.is_some() {
                        state.end_composition(now);
                        ended_composition = true;
                    }
                }
                let lost_mark = had_mark && state.composition.is_none();
                ended_composition |= lost_mark;
                if handled && e.ime == Some(ImeBinding::Continuation) {
                    state.end_composition(now);
                    ended_composition = true;
                }
                if handled || (lost_mark && e.ime == Some(ImeBinding::Continuation)) {
                    e.consume();
                    if let Event::Key(k) = &e.event {
                        unpress(&mut self.core.input.keys, k);
                    }
                    continue;
                }
            }
            let cx = Cx {
                shaper: self.shaper,
                pool,
                style,
                width: input_width,
                now,
                page,
                clipboard: earlier_copy
                    .as_deref()
                    .or_else(|| self.clipboard_sample_at(e.order)),
            };
            match &e.event {
                Event::Key(k) if k.state == KeyState::Down && keyboard => {
                    // Escape in a modal is the toolkit's too: both see it
                    let fresh = !e.consumed();
                    if (fresh || k.key == ev_host::Key::Escape)
                        && let Some(cmd) = keys::resolve(k, rules)
                    {
                        let had_mark = state.composition.is_some();
                        state.run(cmd, &cx, &mut out);
                        ended_composition |= had_mark && state.composition.is_none();
                        // replay may supply text from a local copy or cut
                        // even when the host had an image on arrival.
                        if cmd == keys::Cmd::Paste && cx.clipboard.is_none() {
                            let accepted = self.core.clipboard.field_pasted_image(e.order, full);
                            // A forwarded Paste may replay after focus loss,
                            // but a normal image drain requires focus. A secret
                            // field discards the receipt below.
                            pasted_image |= accepted && focused && !state.secret;
                        }
                        // the toolkit keeps no copy of a pasted secret
                        if state.secret && cmd == keys::Cmd::Paste {
                            self.core.clipboard.forget_paste(e.order);
                            earlier_copy = None;
                        }
                        if cmd == keys::Cmd::Copy
                            && !pasted_image
                            && !self.core.input_suppressed
                            && out.copy.is_none()
                            && !state.secret
                            && state.is_empty()
                            && state.composition.is_none()
                        {
                            out.copy = hook.copy_when_empty(e.order);
                        }
                        // a local copy supplies this field's next paste
                        if let Some(text) = out.copy.take() {
                            self.clipboard_set_at(&text, e.order);
                            earlier_copy = Some(text);
                        }
                    } else if fresh
                        && !k.modifiers.ctrl()
                        && !k.modifiers.meta()
                        && let Some(text) = &k.text
                    {
                        // A field can gain focus before it has published
                        // its input method geometry.
                        ended_composition |= state.commit(text, &cx);
                    } else {
                        continue;
                    }
                    e.consume();
                    if fresh {
                        unpress(&mut self.core.input.keys, k);
                    }
                }
                Event::Text(t, _) if keyboard && !e.consumed() => {
                    ended_composition |= state.text_event(t, e.order, &cx);
                    // a later overlay can only take unresolved callbacks.
                    e.ime = None;
                    e.consume();
                }
                Event::Pointer(p) => {
                    if state.press_epoch != e.pointer_epoch || e.pointer_press != Some(full) {
                        state.drag = None;
                        state.edge_at = None;
                    }
                    state.press_epoch = e.pointer_epoch;
                    state.pointer(p, mine, rect, &cx);
                }
                Event::Scroll(s) if e.target == Some(viewport) && !e.consumed() => {
                    let line = self.core.theme.scroll_line;
                    if state.wheel(s, line, rect, &cx) {
                        e.consume();
                    }
                }
                _ => {}
            }
        }
        self.core.events = events;
        if self.core.claimed_mark.is_some() {
            state.end_composition(now);
        }
        // the request for a forwarded mark may arrive in after_build.
        // the transaction identifies its field before focus is resolved.
        let owns_mark = self.core.ime.active == Some(full);
        if (focused || owns_mark) && !state.mark_fits_window() {
            // keep the user's text as one undo step. the host cannot
            // continue a mark it cannot describe in the next window.
            state.end_composition(now);
            ended_composition = true;
        }
        if !focused && (replay_before_blur || !owns_mark) && state.composition.is_some() {
            // a forwarded composition can be followed by a focus change
            // before the new field has ever held focus.
            state.end_composition(now);
            ended_composition = true;
        }
        // earlier pointer history runs before cancellation. an absent field or
        // a queue with no later pointer still catches up before edge scrolling.
        if state.press_epoch != self.core.press_epoch || self.core.inter.pressed != Some(full) {
            state.drag = None;
            state.edge_at = None;
        }
        state.press_epoch = self.core.press_epoch;

        let mut cx = Cx {
            shaper: self.shaper,
            pool,
            style,
            width: input_width,
            now,
            page,
            clipboard: None,
        };

        // a drag past the edge scrolls
        let pointer = self.core.input.pointer;
        let edge = if self.core.presentation_visible && !self.core.input_suppressed {
            state.edge_scroll(pointer, rect, &cx)
        } else {
            0.0
        };

        // queued input belonged to the previous frame. resolve the new
        // width only for the lines and geometry we are about to publish.
        let outer = style.outer(focused);
        let width = self.core.column_width(&outer).or(previous);
        let wrap_to = width.filter(|_| !single);
        let (min_lines, max_lines) = if single {
            (1, 1)
        } else {
            let min = style.min_lines.max(1);
            (min, style.max_lines.max(min))
        };
        let min_h = lines_of(min_lines) * lh;
        let max_h = lines_of(max_lines) * lh;
        cx.width = wrap_to;
        state.ensure_view(&cx, max_h, state.reveal);
        // a frame already requested before the window hid can still run.
        if state.layout.pending() && self.core.presentation_visible && self.core.window_visible {
            let source = cx.source(&state.buf);
            let worker = self.draft_pool.map(|(pool, wake)| (&**pool, wake));
            let (work, more) = state
                .layout
                .progress(source, &mut state.scroll, max_h, worker);
            state.work += work;
            if more {
                self.request_frame();
            }
        } else {
            state.layout.cancel_batch();
        }
        if state.layout.pending() {
            let field = self.core.table.len();
            self.core.table.cached.pending_fields.push(field);
        }

        // size
        let content = state.layout.height().max(lh);
        let height = content.clamp(min_h, max_h);
        let extent = if single {
            state.layout.para(0).shaped.width() + CARET_ROOM
        } else {
            content
        };
        let room = if single { width } else { Some(height) };
        // a field that just appeared in a row has no width before the
        // layout. the scroll and the caret to show wait for the next frame.
        if let Some(room) = room {
            if single {
                // a narrower field keeps a caret in view that it showed
                state.reveal |= room < state.room && state.shows_caret();
                state.room = room;
            }
            if state.reveal {
                state.reveal(room, single);
            }
            let limit = (extent - room).max(0.0);
            state.scroll = state.scroll.clamp(0.0, limit);
            // keep requesting frames until no text remains on that side
            if (edge < 0.0 && state.scroll > 0.0) || (edge > 0.0 && state.scroll < limit) {
                self.request_frame();
            }
        }

        // a wrapped paragraph sums its line heights. that sum can differ
        // from the product used for the viewport, so keep the row count.
        let rows = self.declare(id, state, placeholder, style, height, outer);
        state.page_lines = rows.clamp(min_lines as usize, max_lines as usize);

        // what the painter and the input method need
        let changed = state.revision != revision;
        let wants_tabs = hook.wants_tabs(state, style.wants_tabs);
        let active = focused && !self.core.input_suppressed;
        let mut caret = None;
        if ended_composition && state.composition.is_none() {
            self.core.text_input_end = Some(full);
        }
        if focused || state.composition.is_some() {
            // placement can move the field even when the local caret
            // stays put. project through the same slot as the painter.
            let claim = crate::logical_flow::TextClaim {
                owner: full,
                viewport,
                caret: state.caret_rect(),
                secret: state.secret,
                collapsed: state.buf.anchor == state.buf.head,
                epoch: state.epoch,
                wants_tabs,
                presentation_visible: self.core.presentation_visible,
            };
            if active && let Some((current, next)) = claim.blink(now) {
                caret = Some(current);
                self.request_frame_at(next);
            }
            // response suppression does not hand the actual input-method owner away.
            if focused {
                self.core.table.text_claim = Some(claim);
                self.core.secret_focus |= state.secret;
                if wants_tabs {
                    self.core.inter.tabs_in = Some(full);
                }
            }
            match state.publish(claim.caret, generation.filter(|_| focused)) {
                ime::Publish::Keep => self.core.text_input_keep = Some(full),
                ime::Publish::New(input, snapshot) if !focused => {
                    self.core.pending_input = Some(crate::core::PendingInput {
                        claim,
                        input,
                        snapshot,
                    });
                }
                ime::Publish::New(input, snapshot) => {
                    self.core.text_input = Some((full, input, Some(snapshot)));
                }
            }
        } else {
            state.published = None;
        }
        if self.core.presentation_visible {
            self.overlay(state, style, viewport, width, caret, height);
        }
        self.core.texts.shaped += state.work.shaped;
        self.core.texts.wrapped += state.work.wrapped;
        state.work = view::Work::default();

        let at = self.core.table.find(full).unwrap_or(0);
        let response = self.core.response(at);
        TextFieldResponse {
            response,
            changed,
            submitted: out.submitted,
            focused: active,
            escaped: out.escaped,
        }
    }

    /// Declares the field's nodes and counts the rows of its visible paragraphs.
    // one declaration, top to bottom
    #[allow(clippy::too_many_arguments)]
    fn declare(
        &mut self,
        id: Id,
        state: &TextFieldState,
        placeholder: &str,
        style: &TextFieldStyle,
        height: f32,
        mut outer: Style,
    ) -> usize {
        let single = style.single_line;
        outer.height = Sizing::Fixed(height + outer.padding.top + outer.padding.bottom);
        let editor = self.core.open(&Spec {
            id,
            // a screen reader is told it is secure text, and no value
            role: if state.secret {
                Role::SecureTextField
            } else {
                Role::TextField
            },
            flags: if style.focus_border.is_some() {
                flag::HIT | flag::FOCUS | flag::NO_RING
            } else {
                flag::HIT | flag::FOCUS
            },
            style: &outer,
            label: placeholder,
            anchor: None,
            modal: false,
            clip_to: None,
        });
        self.core.table.decl[editor].clipboard_keys = crate::node::ClipboardKeys::Field;
        let inner = Style {
            width: Sizing::GROW,
            height: Sizing::Fixed(height),
            direction: if single {
                Direction::Row
            } else {
                Direction::Column
            },
            padding: Edges {
                right: if single { CARET_ROOM } else { 0.0 },
                ..Edges::default()
            },
            clip: true,
            ..Style::default()
        };
        let at = self.core.open(&Spec {
            id: VIEWPORT,
            role: Role::None,
            flags: flag::SCROLL | flag::WHEEL,
            style: &inner,
            label: "",
            anchor: None,
            modal: false,
            clip_to: None,
        });
        if let Some(s) = self.core.table.scroll_of_mut(at) {
            s.logical = f64::from(state.scroll);
        }
        let mut rows = 0;
        let empty = state.buf.text.is_empty() && state.buf.comp.is_none();
        if empty {
            if !placeholder.is_empty() {
                self.label(PLACEHOLDER, placeholder, &style.placeholder, !single);
            }
        } else if single {
            rows = self.paragraph(0, &state.layout.para(0));
        } else {
            let from = state.scroll;
            let visible = state.layout.visible(from, height);
            let top = state.layout.para(visible.start).top;
            let last = state.layout.para(visible.end - 1);
            let after = last.top + last.height;
            self.spacer_of(TOP, top);
            for k in visible {
                rows += self.paragraph(k, &state.layout.para(k));
            }
            let t = &mut self.core.table;
            let unit = &mut t.units[t.decl[at].unit as usize];
            if rows > BLOCK_LINES && unit.kind == UnitKind::Clip {
                unit.kind = UnitKind::FieldIfClipped;
            }
            self.spacer_of(BOTTOM, state.layout.height() - after);
        }
        self.core.close();
        self.core.close();
        rows
    }

    /// A fixed vertical space, when it is more than nothing.
    fn spacer_of(&mut self, id: Id, height: f32) {
        if height < 0.5 {
            return;
        }
        let style = Style::default().size(Sizing::Fixed(0.0), Sizing::Fixed(height));
        self.core.open(&Spec {
            id,
            role: Role::None,
            flags: 0,
            style: &style,
            label: "",
            anchor: None,
            modal: false,
            clip_to: None,
        });
        self.core.close();
    }

    /// declare paragraph `k` with its existing layout and return its row count.
    fn paragraph(&mut self, k: usize, p: &view::Para) -> usize {
        let spec = Spec {
            id: PARA.with(k as u64),
            role: Role::None,
            flags: 0,
            style: &Style::default(),
            // bullets for a masked paragraph, nothing otherwise: never
            // the text, so the layout dump has no secret to write
            label: p.shown(),
            anchor: None,
            modal: false,
            clip_to: None,
        };
        let at = self.core.open(&spec);
        let c = &mut *self.core;
        let full = c.table.decl[at].id;
        let hint = c
            .prev
            .decl
            .get(at)
            .filter(|d| d.id == full && d.label != NONE)
            .map(|d| c.prev.labels[d.label as usize].slot);
        let sizes = c
            .texts
            .external(full, hint, &p.shaped, p.lines.shared(), p.generation);
        let t = &mut c.table;
        t.decl[at].label = u32::try_from(t.labels.len()).unwrap_or(NONE);
        t.hot[at].flags |= flag::TEXT;
        let lines = &p.lines.lines;
        if lines.len() > BLOCK_LINES || lines.iter().any(|line| line.glyphs.len() > BLOCK_GLYPHS) {
            t.units[t.decl[at].unit as usize].kind = UnitKind::Field;
        }
        t.labels.push(Label {
            node: u32::try_from(at).unwrap_or(NONE),
            slot: sizes.slot,
            rev: sizes.rev,
            w: sizes.natural,
            min: sizes.min_content,
            h: sizes.height,
        });
        self.core.close();
        lines.len()
    }

    /// records the selection and the caret for the painter.
    fn overlay(
        &mut self,
        state: &mut TextFieldState,
        style: &TextFieldStyle,
        viewport: Id,
        width: Option<f32>,
        caret: Option<Caret>,
        height: f32,
    ) {
        let (visible, whole) = if style.single_line {
            let text = state.layout.para(0).shaped.width();
            (0..1, text + CARET_ROOM)
        } else {
            (state.layout.visible(state.scroll, height), f32::INFINITY)
        };
        // a pill reaches a little past its glyphs on each side, less than
        // the space between words
        let bleed = (style.text.size * 0.15).min(3.0);
        // only the marks on the paragraphs in view cost geometry and an
        // overlay, however long the draft
        let first = state.layout.para(visible.start);
        let last = state.layout.para(visible.end - 1);
        let shown = first.start..last.start + last.len + 1;
        for at in 0..state.marks.len() {
            let (mark, paint) = state.marks[at].clone();
            let end = mark.end.min(state.buf.len());
            let start = mark.start.min(end);
            if start >= shown.end || end <= shown.start {
                continue;
            }
            let rects = &mut self.core.inter.overlay_rects;
            let from = u32::try_from(rects.len()).unwrap_or(u32::MAX);
            state
                .layout
                .selection(start..end, visible.clone(), 0.0, rects);
            let to = u32::try_from(rects.len()).unwrap_or(u32::MAX);
            if from == to {
                continue;
            }
            self.push_overlay(FieldOverlay {
                viewport,
                rects: from..to,
                caret: None,
                selection: paint,
                caret_paint: paint,
                width,
                whole,
                radius: state.mark_radius,
                bleed,
                marks: true,
            });
        }
        let range = state.buf.range();
        let rects = &mut self.core.inter.overlay_rects;
        let from = u32::try_from(rects.len()).unwrap_or(u32::MAX);
        if !range.is_empty() {
            state
                .layout
                .selection(range, visible, style.text.size * 0.3, rects);
        }
        let to = u32::try_from(rects.len()).unwrap_or(u32::MAX);
        self.push_overlay(FieldOverlay {
            viewport,
            rects: from..to,
            caret,
            selection: style.selection,
            caret_paint: style.caret,
            width,
            whole,
            radius: 0.0,
            bleed: 0.0,
            marks: false,
        });
    }

    /// Notes a field's overlay for the paint, and for the logical flow's
    /// copy of it when the field lives in one.
    fn push_overlay(&mut self, overlay: FieldOverlay) {
        self.core.inter.overlays.push(overlay);
        if self.core.in_flow() {
            let mut overlay = self
                .core
                .inter
                .overlays
                .last()
                .expect("field overlay")
                .clone();
            let rects = &self.core.inter.overlay_rects
                [overlay.rects.start as usize..overlay.rects.end as usize];
            let from =
                u32::try_from(self.core.table.flow_overlay_rects.len()).expect("overlay index");
            self.core.table.flow_overlay_rects.extend_from_slice(rects);
            overlay.rects = from..u32::try_from(self.core.table.flow_overlay_rects.len())
                .expect("overlay index");
            self.core.table.flow_overlays.push(overlay);
        }
    }
}

/// A line count as a length factor.
#[allow(clippy::cast_precision_loss)] // line counts are small
fn lines_of(n: u32) -> f32 {
    n as f32
}

/// Takes the key press out of the list of the frame's unconsumed keys.
fn unpress(keys: &mut Vec<KeyPress>, k: &KeyEvent) {
    if let Some(i) = keys
        .iter()
        .position(|p| p.key == k.key && p.modifiers == k.modifiers && p.repeat == k.repeat)
    {
        keys.remove(i);
    }
}

impl TextFieldState {
    // queued events target the current scroll position. revealing an
    // edit or key motion before a later click would move its target.
    fn ensure_layout(&mut self, cx: &Cx) {
        // a replacement has no painted row for queued hits. disjoint
        // edits can touch both ends too, but carry the visible byte.
        if let Some(edit) = self.buf.unchanged
            && edit.prefix == 0
            && edit.suffix == 0
            && self.buf.visible.is_none()
            && !cx.style.single_line
            && !self.secret
        {
            self.scroll = 0.0;
        }
        if let Some(text) = self.layout.input_style(cx, self.mask()) {
            let style = TextFieldStyle { text, ..*cx.style };
            self.ensure_view(
                &Cx {
                    style: &style,
                    ..*cx
                },
                cx.page,
                false,
            );
        } else {
            self.ensure_view(cx, cx.page, false);
        }
    }

    // input needs the existing page. a new declaration can grow until
    // it runs out of paragraphs or reaches the current line limit.
    fn ensure_view(&mut self, cx: &Cx, height: f32, reveal: bool) {
        // queued input can be the first request for geometry after a
        // switch to one line. its entire extent must be in paragraph zero.
        if cx.style.single_line {
            self.flatten();
        }
        // forget a wheel jump before a rebuild captures the displayed
        // position in the new coordinate system.
        if reveal {
            self.layout.forget_anchor();
        }
        let mask = self.mask();
        self.work += self.layout.ensure_current(
            cx,
            &mut self.buf,
            self.revision,
            mask,
            self.affinity,
            (&mut self.scroll, height),
        );
        if self.layout.pending() {
            self.work += self.layout.prepare(
                cx.source(&self.buf),
                self.affinity,
                &mut self.scroll,
                cx.page,
                height,
                reveal,
            );
        } else if reveal {
            // revealing a new caret can move beyond the restored page.
            self.layout.forget_anchor();
        }
    }

    /// The caret rectangle in text coordinates: the head, on its side of
    /// a soft wrap.
    fn caret_rect(&self) -> Rect {
        self.keep_in_line(self.layout.caret(self.buf.head, self.affinity))
    }

    /// spaces at the end of a wrapped line hang past its edge, where the
    /// viewport cuts the caret off. it waits at the edge instead.
    fn keep_in_line(&self, mut caret: Rect) -> Rect {
        if let Some(width) = self.layout.input_width(None) {
            caret.x = caret.x.min((width - CARET_ROOM).max(0.0));
        }
        caret
    }

    /// The unselected caret in a multiline field, relative to the text
    /// viewport and with the field's scrolling applied. Hidden during IME
    /// composition, when a visual suggestion could cover the marked text.
    /// returns `None` until the current text and caret have been laid out.
    #[must_use]
    pub fn multiline_caret(&self) -> Option<Rect> {
        if self.composition.is_some() || self.buf.anchor != self.buf.head {
            return None;
        }
        let mut caret =
            self.layout
                .current_caret(self.revision, self.mask(), self.buf.head, self.affinity)?;
        caret.y -= self.scroll;
        Some(self.keep_in_line(caret))
    }

    /// Scrolls the least that shows the caret, in a viewport of `room`
    /// pixels.
    fn reveal(&mut self, room: f32, single: bool) {
        self.reveal = false;
        let (lo, size) = if single {
            let x = self.caret_rect().x;
            (x, CARET_ROOM)
        } else {
            self.layout.line_metrics(self.buf.head, self.affinity)
        };
        // use the same subtraction order as the prepared viewport.
        // adding to a large absolute y first can expose another row.
        self.scroll = self.scroll.clamp(lo - (room - size).max(0.0), lo);
    }

    /// Whether the caret of a single line is in view at its last width.
    fn shows_caret(&self) -> bool {
        let x = self.caret_rect().x;
        x >= self.scroll && x + CARET_ROOM <= self.scroll + self.room + 0.01
    }

    /// How far a one-line field `room` pixels wide can scroll. A field
    /// that widened since it was built was drawn scrolled no further than
    /// this, whatever `scroll` still says.
    fn line_overflow(&self, room: f32) -> f32 {
        (self.layout.para(0).shaped.width() + CARET_ROOM - room).max(0.0)
    }

    /// A point of the window in text coordinates, kept inside the viewport
    /// across the scrolling axis: a drag past the edge selects what is at
    /// the edge, and scrolling brings in the rest.
    fn text_point(&mut self, at: (f32, f32), viewport: Rect, cx: &Cx) -> Point {
        self.ensure_layout(cx);
        if cx.style.single_line {
            self.scroll = self.scroll.min(self.line_overflow(viewport.w));
            let x = at.0.clamp(viewport.x, viewport.x + viewport.w);
            Point::new(x - viewport.x + self.scroll, at.1 - viewport.y)
        } else {
            let y = at.1.clamp(viewport.y, viewport.y + viewport.h - 0.5);
            let y = y - viewport.y + self.scroll;
            let bottom = self.scroll + cx.page;
            if self.layout.pending() && y >= bottom {
                self.work += self.layout.prepare_hit(cx.source(&self.buf), bottom, y);
            }
            Point::new(at.0 - viewport.x, y)
        }
    }

    /// A pointer event: a press places the caret or selects, and moves
    /// and the release of a press that started here extend it.
    fn pointer(&mut self, p: &ev_host::Pointer, mine: bool, viewport: Option<Rect>, cx: &Cx) {
        let Some(viewport) = viewport else {
            return;
        };
        let left = matches!(p.button, Some(Button::Left) | None);
        match p.kind {
            PointerKind::Down if mine && left => {
                let at = self.text_point(p.position, viewport, cx);
                let (index, side) = self.layout.index_at(at);
                let clicks = (p.clicks.max(1) - 1) % 3 + 1;
                let (anchor, head, snap, origin) = match clicks {
                    1 if p.modifiers.shift() => {
                        let anchor = self.buf.anchor;
                        (anchor, index, Snap::Char, anchor..anchor)
                    }
                    1 => (index, index, Snap::Char, index..index),
                    2 => {
                        let w = self.word_at(self.cluster_at(at, index, side));
                        (w.start, w.end, Snap::Word, w)
                    }
                    _ => {
                        let l = self.buf.paragraph_at(index);
                        (l.start, l.end, Snap::Line, l)
                    }
                };
                let side = if clicks == 1 {
                    side
                } else {
                    Affinity::Downstream
                };
                self.set_selection(anchor, head, side, cx.now, false);
                self.reveal = false;
                self.drag = Some(Drag { snap, origin });
                self.edge_at = None;
            }
            PointerKind::Moved | PointerKind::Entered | PointerKind::Up
                if self.drag.is_some() && (p.kind != PointerKind::Up || left) =>
            {
                let at = self.text_point(p.position, viewport, cx);
                self.drag_to(at);
                if p.kind == PointerKind::Up {
                    self.drag = None;
                }
            }
            _ => {}
        }
    }

    /// The grapheme cluster under `at`, given the nearest boundary to it.
    /// A caret goes to the nearer side of a cluster, but the word is the
    /// one pointed at, also in the last half of its last letter and past
    /// the end of a wrapped line.
    fn cluster_at(&self, at: Point, index: usize, side: Affinity) -> usize {
        let past = side == Affinity::Upstream || self.layout.caret(index, side).x > at.x.max(0.0);
        if past { self.buf.prev(index) } else { index }
    }

    /// Extends the drag to the point `at` of the text.
    fn drag_to(&mut self, at: Point) {
        let Some(drag) = self.drag.clone() else {
            return;
        };
        let (index, side) = self.layout.index_at(at);
        let unit = match drag.snap {
            Snap::Char => index..index,
            Snap::Word => self.word_at(self.cluster_at(at, index, side)),
            Snap::Line => self.buf.paragraph_at(index),
        };
        let o = drag.origin;
        let (anchor, head) = if unit.start < o.start {
            (o.end, unit.start)
        } else {
            (o.start, unit.end.max(o.end))
        };
        let side = if drag.snap == Snap::Char {
            side
        } else {
            Affinity::Downstream
        };
        self.set_selection(anchor, head, side, self.clock, false);
        // the pointer decides what is in view, not the caret
        self.reveal = false;
    }

    /// While a drag is held outside the viewport, scrolls toward the
    /// pointer and extends the selection; returns how far past the edge
    /// the pointer is, negative before the start and zero inside.
    fn edge_scroll(&mut self, pointer: Option<Point>, viewport: Option<Rect>, cx: &Cx) -> f32 {
        let (Some(_), Some(p), Some(vp)) = (&self.drag, pointer, viewport) else {
            self.edge_at = None;
            return 0.0;
        };
        let single = cx.style.single_line;
        let (pos, lo, size) = if single {
            (p.x, vp.x, vp.w)
        } else {
            (p.y, vp.y, vp.h)
        };
        let past = if pos < lo {
            pos - lo
        } else if pos > lo + size {
            pos - (lo + size)
        } else {
            0.0
        };
        if past == 0.0 {
            self.edge_at = None;
            return 0.0;
        }
        let dt = self
            .edge_at
            .map_or(0.0, |t| cx.now.since(t).as_secs_f32().min(0.05));
        self.edge_at = Some(cx.now);
        // faster the farther the pointer is, in pixels per second
        let speed = 200.0 + 20.0 * past.abs();
        if single {
            self.ensure_layout(cx);
            self.scroll = self.scroll.min(self.line_overflow(size));
        }
        let before = self.scroll;
        let delta = past.signum() * speed.min(3000.0) * dt;
        let measuring = !single && self.layout.pending();
        if measuring {
            self.ensure_layout(cx);
            self.work += self
                .layout
                .scroll_by(cx.source(&self.buf), &mut self.scroll, delta, size);
        } else {
            self.scroll = (self.scroll + delta).max(0.0);
        }
        // resolving an estimate above the viewport can exactly offset
        // an upward drag. hit the new row even at the old scroll value.
        if measuring || (self.scroll - before).abs() > f32::EPSILON || dt == 0.0 {
            self.layout.forget_anchor();
            let at = self.text_point((p.x, p.y), vp, cx);
            self.drag_to(at);
        }
        past
    }

    /// A wheel step over the viewport. Returns whether the field scrolled
    /// by it.
    fn wheel(&mut self, s: &ev_host::Scroll, line: f32, viewport: Option<Rect>, cx: &Cx) -> bool {
        let single = cx.style.single_line;
        let unit = if s.unit == ScrollUnit::Lines {
            line
        } else {
            1.0
        };
        let (dx, dy) = s.delta;
        let along = if single && dx != 0.0 { dx } else { dy };
        let along = if single && along == 0.0 {
            dx + dy
        } else {
            along
        };
        let delta = if along.is_finite() { along * unit } else { 0.0 };
        self.ensure_layout(cx);
        let room = viewport.map_or(0.0, |r| if single { r.w } else { r.h });
        let max = if single {
            self.line_overflow(room)
        } else {
            (self.layout.height() - room).max(0.0)
        };
        if single {
            self.scroll = self.scroll.min(max);
        }
        let next = (self.scroll - delta).clamp(0.0, max);
        let moved = (next - self.scroll).abs() > 1e-3;
        if moved && !single && self.layout.pending() {
            self.work +=
                self.layout
                    .scroll_by(cx.source(&self.buf), &mut self.scroll, -delta, room);
            return true;
        } else if moved {
            self.layout.forget_anchor();
        }
        self.scroll = next;
        // a field with nothing to scroll leaves the wheel to its owner
        max > 0.0 || moved
    }

    /// Turns newlines into spaces, for a single-line field, once per
    /// revision.
    fn flatten(&mut self) {
        if self.clean_at == self.revision || !self.buf.text.contains('\n') {
            self.clean_at = self.revision;
            return;
        }
        // a newline and a space are one byte: no offset moves
        self.buf.text = self.buf.text.replace('\n', " ");
        self.buf.unchanged = Some(buffer::Unchanged::default());
        self.revision += 1;
        self.clean_at = self.revision;
    }
}
