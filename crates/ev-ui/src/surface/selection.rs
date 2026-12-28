//! Selection uses displayed geometry for hit testing and the current row
//! model for copying, including rows outside the retained paint window.

use std::ops::Range;

use ev_draw::chunk::PlacedText;
use ev_draw::color::Paint;
use ev_draw::frame::{Frame, Slot};
use ev_draw::geom::{Point, Rect};
use ev_draw::instance::Instance;
use ev_draw::text::Line;
use ev_host::{Button, Pointer, PointerKind, Time};
use rustc_hash::FxHashMap;

use super::{Change, Prepare, Row, RowList, Surface};
use crate::input::UiEvent;
use crate::text_boundaries;

#[derive(Copy, Clone, Eq, PartialEq)]
struct TextPoint {
    row: u64,
    rev: u32,
    byte: u32,
    group: u8,
}

impl TextPoint {
    fn indexed<L: RowList, P: Prepare<Row = L::Row>>(
        self,
        surface: &Surface<L, P>,
    ) -> Option<IndexedPoint> {
        let cursor = surface.index.find_cursor(self.row)?;
        let row = surface.index.row(&cursor);
        (!row.hidden && row.data.rev == self.rev).then_some((cursor.index(), self.byte))
    }
}

#[derive(Clone, Copy)]
enum Unit {
    Word,
    Line,
}

struct UnitDrag {
    unit: Unit,
    start: TextPoint,
    end: TextPoint,
    words: text_boundaries::WordLine,
}

#[derive(Clone, Copy)]
struct TextHit<'a> {
    row: u64,
    rev: u32,
    index: usize,
    base: u32,
    text: &'a PlacedText,
    line: &'a Line,
    x: f32,
}

impl TextHit<'_> {
    fn at(self, local: u32) -> TextPoint {
        TextPoint {
            row: self.row,
            rev: self.rev,
            byte: self.base + local,
            group: self.text.selection_group,
        }
    }

    fn caret(self) -> TextPoint {
        let local = Point::new(self.x, self.line.top + self.line.height / 2.0);
        self.at(self.text.lines.index_at(&self.text.shaped, local).0)
    }

    fn unit(
        self,
        unit: Unit,
        words: Option<&mut text_boundaries::WordLine>,
    ) -> Option<(TextPoint, TextPoint)> {
        let shaped = &self.text.shaped;
        let bytes = match unit {
            Unit::Word => {
                let at = self.line.grapheme_at(shaped, self.x) as usize;
                if let Some(words) = words {
                    words.at(shaped, at)?
                } else {
                    text_boundaries::word(shaped.source()?, at)
                }
            }
            Unit::Line => {
                let source = shaped.source()?;
                let at = self.line.bytes.start as usize;
                text_boundaries::line_start(source, at)..text_boundaries::line_end(source, at)
            }
        };
        Some((
            self.at(u32::try_from(bytes.start).ok()?),
            self.at(u32::try_from(bytes.end).ok()?),
        ))
    }
}

pub(crate) type CopyRow<R> = fn(&R, Option<&R>, Range<u32>, u8, bool, &mut String) -> bool;
type IndexedPoint = (usize, u32);

pub(crate) struct TextSelection<L: RowList> {
    anchor: Option<TextPoint>,
    focus: Option<TextPoint>,
    pub(crate) clip: Rect,
    pub(crate) tracking: bool,
    suppress_click: bool,
    unit_drag: Option<UnitDrag>,
    pub(crate) press_epoch: u64,
    edge_at: Option<Time>,
    paint: Paint,
    copy_row: CopyRow<L::Row>,
    // the row list is a cheap immutable clone. Only copy walks the range.
    baseline: Option<(L, std::ops::RangeInclusive<usize>)>,
    // keep evidence for conditional text when its selected row scrolls away
    presented: FxHashMap<u64, u32>,
    presentation_invalid: bool,
}

