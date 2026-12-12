//! cooperative line breaking for text too large to wrap in one frame.

use std::sync::Arc;

use super::{LineIndex, Lines, Metrics, Scan, Shaped};

/// An incremental [`Shaped::wrap`] over an immutable snapshot. Drop it
/// to cancel. Partial lines and measurements stay private until complete.
pub struct WrapCursor {
    shaped: Arc<Shaped>,
    limit: f32,
    paragraph: usize,
    scan: Scan,
    phase: Phase,
    lines: Lines,
}

// a single line can contain arbitrarily many hanging spaces or a very
// long joined unit. pause inside each pass, even within a single line.
enum Phase {
    Scan,
    Measure {
        at: usize,
        end: usize,
        metrics: Metrics,
    },
    Replay {
        at: usize,
    },
}

impl WrapCursor {
    pub fn new(shaped: Arc<Shaped>, width: Option<f32>) -> Self {
        let limit = width.unwrap_or(f32::INFINITY);
        // only a single paragraph has a cached total advance. never
        // walk all the glyphs to obtain an allocation hint.
        let count = shaped.paragraphs.len();
        let capacity = if count == 1 {
            shaped.line_estimate(limit)
        } else {
            count
        };
        Self {
            shaped,
            limit,
            paragraph: 0,
            scan: Scan::new(0),
            phase: Phase::Scan,
            lines: Lines {
                lines: Vec::with_capacity(capacity),
                ..Lines::default()
            },
        }
    }

    /// Visit at most `budget` glyphs, charging each line-breaking,
    /// measuring and replay pass separately. An empty paragraph costs
    /// one visit. Returns the completed layout once, otherwise `None`.
    pub fn advance(&mut self, budget: usize) -> Option<Lines> {
        self.advance_with(budget, None)
    }

    pub(super) fn advance_with(
        &mut self,
        mut budget: usize,
        mut positions: Option<&mut LineIndex>,
    ) -> Option<Lines> {
        let shaped = &*self.shaped;
        while budget > 0 {
            let p = shaped.paragraphs.get(self.paragraph)?;
            let end = p.glyphs.end as usize;
            let line = if p.glyphs.is_empty() {
                budget -= 1;
                shaped.empty_line(p, self.lines.size.h)
            } else {
                match &mut self.phase {
                    Phase::Scan => {
                        let start = self.scan.at;
                        let stop = start.saturating_add(budget).min(end);
                        let next = self.scan.find_break(shaped, self.limit, stop);
                        // the overflowing glyph was inspected but not consumed.
                        budget -= self.scan.at - start + usize::from(next.is_some());
                        if next.is_none() && stop < end {
                            return None;
                        }
                        self.phase = Phase::Measure {
                            at: self.scan.start,
                            end: next.unwrap_or(end),
                            metrics: Metrics::default(),
                        };
                        continue;
                    }
                    Phase::Replay { at } => {
                        let n = budget.min(self.scan.at - *at);
                        self.scan.replay(shaped, *at..*at + n);
                        *at += n;
                        budget -= n;
                        if *at == self.scan.at {
                            self.phase = Phase::Scan;
                        }
                        continue;
                    }
                    Phase::Measure { at, end, metrics } => {
                        let n = budget.min(*end - *at);
                        metrics.include(
                            shaped,
                            self.scan.start..*end,
                            *at..*at + n,
                            positions.as_deref_mut(),
                        );
                        *at += n;
                        budget -= n;
                        if *at < *end {
                            return None;
                        }
                        metrics.line(shaped, p, self.scan.start..*end, self.lines.size.h)
                    }
                }
            };
            let next = line.glyphs.end as usize;
            self.lines.size.w = self.lines.size.w.max(line.width);
            self.lines.size.h += line.height;
            let lines = &mut self.lines.lines;
            if lines.len() == lines.capacity() {
                // cap the last doubling. allow this line, one per
                // remaining glyph and one per later empty paragraph.
                let remaining =
                    shaped.glyphs.len() - next + (shaped.paragraphs.len() - self.paragraph);
                if remaining < lines.len() {
                    lines.reserve_exact(remaining);
                }
            }
            lines.push(line);
            if next == end {
                self.paragraph += 1;
                if self.paragraph == shaped.paragraphs.len() {
                    return Some(std::mem::take(&mut self.lines));
                }
                self.scan = Scan::new(end);
                self.phase = Phase::Scan;
            } else {
                self.scan.restart(next);
                self.phase = Phase::Replay { at: next };
            }
        }
        None
    }
}
