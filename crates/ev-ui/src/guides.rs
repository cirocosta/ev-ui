//! Layout guides: outlines, padding and gap tints, text baselines and
//! rulers painted over a finished frame, to read alignment and spacing
//! off a screenshot. An instrument for the showcase, not for users.
//!
//! The painter draws from the frame's node table into a layer above
//! every other layer, as plain quads through the same draw path as the
//! rest of the frame (no pixels are edited). It only runs when the
//! application set [`Guides`] with `Ui::set_guides`; with none set the
//! frame is exactly what it was.
//!
//! Colors are literal, not palette entries, and translucent, so they read
//! on the light and the dark theme alike: magenta outlines, green padding,
//! orange gaps, red baselines, and rulers on a dark translucent strip
//! with white ticks. Inside a virtual list, whose rows are not nodes, the
//! rows reported by the surface (see `trace`) get the same: row bounds,
//! baselines, blue ticks at the left edge of each text line, and the
//! space between consecutive lines or rows as gap tints.

use ev_draw::color::{Paint, Rgba};
use ev_draw::frame::{Frame, Slot, SlotId};
use ev_draw::geom::{Point, Rect};
use ev_draw::instance::Instance;

use crate::node::{NONE, Table, flag};
use crate::style::Direction;
use crate::text_cache::TextCache;
use crate::trace::TraceSurface;

const OUTLINE: Rgba = Rgba::new(230, 30, 170, 170);
const PADDING: Rgba = Rgba::new(20, 190, 110, 80);
const GAP: Rgba = Rgba::new(255, 150, 0, 110);
const BASELINE: Rgba = Rgba::new(235, 40, 40, 230);
const RULER_BG: Rgba = Rgba::new(16, 18, 30, 215);
const TICK: Rgba = Rgba::new(255, 255, 255, 220);
const LEFT: Rgba = Rgba::new(20, 120, 255, 235);
const BOX_MARK: Rgba = Rgba::new(150, 80, 230, 150);

/// Ruler thickness: the strip along the top and the one along the left.
const RULER_H: f32 = 12.0;
const RULER_W: f32 = 7.0;
/// Ticks every this many points, labels every `LABEL`.
const TICK_EVERY: f32 = 4.0;
const LABEL: f32 = 40.0;
/// The size of one pixel of a ruler digit.
const CELL: f32 = 1.25;

/// What to paint; combine with `|` or from a list of names.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Guides(u8);

impl Guides {
    /// Thin outlines of every container.
    pub const BOXES: Guides = Guides(1);
    /// A tint inside each container's edge where it has padding.
    pub const PADDING: Guides = Guides(1 << 1);
    /// A tint where siblings are apart.
    pub const GAPS: Guides = Guides(1 << 2);
    /// A hairline at each text line's baseline.
    pub const BASELINES: Guides = Guides(1 << 3);
    /// The column ruler at the top and the row ruler at the left.
    pub const GRID: Guides = Guides(1 << 4);
    /// A tick at the left edge of each text line of a list's rows.
    pub const LEFTS: Guides = Guides(1 << 5);
    /// All of them.
    pub const ALL: Guides = Guides(0b11_1111);

    /// Parses `boxes,padding,gaps,baselines,grid,lefts`; `1`, `all` or an empty
    /// list mean all of them. `None` when a name is not one of these.
    pub fn parse(list: &str) -> Option<Guides> {
        let mut bits = 0;
        for name in list.split(',').map(str::trim).filter(|n| !n.is_empty()) {
            bits |= match name {
                "1" | "all" => Guides::ALL.0,
                "boxes" => Guides::BOXES.0,
                "padding" => Guides::PADDING.0,
                "gaps" => Guides::GAPS.0,
                "baselines" => Guides::BASELINES.0,
                "grid" => Guides::GRID.0,
                "lefts" => Guides::LEFTS.0,
                _ => return None,
            };
        }
        Some(if bits == 0 { Guides::ALL } else { Guides(bits) })
    }

    /// Whether every guide of `other` is on.
    pub fn has(self, other: Guides) -> bool {
        self.0 & other.0 == other.0
    }
}

impl std::ops::BitOr for Guides {
    type Output = Guides;

    fn bitor(self, other: Guides) -> Guides {
        Guides(self.0 | other.0)
    }
}

/// Where guide quads go: the frame's top layer, unclipped slot, and the
/// device pixel for hairlines.
struct Pen<'f> {
    frame: &'f mut Frame,
    slot: SlotId,
    hair: f32,
}

