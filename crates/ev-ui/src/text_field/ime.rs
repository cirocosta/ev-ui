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
//! boundaries of the real text. marked text is published as bullets too.
//!
//! decode named ranges before the first edit of the batch, while the
//! published bytes are still available. each splice then adjusts the
//! remaining ranges or invalidates them on overlap.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};

use ev_draw::geom::Rect;
use ev_draw::text::Affinity;
use ev_host::{Event, TextEvent, TextInput};
use unicode_segmentation::UnicodeSegmentation;

use super::edit::{Edit, Kind};
use super::{Cx, Id, Published, TextFieldState};
use crate::core::TextSnapshot;
use crate::input::{ImeBinding, UiEvent};

/// Texts up to this size are described whole.
const WHOLE: usize = 4096;
/// The text on each side of the head in a window.
const AROUND: usize = 2048;
/// states can move between fields and windows with matching frame numbers.
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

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
    New(TextInput, TextSnapshot),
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

pub(super) fn named_range(event: &TextEvent) -> Option<(usize, usize)> {
    match event {
        TextEvent::CommitReplacing { range, .. } => Some(*range),
        TextEvent::Compose { replacement, .. } => *replacement,
        _ => None,
    }
}

pub(crate) fn opens_mark(text: &TextEvent) -> bool {
    matches!(text, TextEvent::Compose { text, .. } if !text.is_empty())
}

/// classify an edit and say whether it leaves a mark open.
pub(crate) fn ime_binding(event: &UiEvent, marked: bool) -> Option<(ImeBinding, bool)> {
    let Event::Text(text, _) = &event.event else {
        return None;
    };
    let open = opens_mark(text);
    if named_range(text).is_some() {
        Some((ImeBinding::Named, open))
    } else if marked {
        Some((ImeBinding::Continuation, open))
    } else if open {
        Some((ImeBinding::Selection, true))
    } else {
        None
    }
}

/// a rejection requests a host resync after the batch. only an
/// evicted callback predates every retained field edit.
#[derive(Default)]
pub(crate) struct ImeBatch {
    pub retire_evicted: bool,
    pub needs_resync: bool,
    /// an application-defined text client does not publish a mark range.
    pub active: Option<Id>,
}

impl ImeBatch {
    /// bind a mark through its terminal callback before application routing.
    /// invalidate only that transaction if a callback crosses targets.
    pub(crate) fn bind(
        events: &mut [UiEvent],
        owner: Option<Id>,
        field_owner: bool,
        focus: Option<Id>,
        marked: bool,
        evicted: Option<bool>,
        trailing_claim: Option<bool>,
    ) -> Self {
        let mut batch = Self {
            retire_evicted: marked && evicted.is_some(),
            needs_resync: evicted.is_some(),
            active: None,
        };
        let mut pending = evicted.unwrap_or(marked);
        let mut rejected = evicted == Some(true);
        let mut first = 0;
        let mut target = owner;
        for i in 0..events.len() {
            if let Some(open) = events[i].claimed_mark {
                // the host or pre_input took the last callback. retire the
                // field mark here and reject implicit updates of the
                // application's mark until its terminal callback.
                batch.needs_resync |= pending || open;
                pending = open;
                rejected = open;
            }
            let Some((binding, open)) = ime_binding(&events[i], pending) else {
                continue;
            };
            if binding != ImeBinding::Continuation {
                target = if binding == ImeBinding::Named {
                    owner.or(events[i].target)
                } else {
                    events[i].target
                };
                first = i;
                rejected = false;
            }
            if !rejected && events[i].target != target {
                // roll back only this transaction's callbacks. treating
                // an earlier update as claimed would collapse the mark's
                // inner selection before intervening keys or clicks.
                for earlier in &mut events[first..i] {
                    if earlier.ime.take().is_some() {
                        earlier.consume();
                    }
                }
                events[i].claimed_mark = Some(false);
                rejected = true;
                batch.needs_resync = true;
            }
            let event = &mut events[i];
            if rejected {
                event.consume();
            } else {
                event.ime = Some(binding);
                if field_owner && target == owner && focus != target && !event.forwarded {
                    event.hold_for_replay();
                }
            }
            pending = open;
        }
        if let Some(open) = trailing_claim {
            batch.needs_resync |= pending || open;
        } else if pending && !rejected {
            // pre_input may forward the opening mark to a field whose
            // focus request will only take effect when this frame commits.
            if target == focus
                || events[first..]
                    .iter()
                    .any(|e| e.ime.is_some() && e.forwarded)
            {
                batch.active = target;
            } else {
                // an unfinished mark cannot survive a focus round trip.
                // an explicit underlay replay can still finalize it on blur.
                for event in &events[first..] {
                    if event.ime.is_some() {
                        event.hold_for_replay();
                    }
                }
                batch.needs_resync = true;
            }
        }
        batch
    }
}

/// index the window once per batch with named ranges. a split surrogate
/// has no corresponding byte, and masked text contributes only offsets.
fn boundaries(text: &str, base: usize, secret: bool) -> Vec<Option<usize>> {
    let mut bytes = Vec::with_capacity(text.len().min(WHOLE) + 1);
    if secret {
        bytes.extend(text.grapheme_indices(true).map(|(i, _)| Some(base + i)));
    } else {
        for (i, c) in text.char_indices() {
            bytes.push(Some(base + i));
            if c.len_utf16() == 2 {
                bytes.push(None);
            }
        }
    }
    bytes.push(Some(base + text.len()));
    bytes
}