// The two GPU backends round the slot offset in device pixels and extend
// plain quads by one pixel for antialiasing. Keep four pixels of slack,
// and never cull coordinates too large to retain subpixel precision.
struct SelectionClipY {
    scale: f32,
    shift: f32,
    top: f32,
    bottom: f32,
}

impl SelectionClipY {
    const DEVICE_LIMIT: f32 = 1_048_576.0;

    fn new(clip: Rect, row_y: f32, scale: f32) -> Option<Self> {
        let shift = (row_y * scale + 0.5).floor();
        let top = clip.y * scale;
        let height = clip.h * scale;
        let width = clip.w * scale;
        // The Metal shader scales the origin and size separately; GL also
        // scales their sum. Keep the larger bound for both.
        let bottom = (top + height).max((clip.y + clip.h) * scale);
        let bounded = |n: f32| n.abs() <= Self::DEVICE_LIMIT;
        if ![clip.w, clip.h, width, height, scale]
            .into_iter()
            .all(|n| n >= f32::MIN_POSITIVE && n.is_finite())
            || ![scale, shift, top, height, width, bottom]
                .into_iter()
                .all(bounded)
        {
            return None;
        }
        Some(Self {
            scale,
            shift,
            top,
            bottom,
        })
    }

    fn excludes(&self, origin_y: f32, line: &Line) -> bool {
        let local_y = origin_y + line.top;
        let y = local_y * self.scale;
        let h = line.height * self.scale;
        let low = y + self.shift;
        let high = low + h;
        // The selected rectangle uses this same top and height. If the
        // optional horizontal bounds round its height, reserve slack for
        // that too. Uncertain coordinates keep the stock path.
        // The later selection_bounds intersection recomputes the logical
        // bottom before scaling. A tiny scale can hide logical overflow.
        (local_y + line.height).is_finite()
            && h >= 0.0
            && [y, h, low, high]
                .into_iter()
                .all(|n| n.abs() <= Self::DEVICE_LIMIT)
            && (high + 4.0 < self.top || low - 4.0 > self.bottom)
    }
}

impl<L: RowList> TextSelection<L> {
    pub(crate) fn new(paint: Paint, copy_row: CopyRow<L::Row>) -> Self {
        Self {
            anchor: None,
            focus: None,
            clip: Rect::default(),
            tracking: false,
            suppress_click: false,
            unit_drag: None,
            press_epoch: 0,
            edge_at: None,
            paint,
            copy_row,
            baseline: None,
            presented: FxHashMap::default(),
            presentation_invalid: false,
        }
    }

    pub(crate) fn has_range(&self) -> bool {
        self.anchor.zip(self.focus).is_some_and(|(a, b)| a != b)
    }

    pub(crate) fn anchor_row(&self) -> Option<u64> {
        self.anchor.map(|point| point.row)
    }

    #[cfg(feature = "perf")]
    pub(crate) fn extent(&self) -> Option<crate::selection_measure::Extent> {
        let key = |point: TextPoint| (point.row, point.rev, point.byte);
        let (a, b) = (key(self.anchor?), key(self.focus?));
        (a != b).then_some([a.min(b), a.max(b)])
    }

    pub(crate) fn clear<P: Prepare<Row = L::Row>>(&mut self, surface: &mut Surface<L, P>) {
        self.focus = None;
        self.baseline = None;
        self.stop_drag();
        self.reset_anchor(None);
        surface.selection_rows = None;
    }

    pub(crate) fn stop_drag(&mut self) {
        self.tracking = false;
        self.unit_drag = None;
        self.edge_at = None;
    }

    fn reset_anchor(&mut self, anchor: Option<TextPoint>) {
        self.anchor = anchor;
        self.presented.clear();
        self.presentation_invalid = false;
    }

    pub(crate) fn can_extend<P: Prepare<Row = L::Row>>(&self, surface: &Surface<L, P>) -> bool {
        !self.presentation_invalid && (self.baseline.is_none() || surface.selection_rows.is_some())
    }

