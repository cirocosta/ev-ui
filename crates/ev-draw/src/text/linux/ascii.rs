//! Shaping printable ASCII from pairs that were shaped before.
//!
//! In the bundled Plex faces, what becomes of an ASCII character depends
//! only on the one after it: the pair can be kerned, and `fi` is one glyph
//! in Sans. No longer context matters, which the test below checks for
//! every face. So a run whose pairs were all seen needs no font lookups.

use std::sync::atomic::{AtomicU32, Ordering};

use rustybuzz::GlyphBuffer;

// rows are the printable characters and the ligature. columns are the
// printable characters and the end of the run.
const CHARS: usize = 95;
const LIGATURE: usize = CHARS;
const END: usize = CHARS;
const SIDE: usize = CHARS + 1;

/// One glyph of a run, in font units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Glyph {
    pub id: u16,
    pub advance: i16,
    pub cluster: u32,
}

/// The pairs of one face. Any thread can add one, and all agree on it.
pub(super) struct Pairs(Box<[AtomicU32]>);

impl Default for Pairs {
    fn default() -> Self {
        Self((0..SIDE * SIDE).map(|_| AtomicU32::new(0)).collect())
    }
}

/// Whether a run is only characters that the table has.
pub(super) fn printable(text: &str) -> bool {
    text.bytes().all(|b| matches!(b, b' '..=b'~'))
}

fn column(byte: Option<&u8>) -> Option<usize> {
    match byte {
        None => Some(END),
        Some(b' '..=b'~') => byte.map(|&b| usize::from(b - b' ')),
        Some(_) => None,
    }
}

impl Pairs {
    // zero is a pair that was not seen. glyph 0 is the missing glyph, so
    // no known pair packs to it.
    fn get(&self, row: usize, column: usize) -> Option<(u16, i16)> {
        let [a, b, c, d] = self.0[row * SIDE + column]
            .load(Ordering::Relaxed)
            .to_ne_bytes();
        let id = u16::from_ne_bytes([a, b]);
        (id != 0).then_some((id, i16::from_ne_bytes([c, d])))
    }

    /// Passes on the glyphs of the run in order. Returns false at the first
    /// character or pair that needs the shaper.
    pub(super) fn shape(&self, text: &str, mut push: impl FnMut(Glyph)) -> bool {
        let bytes = text.as_bytes();
        let mut at = 0;
        while at < bytes.len() {
            let (Some(row), Some(next)) = (column(bytes.get(at)), column(bytes.get(at + 1))) else {
                return false;
            };
            let (found, len) = match self.get(row, next) {
                None if bytes[at..].starts_with(b"fi") => {
                    let after = column(bytes.get(at + 2));
                    (after.and_then(|after| self.get(LIGATURE, after)), 2)
                }
                found => (found, 1),
            };
            let Some((id, advance)) = found else {
                return false;
            };
            #[allow(clippy::cast_possible_truncation)] // the caller checks the run's length
            push(Glyph {
                id,
                advance,
                cluster: at as u32,
            });
            at += len;
        }
        true
    }