impl Pen<'_> {
    /// A quad, cut to `clip` when there is one.
    fn quad(&mut self, rect: Rect, clip: Option<Rect>, color: Rgba) {
        let rect = clip.map_or(rect, |c| rect.intersect(c));
        if !rect.is_empty() {
            self.frame
                .over(Instance::quad(rect, Paint::Literal(color)), self.slot);
        }
    }

    /// The four hairline edges of a rectangle.
    fn outline(&mut self, r: Rect, clip: Rect, color: Rgba) {
        let h = self.hair.min(r.w / 2.0).min(r.h / 2.0);
        let c = Some(clip);
        self.quad(Rect::new(r.x, r.y, r.w, h), c, color);
        self.quad(Rect::new(r.x, r.y + r.h - h, r.w, h), c, color);
        self.quad(Rect::new(r.x, r.y + h, h, r.h - 2.0 * h), c, color);
        self.quad(
            Rect::new(r.x + r.w - h, r.y + h, h, r.h - 2.0 * h),
            c,
            color,
        );
    }
}

/// Paints the guides of the frame in `t` into a new top layer of `frame`.
pub(crate) fn paint(
    guides: Guides,
    t: &Table,
    texts: &TextCache,
    surfaces: &[TraceSurface],
    frame: &mut Frame,
    scale: f32,
) {
    frame.layer();
    let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
    let mut pen = Pen {
        frame,
        slot,
        hair: 1.0 / scale.max(1.0),
    };
    for i in 0..t.len() {
        let rect = t.rect(i);
        let clip = t.clip[i];
        if rect.is_empty() || rect.intersect(clip).is_empty() {
            continue;
        }
        if t.has(i, flag::TEXT) {
            if guides.has(Guides::BASELINES) {
                baselines(&mut pen, t, texts, i, rect, clip);
            }
            continue;
        }
        if guides.has(Guides::PADDING) {
            padding(&mut pen, t, i, rect, clip);
        }
        if guides.has(Guides::GAPS) {
            gaps(&mut pen, t, i, clip);
        }
        if guides.has(Guides::BOXES) {
            pen.outline(rect, clip, OUTLINE);
        }
    }
    for surface in surfaces {
        rows(&mut pen, guides, surface);
    }
    if guides.has(Guides::GRID) {
        rulers(&mut pen);
    }
}