    /// Returns whether this release belongs to a selection click.
    pub(crate) fn pointer<P: Prepare<Row = L::Row>>(
        &mut self,
        surface: &mut Surface<L, P>,
        event: &UiEvent,
        pointer: &Pointer,
        owner: crate::id::Id,
        #[cfg(feature = "perf")] measure: Option<ev_host::WindowId>,
    ) -> bool {
        #[cfg(feature = "perf")]
        let measure =
            measure.filter(|_| event.target == Some(owner) || event.press_owner() == Some(owner));
        #[cfg(feature = "perf")]
        let before_extent = measure.and_then(|_| self.extent());
        if self.press_epoch != event.press_epoch() || event.press_owner() != Some(owner) {
            self.stop_drag();
            self.suppress_click = false;
        }
        self.press_epoch = event.press_epoch();
        let before = (self.anchor, self.focus);
        let primary = matches!(pointer.button, Some(Button::Left) | None);
        let point = Point::new(pointer.position.0, pointer.position.1);
        let starts_drag =
            pointer.kind == PointerKind::Down && primary && event.target == Some(owner);
        if starts_drag {
            self.begin_drag(surface, point, pointer);
        } else if self.tracking
            && event.pointer_dragging
            && (pointer.kind == PointerKind::Moved || pointer.kind == PointerKind::Up && primary)
        {
            if self.can_extend(surface) {
                self.drag_to(surface, point);
            } else {
                self.stop_drag();
            }
        }
        if before != (self.anchor, self.focus) || starts_drag && self.unit_drag.is_some() {
            self.remember(surface);
            // another event in this batch may scroll before the next paint
            if let Some((_, selected)) = &self.baseline {
                self.note_presented(surface, selected.clone());
            }
        }
        #[cfg(feature = "perf")]
        if let Some(window) = measure {
            crate::selection_measure::applied(window, *pointer, before_extent, self.extent());
        }
        if pointer.kind == PointerKind::Up && primary {
            self.stop_drag();
            return std::mem::take(&mut self.suppress_click);
        }
        false
    }

    fn begin_drag<P: Prepare<Row = L::Row>>(
        &mut self,
        surface: &Surface<L, P>,
        point: Point,
        pointer: &Pointer,
    ) {
        let hit = surface.text_hit(point, self.clip, false, None);
        let shift = pointer.modifiers.shift();
        let unit = match (shift, pointer.clicks) {
            (false, 2) => Some(Unit::Word),
            (false, 3..) => Some(Unit::Line),
            _ => None,
        };
        self.unit_drag = None;
        if let Some(unit) = unit
            && let Some((start, end)) = hit.and_then(|hit| hit.unit(unit, None))
        {
            self.reset_anchor(Some(start));
            self.focus = Some(end);
            self.unit_drag = Some(UnitDrag {
                unit,
                start,
                end,
                words: text_boundaries::WordLine::default(),
            });
            self.suppress_click = true;
        } else {
            self.focus = hit.map(TextHit::caret);
            // the row of a collapsed anchor can change, fold or go away, and
            // so can a row between the ends. such a press starts over, and
            // is a click like any other.
            self.suppress_click = shift
                && self.can_extend(surface)
                && self
                    .anchor
                    .zip(self.focus)
                    .is_some_and(|(a, b)| a.group == b.group && a.indexed(surface).is_some());
            if !self.suppress_click {
                self.reset_anchor(self.focus);
            }
        }
        self.tracking = self.focus.is_some();
    }

