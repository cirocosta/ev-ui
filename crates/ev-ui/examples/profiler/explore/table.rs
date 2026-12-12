use super::{
    ACCENT, Action, Bold, Canvas, DIM, Explorer, FOCUS, LINE, Label, MUTED, Normal, PAD, PANEL,
    RAISED, ROW, Rect, SUBTLE, Small, TEXT, amount, paint::scrollbar, percent, tint,
};

impl Explorer {
    pub(super) fn table(&mut self, canvas: &mut Canvas) {
        let area = self.layout.table;
        let top = area.y;
        canvas.fill(area, PANEL, 0.);
        canvas.fill(Rect::new(area.x, top, area.w, 1.), LINE, 0.);
        let mut buf = Label::new();
        canvas.text(PAD, top + 23., Bold, TEXT, "Bottom-up");
        canvas.fill(Rect::new(PAD, top + 33., 66., 2.), ACCENT, 0.);
        canvas.fill(Rect::new(0., top + 35., area.w, 26.), SUBTLE, 0.);
        let right = area.max().x - 20.;
        canvas.right(
            right,
            top + 23.,
            Small,
            MUTED,
            buf.format(format_args!("{} functions", self.selection.costs.hot.len())),
        );
        let bar_w = (area.w * 0.12).floor();
        let share = right - 88.;
        let total = share - 74.;
        let start = total - bar_w - 104.;
        for (edge, name) in [(start, "Self"), (total, "Total"), (share, "Self %")] {
            canvas.right(edge, top + 52., Small, MUTED, name);
        }
        canvas.text(PAD, top + 52., Small, MUTED, "Function");
        let page = self.layout.page();
        let selection = &mut self.selection;
        selection.scroll = selection
            .scroll
            .min(selection.costs.hot.len().saturating_sub(page) as f32);
        let first = selection.scroll as usize;
        let selection = &self.selection;
        let selected = selection.focus_symbol(&self.profile);
        let unit = self.active().unit;
        for (i, &sym) in selection
            .costs
            .hot
            .iter()
            .enumerate()
            .skip(first)
            .take(page)
        {
            let y = top + 63. + ROW * (i - first) as f32;
            let area = Rect::new(area.x, y, area.w, ROW);
            if Some(sym) == selected || self.over(area) {
                canvas.fill(area, if selected == Some(sym) { FOCUS } else { RAISED }, 0.);
            }
            self.hits.push((area, Action::Row(i)));
            let func = self.profile.symbol(sym);
            let cost = selection.costs.symbol(sym);
            let color = tint(&func.name);
            canvas.fill(Rect::new(PAD, y + 9., 8., 8.), color, 2.);
            canvas.fit(PAD + 17., y + 17., start - 150., Normal, TEXT, &func.name);
            canvas.right(
                start,
                y + 16.,
                Small,
                TEXT,
                amount(&mut buf, unit, cost.direct),
            );
            let frac = percent(cost.direct, selection.costs.total());
            canvas.fill(Rect::new(start + 13., y + 10., bar_w, 5.), LINE, 2.);
            canvas.fill(
                Rect::new(
                    start + 13.,
                    y + 10.,
                    (bar_w * frac as f32 / 100.).max(1.),
                    5.,
                ),
                color,
                2.,
            );
            canvas.right(
                total,
                y + 16.,
                Small,
                MUTED,
                amount(&mut buf, unit, cost.total),
            );
            canvas.right(
                share,
                y + 16.,
                Small,
                TEXT,
                buf.format(format_args!("{frac:.2}%")),
            );
            canvas.right(
                right,
                y + 16.,
                Small,
                DIM,
                buf.format(format_args!("#{}", i + 1)),
            );
        }
        scrollbar(
            canvas,
            Rect::new(right + 12., top + 64., 4., area.h - 71.),
            selection.scroll,
            selection.costs.hot.len(),
            page,
        );
    }

