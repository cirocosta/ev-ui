//! A wall clock view. Use the same viewport for draw and hit testing.
//! A point's statistical weight is never drawn as an elapsed interval.
use super::events::Item;
use super::{
    ACCENT, Action, BAND, BLUE, Bold, Canvas, Chart, DIM, Explorer, Graph, Kind, LINE, Label, MINT,
    MUTED, Normal, PANEL, Point, Rect, Small, StackId, TEXT, amount, chart::chart_label, fraction,
    paint::scrollbar, tick, tint,
};
use crate::profile::timeline::Viewport;

impl Explorer {
    pub(super) fn time_hit(&self, p: Point) -> Option<Action> {
        let area = self.layout.chart;
        if self.chart != Chart::Time
            || self.tracks.is_some()
            || !area.contains(p)
            || p.y < area.y + BAND
        {
            return None;
        }
        let x = (p.x - area.x) as usize;
        let y = ((p.y - area.y - BAND) / BAND) as usize;
        let stack = self.timeline.at(x, y)?;
        let (i, _) = self.timeline.observation(x)?;
        Some(Action::Observation(i, stack))
    }

    pub(super) fn choose_record(&mut self, i: usize, stack: StackId, zoom: bool) {
        let Some(bar) = Graph::locate(&self.profile, &self.selection.costs, stack) else {
            return;
        };
        let r = self.active().records[i];
        let interval = self.active().kind == Kind::Intervals;
        let s = &mut self.selection;
        s.focus = Some(bar);
        s.stack_scroll = 0.;
        s.mark = None;
        s.record = Some(i);
        self.show_event(r.at, interval.then_some(r.weight), zoom);
        self.reveal_event(Item::Record(i));
        self.reveal_stack(stack);
    }

    pub(super) fn choose_mark(&mut self, i: usize, zoom: bool) {
        self.selection.mark = Some(i);
        self.selection.record = None;
        self.selection.focus = None;
        self.show_event(self.active().marks[i].at, None, zoom);
        self.reveal_event(Item::Mark(i));
    }

    fn show_event(&mut self, start: u64, duration: Option<u64>, zoom: bool) {
        let s = &mut self.selection;
        let full = &s.time.full;
        let at = start.max(full.start);
        let end = (start + duration.unwrap_or(1)).min(full.end);
        if zoom && duration.is_some() {
            s.time.show(at..end);
        } else if zoom || at >= s.time.shown.end || end <= s.time.shown.start {
            let old = s.time.shown.end - s.time.shown.start;
            let width = if zoom { (old / 4).max(1) } else { old };
            let start = at
                .saturating_sub(width / 2)
                .clamp(full.start, full.end - width);
            s.time.show(start..start + width);
        }
    }

    pub(super) fn step_record(&mut self, direction: i8) {
        let s = &self.selection;
        let range = &s.costs.records;
        if range.is_empty() {
            return;
        }
        let i = if let Some(current) = s.record {
            current.saturating_add_signed(isize::from(direction))
        } else {
            let shown = self.active().inside(&s.time.shown);
            if direction > 0 {
                shown.start
            } else {
                shown.end.saturating_sub(1)
            }
        }
        .clamp(range.start, range.end - 1);
        let stack = self.active().records[i].stack;
        self.choose_record(i, stack, false);
    }

    fn reveal_stack(&mut self, stack: StackId) {
        let depth = usize::from(self.profile.node(stack).unwrap().depth);
        let page = self.chart_depth();
        let top = &mut self.selection.depth;
        if depth <= *top as usize || depth > *top as usize + page {
            *top = depth.saturating_sub(page) as f32;
        }
    }

    pub(super) fn clock_chart(&mut self, canvas: &mut Canvas, top: f32, page: usize) {
        let area = self.layout.chart;
        let range = &self.selection.time.shown;
        let width = area.w as usize;
        self.timeline.update(
            &self.profile,
            &self.profile.tracks[self.track],
            Viewport {
                range: range.clone(),
                width,
                top: top as usize,
                depth: page,
                selected: self.selection.record,
            },
        );
        self.ruler(canvas);
        let view = &self.selection.time.shown;
        let selected = self.selection.focus.map(|b| b.stack);
        let hover = self.pointer.and_then(|p| self.time_hit(p));
        let hovered = match hover {
            Some(Action::Observation(_, stack)) => Some(stack),
            _ => None,
        };
        let y0 = area.y + BAND;
        for i in 0..page {
            let y = y0 + i as f32 * BAND;
            for tile in self.timeline.row(i) {
                let x = area.x + tile.start as f32;
                let span = (tile.end - tile.start) as f32;
                let w = if span > 4. { span - 1. } else { span };
                let rect = Rect::new(x, y, w, BAND - 1.);
                let symbol = self.profile.node(tile.stack).unwrap().symbol;
                let name = &self.profile.symbol(symbol).name;
                let color = if hovered == Some(tile.stack) && self.over(Rect::new(x, y, span, BAND))
                {
                    TEXT
                } else if selected == Some(tile.stack) {
                    ACCENT
                } else {
                    tint(name)
                };
                canvas.fill(rect, color, if w >= 5. { 1.5 } else { 0. });
                if w > 32. {
                    canvas.fit(
                        x + 5.,
                        y + 14.,
                        w - 10.,
                        Normal,
                        0x101927,
                        chart_label(name, w - 10.),
                    );
                }
            }
        }
        let selected = self
            .selection
            .record
            .map(|i| self.active().records[i].at.max(self.selection.range.start))
            .or_else(|| self.selection.mark.map(|i| self.active().marks[i].at));
        if let Some(at) = selected.filter(|t| view.contains(t)) {
            let x = area.x + (fraction(view, at) * f64::from(area.w)).floor() as f32;
            canvas.fill(Rect::new(x, y0 - 4., 1., area.h - BAND + 4.), TEXT, 0.);
            canvas.fill(Rect::new(x - 3., y0 - 5., 7., 4.), TEXT, 1.);
        }
        if let Some(p) = self
            .pointer
            .filter(|&p| area.contains(p) && self.tracks.is_none())
        {
            canvas.shade(Rect::new(p.x.floor(), y0, 1., area.h - BAND), TEXT, 155);
        }
        if self.active().inside(view).is_empty() {
            let label = if self.active().marks_inside(view).is_empty() {
                "No observations in this time window"
            } else {
                "Select a flag on the time ruler to inspect an event"
            };
            canvas.text(area.x + 14., y0 + 30., Normal, MUTED, label);
        }
        scrollbar(
            canvas,
            Rect::new(area.max().x + 4., y0, 4., area.h - BAND),
            top,
            self.selection.costs.depth,
            page,
        );
    }