    fn drag_to<P: Prepare<Row = L::Row>>(&mut self, surface: &Surface<L, P>, point: Point) {
        let group = self.anchor.map(|anchor| anchor.group);
        let Some(hit) = surface.text_hit(point, self.clip, true, group) else {
            return;
        };
        let Some(origin) = &mut self.unit_drag else {
            self.focus = Some(hit.caret());
            return;
        };
        let (start, end) = hit
            .unit(origin.unit, Some(&mut origin.words))
            .unwrap_or_else(|| {
                let caret = hit.caret();
                (caret, caret)
            });
        let order = if start.row == origin.start.row && start.rev == origin.start.rev {
            Some(start.byte.cmp(&origin.start.byte))
        } else {
            origin
                .start
                .indexed(surface)
                .map(|(row, _)| hit.index.cmp(&row))
        };
        let Some(order) = order else {
            self.stop_drag();
            return;
        };
        let (anchor, focus) = match order {
            std::cmp::Ordering::Less => (origin.end, start),
            std::cmp::Ordering::Equal => (origin.start, origin.end),
            std::cmp::Ordering::Greater => (origin.start, end),
        };
        self.anchor = Some(anchor);
        self.focus = Some(focus);
    }

    /// The drag's motion before layout, in logical pixels.
    pub(crate) fn edge_motion<P: Prepare<Row = L::Row>>(
        &mut self,
        surface: &Surface<L, P>,
        pointer: Option<Point>,
        now: Time,
    ) -> Option<(Point, f32)> {
        // a caller may publish rows between declaration and paint
        if !self.tracking || !self.can_extend(surface) {
            self.stop_drag();
            return None;
        }
        let last = self.edge_at.replace(now);
        let elapsed = last.map_or(0.0, |at| now.since(at).as_secs_f32().min(0.032));
        let clip = self.clip;
        let point =
            pointer.filter(|p| !clip.is_empty() && (p.y < clip.y || p.y > clip.y + clip.h))?;
        let distance = point.y - point.y.clamp(clip.y, clip.y + clip.h);
        // match text fields: accelerate with distance, cap fast drags
        let rate = (200.0 + 20.0 * distance.abs()).min(3000.0);
        Some((point, distance.signum() * rate * elapsed))
    }

    /// Scrolls once before layout. The caller extends against the new rows.
    pub(crate) fn scroll_edge<P: Prepare<Row = L::Row>>(
        &mut self,
        surface: &mut Surface<L, P>,
        pointer: Option<Point>,
        now: Time,
    ) -> Option<Point> {
        let (point, delta) = self.edge_motion(surface, pointer, now)?;
        let before = surface.resolve_scroll();
        let after = (before + f64::from(delta)).clamp(0.0, surface.max_scroll());
        if (after - before).abs() > f64::EPSILON {
            // the bottom edge is a reading position, so appends don't pull it
            surface.set_external_offset(after);
        }
        Some(point)
    }

    pub(crate) fn update_edge<P: Prepare<Row = L::Row>>(
        &mut self,
        surface: &mut Surface<L, P>,
        point: Point,
    ) -> bool {
        let before = (self.anchor, self.focus);
        self.drag_to(surface, point);
        if before != (self.anchor, self.focus) {
            self.remember(surface);
        }
        // layout may have changed the scroll limit by measuring new rows
        let scroll = surface.resolve_scroll();
        if !self.tracking {
            false
        } else if point.y < self.clip.y {
            scroll > 0.01
        } else {
            scroll < surface.max_scroll() - 0.01
        }
    }

    fn remember<P: Prepare<Row = L::Row>>(&mut self, surface: &mut Surface<L, P>) {
        self.baseline = self.range(surface).and_then(|((first, _), (last, _))| {
            Some((surface.rows.as_ref()?.clone(), first..=last))
        });
        surface.selection_rows = self.baseline.as_ref().map(|(_, rows)| rows.clone());
    }

    fn range<P: Prepare<Row = L::Row>>(
        &self,
        surface: &Surface<L, P>,
    ) -> Option<(IndexedPoint, IndexedPoint)> {
        let (a, b) = self.anchor.zip(self.focus)?;
        if a.group != b.group {
            return None;
        }
        let a = a.indexed(surface)?;
        let b = b.indexed(surface)?;
        (a != b).then(|| (a.min(b), a.max(b)))
    }

