use std::ops::Range;
use std::sync::{Arc, Weak};

use ev_draw::text::Shaped;
use unicode_segmentation::UnicodeSegmentation;

pub(crate) fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |i| i + 1)
}

pub(crate) fn line_end(text: &str, at: usize) -> usize {
    text[at..].find('\n').map_or(text.len(), |i| at + i)
}

/// The word or other Unicode segment at the hit. Work within its logical
/// line, where a soft wrap and the joins between styles have no effect.
pub(crate) fn word(text: &str, at: usize) -> Range<usize> {
    word_in(text, line_start(text, at)..line_end(text, at), at)
}

fn word_in(text: &str, line: Range<usize>, at: usize) -> Range<usize> {
    scan_word(text, line, at, |_| {})
}

fn scan_word(
    text: &str,
    line: Range<usize>,
    at: usize,
    mut boundary: impl FnMut(usize),
) -> Range<usize> {
    let base = line.start;
    let mut range = base..base;
    for (offset, segment) in text[line].split_word_bound_indices() {
        let start = base + offset;
        boundary(start);
        range = start..start + segment.len();
        if at < range.end {
            break;
        }
    }
    range
}

/// Recent restart points within one oversized logical line. Offsets are
/// relative to that line, and zero is always a known boundary.
#[derive(Default)]
struct OversizedWords {
    starts: [usize; 4],
    last: Range<usize>,
}

impl OversizedWords {
    const SPACING: usize = 4096;

    fn at(&mut self, line: &str, at: usize) -> Range<usize> {
        if self.last.contains(&at) || at == line.len() && self.last.end == at {
            return self.last.clone();
        }
        let nearest = self
            .starts
            .iter()
            .rev()
            .copied()
            .find(|&start| start <= at)
            .unwrap_or(0);
        let restart = if self.last.end <= at {
            nearest.max(self.last.end)
        } else {
            nearest
        };
        if restart == 0 {
            self.starts.fill(0);
        }
        let newest = self.starts.len() - 1;
        let mut next = self.starts[newest] + Self::SPACING;
        // Only restart at offsets produced by forward segmentation. Keep
        // the full line end for the iterator's Unicode lookahead.
        self.last = scan_word(line, restart..line.len(), at, |start| {
            if start >= next {
                self.starts.rotate_left(1);
                self.starts[newest] = start;
                next = start + Self::SPACING;
            }
        });
        self.last.clone()
    }
}

/// Index only the touched long line during a word drag. The weak key
/// distinguishes shaped sources without keeping their glyphs or text alive.
#[derive(Default)]
pub(crate) struct WordLine {
    shape: Weak<Shaped>,
    line: Range<usize>,
    ends: Vec<u32>,
    oversized: OversizedWords,
}

impl WordLine {
    const MIN_BYTES: usize = 4096;
    const MAX_BYTES: usize = 1 << 20;

