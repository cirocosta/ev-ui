//! The input method: composition, commits, and what the field tells the
//! host about itself.
//!
//! The marked text lives in the buffer, between the text before and
//! after it, so what the host is told (`TextInput::text`) and what the
//! field shows are the same string, and the offsets of `Compose` and
//! `CommitReplacing` (UTF-16 units of that string) are the same text the
//! field edits. The composition is one step of the history, made when it
//! is committed: the text it replaced, and the text it became.
//!
//! The host is told after each frame that changed the field: the
//! rectangle of the caret (or of the start of the selection) in window
//! coordinates; the text, whole when it is under 4 KiB and otherwise a
//! window of 4 KiB around the head; and the selection in UTF-16 units of
//! that text. `Published` keeps what was sent, by offsets, so the next
//! frame can tell that nothing changed without building a string.
//!
//! A masked field tells the host bullets and no text: one bullet per
//! grapheme cluster of the same window, and the selection and the
//! offsets of `Compose` and `CommitReplacing` count those bullets (one
//! UTF-16 unit each). A range of bullets maps back to the cluster
//! boundaries of the real text (`bullet_to_byte`), so a replacement the
//! host names edits the bytes the reader sees marked. Marked text is
//! published as bullets too.
//!
//! The offsets the host sends refer to the text of the last description.
//! When the content has changed since (earlier events of the same frame),
//! they are read against the current text, which is right for text under
//! 4 KiB and the best guess above.

use std::ops::Range;

use ev_draw::geom::Rect;
use ev_draw::text::Affinity;
use ev_host::{TextEvent, TextInput};
use unicode_segmentation::UnicodeSegmentation;

use super::edit::{Edit, Kind};
use super::{Cx, Published, TextFieldState};

/// Texts up to this size are described whole.
const WHOLE: usize = 4096;
/// The text on each side of the head in a window.
const AROUND: usize = 2048;

/// What a composition replaced, to be one step of the history.
#[derive(Clone, Debug)]
pub(super) struct Origin {
    removed: String,
    before: (usize, usize),
}

/// What to tell the host.
pub(super) enum Publish {
    /// What it was told before still holds.
    Keep,
    New(TextInput),
}

/// The byte offset of UTF-16 offset `at` in `text`, rounded down to a
/// character start; the end of the text past it.
pub(super) fn utf16_to_byte(text: &str, at: usize) -> usize {
    let mut units = 0;
    for (i, c) in text.char_indices() {
        if units + c.len_utf16() > at {
            return i;
        }
        units += c.len_utf16();
    }
    text.len()
}

/// The byte offset of the start of cluster `at` in `text`; the end of the
/// text past the last cluster.
pub(super) fn bullet_to_byte(text: &str, at: usize) -> usize {
    text.grapheme_indices(true)
        .nth(at)
        .map_or(text.len(), |(i, _)| i)
}

/// The number of clusters before byte offset `at` of `text`: the offset
/// of that place in the bullets a masked field publishes.
pub(super) fn byte_to_bullet(text: &str, at: usize) -> usize {
    text.grapheme_indices(true)
        .take_while(|&(i, _)| i < at)
        .count()
}

/// The UTF-16 offset of byte offset `at` in `text`.
pub(super) fn byte_to_utf16(text: &str, at: usize) -> usize {
    text[..at.min(text.len())].encode_utf16().count()
}

impl TextFieldState {
    /// Applies an input method event. Rejection asks the host to discard its mark.
    pub(super) fn text_event(&mut self, event: &TextEvent, cx: &Cx) -> bool {
        let single = cx.style.single_line;
        match event {
            TextEvent::Commit(text) => return self.commit(text, cx),
            TextEvent::CommitReplacing { text, range } => {
                let range = self.read_range(*range);
                if !self.fits(range.len(), text.len()) {
                    return self.reject_composition(cx.now);
                }
                self.finalize(cx.now);
                self.replace(
                    range,
                    &super::edit::clean(text, single),
                    Kind::Other,
                    cx.now,
                );
            }
            TextEvent::Compose {
                text,
                selection,
                replacement,
            } => {
                let replacement = replacement.map(|r| self.read_range(r));
                let replaced = replacement
                    .clone()
                    .or_else(|| self.buf.comp.clone())
                    .unwrap_or_else(|| self.buf.range());
                if !self.fits(replaced.len(), text.len()) {
                    return self.reject_composition(cx.now);
                }
                self.compose(
                    &super::edit::clean(text, single),
                    *selection,
                    replacement,
                    cx,
                );
            }
            TextEvent::CancelCompose => self.cancel(cx.now),
        }
        false
    }

