//! The undo history of a field.
//!
//! An edit replaces `removed` with `inserted` at byte `at`, and keeps the
//! selection before and after. Undo applies it backwards, redo forwards.
//! Typing coalesces: an insertion that continues the one before it joins
//! it while no more than 500 ms passed, the caret did not move and the
//! kind is the same. A run of Backspace coalesces the same way. A
//! composition arrives as one edit when it is committed.
//!
//! The history is bounded by 1,000 steps and 1 MiB of stored text; the
//! oldest steps go first.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::ops::Range;
use std::time::Duration;

use ev_draw::text::Affinity;
use ev_host::Time;

use super::keys::{Cmd, Motion, Unit};
use super::{Cx, Out, TextFieldState};

/// How long a pause ends a run of typing.
pub(crate) const PAUSE: Duration = Duration::from_millis(500);
/// The most steps kept.
pub(crate) const MAX_STEPS: usize = 1000;
/// The most stored text, in bytes.
pub(crate) const MAX_BYTES: usize = 1 << 20;

/// What kind of edit a step is, which decides if the next one joins it.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Typing,
    Backspace,
    /// Never joins: paste, cut, a committed composition, deletes of
    /// ranges, newlines.
    Other,
}

/// One step of the history.
#[derive(Debug)]
pub(crate) struct Edit {
    pub at: usize,
    pub removed: String,
    pub inserted: String,
    pub before: (usize, usize),
    pub after: (usize, usize),
    pub kind: Kind,
    pub time: Time,
}

impl Edit {
    fn bytes(&self) -> usize {
        self.removed.len() + self.inserted.len()
    }
}

/// Undo and redo stacks.
#[derive(Debug, Default)]
pub(crate) struct History {
    undo: VecDeque<Edit>,
    redo: Vec<Edit>,
    bytes: usize,
    /// The caret moved since the last edit: the next edit starts a step.
    pub broken: bool,
}

impl History {
    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.bytes = 0;
        self.broken = false;
    }

    /// Records an edit, joining the last step when it continues it.
    pub fn push(&mut self, edit: Edit) {
        self.redo.clear();
        if let Some(last) = self.undo.back_mut()
            && !self.broken
            && edit.kind == last.kind
            && edit.time.since(last.time) <= PAUSE
            && joins(last, &edit)
        {
            self.bytes += edit.bytes();
            if edit.kind == Kind::Typing {
                last.inserted.push_str(&edit.inserted);
            } else {
                // backspace: the new text came before the old
                last.removed.insert_str(0, &edit.removed);
                last.at = edit.at;
            }
            last.after = edit.after;
            last.time = edit.time;
            self.trim();
            return;
        }
        self.broken = false;
        self.bytes += edit.bytes();
        self.undo.push_back(edit);
        self.trim();
    }

    fn trim(&mut self) {
        while self.undo.len() > MAX_STEPS || (self.bytes > MAX_BYTES && self.undo.len() > 1) {
            if let Some(old) = self.undo.pop_front() {
                self.bytes -= old.bytes();
            }
        }
    }

    /// Moves the step to the redo stack and borrows it.
    pub fn undo(&mut self) -> Option<&Edit> {
        let edit = self.undo.pop_back()?;
        self.bytes -= edit.bytes();
        self.redo.push(edit);
        self.broken = true;
        self.redo.last()
    }

    /// Moves the step back to the undo stack and borrows it.
    pub fn redo(&mut self) -> Option<&Edit> {
        let edit = self.redo.pop()?;
        self.bytes += edit.bytes();
        self.undo.push_back(edit);
        self.broken = true;
        self.undo.back()
    }

    pub fn steps(&self) -> usize {
        self.undo.len()
    }
}

/// Whether `next` continues `last`.
fn joins(last: &Edit, next: &Edit) -> bool {
    match last.kind {
        Kind::Typing => {
            last.removed.is_empty()
                && next.removed.is_empty()
                && next.at == last.at + last.inserted.len()
        }
        Kind::Backspace => {
            last.inserted.is_empty()
                && next.inserted.is_empty()
                && next.at + next.removed.len() == last.at
        }
        Kind::Other => false,
    }
}

