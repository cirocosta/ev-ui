//! Text shaping for the Linux preview, using Desk's bundled Plex fonts.
//! Leaves fallback fonts, bidi/caret parity, color glyphs and native IME
//! to later integration work. No filesystem scan or system font mutation.

use rustybuzz::ttf_parser::{GlyphId, OutlineBuilder};
use rustybuzz::{Direction, Face, GlyphBuffer, ShapePlan, UnicodeBuffer, script};
use std::cell::Cell;
use std::sync::OnceLock;
use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Transform};

use super::{FontError, FontId, FontMetrics, ShapedGlyph, Shaper, StyleRun};
use crate::atlas::{Bitmap, GlyphKey};
use crate::geom::Rect;

mod pairs;

struct Mask {
    left: i16,
    top: i16,
    width: u16,
    height: u16,
    scale: f32,
    shift: f32,
}

// keep one scratch buffer per shaping thread. long runs never take it,
// so a large paste cannot replace the buffer used for short labels.
const SCRATCH_LIMIT: usize = 1024;
thread_local! {
    static SCRATCH: Cell<Option<UnicodeBuffer>> = const { Cell::new(None) };
}

struct BundledFace {
    face: Face<'static>,
    latin: OnceLock<ShapePlan>,
    neutral: OnceLock<ShapePlan>,
    greek: OnceLock<ShapePlan>,
    cyrillic: OnceLock<ShapePlan>,
    // only once the face shapes a run of plain characters
    pairs: OnceLock<pairs::Pairs>,
}

impl BundledFace {
    fn shape(&self, mut buffer: UnicodeBuffer) -> GlyphBuffer {
        buffer.guess_segment_properties();
        // cache the scripts in the bundled Plex layout tables. these
        // buffers have no language or features. guessing leaves
        // the script unset for digits, punctuation and symbols.
        let (slot, script) = match (buffer.direction(), buffer.script()) {
            (Direction::LeftToRight, script::LATIN) => (&self.latin, Some(script::LATIN)),
            (Direction::LeftToRight, script::GREEK) => (&self.greek, Some(script::GREEK)),
            (Direction::LeftToRight, script::CYRILLIC) => (&self.cyrillic, Some(script::CYRILLIC)),
            (Direction::LeftToRight, script::UNKNOWN) => (&self.neutral, None),
            _ => return rustybuzz::shape(&self.face, &[], buffer),
        };
        let plan =
            slot.get_or_init(|| ShapePlan::new(&self.face, buffer.direction(), script, None, &[]));
        rustybuzz::shape_with_plan(&self.face, plan, buffer)
    }
}

/// Bundled text backend for the Linux preview.
pub struct LinuxShaper {
    faces: Vec<BundledFace>,
}

impl Default for LinuxShaper {
    fn default() -> Self {
        Self::new()
    }
}

impl LinuxShaper {
    /// Parses the internal bundled faces once; their IDs are fixed by order.
    pub fn new() -> Self {
        Self {
            faces: ev_fonts::all()
                .iter()
                .map(|font| BundledFace {
                    face: Face::from_slice(font.data, 0).expect("invalid bundled Plex face"),
                    latin: OnceLock::new(),
                    neutral: OnceLock::new(),
                    greek: OnceLock::new(),
                    cyrillic: OnceLock::new(),
                    pairs: OnceLock::new(),
                })
                .collect(),
        }
    }