impl TextFieldState {
    /// whether the state still owns the published description. resolve
    /// the named replacements while the original bytes are available.
    /// the event order keeps a rejected or consumed range from lending its
    /// offsets to the next event.
    pub(super) fn bind_replacements(
        &mut self,
        events: &VecDeque<UiEvent>,
        owner: Id,
        focused: bool,
        generation: Option<u64>,
    ) -> bool {
        self.buf.replacements.clear();
        let Some(p) = self
            .published
            .as_ref()
            .filter(|p| Some(p.generation) == generation && p.revision == self.revision)
        else {
            return false;
        };
        let mut offsets = None;
        for e in events.iter().rev() {
            let Event::Text(t, _) = &e.event else {
                continue;
            };
            if e.target != Some(owner)
                || !(focused || e.forwarded)
                || e.consumed()
                || !e.is_public()
            {
                continue;
            }
            let Some((from, to)) = named_range(t) else {
                continue;
            };
            let bytes = offsets.get_or_insert_with(|| {
                boundaries(&self.buf.text[p.base..p.end], p.base, self.secret)
            });
            if let (Some(&Some(a)), Some(&Some(b))) = (bytes.get(from), bytes.get(to))
                && self.buf.is_boundary(a)
                && self.buf.is_boundary(b)
            {
                self.buf.replacements.push((e.order, a.min(b)..a.max(b)));
            }
        }
        true
    }

    fn replacement(&mut self, order: usize) -> Option<Range<usize>> {
        let (_, range) = self.buf.replacements.pop_if(|(at, _)| *at == order)?;
        // an adjacent edit can join clusters across an old boundary.
        (self.buf.is_boundary(range.start) && self.buf.is_boundary(range.end)).then_some(range)
    }

    /// Applies an input method event. Rejection asks the host to discard its mark.
    pub(super) fn text_event(&mut self, event: &TextEvent, order: usize, cx: &Cx) -> bool {
        let single = cx.style.single_line;
        match event {
            TextEvent::Commit(text) => return self.commit(text, cx),
            TextEvent::CommitReplacing { text, .. } => {
                let Some(range) = self.replacement(order) else {
                    return self.reject_composition(cx.now);
                };
                if self.buf.comp.as_ref() == Some(&range) {
                    return self.commit(text, cx);
                }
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
                let replacement = if replacement.is_some() {
                    let Some(range) = self.replacement(order) else {
                        return self.reject_composition(cx.now);
                    };
                    Some(range)
                } else {
                    None
                };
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
        self.before_edit();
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
        if text.is_empty() && self.buf.comp.is_some() {
            self.cancel(cx.now);
            return false;
        }
        let replaced = self.buf.comp.clone().unwrap_or_else(|| self.buf.range());
        if !self.fits(replaced.len(), text.len()) {
            return self.reject_composition(cx.now);
        }
        let (Some(range), Some(origin)) = (self.buf.comp.take(), self.composition.take()) else {
            self.type_text(text, cx);
            return false;
        };
        let text = super::edit::clean(text, cx.style.single_line);
        self.before_edit();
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
            self.before_edit();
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
        self.before_edit();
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
        let caret = self.buf.snap(range.end);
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

    pub(super) fn mark_fits_window(&self) -> bool {
        self.buf.comp.as_ref().is_none_or(|mark| {
            mark.len() <= WHOLE
                && self.buf.is_boundary(mark.start)
                && self.buf.is_boundary(mark.end)
        })
    }

    /// measuring offscreen paragraphs can move `rect` in text coordinates
    /// without moving the caret on screen. the driver compares the projected
    /// rectangle after layout, even for `Publish::Keep`.
    pub(super) fn publish(&mut self, rect: Rect, generation: Option<u64>) -> Publish {
        let len = self.buf.len();
        let (mut base, mut end) = if len <= WHOLE {
            (0, len)
        } else {
            let head = self.buf.head;
            (
                floor(&self.buf.text, head.saturating_sub(AROUND)),
                floor(&self.buf.text, (head + AROUND).min(len)),
            )
        };
        // a long preedit can extend beyond the normal half-window.
        // slide enough to include the entire accepted mark.
        if let Some(mark) = &self.buf.comp {
            if mark.start < base {
                base = mark.start;
                end = floor(&self.buf.text, base + WHOLE);
            } else if mark.end > end {
                end = mark.end;
                base = floor(&self.buf.text, end.saturating_sub(WHOLE));
            }
        }
        // a window of a masked field starts and ends between clusters, so
        // that its bullets count whole ones
        let (base, end) = if self.secret {
            (self.buf.snap(base), self.buf.snap(end))
        } else {
            (base, end)
        };
        let mut now = Published {
            base,
            end,
            anchor: self.buf.anchor.clamp(base, end),
            head: self.buf.head.clamp(base, end),
            revision: self.revision,
            generation: generation.unwrap_or_default(),
        };
        if let Some(p) = &self.published
            && generation.is_some()
            && *p == now
        {
            return Publish::Keep;
        }
        now.generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
        let text = &self.buf.text[base..end];
        let shown = if self.secret {
            std::iter::repeat_n(super::view::BULLET, text.graphemes(true).count()).collect()
        } else {
            text.to_owned()
        };
        let offset = |at| {
            if self.secret {
                byte_to_bullet(text, at - base)
            } else {
                byte_to_utf16(text, at - base)
            }
        };
        let snapshot = TextSnapshot {
            generation: now.generation,
            mark: self
                .buf
                .comp
                .as_ref()
                .map(|r| (offset(r.start), offset(r.end))),
        };
        let input = TextInput {
            rect: ev_host::Rect {
                x: rect.x,
                y: rect.y,
                width: rect.w,
                height: rect.h,
            },
            text: shown,
            selection: (offset(now.anchor), offset(now.head)),
        };
        self.published = Some(now);
        Publish::New(input, snapshot)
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