/// Text as the field takes it: `"\r\n"` and `'\r'` are newlines, and a
/// single-line field has none.
pub(crate) fn clean(text: &str, single_line: bool) -> Cow<'_, str> {
    if !text.contains(['\r', '\n']) {
        return Cow::Borrowed(text);
    }
    let unified = text.replace("\r\n", "\n").replace('\r', "\n");
    if single_line {
        Cow::Owned(unified.replace('\n', " "))
    } else {
        Cow::Owned(unified)
    }
}

impl TextFieldState {
    /// Marks the content as changed: the layout is stale, the caret
    /// restarts solid and shows.
    pub(super) fn bump(&mut self, now: Time) {
        self.revision += 1;
        self.preferred_x = None;
        self.reveal = true;
        self.epoch = now;
    }

    /// Replaces `range` with `with` as one step of the history, and puts
    /// the caret after it.
    pub(super) fn replace(&mut self, range: Range<usize>, with: &str, kind: Kind, now: Time) {
        if (range.is_empty() && with.is_empty()) || !self.fits(range.len(), with.len()) {
            return;
        }
        let before = (self.buf.anchor, self.buf.head);
        // the mark already changed the bytes underneath older undo steps.
        // record it before this splice, keeping the selection the edit saw.
        if self.composition.is_some() {
            self.end_composition(now);
        }
        let removed = self.buf.text[range.clone()].to_owned();
        self.buf.splice(range.clone(), with);
        let caret = range.start + with.len();
        self.buf.anchor = caret;
        self.buf.head = caret;
        self.buf.snap_selection();
        self.affinity = Affinity::Downstream;
        self.history.push(Edit {
            at: range.start,
            removed,
            inserted: with.to_owned(),
            before,
            after: (self.buf.anchor, self.buf.head),
            kind,
            time: now,
        });
        self.bump(now);
    }

    /// Moves the selection without editing: the run of typing ends.
    pub(super) fn set_selection(
        &mut self,
        anchor: usize,
        head: usize,
        side: Affinity,
        now: Time,
        keep_x: bool,
    ) {
        self.layout.forget_anchor();
        self.buf.anchor = anchor;
        self.buf.head = head;
        self.buf.snap_selection();
        self.affinity = side;
        if !keep_x {
            self.preferred_x = None;
        }
        self.history.broken = true;
        self.reveal = true;
        self.epoch = now;
    }

    /// Runs a command of the keyboard.
    pub(super) fn run(&mut self, cmd: Cmd, cx: &Cx, out: &mut Out) {
        let now = cx.now;
        let single = cx.style.single_line;
        match cmd {
            Cmd::Move {
                motion,
                forward,
                extend,
            } => self.motion(motion, forward, extend, cx),
            Cmd::DeleteBack(unit) => self.delete(unit, false, cx),
            Cmd::DeleteForward(unit) => self.delete(unit, true, cx),
            Cmd::Kill => {
                let head = self.buf.head;
                let end = self.buf.paragraph_end(head);
                let to = if end == head {
                    self.buf.next(head)
                } else {
                    end
                };
                self.replace(head..to, "", Kind::Other, now);
            }
            Cmd::SelectAll => {
                let len = self.buf.len();
                self.set_selection(0, len, Affinity::Downstream, now, false);
            }
            // a secret field never gives its text away: Copy and Cut do
            // nothing at all (Cut deletes nothing either)
            Cmd::Copy | Cmd::Cut if self.secret => {}
            Cmd::Copy => {
                if !self.buf.range().is_empty() {
                    out.copy = Some(self.selected_text().to_owned());
                }
            }
            Cmd::Cut => {
                let range = self.buf.range();
                if !range.is_empty() {
                    out.copy = Some(self.selected_text().to_owned());
                    self.replace(range, "", Kind::Other, now);
                }
            }
            Cmd::Paste => {
                if let Some(text) = cx.clipboard {
                    let range = self.buf.range();
                    if self.fits(range.len(), text.len()) {
                        self.replace(range, &clean(text, single), Kind::Other, now);
                    }
                }
            }
            Cmd::Undo => self.undo(now),
            Cmd::Redo => self.redo(now),
            Cmd::Newline => {
                let range = self.buf.range();
                self.replace(range, "\n", Kind::Other, now);
            }
            Cmd::Tab => {
                let range = self.buf.range();
                self.replace(range, "\t", Kind::Typing, now);
            }
            Cmd::Submit => out.submitted = true,
            Cmd::Escape => out.escaped = true,
        }
    }

