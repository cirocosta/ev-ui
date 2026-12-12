use super::{
    Action, BAND, BLUE, Bold, Canvas, Chart, DIM, Explorer, Label, MINT, MUTED, Normal, PAD, PANEL,
    Rect, Small, TEXT, Unit, amount, fraction, paint::scrollbar, percent, tick, tint,
};

impl Explorer {
    pub(super) fn chart(&mut self, canvas: &mut Canvas) {
        let area = self.layout.chart;
        let page = self.chart_depth();
        let depth = self.selection.costs.depth;
        let top = self
            .selection
            .depth
            .clamp(0., depth.saturating_sub(page) as f32);
        self.selection.depth = top;
        canvas.fill(area, 0x131820, 3.);
        if self.chart == Chart::Time {
            self.clock_chart(canvas, top, page);
            self.chart_header(canvas, area, depth);
            return;
        }
        self.chart_header(canvas, area, depth);
        if self.selection.costs.total() == 0 {
            canvas.text(
                area.x + 16.,
                area.y + 33.,
                Normal,
                MUTED,
                "No stack samples in this range",
            );
            return;
        }
        let selection = &self.selection;
        let picked = selection.focus_symbol(&self.profile);
        for i in 0..page {
            let y = area.y + i as f32 * BAND;
            let span = f64::from(area.w);
            let window = &selection.axis.shown;
            let mut bars = selection
                .graph
                .visible(&selection.costs, i + top as usize, window);
            while let Some((&bar, tail)) = bars.split_first() {
                let last = bar.bounds(&selection.costs).end;
                let left = (fraction(window, bar.at) * span).round() as f32;
                let right = (fraction(window, last) * span).round() as f32;
                bars = tail;
                if right <= left {
                    // Jump over whole runs that cover no pixel centers.
                    // Keep the original integer bounds for hover and zoom.
                    if bars.len() > 8 {
                        let next = tick(window, (f64::from(left) + 0.5) / span);
                        let skip = bars.partition_point(|b| b.bounds(&selection.costs).end < next);
                        bars = &bars[skip..];
                    }
                    continue;
                }
                let rect = Rect::new(area.x + left, y, (right - left - 1.).max(1.), BAND - 1.);
                let symbol = self.profile.node(bar.stack).unwrap().symbol;
                let name = &self.profile.symbol(symbol).name;
                let hover = self.over(rect) && self.tracks.is_none();
                let selected = selection.focus.is_some_and(|f| f.bar == bar);
                let color = if hover { TEXT } else { tint(name) };
                canvas.fill(rect, color, if rect.w >= 5. { 1.8 } else { 0. });
                if rect.w >= 3. && (selected || picked == Some(symbol)) {
                    canvas.outline(
                        rect,
                        if selected { TEXT } else { 0xffdfad },
                        if selected { 2. } else { 1. },
                        1.8,
                    );
                }
                if rect.w > 32. {
                    let label = chart_label(name, rect.w - 12.);
                    canvas.fit(
                        rect.x + 6.,
                        rect.y + 14.,
                        rect.w - 12.,
                        Normal,
                        0x101927,
                        label,
                    );
                }
                self.hits.push((rect, Action::Select(bar)));
            }
        }
        scrollbar(
            canvas,
            Rect::new(area.max().x + 4., area.y, 4., area.h),
            top,
            depth,
            page,
        );
    }