    fn note_presented<P: Prepare<Row = L::Row>>(
        &mut self,
        surface: &Surface<L, P>,
        selected: std::ops::RangeInclusive<usize>,
    ) {
        if self.presentation_invalid {
            return;
        }
        let geometry = surface.keys();
        for row in &surface.shown {
            let Some(held) = &row.held else { continue };
            let conditional = held.chunk.conditional_copy();
            let was_source = self.presented.get(&row.id) == Some(&held.rev);
            if !(conditional || was_source)
                || self.clip.intersect(row.rect).is_empty()
                || (held.width, held.scale) != geometry
                || held
                    .chunk
                    .atlas_epoch()
                    .is_some_and(|epoch| epoch != surface.epoch)
            {
                continue;
            }
            let Some(current) = surface.index.find_cursor(row.id) else {
                continue;
            };
            if !selected.contains(&current.index()) {
                continue;
            }
            let current = surface.index.row(&current);
            if current.hidden || current.data.rev != held.rev {
                continue;
            }
            if conditional {
                self.presented.insert(row.id, held.rev);
            } else {
                // reflow can keep unseen source, but a drawing that actually
                // replaces selected source invalidates the whole range
                self.presentation_invalid = true;
                return;
            }
        }
    }

    pub(crate) fn copy<P: Prepare<Row = L::Row>>(
        &mut self,
        surface: &Surface<L, P>,
    ) -> Option<String> {
        let group = self.anchor?.group;
        let ((first, start), (last, end)) = self.range(surface)?;
        self.note_presented(surface, first..=last);
        if self.presentation_invalid {
            return None;
        }
        let rows = surface.rows.as_ref()?;
        let (original, range) = self.baseline.as_ref()?;
        if last - first != range.end() - range.start() {
            return None;
        }
        let mut text = String::new();
        let mut previous = None;
        for (at, old) in (first..=last).zip(range.clone()) {
            let row = rows.get(at)?;
            let was = original.get(old)?;
            if (row.id(), row.rev()) != (was.id(), was.rev()) {
                return None;
            }
            if surface.index.get(at).is_none_or(|row| row.hidden) {
                continue;
            }
            let from = if at == first { start } else { 0 };
            let to = if at == last { end } else { u32::MAX };
            let before = text.len();
            let displayed = self.presented.get(&row.id()) == Some(&row.rev());
            if (self.copy_row)(
                &row,
                previous.as_ref(),
                from..to,
                group,
                displayed,
                &mut text,
            ) {
                previous = Some(row);
            } else {
                text.truncate(before);
            }
        }
        (!text.is_empty()).then_some(text)
    }

