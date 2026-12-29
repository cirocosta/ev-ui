//! Shaping text from pairs that were shaped before.
//!
//! In the bundled Plex faces, what becomes of a [`plain`] character depends
//! only on the one after it: the pair can be kerned, and `fi` is one glyph
//! in Sans. No longer context matters, which the tests below check for
//! every face. So a run whose pairs were all seen needs no font lookups.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use rustybuzz::GlyphBuffer;

/// The codes of the characters are their own. DEL is not a [`plain`]
/// character. As a row it is the ligature, as a column the end of the run.
const LIGATURE: u16 = 0x7f;
const END: u16 = 0x7f;

// the ASCII table has a row and a column for each code up to DEL.
const FIRST: u16 = b' ' as u16;
const SIDE: usize = (END - FIRST + 1) as usize;

// slots for the pairs with another character. a text in one language needs
// one or two thousand. a pair that finds no slot is left to the shaper.
const SLOTS: usize = 8192;
const PROBES: usize = 32;

/// One glyph of a run, in font units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Glyph {
    pub id: u16,
    pub advance: i16,
    pub cluster: u32,
}

/// The pairs of one face. Any thread can add one, and all agree on it.
pub(super) struct Pairs {
    ascii: Box<[AtomicU32]>,
    /// The pair in the high half and its glyph in the low one, so a slot
    /// is written at once.
    others: OnceLock<Box<[AtomicU64]>>,
    slots: usize,
    // Counts only vacant slots successfully claimed; never touches warm lookups.
    remaining: AtomicUsize,
}

impl Default for Pairs {
    fn default() -> Self {
        Self::new(SLOTS)
    }
}

/// Whether a run is only characters that the tables can have.
pub(super) fn plain(text: &str) -> bool {
    text.chars().all(|c| code(c).is_some())
}

/// The code of a character whose glyph only depends on the next one: Latin
/// letters, and marks that have no script. Soft hyphens, joiners, marks that
/// combine and the fraction slash are left to the shaper.
fn code(c: char) -> Option<u16> {
    matches!(c,
        ' '..='~'
        | '\u{a0}'..='\u{ac}'
        | '\u{ae}'..='\u{17f}'
        | '\u{2010}'..='\u{2027}'
        | '\u{2030}'..='\u{203a}'
        | '€' | '™' | '−' | '≈' | '≠' | '≤' | '≥' | '✓'
        | '←'..='↓'
        // box drawing and blocks
        | '\u{2500}'..='\u{259f}')
    .then_some(c as u16)
}

/// The code and the length of the character at `at`, or of the end.
fn read(text: &str, at: usize) -> Option<(u16, usize)> {
    match text.as_bytes().get(at) {
        None => Some((END, 0)),
        Some(&b @ b' '..=b'~') => Some((b.into(), 1)),
        Some(_) => {
            let c = text.get(at..)?.chars().next()?;
            Some((code(c)?, c.len_utf8()))
        }
    }
}

/// The place of a printable ASCII character in the ASCII table.
#[inline]
fn column(byte: u8) -> Option<usize> {
    let at = usize::from(byte.wrapping_sub(b' '));
    (at < SIDE - 1).then_some(at)
}

// zero is a pair that was not seen. no glyph is that: the missing glyph is
// glyph 0, but it has an advance.
#[inline]
fn unpack(packed: u32) -> Option<(u16, i16)> {
    let [a, b, c, d] = packed.to_ne_bytes();
    (packed != 0).then_some((u16::from_ne_bytes([a, b]), i16::from_ne_bytes([c, d])))
}

/// The codes of a character, or the ligature, and of what follows it.
#[derive(Clone, Copy)]
struct Pair(u16, u16);

impl Pair {
    /// Where the ASCII table has the pair, if it does.
    #[inline]
    fn ascii(self) -> Option<usize> {
        let Self(row, next) = self;
        (row <= LIGATURE && next <= END)
            .then(|| usize::from(row - FIRST) * SIDE + usize::from(next - FIRST))
    }

    fn key(self) -> u32 {
        u32::from(self.0) << 16 | u32::from(self.1)
    }
}

