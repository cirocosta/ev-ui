//! Background prepare workers for `draw.metal.atlas_contention`: threads
//! that rasterize a cold, mixed-script corpus through the CoreText shaper
//! into the shared atlas, as prepare threads do while a window scrolls.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::JoinHandle;

use crate::arena::Arena;
use crate::atlas::Atlas;
use crate::chunk::ChunkBuilder;
use crate::color::Paint;
use crate::geom::{Point, Scale, Size};
use crate::text::{CoreTextShaper, FontId, Lines, Shaper, StyleRun, TextStyle, shape};

/// Glyphs per unit of corpus: one chunk of text.
const UNIT_GLYPHS: usize = 24;
/// CJK unified ideographs, U+4E00..=U+9FA5.
const CJK: u32 = 0x9FA5 - 0x4E00 + 1;
/// Emoticons and supplemental symbols: U+1F300..U+1F64F, U+1F900..U+1F9FF.
const EMOJI: u32 = (0x1F64F - 0x1F300 + 1) + (0x1F9FF - 0x1F900 + 1);

const PANGRAM: &str = "The quick brown fox jumps over the lazy dog 0123456789 ";

/// The text and size of unit `n` of the corpus. It cycles through CJK at
/// two sizes, emoji, and Latin at sixty sizes (no size is 10 pt, which
/// the fixture's placeholder glyphs use), so every unit's glyphs are new
/// for a long while: the corpus holds more than 150,000 distinct glyphs.
fn unit(n: usize) -> (String, f32) {
    let step = n / 4;
    let base = step * UNIT_GLYPHS;
    let units = |count: u32, first: u32| {
        (0..UNIT_GLYPHS)
            .filter_map(|i| {
                let at = u32::try_from((base + i) % count as usize).unwrap_or(0);
                char::from_u32(first + at)
            })
            .collect::<String>()
    };
    match n % 4 {
        // two passes over the ideographs, then a third size
        0 | 1 => {
            let pass = base / CJK as usize;
            let size = [13.0, 17.0, 22.0][pass % 3];
            (units(CJK, 0x4E00), size)
        }
        2 => {
            let size = 11.0 + 0.5 * f32::from(u8::try_from(step % 60).unwrap_or(0));
            let start = step % PANGRAM.len();
            let text: String = PANGRAM.chars().cycle().skip(start).take(48).collect();
            (text, size)
        }
        _ => {
            let pass = base / EMOJI as usize;
            // the two emoji blocks, concatenated
            let text: String = (0..UNIT_GLYPHS / 2)
                .filter_map(|i| {
                    let at = u32::try_from((base / 2 + i) % EMOJI as usize).unwrap_or(0);
                    let block = 0x1F64F - 0x1F300 + 1;
                    char::from_u32(if at < block {
                        0x1F300 + at
                    } else {
                        0x1F900 + at - block
                    })
                })
                .collect();
            (text, if pass.is_multiple_of(2) { 16.0 } else { 22.0 })
        }
    }
}

/// Worker threads rasterizing the corpus until [`Workers::stop`].
pub struct Workers {
    stop: Arc<AtomicBool>,
    handles: Vec<JoinHandle<()>>,
}

impl Workers {
    /// Starts `threads` workers that build text chunks into `arena`,
    /// rasterizing every glyph through `shaper` into `atlas`.
    pub fn start(
        threads: usize,
        shaper: &Arc<CoreTextShaper>,
        atlas: &Atlas,
        arena: &Arena,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let next = Arc::new(AtomicUsize::new(0));
        let handles = (0..threads)
            .map(|_| {
                let (stop, next) = (Arc::clone(&stop), Arc::clone(&next));
                let (shaper, atlas, arena) = (Arc::clone(shaper), atlas.clone(), arena.clone());
                std::thread::spawn(move || work(&stop, &next, &shaper, &atlas, &arena))
            })
            .collect();
        Self { stop, handles }
    }

    /// Stops the workers and waits for them.
    pub fn stop(self) {
        self.stop.store(true, Ordering::Relaxed);
        for handle in self.handles {
            let _ = handle.join();
        }
    }
}

fn work(
    stop: &AtomicBool,
    next: &AtomicUsize,
    shaper: &CoreTextShaper,
    atlas: &Atlas,
    arena: &Arena,
) {
    let mut builder = ChunkBuilder::new();
    let font: FontId = shaper.font("system-ui", 400, false);
    while !stop.load(Ordering::Relaxed) {
        let (text, size) = unit(next.fetch_add(1, Ordering::Relaxed));
        let runs = [StyleRun {
            len: u32::try_from(text.len()).unwrap_or(u32::MAX),
            style: TextStyle {
                font,
                size,
                line_height: size * 1.25,
                paint: Paint::indexed(4),
                underline: false,
                strike: false,
                background: None,
            },
        }];
        let layout = Arc::new(shape(shaper, &text, &runs));
        let mut lines = Lines::default();
        layout.wrap(Some(480.0), &mut lines);
        builder.text(
            Point::new(0.0, 0.0),
            &layout,
            &Arc::new(lines),
            shaper,
            atlas,
            Scale(2.0),
        );
        // dropped at once: the point is the rasterization and the upload
        drop(builder.finish(Size::new(480.0, 120.0), arena));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_corpus_is_mixed_and_never_uses_the_fixture_size() {
        let kinds: Vec<(String, f32)> = (0..8).map(unit).collect();
        assert!(
            kinds
                .iter()
                .any(|(t, _)| t.chars().any(|c| c as u32 >= 0x4E00 && (c as u32) < 0xA000))
        );
        assert!(
            kinds
                .iter()
                .any(|(t, _)| t.chars().any(|c| c as u32 >= 0x1F000))
        );
        assert!(
            kinds
                .iter()
                .any(|(t, _)| t.starts_with("The") || t.contains("quick"))
        );
        assert!(
            kinds
                .iter()
                .all(|(t, s)| !t.is_empty() && (*s - 10.0).abs() > 0.1)
        );
    }
}
