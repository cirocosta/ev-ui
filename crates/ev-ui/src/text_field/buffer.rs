//! The text of a field and its selection.
//!
//! The text is one `String` edited by byte range. A composer draft is
//! kilobytes, so a range replacement costs O(len) for the move of the
//! tail, plus O(range) for the edit itself, and finding a neighbouring
//! grapheme cluster costs O(cluster). A 64 KiB replacement moves 64 KiB
//! once (a few microseconds); the layout, not the buffer, is what must
//! not grow with the text (see `view`).
//!
//! Positions are byte offsets. After every operation the selection's
//! offsets sit on grapheme cluster boundaries: an offset inside a cluster
//! (or inside a character) snaps to the start of that cluster. The one
//! exception is the inside of a composition, where the input method owns
//! the selection and character boundaries are what holds.

use std::ops::Range;

use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

use crate::text_boundaries;

/// The text, the selection as (anchor, head), and the marked range.
#[derive(Clone, Debug, Default)]
pub(crate) struct Buffer {
    pub text: String,
    pub anchor: usize,
    pub head: usize,
    /// The marked text of an input method, inside `text`.
    pub comp: Option<Range<usize>>,
    /// named replacements still to come, in reverse event order. only
    /// offsets survive decoding, including for a masked field.
    pub(super) replacements: Vec<(usize, Range<usize>)>,
    /// bytes at each end untouched since the last layout
    pub(super) unchanged: Option<Unchanged>,
    /// first visible byte and its screen offset at the start of a batch.
    /// an edit above it moves the byte along with the text.
    pub(super) visible: Option<(usize, f32)>,
}

/// Common ends compose across a batch without keeping an edit history.
/// The prefix is measured from the start and the suffix from the end,
/// so neither needs rebasing when the edit changes the buffer length.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Unchanged {
    pub prefix: usize,
    pub suffix: usize,
}

impl Unchanged {
    pub fn exclude(&mut self, range: &Range<usize>, len: usize) {
        self.prefix = self.prefix.min(range.start);
        self.suffix = self.suffix.min(len - range.end);
    }
}

/// What a word move or a word delete walks over.
fn is_word_like(segment: &str) -> bool {
    segment
        .chars()
        .any(|c| !(c.is_whitespace() || c.is_ascii_punctuation()))
}

impl Buffer {
    pub fn len(&self) -> usize {
        self.text.len()
    }