    pub(super) fn details(&mut self, canvas: &mut Canvas) {
        let area = self.layout.detail;
        let left = area.x + 17.;
        let width = area.w - 34.;
        canvas.fill(area, 0x151a21, 0.);
        canvas.fill(Rect::new(area.x, area.y, 1., area.h), LINE, 0.);
        canvas.fill(Rect::new(area.x, area.y, area.w, 1.), LINE, 0.);
        let mut buf = Label::new();
        canvas.text(left, area.y + 23., Bold, TEXT, "Details");
        if let Some(i) = self.selection.mark {
            self.button(
                canvas,
                Rect::new(area.max().x - 69., area.y + 6., 53., 23.),
                "Copy",
                Action::Copy,
            );
            let m = self.active().marks[i];
            let event = self.profile.symbol(m.symbol);
            canvas.text(left, area.y + 57., Small, ACCENT, "Event");
            canvas.text(
                left + 60.,
                area.y + 57.,
                Small,
                super::BLUE,
                super::time::timestamp(&mut buf, m.at, 1),
            );
            canvas.fit(left, area.y + 85., width, Bold, TEXT, &event.name);
            canvas.fit(left, area.y + 107., width, Normal, MUTED, &event.detail);
            return;
        }
        let Some(focus) = self.selection.focus else {
            canvas.text(
                left,
                area.y + 57.,
                Normal,
                MUTED,
                "Select a function to inspect its callers.",
            );
            return;
        };
        self.button(
            canvas,
            Rect::new(area.max().x - 69., area.y + 6., 53., 23.),
            "Copy",
            Action::Copy,
        );
        if let Some(i) = self.selection.record {
            let r = self.active().records[i];
            canvas.fit(
                left + 62.,
                area.y + 23.,
                width - 125.,
                Small,
                super::BLUE,
                super::time::timestamp(&mut buf, r.at, 1),
            );
        }
        self.stack_details(canvas, focus.stack);
    }

    fn stack_details(&mut self, canvas: &mut Canvas, stack: super::StackId) {
        let area = self.layout.detail;
        let left = area.x + 17.;
        let width = area.w - 34.;
        let mut buf = Label::new();
        let symbol = self.profile.node(stack).unwrap().symbol;
        let func = self.profile.symbol(symbol);
        let color = tint(&func.name);
        canvas.fill(Rect::new(left, area.y + 45., 4., 35.), color, 2.);
        canvas.fit(
            left + 13.,
            area.y + 56.,
            width - 13.,
            Bold,
            TEXT,
            &func.name,
        );
        let sub = if func.detail.is_empty() {
            self.active().name.as_str()
        } else {
            &func.detail
        };
        canvas.fit(left + 13., area.y + 76., width - 13., Small, MUTED, sub);
        let stats = &self.selection.costs;
        let cost = stats.symbol(symbol);
        for (i, (name, n)) in [
            ("Self", cost.direct),
            ("Total", cost.total),
            ("Path", stats.cost(stack).total),
        ]
        .into_iter()
        .enumerate()
        {
            let x = left + width / 3. * i as f32;
            canvas.text(x, area.y + 104., Small, DIM, name);
            canvas.fit(
                x,
                area.y + 125.,
                width / 3. - 2.,
                Bold,
                TEXT,
                amount(&mut buf, self.active().unit, n),
            );
        }
        canvas.fill(Rect::new(left, area.y + 140., width, 1.), LINE, 0.);
        canvas.text(left, area.y + 162., Bold, TEXT, "Call stack");
        canvas.right(
            area.max().x - 17.,
            area.y + 162.,
            Small,
            DIM,
            "selected first",
        );
        let mut cursor = stack;
        let max = ((area.h - 172.) / 22.).floor() as usize;
        for i in 0..max {
            let Some(node) = self.profile.node(cursor) else {
                break;
            };
            let name = &self.profile.symbol(node.symbol).name;
            let rect = Rect::new(left - 5., area.y + 171. + 22. * i as f32, width + 10., 22.);
            if self.over(rect) {
                canvas.fill(rect, RAISED, 3.);
            }
            canvas.fill(Rect::new(left, rect.y + 8., 6., 6.), tint(name), 1.5);
            canvas.fit(
                left + 14.,
                rect.y + 15.,
                width - 16.,
                Normal,
                if i == 0 { TEXT } else { MUTED },
                name,
            );
            // Only resolve the exact call site when this row is clicked.
            self.hits.push((rect, Action::Caller(cursor)));
            cursor = node.parent;
        }
    }
}