    fn ruler(&mut self, canvas: &mut Canvas) {
        let area = self.layout.chart;
        let range = &self.selection.time.shown;
        let divisions = ((area.w / 138.).floor() as u64).clamp(1, range.end - range.start);
        let mut buf = Label::new();
        for i in 0..=divisions {
            let part = i as f64 / divisions as f64;
            let x = area.x + (f64::from(area.w) * part).round() as f32;
            let at = tick(range, part);
            canvas.fill(Rect::new(x, area.y + 15., 1., area.h - 15.), LINE, 0.);
            let label = timestamp(&mut buf, at, range.end - range.start);
            if i == divisions {
                canvas.right(x - 4., area.y + 12., Small, DIM, label);
            } else {
                canvas.text(x + 4., area.y + 12., Small, DIM, label);
            }
        }
        for &(x, i) in &self.timeline.flags {
            let x = area.x + x as f32;
            let y = area.y + BAND;
            let r = Rect::new(x - 4., y - 11., 8., 13.);
            let color = if self.over(r) || self.selection.mark == Some(i) {
                TEXT
            } else {
                ACCENT
            };
            canvas.fill(Rect::new(x, y - 7., 1., area.h - BAND + 7.), color, 0.);
            canvas.fill(Rect::new(x - 3., y - 7., 7., 5.), color, 1.);
            self.hits.push((r, Action::Mark(i)));
        }
    }

    pub(super) fn time_tooltip(&self, canvas: &mut Canvas, pointer: Point) {
        let mut buf = Label::new();
        let track = self.active();
        let unit = track.unit;
        let area = self.layout.chart;
        let (symbol, clock, weight, group) = match self.hit(pointer) {
            Some(Action::Mark(i)) => {
                let m = track.marks[i];
                (m.symbol, m.at, None, None)
            }
            Some(Action::Observation(i, stack)) => {
                let r = track.records[i];
                let (_, peers) = self
                    .timeline
                    .observation((pointer.x - area.x) as usize)
                    .unwrap();
                (
                    self.profile.node(stack).unwrap().symbol,
                    r.at,
                    Some(r.weight),
                    (peers.len() > 1).then_some((i + 1 - peers.start, peers.len())),
                )
            }
            _ => return,
        };
        let sym = self.profile.symbol(symbol);
        let w = (canvas.area.w * 0.40).clamp(420., 720.);
        let h = 60.
            + if sym.detail.is_empty() { 0. } else { 21. }
            + if group.is_some() { 21. } else { 0. };
        let x = (pointer.x + 14.).min(canvas.area.w - w - 10.);
        let y = (pointer.y + 17.).min(canvas.area.h - h - 6.);
        canvas.fill(Rect::new(x + 2., y + 4., w, h), 0x080b0e, 7.);
        canvas.fill(Rect::new(x, y, w, h), PANEL, 7.);
        canvas.outline(Rect::new(x, y, w, h), 0x485463, 1., 7.);
        canvas.fill(Rect::new(x + 13., y + 15., 8., 8.), tint(&sym.name), 2.);
        canvas.fit(x + 29., y + 24., w - 42., Bold, TEXT, &sym.name);
        let edge = canvas.text(x + 13., y + 45., Small, BLUE, timestamp(&mut buf, clock, 1));
        if let Some(n) = weight {
            let edge = if track.kind == Kind::Intervals {
                let edge = canvas.text(edge + 7., y + 45., Small, MUTED, "-");
                canvas.text(
                    edge + 7.,
                    y + 45.,
                    Small,
                    BLUE,
                    timestamp(&mut buf, clock + n, 1),
                )
            } else {
                canvas.text(edge + 18., y + 45., Small, MUTED, "Weight")
            };
            canvas.text(edge + 10., y + 45., Small, MINT, amount(&mut buf, unit, n));
        }
        let mut line = y + 66.;
        if let Some((pos, count)) = group {
            canvas.text(
                x + 13.,
                line,
                Small,
                ACCENT,
                buf.format(format_args!(
                    "{pos} of {count} at this pixel     Click then use left / right"
                )),
            );
            line += 21.;
        }
        if !sym.detail.is_empty() {
            canvas.fit(x + 13., line, w - 26., Small, DIM, &sym.detail);
        }
    }
}

// Format integer nanoseconds without losing small differences late in a trace.
pub(super) fn timestamp(buf: &mut Label, at: u64, span: u64) -> &str {
    let ms = at / 1_000_000;
    let ns = at % 1_000_000;
    if span >= 1_000_000_000 {
        buf.format(format_args!("{ms} ms"))
    } else if span >= 1_000_000 {
        buf.format(format_args!("{ms}.{:03} ms", ns / 1000))
    } else {
        buf.format(format_args!("{ms}.{ns:06} ms"))
    }
}
