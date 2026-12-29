//! sparse pen positions for hitting a long line.

use std::ops::Range;
use std::sync::Arc;

use super::shaped::{JOINED, SPACE};
use super::{Line, Shaped, ShapedGlyph};

const STEP: usize = 128;
const LONG_LINE: usize = 4 * STEP;

#[derive(Clone)]
struct Pen {
    // caret units may straddle a checkpoint. store the exact sum of
    // unit advances up to the start of the unit that owns this glyph.
    unit: u32,
    caret: f32,
}

// caret advances group joined glyphs before adding them to the pen.
// those additions need not round like the line breaker's running sum.
struct Builder {
    start: usize,
    unit: usize,
    last_cluster: u32,
    caret: f32,
    advance: f32,
    hanging: Option<u32>,
    ordered: bool,
}

impl Builder {
    fn new(start: usize) -> Self {
        Self {
            start,
            unit: start,
            last_cluster: 0,
            caret: 0.0,
            advance: 0.0,
            hanging: None,
            ordered: true,
        }
    }

    #[inline]
    fn include(&mut self, i: usize, g: &ShapedGlyph, flags: u8, pens: &mut Vec<Pen>) {
        if i == self.start || flags & JOINED == 0 {
            self.caret += self.advance;
            self.advance = 0.0;
            self.unit = i;
            if flags & SPACE == 0 {
                self.hanging = None;
            } else {
                self.hanging.get_or_insert(g.cluster);
            }
        }
        if (i - self.start).is_multiple_of(STEP) {
            pens.push(Pen {
                unit: u32::try_from(self.unit).unwrap(),
                caret: self.caret,
            });
        }
        self.ordered &= g.advance.is_finite() && g.advance >= 0.0 && g.cluster >= self.last_cluster;
        self.last_cluster = g.cluster;
        self.advance += g.advance;
    }
}

#[derive(Clone)]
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
        let mut builder = Builder::new(0);
        for (i, g) in shaped.glyphs.iter().enumerate() {
            builder.include(i, g, shaped.flags[i], &mut pens);
        }
        Self {
            pens: pens.into_boxed_slice(),
            ordered: builder.ordered,
        }
    }
}

// allocate nothing for the common case of a paragraph of short lines.
// all indexed lines in a paragraph share one checkpoint vector.
#[derive(Clone, Default)]
pub(super) struct LineIndex(Option<Arc<Table>>);

pub(super) struct Table {
    lines: Vec<Record>,
    pens: Vec<Pen>,
    builder: Builder,
}

impl Table {
    #[inline]
    pub fn include(&mut self, i: usize, g: &ShapedGlyph, flags: u8) {
        self.builder.include(i, g, flags, &mut self.pens);
    }
}

struct Record {
    start: u32,
    pens: Range<usize>,
    hanging: Option<u32>,
}

#[derive(Copy, Clone, Default)]
pub(super) struct Lookup<'a> {
    pens: &'a [Pen],
    pub hanging: Option<u32>,
}

impl LineIndex {
    pub fn record(
        &mut self,
        line: Range<usize>,
        part: Range<usize>,
        measure: impl FnOnce(&mut Table),
    ) {
        let table = self.0.get_or_insert_with(|| {
            Arc::new(Table {
                lines: Vec::new(),
                pens: Vec::new(),
                builder: Builder::new(line.start),
            })
        });
        let table = Arc::get_mut(table).expect("only completed wraps can be shared");
        let count = line.len().div_ceil(STEP);
        if part.start == line.start {
            table.builder = Builder::new(line.start);
            table.pens.reserve(count);
        }
        measure(table);
        if part.end == line.end {
            let end = table.pens.len();
            if table.builder.ordered {
                table.lines.push(Record {
                    start: u32::try_from(line.start).unwrap(),
                    pens: end - count..end,
                    hanging: table.builder.hanging,
                });
            } else {
                table.pens.truncate(end - count);
            }
        }
    }

    pub fn long(glyphs: usize) -> bool {
        glyphs >= LONG_LINE
    }

    pub fn lookup(&self, line: &Line) -> Lookup<'_> {
        if Self::long(line.glyphs.len())
            && line.left == 0.0
            && let Some(table) = &self.0
            && let Ok(i) = table
                .lines
                .binary_search_by_key(&line.glyphs.start, |r| r.start)
        {
            let record = &table.lines[i];
            Lookup {
                pens: &table.pens[record.pens.clone()],
                hanging: record.hanging,
            }
        } else {
            Lookup::default()
        }
    }
}

impl Line {
    pub(super) fn seek(
        &self,
        shaped: &Shaped,
        lookup: Lookup<'_>,
        before: impl Fn(f32, u32) -> bool,
    ) -> Option<(usize, f32)> {
        let pens = if lookup.pens.is_empty() {
            // a paragraph-wide table only applies to its unwrapped line.
            if self.left != 0.0
                || self.glyphs.start != 0
                || self.glyphs.len() != shaped.glyphs.len()
            {
                return None;
            }
            &shaped.positions.get().filter(|p| p.ordered)?.pens[..]
        } else {
            lookup.pens
        };
        let end = pens.partition_point(|p| before(p.caret, shaped.glyphs[p.unit as usize].cluster));
        let pen = &pens[end.checked_sub(1)?];
        Some((pen.unit as usize, pen.caret))
    }
}

#[cfg(test)]
mod tests {
    use super::{LONG_LINE, LineIndex, Lookup, STEP};
    use crate::color::Paint;
    use crate::text::{FixedShaper, FontId, Lines, StyleRun, TextStyle, shape};

    fn shaped(len: usize) -> super::Shaped {
        let text = "a".repeat(len);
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
        shape(&FixedShaper, &text, &[run])
    }

    #[test]
    fn near_the_end_both_searches_leave_just_the_last_group_to_scan() {
        let shaped = shaped(65_536);
        let mut lines = Lines::default();
        shaped.wrap(None, &mut lines);
        let line = &lines.lines[0];
        assert!(shaped.index_positions());
        let click = line.seek(&shaped, Lookup::default(), |pen, _| {
            pen <= shaped.width() - 12.0
        });
        let caret = line.seek(&shaped, Lookup::default(), |_, byte| {
            byte <= shaped.len() - 2
        });
        assert_eq!(click, caret);
        assert_eq!(click.unwrap().0, shaped.glyphs().len() - STEP);
    }

    #[test]
    fn only_ordered_long_lines_at_the_original_origin_can_seek() {
        for count in [LONG_LINE - 1, LONG_LINE, LONG_LINE + 1] {
            let mut s = shaped(count);
            let mut lines = Lines::default();
            let mut index = LineIndex::default();
            s.wrap_with(None, &mut lines, Some(&mut index));
            let line = &mut lines.lines[0];
            assert_eq!(index.0.is_some(), count >= LONG_LINE);
            assert_eq!(!index.lookup(line).pens.is_empty(), count >= LONG_LINE);
            line.left = 0.25;
            assert!(index.lookup(line).pens.is_empty());

            for (advance, reversed) in [
                (-1.0, false),
                (f32::INFINITY, false),
                (f32::NAN, false),
                (1.0, true),
            ] {
                s.glyphs[STEP].advance = advance;
                if reversed {
                    s.glyphs[STEP].cluster = 0;
                }
                let mut index = LineIndex::default();
                s.wrap_with(None, &mut lines, Some(&mut index));
                assert!(index.lookup(&lines.lines[0]).pens.is_empty());
            }
        }
    }
}