/// The guides of a list's rows, cut to the list's viewport.
fn rows(pen: &mut Pen, guides: Guides, surface: &TraceSurface) {
    let view = surface.viewport;
    let hair = pen.hair;
    let mut above: Option<Rect> = None;
    for row in &surface.rows {
        if guides.has(Guides::BOXES) {
            pen.outline(row.rect, view, OUTLINE);
            for mark in &row.marks {
                pen.outline(mark.rect, view, BOX_MARK);
            }
        }
        // the space between a row and the one above it
        if guides.has(Guides::GAPS)
            && let Some(prev) = above
        {
            let gap = Rect::new(
                row.rect.x,
                prev.y + prev.h,
                row.rect.w,
                row.rect.y - (prev.y + prev.h),
            );
            if gap.h > 0.0 {
                pen.quad(gap, Some(view), GAP);
            }
        }
        above = Some(row.rect);
        let mut lines: Vec<&crate::trace::TraceText> = row.texts.iter().collect();
        lines.sort_by(|a, b| {
            a.rect
                .y
                .partial_cmp(&b.rect.y)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let mut bottom: Option<f32> = None;
        for line in lines {
            if guides.has(Guides::BASELINES) {
                let rule = Rect::new(line.rect.x, line.baseline, line.rect.w.max(1.0), hair);
                pen.quad(rule, Some(view), BASELINE);
            }
            if guides.has(Guides::LEFTS) {
                pen.quad(
                    Rect::new(line.rect.x, line.rect.y, hair * 2.0, line.rect.h),
                    Some(view),
                    LEFT,
                );
            }
            // the space between two lines of a row, when they do not touch
            if guides.has(Guides::GAPS)
                && let Some(b) = bottom
                && line.rect.y > b
            {
                pen.quad(
                    Rect::new(row.rect.x, b, row.rect.w, line.rect.y - b),
                    Some(view),
                    GAP,
                );
            }
            bottom = Some(bottom.map_or(line.rect.y + line.rect.h, |b| {
                b.max(line.rect.y + line.rect.h)
            }));
        }
    }
}

fn baselines(pen: &mut Pen, t: &Table, texts: &TextCache, i: usize, rect: Rect, clip: Rect) {
    let label = t.decl[i].label;
    if label == NONE {
        return;
    }
    let (_, lines) = texts.parts(t.labels[label as usize].slot);
    for line in &lines.lines {
        let y = rect.y + line.baseline;
        let line_rect = Rect::new(rect.x + line.left, y, line.width.max(1.0), pen.hair);
        pen.quad(line_rect, Some(clip), BASELINE);
    }
}

fn padding(pen: &mut Pen, t: &Table, i: usize, rect: Rect, clip: Rect) {
    let p = t.style(i).padding;
    let c = Some(clip);
    let inner_h = (rect.h - p.top - p.bottom).max(0.0);
    if p.top > 0.0 {
        pen.quad(Rect::new(rect.x, rect.y, rect.w, p.top), c, PADDING);
    }
    if p.bottom > 0.0 {
        pen.quad(
            Rect::new(rect.x, rect.y + rect.h - p.bottom, rect.w, p.bottom),
            c,
            PADDING,
        );
    }
    if p.left > 0.0 {
        pen.quad(
            Rect::new(rect.x, rect.y + p.top, p.left, inner_h),
            c,
            PADDING,
        );
    }
    if p.right > 0.0 {
        pen.quad(
            Rect::new(rect.x + rect.w - p.right, rect.y + p.top, p.right, inner_h),
            c,
            PADDING,
        );
    }
}

/// The space between consecutive children of container `i` along its
/// main axis, as it is on screen: spacers and declared gaps alike.
fn gaps(pen: &mut Pen, t: &Table, i: usize, clip: Rect) {
    let row = t.style(i).direction == Direction::Row;
    let mut prev: Option<Rect> = None;
    let mut next = i + 1;
    let end = t.end(i);
    while next < end {
        let c = next;
        next = t.end(c);
        if t.has(c, flag::FLOAT) {
            continue;
        }
        let r = t.rect(c);
        if let Some(p) = prev {
            let between = if row {
                let (y0, y1) = (p.y.min(r.y), (p.y + p.h).max(r.y + r.h));
                Rect::new(p.x + p.w, y0, r.x - (p.x + p.w), y1 - y0)
            } else {
                let (x0, x1) = (p.x.min(r.x), (p.x + p.w).max(r.x + r.w));
                Rect::new(x0, p.y + p.h, x1 - x0, r.y - (p.y + p.h))
            };
            if between.w > 0.0 && between.h > 0.0 {
                pen.quad(between, Some(clip), GAP);
            }
        }
        prev = Some(r);
    }
}

/// 3 by 5 digit glyphs, one row per entry, the high bit of three on the
/// left.
const DIGITS: [[u8; 5]; 10] = [
    [0b111, 0b101, 0b101, 0b101, 0b111],
    [0b010, 0b110, 0b010, 0b010, 0b111],
    [0b111, 0b001, 0b111, 0b100, 0b111],
    [0b111, 0b001, 0b111, 0b001, 0b111],
    [0b101, 0b101, 0b111, 0b001, 0b001],
    [0b111, 0b100, 0b111, 0b001, 0b111],
    [0b111, 0b100, 0b111, 0b101, 0b111],
    [0b111, 0b001, 0b001, 0b001, 0b001],
    [0b111, 0b101, 0b111, 0b101, 0b111],
    [0b111, 0b101, 0b111, 0b001, 0b111],
];

/// Draws `n` in digits with its top-left corner at `at`: side by side, or
/// one under the other (`stacked`) for the narrow row ruler, which then
/// hides almost nothing of the window.
fn number(pen: &mut Pen, n: u32, at: Point, stacked: bool) {
    let digits = n.to_string();
    for (k, d) in digits.bytes().enumerate() {
        let glyph = &DIGITS[usize::from(d - b'0')];
        #[allow(clippy::cast_precision_loss)] // a handful of digits
        let (x0, y0) = if stacked {
            (at.x, at.y + k as f32 * 6.0 * CELL)
        } else {
            (at.x + k as f32 * 4.0 * CELL, at.y)
        };
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..3 {
                if bits >> (2 - col) & 1 == 1 {
                    #[allow(clippy::cast_precision_loss)] // 0..5
                    let r = Rect::new(x0 + col as f32 * CELL, y0 + row as f32 * CELL, CELL, CELL);
                    pen.quad(r, None, TICK);
                }
            }
        }
    }
}

fn rulers(pen: &mut Pen) {
    let size = pen.frame.size();
    pen.quad(Rect::new(0.0, 0.0, size.w, RULER_H), None, RULER_BG);
    pen.quad(Rect::new(0.0, 0.0, RULER_W, size.h), None, RULER_BG);
    let hair = pen.hair;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // a few thousand points
    let steps = |extent: f32| (extent / TICK_EVERY) as u32;
    for k in 0..=steps(size.w) {
        #[allow(clippy::cast_precision_loss)] // as above
        let x = k as f32 * TICK_EVERY;
        let long = x % LABEL == 0.0;
        let h = if long {
            RULER_H
        } else if x % 20.0 == 0.0 {
            6.0
        } else {
            3.0
        };
        pen.quad(Rect::new(x, RULER_H - h, hair, h), None, TICK);
        if long && x > 0.0 {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // 0..few thousand
            number(pen, x as u32, Point::new(x + 2.0, 1.0), false);
        }
    }
    for k in 0..=steps(size.h) {
        #[allow(clippy::cast_precision_loss)] // as above
        let y = k as f32 * TICK_EVERY;
        let long = y % LABEL == 0.0;
        let w = if long {
            RULER_W
        } else if y % 20.0 == 0.0 {
            4.0
        } else {
            2.0
        };
        pen.quad(Rect::new(RULER_W - w, y, w, hair), None, TICK);
        if long && y > 0.0 {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // as above
            number(pen, y as u32, Point::new(1.5, y + 1.5), true);
        }
    }
}