    fn face(&self, id: FontId) -> &Face<'static> {
        &self.bundled(id).face
    }

    fn bundled(&self, id: FontId) -> &BundledFace {
        self.faces.get(usize::from(id.0)).unwrap_or(&self.faces[0])
    }

    // the bundled faces map no glyph to these characters. shaping gives
    // them the missing-glyph box, but layout treats them as whitespace.
    // move a tab to the next stop from the start of the paragraph. four
    // figures are four cells in Mono and just as wide in Sans. the pen
    // enters at the end of the earlier runs and leaves at the end of this one.
    #[allow(clippy::cast_precision_loss)] // font units are bounded by the font's em
    fn blank_controls(
        &self,
        text: &str,
        run: &StyleRun,
        shaped: &mut [ShapedGlyph],
        pen: &mut f32,
    ) {
        let face = self.face(run.style.font);
        let unit = run.style.size / face.units_per_em() as f32;
        let space = face.glyph_index(' ').unwrap_or_default();
        let width = |glyph| f32::from(face.glyph_hor_advance(glyph).unwrap_or(0)) * unit;
        let stop = 4.0 * face.glyph_index('0').map_or(run.style.size, width);
        for glyph in shaped {
            match text.as_bytes()[glyph.cluster as usize] {
                b'\t' if stop > 0.0 => {
                    glyph.glyph = space.0.into();
                    // rounding can leave the pen just short of a stop.
                    let next = (*pen / stop + 0.001).floor() + 1.0;
                    glyph.advance = next * stop - *pen;
                }
                b'\t' | b'\x0b' | b'\x0c' => {
                    glyph.glyph = space.0.into();
                    glyph.advance = width(space);
                }
                _ => {}
            }
            *pen += glyph.advance;
        }
    }

    // use the same outline and padding for the bounds and the mask.
    // a bounds query needs neither a path allocation nor a pixmap.
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)] // font-space bounds fit i32; output checked before narrowing
    fn mask(&self, key: GlyphKey, outline: Option<&mut Outline>) -> Option<Mask> {
        if key.size_q == 0 {
            return None;
        }
        let id = GlyphId(key.glyph.try_into().ok()?);
        let face = self.face(key.font);
        let bounds = match outline {
            Some(out) => face.outline_glyph(id, out)?,
            None => face.glyph_bounding_box(id)?,
        };
        let scale = f32::from(key.size_q) / (4.0 * face.units_per_em() as f32);
        let shift = f32::from(key.subpixel.min(3)) / 4.0;
        let left = (f32::from(bounds.x_min) * scale + shift).floor() as i32 - 1;
        let right = (f32::from(bounds.x_max) * scale + shift).ceil() as i32 + 1;
        let top = (f32::from(bounds.y_max) * scale).ceil() as i32 + 1;
        let bottom = (f32::from(bounds.y_min) * scale).floor() as i32 - 1;
        let (width, height) = (right - left, top - bottom);
        if !(1..=1024).contains(&width) || !(1..=1024).contains(&height) {
            return None;
        }
        Some(Mask {
            left: left.try_into().ok()?,
            top: top.try_into().ok()?,
            width: width.try_into().ok()?,
            height: height.try_into().ok()?,
            scale,
            shift,
        })
    }
}

impl Shaper for LinuxShaper {
    fn font(&self, family: &str, weight: u16, italic: bool) -> FontId {
        let family = if family == ev_fonts::MONO || family == "ui-monospace" {
            ev_fonts::MONO
        } else {
            ev_fonts::SANS
        };
        let at = ev_fonts::all()
            .iter()
            .enumerate()
            .filter(|(_, font)| font.family == family)
            .min_by_key(|(_, font)| {
                (
                    font.italic != italic,
                    font.weight.abs_diff(weight),
                    std::cmp::Reverse(font.weight),
                )
            })
            .map_or(0, |(index, _)| index);
        FontId(u16::try_from(at).expect("bundled face index"))
    }

    fn register(&self, bytes: &'static [u8]) -> Result<(), FontError> {
        if ev_fonts::all().iter().any(|font| font.data == bytes) {
            Ok(())
        } else {
            Err(FontError(
                "Linux render probe only supports bundled Plex faces".into(),
            ))
        }
    }

    fn metrics(&self, font: FontId) -> FontMetrics {
        let face = self.face(font);
        let em = f32::from(face.as_ref().units_per_em());
        FontMetrics {
            ascent: f32::from(face.ascender()) / em,
            descent: -f32::from(face.descender()) / em,
            line_gap: f32::from(face.line_gap()) / em,
        }
    }

