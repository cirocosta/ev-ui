//! Shaping: one `CTLine` per call, walked run by run.

use std::cell::RefCell;
use std::ptr::{self, NonNull};

use objc2_core_foundation::{
    CFAttributedString, CFIndex, CFMutableAttributedString, CFRange, CFRetained, CFString,
    CFStringBuiltInEncodings, CGPoint, CGSize,
};
use objc2_core_text::{CTFont, CTLine, CTRun, kCTFontAttributeName};

use super::fonts::{Fonts, Sized};
use crate::text::{FontId, ShapedGlyph, StyleRun};

/// Buffers reused by every call on a thread, so a call allocates only
/// inside CoreText.
#[derive(Default)]
struct Scratch {
    /// UTF-16 index -> byte offset, for text that is not ASCII.
    map: Vec<u32>,
    /// Byte offset where each style run starts.
    starts: Vec<u32>,
    sized: Vec<Sized>,
    glyphs: Vec<u16>,
    positions: Vec<CGPoint>,
    advances: Vec<CGSize>,
    indices: Vec<CFIndex>,
}

thread_local! {
    static SCRATCH: RefCell<Scratch> = RefCell::default();
}

/// A byte count as an offset; text beyond 4 GiB is not shaped.
fn offset(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn index(n: usize) -> CFIndex {
    CFIndex::try_from(n).unwrap_or(CFIndex::MAX)
}

/// Appends the glyphs of `text` to `out`. See the module docs of
/// `coretext` for the contract.
pub(super) fn shape(fonts: &Fonts, text: &str, runs: &[StyleRun], out: &mut Vec<ShapedGlyph>) {
    if text.is_empty() || runs.is_empty() {
        return;
    }
    SCRATCH.with(|cell| {
        // nothing in a call re-enters this function, so the borrow is
        // free; if it ever is not, shape with fresh buffers
        match cell.try_borrow_mut() {
            Ok(mut buffers) => shape_with(&mut buffers, fonts, text, runs, out),
            Err(_) => shape_with(&mut Scratch::default(), fonts, text, runs, out),
        }
    });
}

fn shape_with(
    buffers: &mut Scratch,
    fonts: &Fonts,
    text: &str,
    runs: &[StyleRun],
    out: &mut Vec<ShapedGlyph>,
) {
    let ascii = text.is_ascii();
    if !ascii {
        buffers.map.clear();
        for (at, c) in text.char_indices() {
            for _ in 0..c.len_utf16() {
                buffers.map.push(offset(at));
            }
        }
        buffers.map.push(offset(text.len()));
    }

    // style runs clipped to the text; the last one reaches its end, so
    // a run list that does not add up still shapes every byte
    buffers.starts.clear();
    buffers.sized.clear();
    let mut at = 0u32;
    for (i, run) in runs.iter().enumerate() {
        buffers.starts.push(at);
        at = if i + 1 == runs.len() {
            offset(text.len())
        } else {
            at.saturating_add(run.len).min(offset(text.len()))
        };
        buffers
            .sized
            .push(fonts.sized(run.style.font, run.style.size));
    }

    if let Some(line) = line_for(buffers, text, ascii) {
        // SAFETY: `line` is live; the array it returns is retained here.
        let owned = unsafe { line.glyph_runs() };
        // SAFETY: CTLine's run array holds CTRun objects.
        let glyph_runs = unsafe { owned.cast_unchecked::<CTRun>() };
        let mut pen = 0.0f64;
        let mut hint = 0usize;
        for i in 0..glyph_runs.len() {
            // SAFETY: `i` is below the array's length, and the run is
            // retained by the array, which `owned` keeps alive.
            let run = unsafe { glyph_runs.get_unchecked(index(i)) };
            emit_run(buffers, fonts, run, ascii, &mut pen, &mut hint, out);
        }
    }
    // release the fonts now, not at the next call
    buffers.sized.clear();
}

/// The `CTLine` for `text` with each style run's font.
fn line_for(buffers: &Scratch, text: &str, ascii: bool) -> Option<CFRetained<CTLine>> {
    // SAFETY: the pointer and length describe `text`, which is valid
    // UTF-8; CoreFoundation copies the bytes.
    let string = unsafe {
        CFString::with_bytes(
            None,
            text.as_ptr(),
            index(text.len()),
            CFStringBuiltInEncodings::EncodingUTF8.0,
            false,
        )
    }?;
    let ends = |i: usize| {
        buffers
            .starts
            .get(i + 1)
            .copied()
            .unwrap_or_else(|| offset(text.len()))
    };
    let single = (0..buffers.starts.len()).all(|i| i == 0 || buffers.starts[i] >= ends(i));
    if single {
        // SAFETY: a string and a dictionary of CoreText attributes.
        let attributed = unsafe {
            CFAttributedString::new(None, Some(&string), Some(&buffers.sized.first()?.attrs))
        }?;
        // SAFETY: a valid attributed string.
        return Some(unsafe { CTLine::with_attributed_string(&attributed) });
    }
    let mutable = CFMutableAttributedString::new(None, 0)?;
    // SAFETY: an empty mutable string takes the whole string at 0.
    unsafe {
        CFMutableAttributedString::replace_string(
            Some(&mutable),
            CFRange::new(0, 0),
            Some(&string),
        );
    }
    for (i, sized) in buffers.sized.iter().enumerate() {
        let (start, end) = (buffers.starts[i], ends(i));
        if end <= start {
            continue;
        }
        // CoreText counts UTF-16 units: where each byte offset falls
        let (from, to) = if ascii {
            (start as usize, end as usize)
        } else {
            (
                buffers.map.partition_point(|&b| b < start),
                buffers.map.partition_point(|&b| b < end),
            )
        };
        // SAFETY: the range lies inside the string set above.
        unsafe {
            CFMutableAttributedString::set_attributes(
                Some(&mutable),
                CFRange::new(index(from), index(to - from)),
                Some(&sized.attrs),
                false,
            );
        }
    }
    // SAFETY: a valid attributed string (a mutable one derefs to it).
    Some(unsafe { CTLine::with_attributed_string(&mutable) })
}

/// A run's values: CoreText's own array when it has one, else a copy of
/// all `len` of them in `buffer`.
///
/// # Safety
///
/// `ptr` is null, or points at `len` values that stay valid for `'a`;
/// `copy` writes `len` values at the pointer it gets.
unsafe fn values<T: Copy>(
    ptr: *const T,
    len: usize,
    zero: T,
    buffer: &mut Vec<T>,
    copy: impl FnOnce(NonNull<T>),
) -> &[T] {
    if ptr.is_null() {
        buffer.clear();
        buffer.resize(len, zero);
        copy(NonNull::from(&mut buffer[0]));
        buffer
    } else {
        // SAFETY: the caller's guarantee about `ptr`.
        unsafe { std::slice::from_raw_parts(ptr, len) }
    }
}

/// Appends one `CTRun`'s glyphs.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // CoreText indices are small and non-negative
fn emit_run(
    buffers: &mut Scratch,
    fonts: &Fonts,
    run: &CTRun,
    ascii: bool,
    pen: &mut f64,
    hint: &mut usize,
    out: &mut Vec<ShapedGlyph>,
) {
    // SAFETY: `run` is live for this call.
    let count = unsafe { run.glyph_count() };
    let Ok(len) = usize::try_from(count) else {
        return;
    };
    if len == 0 {
        return;
    }
    let font = run_font_id(fonts, run);
    let all = CFRange::new(0, 0);

    // SAFETY: each accessor returns a pointer to `len` values owned by the
    // run (valid while `run` is), or null; then the copying form fills
    // `len` values of a buffer sized to match.
    let (glyphs, positions, advances, indices) = unsafe {
        (
            values(run.glyphs_ptr(), len, 0, &mut buffers.glyphs, |to| {
                run.glyphs(all, to);
            }),
            values(
                run.positions_ptr(),
                len,
                CGPoint::ZERO,
                &mut buffers.positions,
                |to| {
                    run.positions(all, to);
                },
            ),
            values(
                run.advances_ptr(),
                len,
                CGSize::ZERO,
                &mut buffers.advances,
                |to| {
                    run.advances(all, to);
                },
            ),
            values(
                run.string_indices_ptr(),
                len,
                0,
                &mut buffers.indices,
                |to| {
                    run.string_indices(all, to);
                },
            ),
        )
    };

    for k in 0..len {
        let unit = indices[k].max(0) as usize;
        let cluster = if ascii {
            offset(unit)
        } else {
            buffers.map[unit.min(buffers.map.len() - 1)]
        };
        // the style run holding the cluster, starting from the last answer
        let starts = &buffers.starts;
        let at = if starts.get(*hint).is_some_and(|&b| b <= cluster)
            && starts.get(*hint + 1).is_none_or(|&b| b > cluster)
        {
            *hint
        } else {
            starts.partition_point(|&b| b <= cluster).saturating_sub(1)
        };
        *hint = at;
        let drift = positions[k].x - *pen;
        *pen += advances[k].width;
        out.push(ShapedGlyph {
            glyph: u32::from(glyphs[k]),
            font,
            cluster,
            advance: advances[k].width as f32,
            // within a run the pen follows the advances; a difference is
            // an adjustment CoreText made, such as a mark's placement
            x_offset: if drift.abs() < 1e-4 {
                0.0
            } else {
                drift as f32
            },
            // CoreText's y points up, the layout's down
            y_offset: if positions[k].y.abs() < 1e-4 {
                0.0
            } else {
                -positions[k].y as f32
            },
            run: u16::try_from(at).unwrap_or(u16::MAX),
        });
    }
}

/// The id of the font CoreText used, which differs
/// from the requested one when it fell back.
fn run_font_id(fonts: &Fonts, run: &CTRun) -> FontId {
    // SAFETY: `run` is live; the key is CoreText's constant.
    let (attributes, key) = unsafe { (run.attributes(), kCTFontAttributeName) };
    // SAFETY: the retained run attributes keep the CTFont under CoreText's
    // font key alive. The borrow stays within identification.
    let font = unsafe {
        attributes
            .value(ptr::from_ref(key).cast())
            .cast::<CTFont>()
            .as_ref()
    };
    font.map_or(FontId(0), |font| fonts.identify(font))
}
