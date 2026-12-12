//! optional search table for painting and hitting a long unwrapped line.

use std::ops::Range;

use super::shaped::JOINED;
use super::{Line, Shaped};

const STEP: usize = 128;

struct Pen {
    // paint advances one glyph at a time.
    x: f32,
    left: f32,
    right: f32,
    // caret units may straddle a checkpoint. store the exact sum of
    // unit advances up to the start of the unit that owns this glyph.
    unit: u32,
    caret: f32,
}

pub(super) struct Positions {
    pens: Box<[Pen]>,
    ordered: bool,
    em: f32,
}

impl Shaped {
    /// prepare a shared lookup table for repeated hit testing, carets
    /// and [horizontal clipping](Line::visible_glyphs). returns whether
    /// the table is available. short texts and multiple paragraphs use
    /// the direct path. subsequent calls reuse the same table.
    pub fn index_positions(&self) -> bool {
        if self.position_bytes() == 0 {
            return false;
        }
        self.positions.get_or_init(|| Positions::new(self));
        true
    }

    pub(super) fn position_bytes(&self) -> usize {
        if self.paragraphs.len() == 1 && self.glyphs.len() > STEP {
            self.glyphs.len().div_ceil(STEP) * size_of::<Pen>()
        } else {
            0
        }
    }
}

impl Positions {
    fn new(shaped: &Shaped) -> Self {
        let mut pens = Vec::with_capacity(shaped.glyphs.len().div_ceil(STEP));
        let (mut x, mut right) = (0.0_f32, 0.0_f32);
        let (mut unit, mut caret, mut advance) = (0, 0.0, 0.0);
        let mut ordered = true;
        for (i, g) in shaped.glyphs.iter().enumerate() {
            if shaped.flags[i] & JOINED == 0 {
                caret += advance;
                advance = 0.0;
                unit = u32::try_from(i).unwrap();
            }
            if i.is_multiple_of(STEP) {
                pens.push(Pen {
                    x,
                    left: x,
                    right,
                    unit,
                    caret,
                });
            }
            if !g.advance.is_finite()
                || g.advance < 0.0
                || (i > 0 && g.cluster < shaped.glyphs[i - 1].cluster)
            {
                ordered = false;
            }
            let ink = x + g.x_offset;
            x += g.advance;
            advance += g.advance;
            let pen = pens.last_mut().unwrap();
            pen.left = pen.left.min(ink).min(x);
            right = right.max(ink).max(x);
            pen.right = right;
        }
        // prefix maxima and suffix minima keep the clip searches monotone
        // even for negative advances or marks far from their pen.
        for i in (1..pens.len()).rev() {
            pens[i - 1].left = pens[i - 1].left.min(pens[i].left);
        }
        Self {
            pens: pens.into_boxed_slice(),
            ordered,
            em: shaped
                .runs
                .iter()
                .map(|run| run.style.size)
                .fold(0.0, f32::max),
        }
    }
}

impl Line {
    fn positions<'a>(&self, shaped: &'a Shaped) -> Option<&'a Positions> {
        // sums with a different starting x need not round the same way.
        if self.left != 0.0 || self.glyphs.start != 0 || self.glyphs.len() != shaped.glyphs.len() {
            return None;
        }
        shaped.positions.get()
    }

    /// a paint-only fragment of this line for a horizontal clip in text
    /// coordinates, including neighboring glyphs for overhang. pass the
    /// original line and its shaping after [indexing](Shaped::index_positions).
    /// returns `None` for a wrapped, aligned or unindexed line.
    ///
    /// paint at the original origin. the fragment retains the full byte
    /// range and can start within a cluster. use the original line for
    /// logical operations such as hit testing and selection.
    pub fn visible_glyphs(&self, shaped: &Shaped, clip: Range<f32>) -> Option<Self> {
        if clip.is_empty() {
            return None;
        }
        let positions = self.positions(shaped)?;
        let pens = &positions.pens;
        // keep one contiguous span to avoid splitting decorations inside
        // the clip, which can introduce seams in fractional backgrounds.
        let first = pens
            .partition_point(|p| p.right < clip.start - positions.em)
            .saturating_sub(1);
        let end = pens.partition_point(|p| p.left <= clip.end + positions.em) + 1;
        let left = pens[first].x;
        let start = u32::try_from(first * STEP).unwrap();
        let end = u32::try_from(end * STEP)
            .unwrap_or(u32::MAX)
            .min(self.glyphs.end);
        Some(Self {
            glyphs: start..end,
            left,
            width: (self.width - left).max(0.0),
            ..self.clone()
        })
    }

    pub(super) fn seek(
        &self,
        shaped: &Shaped,
        before: impl Fn(f32, u32) -> bool,
    ) -> Option<(usize, f32)> {
        let positions = self.positions(shaped).filter(|p| p.ordered)?;
        let pens = &positions.pens;
        let end = pens.partition_point(|p| before(p.caret, shaped.glyphs[p.unit as usize].cluster));
        let pen = &pens[end.checked_sub(1)?];
        Some((pen.unit as usize, pen.caret))
    }
}

#[cfg(test)]
mod tests {
    use super::STEP;
    use crate::color::Paint;
    use crate::text::{FixedShaper, FontId, Lines, StyleRun, TextStyle, shape};

    #[test]
    fn near_the_end_both_searches_leave_just_the_last_group_to_scan() {
        let text = "a".repeat(65_536);
        let run = StyleRun {
            len: u32::try_from(text.len()).unwrap(),
            style: TextStyle {
                font: FontId(0),
                size: 10.0,
                line_height: 14.0,
                paint: Paint::indexed(0),
                underline: false,
                strike: false,
                background: None,
            },
        };
        let shaped = shape(&FixedShaper, &text, &[run]);
        let mut lines = Lines::default();
        shaped.wrap(None, &mut lines);
        let line = &lines.lines[0];
        assert!(shaped.index_positions());
        let click = line.seek(&shaped, |pen, _| pen <= shaped.width() - 12.0);
        let caret = line.seek(&shaped, |_, byte| byte <= shaped.len() - 2);
        assert_eq!(click, caret);
        assert_eq!(click.unwrap().0, text.len() - STEP);
    }
}