    /// A range of the host's text as bytes of ours.
    fn read_range(&self, (from, to): (usize, usize)) -> Range<usize> {
        let (text, base) = match &self.published {
            Some(p) if p.revision == self.revision => (&self.buf.text[p.base..p.end], p.base),
            _ => (self.buf.text.as_str(), 0),
        };
        let (from, to) = (from.min(to), from.max(to));
        let to_byte = |at: usize| {
            if self.secret {
                bullet_to_byte(text, at)
            } else {
                utf16_to_byte(text, at)
            }
        };
        let lo = (base + to_byte(from)).min(self.buf.len());
        let hi = (base + to_byte(to)).min(self.buf.len());
        let lo = floor(&self.buf.text, lo);
        lo..floor(&self.buf.text, hi).max(lo)
    }

    /// Shows marked text in place of the composition, or of `replacement`,
    /// or of the selection.
    fn compose(
        &mut self,
        text: &str,
        selection: (usize, usize),
        replacement: Option<Range<usize>>,
        cx: &Cx,
    ) {
        if text.is_empty() {
            self.cancel(cx.now);
            return;
        }
        let now = cx.now;
        // the input method names a range other than the marked one: what
        // was marked is final, and the new range starts a composition
        if let (Some(r), Some(c)) = (&replacement, &self.buf.comp)
            && r != c
        {
            self.finalize(now);
        }
        let (range, fresh) = match (replacement, self.buf.comp.clone()) {
            (Some(r), None) => (r, true),
            (Some(r), Some(_)) => (r, false),
            (None, Some(c)) => (c, false),
            (None, None) => (self.buf.range(), true),
        };
        if fresh {
            self.composition = Some(Origin {
                removed: self.buf.text[range.clone()].to_owned(),
                before: (self.buf.anchor, self.buf.head),
            });
        }
        self.buf.splice(range.clone(), text);
        let start = range.start;
        self.buf.comp = Some(start..start + text.len());
        let inner = |at: usize| start + utf16_to_byte(text, at);
        self.buf.anchor = inner(selection.0);
        self.buf.head = inner(selection.1);
        self.affinity = Affinity::Downstream;
        self.bump(now);
    }

    /// Final text: replaces the marked text, or the selection.
    /// Rejection asks the host to discard its mark.
    pub(super) fn commit(&mut self, text: &str, cx: &Cx) -> bool {
        let replaced = self.buf.comp.clone().unwrap_or_else(|| self.buf.range());
        if !self.fits(replaced.len(), text.len()) {
            return self.reject_composition(cx.now);
        }
        let (Some(range), Some(origin)) = (self.buf.comp.take(), self.composition.take()) else {
            self.type_text(text, cx);
            return false;
        };
        let text = super::edit::clean(text, cx.style.single_line);
        self.buf.splice(range.clone(), &text);
        let caret = range.start + text.len();
        self.buf.anchor = caret;
        self.buf.head = caret;
        self.buf.snap_selection();
        self.affinity = Affinity::Downstream;
        self.history.push(Edit {
            at: range.start,
            removed: origin.removed,
            inserted: text.into_owned(),
            before: origin.before,
            after: (self.buf.anchor, self.buf.head),
            kind: Kind::Other,
            time: cx.now,
        });
        self.bump(cx.now);
        false
    }

    fn reject_composition(&mut self, now: ev_host::Time) -> bool {
        // the rejected transaction never replaces the original selection.
        if let (Some(range), Some(origin)) = (self.buf.comp.take(), self.composition.take()) {
            self.buf.splice(range, &origin.removed);
            self.restore(origin.before, now);
        }
        // the host might already have marked text even when we rejected
        // the initial composition.
        true
    }