    /// Where a word move from `at` ends. In a secret field it goes to the
    /// edge of the paragraph: stopping at words would show where the
    /// spaces and punctuation of the text are.
    fn word_edge(&self, at: usize, forward: bool) -> usize {
        match (self.secret, forward) {
            (true, true) => self.buf.paragraph_end(at),
            (true, false) => self.buf.paragraph_start(at),
            (false, true) => self.buf.next_word(at),
            (false, false) => self.buf.prev_word(at),
        }
    }

    /// What a double click at `at` selects: the word, or in a secret field
    /// the whole paragraph, for the same reason.
    pub(super) fn word_at(&self, at: usize) -> Range<usize> {
        if self.secret {
            self.buf.paragraph_start(at)..self.buf.paragraph_end(at)
        } else {
            self.buf.word_at(at)
        }
    }

    fn motion(&mut self, motion: Motion, forward: bool, extend: bool, cx: &Cx) {
        let sel = self.buf.range();
        // a plain Left or Right collapses a selection to its edge
        if motion == Motion::Char && !extend && !sel.is_empty() {
            let at = if forward { sel.end } else { sel.start };
            self.set_selection(at, at, Affinity::Downstream, cx.now, false);
            return;
        }
        let (mut head, mut side) = (self.buf.head, self.affinity);
        let mut keep_x = false;
        match motion {
            Motion::Char => {
                head = if forward {
                    self.buf.next(head)
                } else {
                    self.buf.prev(head)
                };
                side = Affinity::Downstream;
            }
            Motion::Word => {
                head = self.word_edge(head, forward);
                side = Affinity::Downstream;
            }
            Motion::Edge => {
                self.ensure_layout(cx);
                (head, side) = self.layout.line_edge(head, side, forward);
            }
            Motion::Doc => {
                head = if forward { self.buf.len() } else { 0 };
                side = Affinity::Downstream;
            }
            Motion::Line | Motion::Page => {
                self.ensure_layout(cx);
                let x = self
                    .preferred_x
                    .unwrap_or_else(|| self.layout.caret(head, side).x);
                let lines = if motion == Motion::Line {
                    1
                } else {
                    page_lines(cx)
                };
                self.work += self.layout.prepare_motion(
                    cx.source(&self.buf),
                    side,
                    forward,
                    lines,
                    &mut self.scroll,
                    cx.page,
                );
                for _ in 0..lines {
                    if let Some((h, s)) = self.layout.vertical(head, side, forward, x) {
                        (head, side) = (h, s);
                    } else {
                        // past the first or last line: to the text's end
                        head = if forward { self.buf.len() } else { 0 };
                        side = Affinity::Downstream;
                        break;
                    }
                }
                self.preferred_x = Some(x);
                keep_x = true;
            }
        }
        let anchor = if extend { self.buf.anchor } else { head };
        self.set_selection(anchor, head, side, cx.now, keep_x);
    }

    fn delete(&mut self, unit: Unit, forward: bool, cx: &Cx) {
        let sel = self.buf.range();
        if !sel.is_empty() {
            self.replace(sel, "", Kind::Other, cx.now);
            return;
        }
        let head = self.buf.head;
        let (range, kind) = match (unit, forward) {
            (Unit::Char, false) => (self.buf.prev(head)..head, Kind::Backspace),
            (Unit::Char, true) => (head..self.buf.next(head), Kind::Other),
            (Unit::Word, false) => (self.word_edge(head, false)..head, Kind::Other),
            (Unit::Word, true) => (head..self.word_edge(head, true), Kind::Other),
            (Unit::Line, _) => {
                self.ensure_layout(cx);
                let (start, _) = self.layout.line_edge(head, self.affinity, false);
                let start = if start == head {
                    self.buf.prev(head)
                } else {
                    start
                };
                (start..head, Kind::Other)
            }
        };
        self.replace(range, "", kind, cx.now);
    }