    #[allow(clippy::cast_precision_loss)] // font units are bounded by the font's em and size
    fn shape(&self, text: &str, runs: &[StyleRun], out: &mut Vec<ShapedGlyph>) {
        let mut start = 0;
        // Start tracking the pen only at the first control, and only
        // sum this paragraph's existing glyphs once.
        let first = out.len();
        let mut pen = None;
        for (run_no, run) in runs.iter().enumerate() {
            let end = start + run.len as usize;
            let Some(span) = text.get(start..end) else {
                break;
            };
            let (Ok(run_no), Ok(base)) = (u16::try_from(run_no), u32::try_from(start)) else {
                break;
            };
            if !span.is_empty() {
                let font = self.bundled(run.style.font);
                let unit = run.style.size / font.face.units_per_em() as f32;
                let from = out.len();
                let known = font.pairs.get().is_some_and(|pairs| {
                    pairs.shape(span, |glyph| {
                        out.push(ShapedGlyph {
                            glyph: glyph.id.into(),
                            font: run.style.font,
                            cluster: base + glyph.cluster,
                            advance: f32::from(glyph.advance) * unit,
                            x_offset: 0.0,
                            // the same zero that the shaper's offset gives below
                            y_offset: -0.0,
                            run: run_no,
                        });
                    })
                });
                if known {
                    if let Some(pen) = &mut pen {
                        *pen = out[from..].iter().fold(*pen, |pen, g| pen + g.advance);
                    }
                    start = end;
                    continue;
                }
                out.truncate(from);
                let short = span.len() <= SCRATCH_LIMIT;
                let mut buffer = if short {
                    SCRATCH
                        .try_with(Cell::take)
                        .ok()
                        .flatten()
                        .unwrap_or_default()
                } else {
                    UnicodeBuffer::new()
                };
                buffer.push_str(span);
                let result = font.shape(buffer);
                if pairs::plain(span) {
                    let pairs = font.pairs.get_or_init(pairs::Pairs::default);
                    pairs.learn(span, &result);
                }
                out.extend(
                    result
                        .glyph_infos()
                        .iter()
                        .zip(result.glyph_positions())
                        .map(|(glyph, pos)| ShapedGlyph {
                            glyph: glyph.glyph_id,
                            font: run.style.font,
                            cluster: base + glyph.cluster,
                            advance: pos.x_advance as f32 * unit,
                            x_offset: pos.x_offset as f32 * unit,
                            y_offset: -(pos.y_offset as f32) * unit,
                            run: run_no,
                        }),
                );
                if span.bytes().any(|b| matches!(b, b'\t' | b'\x0b' | b'\x0c')) {
                    let pen = pen.get_or_insert_with(|| {
                        out[first..from]
                            .iter()
                            .fold(0.0, |pen, glyph| pen + glyph.advance)
                    });
                    self.blank_controls(text, run, &mut out[from..], pen);
                } else if let Some(pen) = &mut pen {
                    for glyph in &out[from..] {
                        *pen += glyph.advance;
                    }
                }
                if short && result.len() <= SCRATCH_LIMIT {
                    let _ = SCRATCH.try_with(|slot| slot.set(Some(result.clear())));
                }
            }
            start = end;
        }
    }

    fn glyph_ink_bounds(&self, key: GlyphKey) -> Rect {
        self.mask(key, None).map_or_else(Rect::default, |m| {
            Rect::new(
                f32::from(m.left),
                -f32::from(m.top),
                f32::from(m.width),
                f32::from(m.height),
            )
        })
    }

    fn rasterize(&self, key: GlyphKey, out: &mut Bitmap) {
        out.width = 0;
        out.height = 0;
        out.left = 0;
        out.top = 0;
        out.color = false;
        out.data.clear();
        let mut outline = Outline(PathBuilder::new());
        let Some(Mask {
            left,
            top,
            width: w,
            height: h,
            scale,
            shift,
        }) = self.mask(key, Some(&mut outline))
        else {
            return;
        };
        let Some(path) = outline.0.finish() else {
            return;
        };
        let Some(mut pixmap) = Pixmap::new(u32::from(w), u32::from(h)) else {
            return;
        };
        let mut paint = Paint::default();
        paint.set_color_rgba8(255, 255, 255, 255);
        let tx = Transform::from_row(
            scale,
            0.0,
            0.0,
            -scale,
            shift - f32::from(left),
            f32::from(top),
        );
        pixmap.fill_path(&path, &paint, FillRule::Winding, tx, None);
        out.data
            .extend(pixmap.pixels().iter().map(|pixel| pixel.alpha()));
        (out.width, out.height, out.left, out.top) = (w, h, left, top);
    }
}

