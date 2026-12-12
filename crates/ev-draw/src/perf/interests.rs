//! Four windows replace their visible interests while a worker publishes
//! unrelated glyphs. Measure one window's 128 registrations or the worker's
//! 128 completions. Each sample starts at the same barrier.

use std::sync::{Arc, Barrier};

use ev_gauge::{Run, measure};

use crate::atlas::{Atlas, GlyphKey, GlyphMiss};
use crate::text::FontId;

const WINDOWS: u32 = 4;
const KEYS: u32 = 128;
const FRAMES: u32 = 300;

fn key(glyph: u32) -> GlyphKey {
    GlyphKey {
        font: FontId(0),
        glyph,
        size_q: 40,
        subpixel: 0,
    }
}

// Nest the claims to hold real cells without starting 512 producer threads.
fn hold(atlas: &Atlas, keys: &[GlyphKey], work: &mut dyn FnMut()) {
    if let Some((first, rest)) = keys.split_first() {
        atlas.glyph(*first, &mut |_| hold(atlas, rest, work));
    } else {
        work();
    }
}

pub(super) fn windows<const SHARED: bool, const COMPLETIONS: bool>(run: &mut Run) {
    let atlas = &Atlas::default();
    let phase = &Barrier::new(WINDOWS as usize + 1);
    std::thread::scope(|scope| {
        let mut windows = Vec::new();
        for window in 0..WINDOWS {
            windows.push(scope.spawn(move || {
                let start = if SHARED { 0 } else { window * KEYS };
                let keys: Vec<_> = (start..start + KEYS).map(key).collect();
                let mut samples = Vec::with_capacity(FRAMES as usize);
                let owned = if SHARED && window != 0 {
                    &[][..]
                } else {
                    &keys
                };
                hold(atlas, owned, &mut || {
                    for _ in 0..FRAMES {
                        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
                        phase.wait();
                        let ((), sample) = measure(|| {
                            for &key in &keys {
                                let Err(GlyphMiss::Pending(receipt)) =
                                    atlas.try_glyph_entry(key, &mut 0, &mut |_| unreachable!())
                                else {
                                    unreachable!("the producers are held");
                                };
                                receipt.wake_when_ready(&wake);
                            }
                        });
                        samples.push(sample);
                        phase.wait();
                    }
                });
                samples
            }));
        }
        for frame in 0..FRAMES {
            let start = (WINDOWS + frame) * KEYS;
            phase.wait();
            let ((), sample) = measure(|| {
                for glyph in start..start + KEYS {
                    atlas.glyph(key(glyph), &mut |_| {});
                }
            });
            if COMPLETIONS {
                run.record(sample);
            }
            phase.wait();
        }
        for window in windows {
            let samples = window.join().unwrap();
            if !COMPLETIONS {
                for sample in samples {
                    run.record(sample);
                }
            }
        }
    });
}