    /// Undoes the newest step.
    pub(super) fn undo(&mut self, now: Time) {
        self.end_composition(now);
        let Some(e) = self.history.undo() else {
            return;
        };
        self.buf.splice(e.at..e.at + e.inserted.len(), &e.removed);
        let selection = e.before;
        self.restore(selection, now);
        self.undone_at = Some(self.revision);
    }

    /// Does the step again that was undone last.
    pub(super) fn redo(&mut self, now: Time) {
        self.end_composition(now);
        let Some(e) = self.history.redo() else {
            return;
        };
        self.buf.splice(e.at..e.at + e.removed.len(), &e.inserted);
        let selection = e.after;
        self.restore(selection, now);
        self.redone_at = Some(self.revision);
    }

    pub(super) fn restore(&mut self, selection: (usize, usize), now: Time) {
        self.buf.comp = None;
        self.composition = None;
        self.buf.anchor = selection.0;
        self.buf.head = selection.1;
        self.buf.snap_selection();
        self.affinity = Affinity::Downstream;
        self.bump(now);
    }

    /// Inserts typed text at the selection: a step that joins the typing
    /// before it.
    pub(super) fn type_text(&mut self, text: &str, cx: &Cx) {
        let range = self.buf.range();
        let text = clean(text, cx.style.single_line);
        self.replace(range, &text, Kind::Typing, cx.now);
    }
}

/// How many visual lines a page is.
pub(super) fn page_lines(cx: &Cx) -> usize {
    let lh = cx.style.text.line_height.max(1.0);
    // division can round just below a whole line. check the candidate
    // with the same multiplication that sized the viewport.
    let lines = (cx.page / lh).ceil();
    let whole = if lines * lh > cx.page {
        lines - 1.0
    } else {
        lines
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let n = whole as usize;
    n.max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typing(at: usize, text: &str, ms: u64) -> Edit {
        Edit {
            at,
            removed: String::new(),
            inserted: text.to_owned(),
            before: (at, at),
            after: (at + text.len(), at + text.len()),
            kind: Kind::Typing,
            time: Time::from_nanos(ms * 1_000_000),
        }
    }

    #[test]
    fn typing_joins_until_a_pause() {
        let mut h = History::default();
        h.push(typing(0, "a", 0));
        h.push(typing(1, "b", 100));
        h.push(typing(2, "c", 400));
        assert_eq!(h.steps(), 1);
        h.push(typing(3, "d", 1000));
        assert_eq!(h.steps(), 2);
        let last = h.undo().expect("a step");
        assert_eq!((last.at, last.inserted.as_str()), (3, "d"));
        let first = h.undo().expect("a step");
        assert_eq!(first.inserted, "abc");
    }

    #[test]
    fn a_caret_move_breaks_the_run() {
        let mut h = History::default();
        h.push(typing(0, "a", 0));
        h.broken = true;
        h.push(typing(1, "b", 10));
        assert_eq!(h.steps(), 2);
    }

    #[test]
    fn the_history_is_bounded() {
        let mut h = History::default();
        for i in 0..(MAX_STEPS + 50) {
            let mut e = typing(0, "x", 0);
            e.kind = Kind::Other;
            e.time = Time::from_nanos(i as u64);
            h.push(e);
        }
        assert_eq!(h.steps(), MAX_STEPS);
        let big = "y".repeat(MAX_BYTES / 2 + 1);
        for _ in 0..3 {
            let mut e = typing(0, &big, 0);
            e.kind = Kind::Other;
            h.push(e);
        }
        assert!(h.bytes <= MAX_BYTES + big.len());
        assert!(h.steps() <= 2);
    }
}