struct Outline(PathBuilder);
impl OutlineBuilder for Outline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to(x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to(x, y);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.0.quad_to(x1, y1, x, y);
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.0.cubic_to(x1, y1, x2, y2, x, y);
    }
    fn close(&mut self) {
        self.0.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::Rgba;
    use crate::text::TextStyle;

    fn style(font: FontId) -> TextStyle {
        TextStyle {
            font,
            size: 16.0,
            line_height: 22.0,
            paint: Rgba::hex(0xffff_ffff).into(),
            underline: false,
            strike: false,
            background: None,
        }
    }

    // use a fresh buffer and Rustybuzz's uncached plan for each span.
    // compare complete glyph records, including cluster offsets across runs.
    #[allow(clippy::cast_precision_loss)]
    fn check_runs(shaper: &LinuxShaper, spans: &[&str], first: usize) {
        let mut runs = Vec::new();
        let mut expected = Vec::new();
        let mut text = String::new();
        let controls = spans
            .iter()
            .any(|span| span.bytes().any(|b| matches!(b, b'\t' | b'\x0b' | b'\x0c')));
        let mut pen = 0.0;
        for (i, span) in spans.iter().enumerate() {
            let index = (first + i) % (ev_fonts::all().len() + 1);
            let font = FontId(u16::try_from(index).unwrap());
            let style = TextStyle {
                size: if i % 2 == 0 { 13.25 } else { 17.0 },
                ..style(font)
            };
            let base = u32::try_from(text.len()).unwrap();
            text.push_str(span);
            runs.push(StyleRun {
                len: u32::try_from(span.len()).unwrap(),
                style,
            });
            let face = shaper.face(font);
            let unit = style.size / face.units_per_em() as f32;
            let mut input = UnicodeBuffer::new();
            input.push_str(span);
            let direct = rustybuzz::shape(face, &[], input);
            let from = expected.len();
            for (glyph, pos) in direct.glyph_infos().iter().zip(direct.glyph_positions()) {
                expected.push(ShapedGlyph {
                    glyph: glyph.glyph_id,
                    font,
                    cluster: base + glyph.cluster,
                    advance: pos.x_advance as f32 * unit,
                    x_offset: pos.x_offset as f32 * unit,
                    y_offset: -(pos.y_offset as f32) * unit,
                    run: u16::try_from(i).unwrap(),
                });
            }
            // Eager reference pen: visit all runs, just as the original
            // linear implementation does whenever the paragraph has a control.
            if controls {
                shaper.blank_controls(&text, &runs[i], &mut expected[from..], &mut pen);
            }
        }
        let mut actual = Vec::new();
        shaper.shape(&text, &runs, &mut actual);
        assert_eq!(actual, expected);
    }

    #[test]
    fn shared_shaper_matches_fresh_plans_across_faces_and_scripts() {
        let shaper = LinuxShaper::new();
        let spans = [
            "AV office é",
            "123:45.6",
            "Ελληνικά",
            "Привет",
            "",
            "مرحبا",
            "…",
            "e\u{301}",
            "אבג",
            "中文",
            "👩‍💻",
            " 42 aЖ",
            "👋🏻",
            "A\u{30a}",
            "99",
        ];
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for start in 0..=ev_fonts::all().len() {
                        check_runs(&shaper, &spans, start);
                    }
                });
            }
        });
    }

    #[test]
    fn lazy_tab_pen_matches_eager_across_faces_and_scripts() {
        let shaper = LinuxShaper::new();
        for start in 0..=ev_fonts::all().len() {
            check_runs(
                &shaper,
                &[
                    "AV office é",
                    "",
                    "مرحبا",
                    "e\u{301}",
                    "\t",
                    "אבג",
                    "\u{b}00",
                    "👩‍💻",
                    "\u{c}\t",
                ],
                start,
            );
        }
    }

    #[test]
    fn known_ascii_runs_match_fresh_plans_and_move_the_tab_pen() {
        let shaper = LinuxShaper::new();
        // the second pass finds every ASCII pair of the first.
        for _ in 0..2 {
            for start in 0..=ev_fonts::all().len() {
                check_runs(
                    &shaper,
                    &["AV office", "\t", "fi", "To 12:30", "\ta", "x\u{e9}", "~"],
                    start,
                );
            }
        }
    }

    #[test]
    fn mixed_runs_match_fresh_plans_while_pairs_are_learned() {
        let mut state = 5_u32;
        let mut random = |below: usize| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 16) as usize % below
        };
        // what the table holds, then what always goes to the shaper.
        let known: Vec<char> = "fi AVTo.é œł\u{a0}«’…—•✓─█".chars().collect();
        let other: Vec<char> = "\u{301}\u{200d}\u{ad}\u{2044}👩💻🏽漢Жβع".chars().collect();
        let paragraphs: Vec<Vec<String>> = (0..150)
            .map(|i| {
                // one paragraph in three has no character of the second kind.
                let mut run = || {
                    let pick = |random: &mut dyn FnMut(usize) -> usize| match random(8) {
                        0 if i % 3 != 0 => other[random(other.len())],
                        _ => known[random(known.len())],
                    };
                    (0..random(40)).map(|_| pick(&mut random)).collect()
                };
                (0..4).map(|_| run()).collect()
            })
            .collect();
        let shaper = LinuxShaper::new();
        // the first pass learns pairs from some runs and uses them in the
        // next. the second finds them all.
        for _ in 0..2 {
            for (i, spans) in paragraphs.iter().enumerate() {
                let spans: Vec<&str> = spans.iter().map(String::as_str).collect();
                check_runs(&shaper, &spans, i);
            }
        }
    }

    #[test]
    fn only_a_face_that_shapes_ascii_keeps_pairs() {
        let shaper = LinuxShaper::new();
        let kept = || shaper.faces.iter().filter(|f| f.pairs.get().is_some());
        check_runs(&shaper, &["cafe\u{301}", "\u{41f}", "\ta", "\n"], 0);
        assert_eq!(kept().count(), 0);
        check_runs(&shaper, &["cafe", "\u{41f}"], 0);
        assert_eq!(kept().count(), 1);
    }

    #[test]
    fn scratch_handles_size_boundaries_and_resets_direction() {
        let shaper = LinuxShaper::new();
        let exact = "8".repeat(SCRATCH_LIMIT);
        let long = "W".repeat(SCRATCH_LIMIT + 1);
        SCRATCH.take();
        check_runs(&shaper, &[&long], 0);
        assert!(SCRATCH.take().is_none());
        check_runs(&shaper, &[&exact], 0);
        assert!(SCRATCH.take().is_some());
        check_runs(
            &shaper,
            &["AV", &long, "مرحبا", "fi", "אב", "123", &exact, "x"],
            0,
        );
    }

    #[test]
    fn ink_bounds_match_empty_and_visible_plex_masks() {
        let shaper = LinuxShaper::new();
        let mut mask = Bitmap::default();
        for font in ev_fonts::all() {
            let font = shaper.font(font.family, font.weight, font.italic);
            for c in [' ', 'W', 'é', 'j', '.'] {
                let glyph = shaper.face(font).glyph_index(c).unwrap().0;
                for subpixel in 0..4 {
                    let key = GlyphKey {
                        font,
                        glyph: glyph.into(),
                        size_q: 40,
                        subpixel,
                    };
                    shaper.rasterize(key, &mut mask);
                    let ink = shaper.glyph_ink_bounds(key);
                    assert_eq!(ink.is_empty(), c == ' ', "{key:?}");
                    assert_eq!(
                        ink,
                        crate::geom::Rect::new(
                            f32::from(mask.left),
                            -f32::from(mask.top),
                            f32::from(mask.width),
                            f32::from(mask.height),
                        ),
                        "{key:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn tabs_reach_their_stops_and_control_spaces_draw_no_ink() {
        let shaper = LinuxShaper::new();
        let shape = |text: &str, runs: &[StyleRun]| {
            let mut out = Vec::new();
            shaper.shape(text, runs, &mut out);
            out
        };
        for font in ev_fonts::all() {
            let font = shaper.font(font.family, font.weight, font.italic);
            let run = |len| StyleRun {
                len,
                style: style(font),
            };
            let cell = shape("0", &[run(1)])[0].advance;
            // the first tab starts a line, the third is already on a stop.
            for (text, stops) in [("\tx", 1.0), ("00\tx", 1.0), ("0000\tx", 2.0)] {
                let len = u32::try_from(text.len()).unwrap();
                // a stop does not depend on where the style runs meet.
                for runs in [vec![run(len)], vec![run(len - 2), run(2)]] {
                    let line = shape(text, &runs);
                    let end: f32 = line[..line.len() - 1].iter().map(|g| g.advance).sum();
                    assert!((end - stops * 4.0 * cell).abs() < 0.01, "{text:?} {end}");
                }
            }
            let space = shape(" ", &[run(1)])[0].advance;
            for text in ["\t", "\u{b}", "\u{c}"] {
                let line = shape(text, &[run(1)]);
                assert_eq!(line.len(), 1);
                let ink = shaper.glyph_ink_bounds(GlyphKey {
                    font,
                    glyph: line[0].glyph,
                    size_q: 64,
                    subpixel: 0,
                });
                assert!(ink.is_empty(), "{text:?} draws {ink:?}");
                let extra = (line[0].advance - space).abs();
                assert!(text == "\t" || extra < 0.01, "{text:?}");
            }
        }
    }

    #[test]
    fn tab_stops_do_not_depend_on_the_number_of_style_runs() {
        let shaper = LinuxShaper::new();
        let font = shaper.font(ev_fonts::MONO, 400, false);
        // most runs hold no tab of their own, but still move the pen.
        let dense = "\t0\t00\u{b}\t000\t".repeat(1_000);
        let late = "0".repeat(10_003) + "\t";
        let run = |len, underline| StyleRun {
            len,
            style: TextStyle {
                underline,
                ..style(font)
            },
        };
        for text in [dense, late] {
            let shape = |runs: &[StyleRun]| {
                // the output can already hold another paragraph.
                let mut out = Vec::new();
                shaper.shape("00", &[run(2, false)], &mut out);
                shaper.shape(&text, runs, &mut out);
                out.split_off(2)
            };
            let whole = shape(&[run(u32::try_from(text.len()).unwrap(), false)]);
            let runs: Vec<_> = (0..text.len()).map(|i| run(1, i % 2 == 0)).collect();
            let styled = shape(&runs);
            assert_eq!(styled.len(), text.len());
            for (at, (one, many)) in whole.iter().zip(&styled).enumerate() {
                assert_eq!(usize::from(many.run), at);
                assert_eq!(
                    (many.glyph, many.cluster, many.advance),
                    (one.glyph, one.cluster, one.advance)
                );
            }
        }
    }

    #[test]
    fn plex_faces_keep_stable_metrics_clusters_and_real_masks() {
        let shaper = LinuxShaper::new();
        for font in ev_fonts::all() {
            shaper.register(font.data).unwrap();
        }
        let sans = shaper.font(ev_fonts::SANS, 400, false);
        let mono = shaper.font(ev_fonts::MONO, 400, false);
        assert_ne!(sans, mono);
        assert_ne!(sans, shaper.font(ev_fonts::SANS, 400, true));
        assert!(shaper.metrics(sans).ascent > 0.5);
        let style = style(sans);
        let text = "Widé here";
        let mut glyphs = Vec::new();
        shaper.shape(
            text,
            &[
                StyleRun { len: 5, style },
                StyleRun {
                    len: 5,
                    style: TextStyle {
                        font: mono,
                        ..style
                    },
                },
            ],
            &mut glyphs,
        );
        assert_eq!(glyphs.first().unwrap().font, sans);
        assert_eq!(glyphs.last().unwrap().font, mono);
        assert!(
            glyphs
                .iter()
                .all(|glyph| text.is_char_boundary(glyph.cluster as usize))
        );
        assert!(glyphs.iter().all(|glyph| glyph.advance.is_finite()));
        let key = GlyphKey {
            font: sans,
            glyph: glyphs[0].glyph,
            size_q: 128,
            subpixel: 0,
        };
        let (mut aligned, mut shifted) = (Bitmap::default(), Bitmap::default());
        shaper.rasterize(key, &mut aligned);
        shaper.rasterize(GlyphKey { subpixel: 3, ..key }, &mut shifted);
        assert_eq!(
            aligned.data.len(),
            usize::from(aligned.width) * usize::from(aligned.height)
        );
        assert!(aligned.data.contains(&0));
        assert!(aligned.data.contains(&255));
        assert!(aligned.data.iter().any(|&c| c > 0 && c < 255));
        assert_ne!(aligned.data, shifted.data);
    }
}