    pub(crate) fn paint<P: Prepare<Row = L::Row>>(
        &mut self,
        surface: &Surface<L, P>,
        frame: &mut Frame,
        #[cfg(feature = "perf")] mut visible: Option<&mut bool>,
    ) {
        if !self.can_extend(surface) {
            return;
        }
        let Some(group) = self.anchor.map(|anchor| anchor.group) else {
            return;
        };
        let Some(((first, start), (last, end))) = self.range(surface) else {
            return;
        };
        if self
            .baseline
            .as_ref()
            .is_none_or(|(_, original)| last - first != original.end() - original.start())
        {
            return;
        }
        self.note_presented(surface, first..=last);
        if self.presentation_invalid {
            return;
        }
        for row in surface.shown_rows() {
            let Some(chunk) = row.chunk else { continue };
            if row.index < first || row.index > last {
                continue;
            }
            let clip = self.clip.intersect(row.rect);
            if clip.is_empty() {
                continue;
            }
            let from = if row.index == first { start } else { 0 };
            let to = if row.index == last { end } else { u32::MAX };
            let mut slot = None;
            let clip_y = SelectionClipY::new(clip, row.rect.y, frame.scale().0);
            for text in chunk.texts() {
                let Some(base) = text
                    .selection_start
                    .filter(|_| text.selection_group == group)
                else {
                    continue;
                };
                let range =
                    from.saturating_sub(base)..to.saturating_sub(base).min(text.shaped.len());
                if range.start >= range.end {
                    continue;
                }
                for line in &text.lines.lines {
                    if line.bytes.end < range.start {
                        continue;
                    }
                    if line.bytes.start >= range.end {
                        break;
                    }
                    if clip_y
                        .as_ref()
                        .is_some_and(|clip| clip.excludes(text.origin.y, line))
                    {
                        continue;
                    }
                    let Some(rect) = line.selection(&text.shaped, range.clone()) else {
                        continue;
                    };
                    let rect = Rect::new(
                        text.origin.x + rect.x,
                        text.origin.y + rect.y,
                        rect.w,
                        rect.h,
                    );
                    let rect = text.selection_bounds.map_or(rect, |[left, right]| {
                        rect.intersect(Rect::new(left, rect.y, right - left, rect.h))
                    });
                    if rect.is_empty() {
                        continue;
                    }
                    let slot = *slot.get_or_insert_with(|| {
                        frame.slot(Slot::new(Point::new(row.rect.x, row.rect.y), clip, 1.0))
                    });
                    #[cfg(feature = "perf")]
                    if let Some(visible) = visible.as_deref_mut()
                        && !*visible
                    {
                        let window_rect =
                            Rect::new(row.rect.x + rect.x, row.rect.y + rect.y, rect.w, rect.h);
                        *visible = !clip.intersect(window_rect).is_empty();
                    }
                    frame.mid(Instance::quad(rect, self.paint), slot);
                }
            }
        }
    }
}

impl<L: RowList, P: Prepare<Row = L::Row>> Surface<L, P> {
    /// Keeps the live range in the new snapshot's coordinates. An edit
    /// within it prevents extension from rebasing the copy baseline.
    pub(super) fn reconcile_selection(&mut self, changes: &[Change]) {
        let Some(range) = self.selection_rows.take() else {
            return;
        };
        let (first, last) = range.into_inner();
        let mut old = 0;
        let mut new = 0;
        for change in changes {
            if change.old.end <= first {
                old = change.old.end;
                new = change.new.end;
            } else if change.old.start <= last {
                return;
            } else {
                break;
            }
        }
        self.selection_rows = Some(first - old + new..=last - old + new);
    }

    pub(crate) fn contains_selectable_text(&self, point: Point, clip: Rect) -> bool {
        self.text_hit(point, clip, false, None).is_some()
    }

    /// Walks only the presented rows. A press must touch a text line. A
    /// captured drag may extend through whitespace to its nearest text.
    fn text_hit(
        &self,
        point: Point,
        clip: Rect,
        nearest: bool,
        group: Option<u8>,
    ) -> Option<TextHit<'_>> {
        if clip.is_empty() || !nearest && !clip.contains(point) {
            return None;
        }
        let mut best = None;
        let mut distance = (f32::INFINITY, f32::INFINITY);
        'rows: for row in &self.shown {
            let Some(held) = &row.held else { continue };
            if !nearest && (point.y < row.rect.y || point.y >= row.rect.y + row.rect.h) {
                continue;
            }
            let Some(cursor) = self.index.find_cursor(row.id) else {
                continue;
            };
            let current = self.index.row(&cursor);
            if current.hidden || current.data.rev != held.rev {
                continue;
            }
            for text in held.chunk.texts() {
                let Some(base) = text
                    .selection_start
                    .filter(|_| group.is_none_or(|value| text.selection_group == value))
                else {
                    continue;
                };
                let x = row.rect.x + text.origin.x;
                let y = row.rect.y + text.origin.y;
                let text_clip = text.selection_bounds.map_or(clip, |[left, right]| {
                    clip.intersect(Rect::new(
                        row.rect.x + left,
                        row.rect.y,
                        right - left,
                        row.rect.h,
                    ))
                });
                for line in &text.lines.lines {
                    let bounds = Rect::new(
                        x + line.left,
                        y + line.top,
                        line.width.max(1.0),
                        line.height,
                    )
                    .intersect(text_clip);
                    if bounds.is_empty() || !nearest && !bounds.contains(point) {
                        continue;
                    }
                    let dx = (point.x - point.x.clamp(bounds.x, bounds.x + bounds.w)).abs();
                    let dy = (point.y - point.y.clamp(bounds.y, bounds.y + bounds.h)).abs();
                    let score = (dy, dx);
                    if score >= distance {
                        continue;
                    }
                    best = Some(TextHit {
                        row: row.id,
                        rev: held.rev,
                        index: cursor.index(),
                        base,
                        text,
                        line,
                        x: point.x - x,
                    });
                    if score == (0.0, 0.0) {
                        break 'rows;
                    }
                    distance = score;
                }
            }
        }
        best
    }
}