    /// Keeps the pairs of a [`printable`] run that the shaper did.
    pub(super) fn learn(&self, text: &str, shaped: &GlyphBuffer) {
        let bytes = text.as_bytes();
        let glyphs = shaped.glyph_infos();
        for (i, (glyph, pos)) in glyphs.iter().zip(shaped.glyph_positions()).enumerate() {
            let at = glyph.cluster as usize;
            let end = glyphs
                .get(i + 1)
                .map_or(bytes.len(), |g| g.cluster as usize);
            let row = match bytes.get(at..end) {
                Some(b"fi") => LIGATURE,
                Some(&[b]) => usize::from(b - b' '),
                _ => continue,
            };
            let (Some(column), Ok(id), Ok(advance)) = (
                column(bytes.get(end)),
                u16::try_from(glyph.glyph_id),
                i16::try_from(pos.x_advance),
            ) else {
                continue;
            };
            if (pos.x_offset, pos.y_offset) == (0, 0) {
                let ([a, b], [c, d]) = (id.to_ne_bytes(), advance.to_ne_bytes());
                self.0[row * SIDE + column]
                    .store(u32::from_ne_bytes([a, b, c, d]), Ordering::Relaxed);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use rustybuzz::UnicodeBuffer;

    use super::*;
    use crate::text::LinuxShaper;

    // every ordered pair, every last character, and all that can follow `fi`.
    fn all_pairs() -> impl Iterator<Item = String> {
        let printable = || (b' '..=b'~').map(char::from);
        printable()
            .map(move |a| printable().flat_map(|b| [a, b]).collect())
            .chain(printable().map(String::from))
            .chain([
                printable().flat_map(|a| ['f', 'i', a]).collect(),
                "fi".into(),
            ])
    }

    fn shaped(face: &rustybuzz::Face, text: &str) -> GlyphBuffer {
        let mut buffer = UnicodeBuffer::new();
        buffer.push_str(text);
        rustybuzz::shape(face, &[], buffer)
    }

    // the table knows every pair of the run, and gives the shaper's glyphs.
    fn check(pairs: &Pairs, face: &rustybuzz::Face, text: &str) {
        let shaped = shaped(face, text);
        let want: Vec<_> = shaped
            .glyph_infos()
            .iter()
            .zip(shaped.glyph_positions())
            .map(|(glyph, pos)| {
                assert_eq!((pos.x_offset, pos.y_offset), (0, 0), "{text:?}");
                Glyph {
                    id: glyph.glyph_id.try_into().unwrap(),
                    advance: pos.x_advance.try_into().unwrap(),
                    cluster: glyph.cluster,
                }
            })
            .collect();
        let mut got = Vec::new();
        assert!(pairs.shape(text, |glyph| got.push(glyph)), "{text:?}");
        assert_eq!(got, want, "{text:?}");
    }

    // teach each pair once. nothing is learned from the runs under test, so
    // they can't correct a pair that a longer context changes.
    fn taught(face: &rustybuzz::Face) -> Pairs {
        let pairs = Pairs::default();
        for text in all_pairs() {
            pairs.learn(&text, &shaped(face, &text));
        }
        pairs
    }

    #[test]
    fn taught_pairs_shape_a_run_as_the_shaper_does() {
        let mut state = 7_u32;
        let mut random = |below: u32| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 16) % below
        };
        // letters often meet, and so do `f` and `i`. runs without a letter
        // use another shaping plan.
        let alphabets = [
            (b' '..=b'~').collect(),
            b"ffi ilt.jAVTo".to_vec(),
            (b' '..=b'@').collect::<Vec<_>>(),
        ];
        let runs: Vec<String> = (0..600)
            .map(|i| {
                let alphabet = &alphabets[i % alphabets.len()];
                let count = u32::try_from(alphabet.len()).unwrap();
                (0..=random(60))
                    .map(|_| char::from(alphabet[random(count) as usize]))
                    .collect()
            })
            .collect();
        for font in &LinuxShaper::new().faces {
            let pairs = taught(&font.face);
            for text in all_pairs().chain(runs.iter().cloned()) {
                check(&pairs, &font.face, &text);
            }
            for text in ["caf\u{e9}", "a\tb", "\u{4f60}", "a\n"] {
                assert!(!pairs.shape(text, |_| {}), "{text:?}");
            }
        }
    }

    // run it in release after a change to the fonts or to Rustybuzz.
    #[test]
    #[ignore = "shapes all 857,375 runs of three characters in each face"]
    fn taught_pairs_shape_every_run_of_three_characters() {
        std::thread::scope(|scope| {
            for font in &LinuxShaper::new().faces {
                let face = font.face.clone();
                scope.spawn(move || {
                    let pairs = taught(&face);
                    let mut text = String::new();
                    for a in ' '..='~' {
                        for b in ' '..='~' {
                            for c in ' '..='~' {
                                text.clear();
                                text.extend([a, b, c]);
                                check(&pairs, &face, &text);
                            }
                        }
                    }
                });
            }
        });
    }
}
