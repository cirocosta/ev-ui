//! optional search table for hitting a long unwrapped line.

use super::shaped::JOINED;
use super::{Line, Shaped};

const STEP: usize = 128;

struct Pen {
    // caret units may straddle a checkpoint. store the exact sum of
    // unit advances up to the start of the unit that owns this glyph.
    unit: u32,
    caret: f32,
}

pub(super) struct Positions {
    pens: Box<[Pen]>,
    ordered: bool,
}

impl Shaped {
    /// prepare a shared lookup table for repeated hit testing and caret
    /// placement. returns whether a table was built or reused. short
    /// texts and multiple paragraphs skip it. queries use it only for
    /// a line starting at zero that contains every glyph, with ordered
    /// clusters and finite nonnegative advances. other lines retain
    /// the direct search.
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
        let (mut unit, mut caret, mut advance) = (0, 0.0, 0.0);
        let mut ordered = true;
        for (i, g) in shaped.glyphs.iter().enumerate() {
            if shaped.flags[i] & JOINED == 0 {
                caret += advance;
                advance = 0.0;
                unit = u32::try_from(i).unwrap();
            }
            if i.is_multiple_of(STEP) {
                pens.push(Pen { unit, caret });
            }
            if !g.advance.is_finite()
                || g.advance < 0.0
                || (i > 0 && g.cluster < shaped.glyphs[i - 1].cluster)
            {
                ordered = false;
            }
            advance += g.advance;
        }
        Self {
            pens: pens.into_boxed_slice(),
            ordered,
        }
    }
}

impl Line {
    pub(super) fn seek(
        &self,
        shaped: &Shaped,
        before: impl Fn(f32, u32) -> bool,
    ) -> Option<(usize, f32)> {
        // sums with a different starting x need not round the same way.
        if self.left != 0.0 || self.glyphs.start != 0 || self.glyphs.len() != shaped.glyphs.len() {
            return None;
        }
        let positions = shaped.positions.get().filter(|p| p.ordered)?;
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