    pub(crate) fn at(&mut self, shaped: &Arc<Shaped>, at: usize) -> Option<Range<usize>> {
        let text = shaped.source()?;
        if self.shape.as_ptr() != Arc::as_ptr(shaped)
            || !(self.line.start..=self.line.end).contains(&at)
        {
            let line = line_start(text, at)..line_end(text, at);
            if line.len() > Self::MAX_BYTES {
                self.oversized = OversizedWords::default();
            } else {
                // small moves near the start need only a short forward walk.
                if at - line.start < Self::MIN_BYTES {
                    return Some(word_in(text, line, at));
                }
                self.ends.clear();
                self.ends
                    .extend(text[line.clone()].split_word_bound_indices().map(
                        |(offset, segment)| {
                            u32::try_from(offset + segment.len()).expect("bounded line index")
                        },
                    ));
            }
            self.shape = Arc::downgrade(shaped);
            self.line = line;
        }
        let at = at - self.line.start;
        if self.line.len() > Self::MAX_BYTES {
            let range = self.oversized.at(&text[self.line.clone()], at);
            return Some(self.line.start + range.start..self.line.start + range.end);
        }
        let index = self
            .ends
            .partition_point(|&end| end as usize <= at)
            .min(self.ends.len() - 1);
        let start = index.checked_sub(1).map_or(0, |prior| self.ends[prior]) as usize;
        Some(self.line.start + start..self.line.start + self.ends[index] as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ev_draw::color::Paint;
    use ev_draw::text::{FixedShaper, FontId, ShapeCache, StyleRun, TextStyle};

    fn shape(cache: &ShapeCache, text: &str) -> Arc<Shaped> {
        cache.shape(
            &FixedShaper,
            text,
            &[StyleRun {
                len: u32::try_from(text.len()).unwrap(),
                style: TextStyle {
                    font: FontId(0),
                    size: 10.0,
                    line_height: 12.0,
                    paint: Paint::indexed(1),
                    underline: false,
                    strike: false,
                    background: None,
                },
            }],
        )
    }

    #[test]
    fn a_cached_word_drag_preserves_unicode_boundaries_across_lines_and_sources() {
        let suffixes = ["foo_bar  e\u{301} foo.txt 👨‍👩‍👧 🇨🇭🇺🇸🇫🇷 can't", "a.b  中文"];
        let prefix = "word ".repeat(900);
        let mut words = WordLine::default();
        for suffix in suffixes.into_iter().chain(suffixes.into_iter().rev()) {
            let text = format!("{prefix}{suffix}\n{prefix}{suffix}");
            let cache = ShapeCache::new(0);
            let shaped = shape(&cache, &text);
            let mut nearby = WordLine::default();
            assert_eq!(nearby.at(&shaped, 1), Some(0..4));
            assert_eq!(nearby.ends, [] as [u32; 0]);
            for start in [prefix.len(), text.len() - suffix.len(), prefix.len()] {
                for at in suffix
                    .char_indices()
                    .map(|(offset, _)| start + offset)
                    .chain(std::iter::once(start + suffix.len()))
                {
                    assert_eq!(words.at(&shaped, at), Some(word(&text, at)), "byte {at}");
                }
            }
        }
    }

    #[test]
    fn oversized_restarts_preserve_forward_unicode_ranges() {
        assert!(std::mem::size_of::<OversizedWords>() <= 48);
        let mixed = "e\u{301} 👩\u{200d}💻 א\u{5f4}ב 3,456.7 中文 can't ";
        for pairs in [1024, 1025] {
            let mut line = String::from("\u{301}\u{200e}\u{200d}");
            let flags_at = line.len();
            // interleave Extend and Format across even and odd RI runs.
            for index in 0..pairs {
                line.push(['🇦', '🇧', '🇨'][index % 3]);
                if index % 2 == 0 {
                    line.push_str("\u{301}\u{200e}");
                }
            }
            let flags_end = line.len();
            line.push(' ');
            line.push_str(&mixed.repeat(260));
            let segments: Vec<_> = line.split_word_bound_indices().collect();
            let expected = |at: usize| {
                let hi = segments.partition_point(|(start, _)| *start <= at);
                let (start, segment) = segments[hi - 1];
                start..start + segment.len()
            };
            let flag_units = segments
                .iter()
                .filter(|(start, _)| (*start >= flags_at) && (*start < flags_end))
                .count();
            assert_eq!(flag_units, pairs.div_ceil(2));

            let mut cached = OversizedWords::default();
            for at in [flags_end, line.len(), flags_at, flags_end, line.len()] {
                assert_eq!(cached.at(&line, at), expected(at));
                for start in cached.starts {
                    let index = segments
                        .binary_search_by_key(&start, |(offset, _)| *offset)
                        .expect("checkpoint is a forward word boundary");
                    assert!(
                        line[start..]
                            .split_word_bounds()
                            .eq(segments[index..].iter().map(|(_, word)| *word))
                    );
                    let previous = line[..start]
                        .char_indices()
                        .next_back()
                        .map_or(0, |(offset, _)| offset);
                    let next = start + line[start..].chars().next().unwrap().len_utf8();
                    for probe in [next, start, previous, start, next] {
                        assert_eq!(cached.at(&line, probe), expected(probe));
                    }
                }
            }
        }
    }

    #[test]
    fn oversized_drag_memoizes_a_giant_word_and_retires_its_source() {
        let token = "𐐀".repeat(WordLine::MAX_BYTES / 4 + 1);
        let first = format!("{token} e\u{301}");
        let text = format!("{first}\n{token} 🇨🇭");
        let cache = ShapeCache::new(0);
        let shaped = shape(&cache, &text);
        let mut words = WordLine::default();
        assert_eq!(words.at(&shaped, token.len() - 4), Some(0..token.len()));
        assert_eq!(words.at(&shaped, 4), Some(0..token.len()));
        assert_eq!(words.oversized.last, 0..token.len());
        assert!(
            words.ends.is_empty(),
            "oversized lines never allocate a dense index"
        );
        assert_eq!(
            words.at(&shaped, first.len()),
            Some(token.len() + 1..first.len())
        );
        assert_eq!(
            words.at(&shaped, text.len() - 8),
            Some(text.len() - 8..text.len())
        );
        assert_eq!(
            words.at(&shaped, text.len()),
            Some(text.len() - 8..text.len())
        );
        assert_eq!(words.line, first.len() + 1..text.len());
        let old = Arc::downgrade(&shaped);
        drop(shaped);
        assert!(old.upgrade().is_none(), "the drag only holds a weak source");
        assert_eq!(words.at(&shape(&cache, "new text"), 0), Some(0..3));
    }
}