    /// The selection as an ordered range.
    pub fn range(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    pub fn is_boundary(&self, at: usize) -> bool {
        if at == 0 || at == self.text.len() {
            return true;
        }
        if at > self.text.len() || !self.text.is_char_boundary(at) {
            return false;
        }
        GraphemeCursor::new(at, self.text.len(), true)
            .is_boundary(&self.text, 0)
            .unwrap_or(true)
    }

    /// The start of the cluster `at` is in; `at` past the end clamps.
    pub fn snap(&self, at: usize) -> usize {
        let mut at = at.min(self.text.len());
        if self.is_boundary(at) {
            return at;
        }
        while !self.text.is_char_boundary(at) {
            at -= 1;
        }
        if self.is_boundary(at) {
            return at;
        }
        self.prev(at)
    }

    /// The boundary before `at`; 0 stays 0.
    pub fn prev(&self, at: usize) -> usize {
        let at = at.min(self.text.len());
        GraphemeCursor::new(at, self.text.len(), true)
            .prev_boundary(&self.text, 0)
            .ok()
            .flatten()
            .unwrap_or(0)
    }

    /// The boundary after `at`; the end stays the end.
    pub fn next(&self, at: usize) -> usize {
        let at = at.min(self.text.len());
        GraphemeCursor::new(at, self.text.len(), true)
            .next_boundary(&self.text, 0)
            .ok()
            .flatten()
            .unwrap_or(self.text.len())
    }

    /// The end of the next word after `at`, skipping whitespace and
    /// punctuation first, as Option-Right does on macOS.
    pub fn next_word(&self, at: usize) -> usize {
        let at = self.snap(at);
        let mut end = at;
        for (i, segment) in self.text[at..].split_word_bound_indices() {
            end = at + i + segment.len();
            if is_word_like(segment) {
                return end;
            }
        }
        end
    }

    /// The start of the word before `at`, skipping whitespace and
    /// punctuation first, as Option-Left does on macOS.
    pub fn prev_word(&self, at: usize) -> usize {
        let at = self.snap(at);
        let mut start = at;
        for (i, segment) in self.text[..at].split_word_bound_indices().rev() {
            start = i;
            if is_word_like(segment) {
                return start;
            }
        }
        start
    }

    /// The word, or the run of spaces or punctuation, that `at` is in:
    /// what a double click selects. At the end of the text it is the
    /// last one.
    pub fn word_at(&self, at: usize) -> Range<usize> {
        text_boundaries::word(&self.text, self.snap(at))
    }

    /// Where the paragraph (hard line) containing `at` starts.
    pub fn paragraph_start(&self, at: usize) -> usize {
        text_boundaries::line_start(&self.text, at.min(self.text.len()))
    }

    /// Where the paragraph containing `at` ends, before its newline.
    pub fn paragraph_end(&self, at: usize) -> usize {
        text_boundaries::line_end(&self.text, at.min(self.text.len()))
    }

    /// The paragraph containing `at` with its newline, what a triple
    /// click selects.
    pub fn paragraph_at(&self, at: usize) -> Range<usize> {
        let start = self.paragraph_start(at);
        let end = (self.paragraph_end(at) + 1).min(self.text.len());
        start..end
    }

    /// Replaces `range` with `with` and moves nothing else: the caller
    /// sets the selection.
    pub fn splice(&mut self, range: Range<usize>, with: &str) {
        // an insertion at the first visible byte belongs on that row.
        // a full replacement has no old viewport to preserve.
        if range.start == 0 && range.end == self.len() {
            self.visible = None;
        } else if let Some((at, _)) = &mut self.visible
            && range.start < *at
        {
            *at = if range.end <= *at {
                *at - range.len() + with.len()
            } else {
                range.start
            };
        }
        // keep insertions at either edge outside the named bytes. an edit
        // inside them makes the original range ambiguous, so drop it.
        self.replacements.retain_mut(|(_, named)| {
            if range.end <= named.start {
                named.start = named.start - range.len() + with.len();
                named.end = named.end - range.len() + with.len();
                true
            } else {
                range.start >= named.end
            }
        });
        let len = self.len();
        self.unchanged
            .get_or_insert(Unchanged {
                prefix: len,
                suffix: len,
            })
            .exclude(&range, len);
        self.text.replace_range(range, with);
    }

    /// Puts both ends of the selection on boundaries.
    pub fn snap_selection(&mut self) {
        self.anchor = self.snap(self.anchor);
        self.head = self.snap(self.head);
    }

    /// The text of `range`, clamped to character boundaries.
    pub fn slice(&self, range: Range<usize>) -> &str {
        self.text.get(range).unwrap_or("")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buf(text: &str) -> Buffer {
        Buffer {
            text: text.to_owned(),
            ..Buffer::default()
        }
    }

    #[test]
    fn graphemes_stay_whole() {
        // e + combining acute, a family emoji, a flag, a CJK character
        let b =
            buf("e\u{301}\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}\u{1f1e9}\u{1f1ea}\u{4e2d}");
        let mut at = 0;
        let mut seen = vec![0];
        while at < b.len() {
            at = b.next(at);
            seen.push(at);
        }
        assert_eq!(seen, vec![0, 3, 21, 29, 32]);
        for w in seen.windows(2).rev() {
            assert_eq!(b.prev(w[1]), w[0]);
        }
        assert_eq!(b.snap(1), 0);
        assert_eq!(b.snap(5), 3);
        assert_eq!(b.snap(99), 32);
    }

    #[test]
    fn words_skip_spaces_and_punctuation() {
        let b = buf("hello,  world! foo");
        assert_eq!(b.next_word(0), 5);
        assert_eq!(b.next_word(5), 13);
        assert_eq!(b.next_word(13), 18);
        assert_eq!(b.prev_word(18), 15);
        assert_eq!(b.prev_word(15), 8);
        assert_eq!(b.prev_word(8), 0);
        assert_eq!(b.prev_word(0), 0);
        assert_eq!(b.next_word(18), 18);
    }

    #[test]
    fn word_and_paragraph_at() {
        let b = buf("one two\nthree");
        assert_eq!(b.word_at(1), 0..3);
        assert_eq!(b.word_at(3), 3..4);
        assert_eq!(b.word_at(13), 8..13);
        assert_eq!(b.paragraph_at(2), 0..8);
        assert_eq!(b.paragraph_at(9), 8..13);
        assert_eq!(buf("").paragraph_at(0), 0..0);
    }
}