#[cfg(test)]
mod selection_clip_tests {
    use super::*;

    #[test]
    fn clip_culling_keeps_antialiased_and_rounded_boundary_lines() {
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let clip = Rect::new(10.3, 17.2, 200.7, 50.6);
            for row_y in [-100_000.5, -230.75, -0.5, 0.5, 25.25] {
                let bounds = SelectionClipY::new(clip, row_y, scale).unwrap();
                for height in [0.25, 3.5, 16.0, 40.0] {
                    for y in [-100.0, -1.0, 0.0, 1.0, 17.2, 18.0, 67.5, 68.0, 100.0, 200.0] {
                        let line = Line {
                            glyphs: 0..0,
                            bytes: 0..0,
                            width: 12.0,
                            left: 0.0,
                            top: y - row_y - 8.0,
                            height,
                            baseline: 0.0,
                        };
                        let top = (8.0 + line.top) * scale + (row_y * scale + 0.5).floor();
                        let bottom = top + height * scale;
                        let clip_top = clip.y * scale;
                        let clip_bottom =
                            (clip_top + clip.h * scale).max((clip.y + clip.h) * scale);
                        let possibly_drawn = bottom + 1.0 > clip_top && top - 1.0 < clip_bottom;
                        if possibly_drawn {
                            assert!(!bounds.excludes(8.0, &line));
                        }
                        if y < -50.0 || y > 150.0 {
                            assert!(bounds.excludes(8.0, &line));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn clip_culling_falls_back_for_uncertain_device_coordinates() {
        let clip = Rect::new(0.0, 0.0, 100.0, 100.0);
        for (row_y, scale) in [
            (0.0, 0.0),
            (0.0, f32::NAN),
            (-2_000_000.0, 1.0),
            (0.0, f32::INFINITY),
        ] {
            assert!(SelectionClipY::new(clip, row_y, scale).is_none());
        }
        let bounds = SelectionClipY::new(clip, 0.0, 1.0).unwrap();
        for top in [f32::NAN, f32::INFINITY, -2_000_000.0, 2_000_000.0] {
            let line = Line {
                glyphs: 0..0,
                bytes: 0..0,
                width: 12.0,
                left: 0.0,
                top,
                height: 16.0,
                baseline: 0.0,
            };
            assert!(!bounds.excludes(0.0, &line));
        }
        assert!(
            SelectionClipY::new(Rect::new(0.0, 0.0, f32::from_bits(1), 100.0), 0.0, 1.0).is_none()
        );
        let tiny = SelectionClipY::new(Rect::new(0.0, 0.0, 1.0e37, 1.0e37), 0.0, 1.0e-33).unwrap();
        let line = Line {
            glyphs: 0..0,
            bytes: 0..0,
            width: 12.0,
            left: 0.0,
            top: 2.0e38,
            height: 2.0e38,
            baseline: 0.0,
        };
        assert!(!(line.top + line.height).is_finite());
        assert!(!tiny.excludes(0.0, &line));
    }
}