    fn chart_header(&mut self, canvas: &mut Canvas, area: Rect, depth: usize) {
        let mut buf = Label::new();
        let mut x = PAD;
        for (mode, label) in [(Chart::Flame, "Flame graph"), (Chart::Time, "Stack chart")] {
            if !self.supports_chart(mode) {
                continue;
            }
            let width = canvas.width(Bold, label);
            let r = Rect::new(x - 4., 147., width + 8., 26.);
            let active = mode == self.chart;
            let ink = if active || self.over(r) { TEXT } else { MUTED };
            canvas.text(x, 163., Bold, ink, label);
            if active {
                canvas.fill(Rect::new(x, 170., width, 2.), MINT, 1.);
            }
            self.hits.push((r, Action::Chart(mode)));
            x += width + 19.;
        }
        let timed = self.chart == Chart::Time;
        let mut edge = canvas.area.w - PAD;
        let controls = if timed {
            [
                (Action::Fit, "Fit", 44.),
                (Action::In, "+", 30.),
                (Action::Out, "-", 30.),
                (Action::Step(1), "Next", 49.),
                (Action::Step(-1), "Prev", 49.),
                (Action::UseRange, "Use range", 88.),
            ]
        } else {
            [
                (Action::Fit, "Fit", 44.),
                (Action::In, "+", 30.),
                (Action::Out, "-", 30.),
                (Action::Focus, "Focus", 63.),
                (Action::Back, "Back", 52.),
                (Action::Fit, "", 0.),
            ]
        };
        for (action, label, w) in controls {
            if w == 0.
                || (action == Action::Back && self.history.is_empty())
                || (action == Action::UseRange && self.selection.time.shown == self.selection.range)
                || (matches!(action, Action::Step(_))
                    && self.selection.costs.records.is_empty()
                    && self.selection.costs.marks.is_empty())
            {
                continue;
            }
            edge -= w;
            self.button(canvas, Rect::new(edge, area.y - 30., w, 24.), label, action);
            edge -= 5.;
        }
        let (axis, unit) = if timed {
            (&self.selection.time, Unit::Time)
        } else {
            (&self.selection.axis, self.active().unit)
        };
        let n = axis.shown.end - axis.shown.start;
        let zoom = (axis.full.end - axis.full.start) as f64 / n as f64;
        let x = canvas.text(
            x + 8.,
            163.,
            Small,
            DIM,
            if self.active().records.is_empty() {
                "Markers"
            } else {
                buf.format(format_args!("{depth} levels"))
            },
        );
        let x = canvas.text(
            x + 18.,
            163.,
            Small,
            MUTED,
            if timed { "Span" } else { "Width" },
        );
        let x = canvas.text(x + 8., 163., Small, BLUE, amount(&mut buf, unit, n));
        let extra = if timed && self.timeline.grouped > 0 {
            buf.format(format_args!(
                "{zoom:.1}x     {} grouped",
                self.timeline.grouped
            ))
        } else {
            buf.format(format_args!("{zoom:.1}x"))
        };
        canvas.fit(x + 10., 163., edge - x - 20., Small, DIM, extra);
    }

    pub(super) fn tooltip(&self, canvas: &mut Canvas) {
        let Some(pointer) = self.pointer else { return };
        if self.brush.is_some() {
            return;
        }
        if self.chart == Chart::Time {
            self.time_tooltip(canvas, pointer);
            return;
        }
        let Some(Action::Select(bar)) = self.hit(pointer) else {
            return;
        };
        let symbol = self.profile.node(bar.stack).unwrap().symbol;
        let name = self.profile.symbol(symbol);
        let w = (canvas.area.w * 0.38).clamp(360., 700.);
        let h = if name.detail.is_empty() { 62. } else { 83. };
        let x = (pointer.x + 14.).min(canvas.area.w - w - 10.);
        let y = (pointer.y + 17.).min(canvas.area.h - h - 6.);
        canvas.fill(Rect::new(x + 2., y + 4., w, h), 0x080b0e, 7.);
        canvas.fill(Rect::new(x, y, w, h), PANEL, 7.);
        canvas.outline(Rect::new(x, y, w, h), 0x485463, 1., 7.);
        canvas.fill(Rect::new(x + 13., y + 15., 8., 8.), tint(&name.name), 2.);
        canvas.fit(x + 29., y + 24., w - 42., Bold, TEXT, &name.name);
        let mut buf = Label::new();
        let unit = self.active().unit;
        let cost = self.selection.costs.cost(bar.stack);
        let x0 = canvas.text(x + 13., y + 46., Small, MUTED, "Path");
        let x0 = canvas.text(
            x0 + 7.,
            y + 46.,
            Small,
            MINT,
            amount(&mut buf, unit, cost.total),
        );
        let x0 = canvas.text(
            x0 + 12.,
            y + 46.,
            Small,
            MUTED,
            buf.format(format_args!(
                "{:.2}%",
                percent(cost.total, self.selection.costs.total())
            )),
        );
        let x0 = canvas.text(x0 + 18., y + 46., Small, MUTED, "Self");
        canvas.text(
            x0 + 7.,
            y + 46.,
            Small,
            TEXT,
            amount(&mut buf, unit, cost.direct),
        );
        if !name.detail.is_empty() {
            canvas.fit(x + 13., y + 67., w - 26., Small, DIM, &name.detail);
        }
    }
}

pub(super) fn chart_label(name: &str, width: f32) -> &str {
    if name.len() as f32 * 6.4 <= width {
        return name;
    }
    let base = name.split_once("::<").map_or(name, |selection| selection.0);
    if let Some((_, method)) = base.rsplit_once("::")
        && !method.is_empty()
    {
        return method;
    }
    name
}