impl Pairs {
    /// `slots` is a power of two.
    fn new(slots: usize) -> Self {
        Self {
            ascii: (0..SIDE * SIDE).map(|_| AtomicU32::new(0)).collect(),
            others: OnceLock::new(),
            slots,
            remaining: AtomicUsize::new(slots),
        }
    }

    /// The slots that can have a pair, in order.
    fn probe(&self, key: u32) -> impl Iterator<Item = usize> {
        // the product's high bits depend on the whole key
        let first = (key.wrapping_mul(0x9e37_79b1) >> (32 - self.slots.ilog2())) as usize;
        let last = self.slots - 1;
        (first..first + PROBES).map(move |slot| slot & last)
    }

    fn get(&self, pair: Pair) -> Option<(u16, i16)> {
        let packed = match pair.ascii() {
            Some(at) => self.ascii[at].load(Ordering::Relaxed),
            None => self.other(pair.key())?,
        };
        unpack(packed)
    }

    #[allow(clippy::cast_possible_truncation)] // the halves of a slot
    fn other(&self, key: u32) -> Option<u32> {
        let slots = self.others.get()?;
        for slot in self.probe(key) {
            let found = slots[slot].load(Ordering::Relaxed);
            if (found >> 32) as u32 == key {
                return Some(found as u32);
            }
            if found == 0 {
                break;
            }
        }
        None
    }

    fn set(&self, pair: Pair, (id, advance): (u16, i16)) {
        let ([a, b], [c, d]) = (id.to_ne_bytes(), advance.to_ne_bytes());
        let packed = u32::from_ne_bytes([a, b, c, d]);
        if packed == 0 {
            return;
        }
        if let Some(at) = pair.ascii() {
            self.ascii[at].store(packed, Ordering::Relaxed);
            return;
        }
        // Once every slot is occupied, new non-ASCII pairs always fall back.
        // ASCII admission above stays independent of the bounded table.
        if self.remaining.load(Ordering::Relaxed) == 0 {
            return;
        }
        let key = pair.key();
        let full = u64::from(key) << 32 | u64::from(packed);
        let slots = self
            .others
            .get_or_init(|| (0..self.slots).map(|_| AtomicU64::new(0)).collect());
        for slot in self.probe(key) {
            // look first: a run that finds the table full does this for each
            // of its pairs, every time.
            let mut old = slots[slot].load(Ordering::Relaxed);
            if old == 0 {
                match slots[slot].compare_exchange(0, full, Ordering::Relaxed, Ordering::Relaxed) {
                    Ok(_) => {
                        self.remaining.fetch_sub(1, Ordering::Relaxed);
                        return;
                    }
                    Err(found) => old = found,
                }
            }
            if old == full {
                return;
            }
        }
    }

    /// Passes on the glyphs of the run in order. Returns false at the first
    /// character or pair that needs the shaper.
    #[allow(clippy::cast_possible_truncation)] // the caller checks the run's length
    pub(super) fn shape(&self, text: &str, mut push: impl FnMut(Glyph)) -> bool {
        let bytes = text.as_bytes();
        let mut at = 0;
        while at < bytes.len() {
            // ASCII first. the column of a character is the row of the next.
            let mut row = column(bytes[at]);
            while let Some(from) = row {
                row = match bytes.get(at + 1) {
                    Some(&next) => column(next),
                    None => Some(SIDE - 1),
                };
                let Some(next) = row else {
                    break;
                };
                let packed = self.ascii[from * SIDE + next].load(Ordering::Relaxed);
                let Some((id, advance)) = unpack(packed) else {
                    break;
                };
                push(Glyph {
                    id,
                    advance,
                    cluster: at as u32,
                });
                at += 1;
                if at == bytes.len() {
                    return true;
                }
            }
            let (Some((id, advance)), len) = self.step(text, at) else {
                return false;
            };
            push(Glyph {
                id,
                advance,
                cluster: at as u32,
            });
            at += len;
        }
        true
    }