    /// Removes the marked text, with nothing in its place.
    pub(super) fn cancel(&mut self, now: ev_host::Time) {
        let (Some(range), Some(origin)) = (self.buf.comp.take(), self.composition.take()) else {
            return;
        };
        self.buf.splice(range.clone(), "");
        self.buf.anchor = range.start;
        self.buf.head = range.start;
        self.buf.snap_selection();
        // what the composition replaced is gone for good
        if !origin.removed.is_empty() {
            self.history.push(Edit {
                at: range.start,
                removed: origin.removed,
                inserted: String::new(),
                before: origin.before,
                after: (self.buf.anchor, self.buf.head),
                kind: Kind::Other,
                time: now,
            });
        }
        self.bump(now);
    }

    /// Takes the marked text as final, as it stands.
    fn finalize(&mut self, now: ev_host::Time) {
        let (Some(range), Some(origin)) = (self.buf.comp.take(), self.composition.take()) else {
            return;
        };
        let inserted = self.buf.text[range.clone()].to_owned();
        let caret = range.end;
        self.buf.anchor = caret;
        self.buf.head = caret;
        self.history.push(Edit {
            at: range.start,
            removed: origin.removed,
            inserted,
            before: origin.before,
            after: (caret, caret),
            kind: Kind::Other,
            time: now,
        });
        self.bump(now);
    }

    /// Finishes marked text as one edit, keeping its current form.
    pub(super) fn end_composition(&mut self, now: ev_host::Time) {
        self.finalize(now);
    }

    /// `rect` is the caret in text coordinates. the driver supplies its
    /// window rectangle after layout, even when the text stays the same.
    pub(super) fn publish(&mut self, rect: Rect, frame: u64) -> Publish {
        let len = self.buf.len();
        let (base, end) = if len <= WHOLE {
            (0, len)
        } else {
            let head = self.buf.head;
            (
                floor(&self.buf.text, head.saturating_sub(AROUND)),
                floor(&self.buf.text, (head + AROUND).min(len)),
            )
        };
        // a window of a masked field starts and ends between clusters, so
        // that its bullets count whole ones
        let (base, end) = if self.secret {
            (self.buf.snap(base), self.buf.snap(end))
        } else {
            (base, end)
        };
        let now = Published {
            rect,
            base,
            end,
            anchor: self.buf.anchor.clamp(base, end),
            head: self.buf.head.clamp(base, end),
            revision: self.revision,
            frame,
        };
        if let Some(p) = &self.published
            && p.frame + 1 == frame
            && (p.rect, p.base, p.end, p.anchor, p.head, p.revision)
                == (
                    now.rect,
                    now.base,
                    now.end,
                    now.anchor,
                    now.head,
                    now.revision,
                )
        {
            self.published = Some(now);
            return Publish::Keep;
        }
        let text = &self.buf.text[base..end];
        // the rectangle of the start of the selection
        let (shown, selection) = if self.secret {
            (
                // one bullet per cluster, never the text
                std::iter::repeat_n(super::view::BULLET, text.graphemes(true).count()).collect(),
                (
                    byte_to_bullet(text, now.anchor - base),
                    byte_to_bullet(text, now.head - base),
                ),
            )
        } else {
            (
                text.to_owned(),
                (
                    byte_to_utf16(text, now.anchor - base),
                    byte_to_utf16(text, now.head - base),
                ),
            )
        };
        let input = TextInput {
            rect: ev_host::Rect {
                x: rect.x,
                y: rect.y,
                width: rect.w,
                height: rect.h,
            },
            text: shown,
            selection,
        };
        self.published = Some(now);
        Publish::New(input)
    }
}

/// `at` moved back to a character start.
fn floor(text: &str, mut at: usize) -> usize {
    at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_offsets_count_surrogate_pairs() {
        let text = "a\u{1f600}b\u{4e2d}";
        assert_eq!(byte_to_utf16(text, 0), 0);
        assert_eq!(byte_to_utf16(text, 1), 1);
        assert_eq!(byte_to_utf16(text, 5), 3);
        assert_eq!(byte_to_utf16(text, 6), 4);
        assert_eq!(utf16_to_byte(text, 1), 1);
        // inside the pair: rounds down to the emoji's start
        assert_eq!(utf16_to_byte(text, 2), 1);
        assert_eq!(utf16_to_byte(text, 3), 5);
        assert_eq!(utf16_to_byte(text, 99), text.len());
    }
}