    /// The glyph at `at` and the length of its text: any character with a
    /// code, or the ligature.
    #[inline(never)]
    fn step(&self, text: &str, at: usize) -> (Option<(u16, i16)>, usize) {
        let glyph = |row, len| {
            let (next, _) = read(text, at + len)?;
            self.get(Pair(row, next))
        };
        let Some((row, len)) = read(text, at) else {
            return (None, 0);
        };
        match glyph(row, len) {
            None if text.as_bytes()[at..].starts_with(b"fi") => (glyph(LIGATURE, 2), 2),
            found => (found, len),
        }
    }

    /// Keeps the pairs of a [`plain`] run that the shaper did.
    pub(super) fn learn(&self, text: &str, shaped: &GlyphBuffer) {
        let glyphs = shaped.glyph_infos();
        let mut last = None;
        for (i, (glyph, pos)) in glyphs.iter().zip(shaped.glyph_positions()).enumerate() {
            let at = glyph.cluster as usize;
            let end = glyphs.get(i + 1).map_or(text.len(), |g| g.cluster as usize);
            // a character that the face does not have can become a letter
            // and a mark. neither glyph is the character.
            let alone = last.replace(at) != Some(at);
            let mut chars = text.get(at..end).unwrap_or_default().chars();
            let row = match (chars.next(), chars.next(), chars.next()) {
                (Some('f'), Some('i'), None) => Some(LIGATURE),
                (Some(c), None, _) => code(c),
                _ => None,
            };
            let next = read(text, end).map(|(next, _)| next);
            if let (true, Some(row), Some(next)) = (alone, row, next)
                && let (Ok(id), Ok(advance)) = (glyph.glyph_id.try_into(), pos.x_advance.try_into())
                && (pos.x_offset, pos.y_offset) == (0, 0)
            {
                self.set(Pair(row, next), (id, advance));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use rustybuzz::UnicodeBuffer;

    use super::*;
    use crate::text::LinuxShaper;

    const MARKS: &str = "éœł\u{a0}«’…—•✓─";

    /// The characters of the ASCII table.
    fn ascii() -> impl Iterator<Item = char> + Clone {
        ' '..='~'
    }

    /// Every ordered pair of `chars`, and what can follow `fi`.
    fn pairs(chars: impl Iterator<Item = char> + Clone) -> impl Iterator<Item = String> {
        let all = chars.clone();
        let ligatures = chars.clone().flat_map(|c| ['f', 'i', c]).collect();
        chars
            .map(move |a| all.clone().flat_map(|b| [a, b]).chain([a]).collect())
            .chain([ligatures, "fi".into()])
    }

    fn shaped(face: &rustybuzz::Face, text: &str) -> GlyphBuffer {
        let mut buffer = UnicodeBuffer::new();
        buffer.push_str(text);
        rustybuzz::shape(face, &[], buffer)
    }

    // the shaper's glyphs of a run, if the table can hold them all.
    fn wanted(face: &rustybuzz::Face, text: &str) -> Option<Vec<Glyph>> {
        let shaped = shaped(face, text);
        let mut last = None;
        shaped
            .glyph_infos()
            .iter()
            .zip(shaped.glyph_positions())
            .map(|(glyph, pos)| {
                let split = last.replace(glyph.cluster) == Some(glyph.cluster);
                let moved = (pos.x_offset, pos.y_offset) != (0, 0);
                (!split && !moved).then(|| Glyph {
                    id: glyph.glyph_id.try_into().unwrap(),
                    advance: pos.x_advance.try_into().unwrap(),
                    cluster: glyph.cluster,
                })
            })
            .collect()
    }

    // the table knows every pair of the run, and gives the shaper's glyphs.
    // it knows no run that the shaper splits or moves.
    fn check(table: &Pairs, face: &rustybuzz::Face, text: &str) {
        let mut got = Vec::new();
        let known = table.shape(text, |glyph| got.push(glyph));
        assert_eq!(known.then_some(got), wanted(face, text), "{text:?}");
    }

    // teach each pair once. nothing is learned from the runs under test, so
    // they can't correct a pair that a longer context changes.
    fn taught(face: &rustybuzz::Face, slots: usize, runs: impl Iterator<Item = String>) -> Pairs {
        let table = Pairs::new(slots);
        for text in runs {
            table.learn(&text, &shaped(face, &text));
        }
        table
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
        let alphabets: [Vec<char>; 5] = [
            ascii().collect(),
            "ffi ilt.jAVTo".chars().collect(),
            (' '..='@').collect(),
            ascii().chain(MARKS.chars()).collect(),
            "fi lTVA".chars().chain(MARKS.chars()).collect(),
        ];
        let runs: Vec<String> = (0..700)
            .map(|i| {
                let alphabet = &alphabets[i % alphabets.len()];
                let count = u32::try_from(alphabet.len()).unwrap();
                (0..=random(60))
                    .map(|_| alphabet[random(count) as usize])
                    .collect()
            })
            .collect();
        for font in &LinuxShaper::new().faces {
            let face = &font.face;
            let all = || pairs(ascii().chain(MARKS.chars()));
            let table = taught(face, SLOTS, all());
            for text in all().chain(runs.iter().cloned()) {
                assert!(table.shape(&text, |_| {}), "{text:?}");
                check(&table, face, &text);
            }
            for text in [
                "a\tb",
                "a\u{7f}b",
                "\u{7f}",
                "\u{4f60}",
                "a\n",
                "e\u{301}",
                "a\u{ad}b",
                "1\u{2044}2",
            ] {
                assert!(!table.shape(text, |_| {}), "{text:?}");
                assert!(!plain(text), "{text:?}");
            }
        }
    }

    #[test]
    fn a_full_table_leaves_pairs_to_the_shaper() {
        let face = &LinuxShaper::new().faces[0].face;
        let runs: Vec<_> = pairs(MARKS.chars()).collect();
        let table = taught(face, 32, runs.iter().cloned());
        let mut known = 0;
        let two = |a: char| {
            MARKS
                .chars()
                .map(move |b| [a, b].iter().collect::<String>())
        };
        for text in MARKS.chars().flat_map(two) {
            let mut got = Vec::new();
            if table.shape(&text, |glyph| got.push(glyph)) {
                assert_eq!(Some(got), wanted(face, &text), "{text:?}");
                known += 1;
            }
        }
        // some of the pairs fit, and no slot is left
        assert!(known > 0);
        let slots = table.others.get().unwrap().iter();
        assert!(slots.clone().all(|slot| slot.load(Ordering::Relaxed) != 0));
        assert_eq!(table.remaining.load(Ordering::Relaxed), 0);
        // Saturation must not disable learning ASCII pairs.
        let pair = Pair(u16::from(b'A'), u16::from(b'V'));
        table.set(pair, (1, 2));
        assert_eq!(table.get(pair), Some((1, 2)));
    }

    #[test]
    fn concurrent_insertions_count_only_vacant_slots() {
        let table = Pairs::new(32);
        let pair = Pair(0xe9, 0xf1);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for _ in 0..100 {
                        table.set(pair, (1, 2));
                    }
                });
            }
        });
        assert_eq!(table.get(pair), Some((1, 2)));
        assert_eq!(table.remaining.load(Ordering::Relaxed), 31);
    }

    // run it in release after a change to the fonts or to Rustybuzz.
    #[test]
    #[ignore = "shapes every run of three characters in each face, for minutes"]
    fn taught_pairs_shape_every_run_of_three_characters() {
        let all: Vec<char> = (0..u16::MAX)
            .filter_map(|c| char::from_u32(c.into()))
            .filter(|&c| code(c).is_some())
            .collect();
        for font in &LinuxShaper::new().faces {
            let table = &taught(&font.face, 1 << 20, pairs(all.iter().copied()));
            let next = std::sync::atomic::AtomicUsize::new(0);
            std::thread::scope(|scope| {
                for _ in 0..std::thread::available_parallelism().unwrap().get() {
                    let face = font.face.clone();
                    let (all, next) = (&all, &next);
                    scope.spawn(move || {
                        while let Some(&a) = all.get(next.fetch_add(1, Ordering::Relaxed)) {
                            for &b in all {
                                // the pair by itself, then in the middle of
                                // a run and before each other character.
                                check(table, &face, &String::from_iter([a, b]));
                                let run: String = all.iter().flat_map(|&c| [a, b, c]).collect();
                                check(table, &face, &run);
                            }
                        }
                    });
                }
            });
        }
    }
}
