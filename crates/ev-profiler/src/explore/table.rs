use super::{
    ACCENT, Action, Bold, Canvas, DIM, Entry, Explorer, FOCUS, Focus, LINE, Label, MINT, MUTED,
    Normal, PAD, PANEL, RAISED, ROW, Rect, SUBTLE, Small, Sort, StackId, TEXT, Tab, amount,
    paint::scrollbar, percent, tint,
};

struct Row {
    action: Action,
    symbol: super::SymbolId,
    cost: crate::profile::analysis::Cost,
    selected: bool,
    expand: Option<bool>,
    indent: f32,
}

struct Columns {
    right: f32,
    percent: f32,
    total: f32,
    direct: f32,
    bar: f32,
}

impl Columns {
    fn new(area: Rect) -> Self {
        let right = area.max().x - 20.;
        let percent = right - 66.;
        let total = percent - 74.;
        let bar = (area.w * 0.102).floor();
        let direct = total - bar - 101.;
        Self {
            right,
            percent,
            total,
            direct,
            bar,
        }
    }

    fn meter(&self, canvas: &mut Canvas, y: f32, frac: f64, color: u32) {
        let x = self.direct + 10.;
        canvas.fill(Rect::new(x, y + 10., self.bar, 5.), LINE, 2.);
        if frac > 0. {
            let width = (self.bar * frac as f32 / 100.).max(1.);
            canvas.fill(Rect::new(x, y + 10., width, 5.), color, 2.);
        }
    }
}

impl Explorer {
    pub(super) fn table(&mut self, canvas: &mut Canvas) {
        let area = self.layout.table;
        let top = area.y;
        canvas.fill(area, PANEL, 0.);
        canvas.fill(Rect::new(area.x, top, area.w, 1.), LINE, 0.);
        let mut buf = Label::new();
        let tab = self.selection.rows.tab;
        let mut x = PAD;
        for (kind, label) in [
            (Tab::Functions, "Function list"),
            (Tab::Tree, "Call tree"),
            (Tab::Inverted, "Inverted"),
            (Tab::Events, "Events"),
        ] {
            if (kind == Tab::Events && self.active().kind == super::Kind::Aggregate)
                || (kind != Tab::Events && self.active().records.is_empty())
            {
                continue;
            }
            let w = canvas.width(Bold, label);
            let target = Rect::new(x - 6., top, w + 12., 34.);
            let selected = tab == kind;
            canvas.text(
                x,
                top + 23.,
                Bold,
                if selected || self.over(target) {
                    TEXT
                } else {
                    MUTED
                },
                label,
            );
            if selected {
                canvas.fill(Rect::new(x, top + 33., w, 2.), ACCENT, 0.);
            }
            self.hits.push((target, Action::Tab(kind)));
            x += w + 23.;
        }
        canvas.fill(Rect::new(0., top + 35., area.w, 26.), SUBTLE, 0.);
        let cols = Columns::new(area);
        let s = &mut self.selection;
        let len = s.rows.len(&s.costs);
        let desc = match tab {
            Tab::Functions => buf.format(format_args!("{} functions", s.costs.functions().len())),
            Tab::Inverted | Tab::Tree => buf.format(format_args!("{len} paths shown")),
            Tab::Events if s.costs.records.is_empty() => {
                buf.format(format_args!("{} markers", s.costs.marks.len()))
            }
            Tab::Events => buf.format(format_args!(
                "{} readings    {} markers",
                s.costs.records.len(),
                s.costs.marks.len()
            )),
        };
        if x + canvas.width(Small, desc) < cols.right {
            canvas.right(cols.right, top + 23., Small, MUTED, desc);
        }
        let page = self.layout.page();
        s.rows.scroll = s.rows.scroll.min(len.saturating_sub(page) as f32);
        let at = s.rows.scroll;
        let first = at as usize;
        if tab == Tab::Events {
            self.event_rows(canvas, first..(first + page).min(len), cols.right);
        } else {
            self.headings(canvas, &cols, top);
            for i in first..(first + page).min(len) {
                let y = top + 63. + ROW * (i - first) as f32;
                let r = Rect::new(area.x, y, area.w, ROW);
                self.table_row(canvas, &cols, i, r);
            }
        }
        scrollbar(
            canvas,
            Rect::new(cols.right + 12., top + 64., 4., area.h - 71.),
            at,
            len,
            page,
        );
    }

    fn self_share(&self) -> bool {
        let rows = &self.selection.rows;
        rows.tab == Tab::Functions && rows.sort != Sort::Total
    }

    fn headings(&mut self, canvas: &mut Canvas, cols: &Columns, top: f32) {
        let rows = &self.selection.rows;
        let y = top + 52.;
        let inverted = rows.tab == Tab::Inverted;
        let sortable = rows.tab == Tab::Functions;
        for (by, name, edge) in [
            (
                Sort::Name,
                if inverted {
                    "Leaf / caller"
                } else {
                    "Function"
                },
                PAD,
            ),
            (
                Sort::Direct,
                if inverted { "Leaf self" } else { "Self" },
                cols.direct,
            ),
            (
                Sort::Total,
                if inverted { "Attributed" } else { "Total" },
                cols.total,
            ),
        ] {
            let active = sortable && by == rows.sort;
            let w = canvas.width(Small, name);
            let x = if by == Sort::Name { edge } else { edge - w };
            let hit = Rect::new(x - 20., top + 35., w + 42., 26.);
            let hot = sortable && self.over(hit);
            canvas.text(
                x,
                y,
                Small,
                if active {
                    MINT
                } else if hot {
                    TEXT
                } else {
                    MUTED
                },
                name,
            );
            if sortable {
                self.hits.push((hit, Action::Sort(by)));
            }
            if active || hot {
                let left = if by == Sort::Name {
                    x + w + 6.
                } else {
                    x - 14.
                };
                let down = (by != Sort::Name) ^ (active && rows.reversed);
                let h = if down { 3. } else { -3. };
                let color = if active { MINT } else { MUTED };
                canvas.line(
                    (left, y - 4. - h / 2.),
                    (left + 3., y - 4. + h / 2.),
                    1.5,
                    color,
                );
                canvas.line(
                    (left + 3., y - 4. + h / 2.),
                    (left + 6., y - 4. - h / 2.),
                    1.5,
                    color,
                );
            }
        }
        let share = if self.self_share() {
            "Self %"
        } else if inverted {
            "Share"
        } else {
            "Total %"
        };
        canvas.right(cols.percent, y, Small, MUTED, share);
    }

    fn table_row(&mut self, canvas: &mut Canvas, cols: &Columns, i: usize, rect: Rect) {
        let mut buf = Label::new();
        let selection = &self.selection;
        let profile = &self.profile;
        let entry = selection.rows.get(i, profile, &selection.costs);
        let Row {
            action,
            symbol,
            cost,
            selected,
            expand,
            indent,
        } = self.describe(entry, cols);
        let color = tint(&profile.symbol(symbol).name);
        let selected = selected && selection.mark.is_none();
        let ink = if selected {
            FOCUS
        } else if self.over(rect) {
            RAISED
        } else if matches!(entry, Entry::Site(_)) {
            SUBTLE
        } else {
            PANEL
        };
        if ink != PANEL {
            canvas.fill(rect, ink, 0.);
        }
        self.hits.push((rect, action));
        let x = PAD + indent;
        let y = rect.y;
        if let Some(expanded) = expand {
            let target = Rect::new(x - 8., y, 26., ROW);
            self.disclosure(canvas, target, expanded);
            self.hits.push((target, Action::Toggle(i, entry)));
        }
        canvas.fill(Rect::new(x + 18., y + 9., 8., 8.), color, 2.);
        let w = cols.direct - 125. - x;
        if let Entry::Site(id) = entry {
            self.site_label(canvas, id, x + 34., y + 17., w);
        } else {
            canvas.fit(
                x + 34.,
                y + 17.,
                w,
                Normal,
                TEXT,
                &profile.symbol(symbol).name,
            );
        }
        let weight = if self.self_share() {
            cost.direct
        } else {
            cost.total
        };
        let frac = percent(weight, selection.costs.total());
        let unit = self.active().unit;
        canvas.right(
            cols.direct,
            y + 16.,
            Small,
            TEXT,
            if let Entry::Inverted(idx, ..) = entry
                && selection.rows.caller(idx).depth > 0
            {
                "-"
            } else {
                amount(&mut buf, unit, cost.direct)
            },
        );
        cols.meter(canvas, y, frac, color);
        canvas.right(
            cols.total,
            y + 16.,
            Small,
            MUTED,
            amount(&mut buf, unit, cost.total),
        );
        canvas.right(
            cols.percent,
            y + 16.,
            Small,
            TEXT,
            buf.format(format_args!("{frac:.2}%")),
        );
        let note = match entry {
            Entry::Function(index, _) => buf.format(format_args!("#{}", index + 1)),
            Entry::Inverted(index, ..) => {
                buf.format(format_args!("d{}", selection.rows.caller(index).depth))
            }
            Entry::Site(id) | Entry::Node(id, _) => {
                buf.format(format_args!("d{}", profile.node(id).unwrap().depth))
            }
        };
        canvas.right(cols.right, y + 16., Small, DIM, note);
    }

    fn disclosure(&self, canvas: &mut Canvas, target: Rect, expanded: bool) {
        let (x, y) = (target.x + 8., target.y);
        let shade = if self.over(target) { MINT } else { MUTED };
        let a = y + 12.;
        if expanded {
            canvas.line((x, a - 2.), (x + 4., a + 2.), 1.5, shade);
            canvas.line((x + 4., a + 2.), (x + 8., a - 2.), 1.5, shade);
        } else {
            canvas.line((x + 2., a - 4.), (x + 6., a), 1.5, shade);
            canvas.line((x + 6., a), (x + 2., a + 4.), 1.5, shade);
        }
    }

    #[cfg(test)]
    pub(super) fn selected_rows(&self) -> Vec<usize> {
        let s = &self.selection;
        let cols = Columns::new(self.layout.table);
        (0..s.rows.len(&s.costs))
            .filter(|&i| {
                self.describe(s.rows.get(i, &self.profile, &s.costs), &cols)
                    .selected
            })
            .collect()
    }

    fn describe(&self, entry: Entry, cols: &Columns) -> Row {
        let p = &self.profile;
        let s = &self.selection;
        match entry {
            Entry::Function(index, sym) => {
                let cost = s.costs.symbol(sym);
                let multiple = s
                    .graph
                    .heaviest(sym)
                    .is_some_and(|b| s.costs.cost(b.stack).direct < cost.direct);
                Row {
                    action: Action::Function(sym),
                    symbol: sym,
                    cost,
                    selected: s.focus_symbol(p) == Some(sym),
                    expand: multiple.then_some(s.rows.open == Some(index)),
                    indent: 0.,
                }
            }
            Entry::Inverted(index, stack, leaf) => {
                let row = s.rows.caller(index);
                Row {
                    action: Action::Caller { stack, leaf },
                    symbol: row.symbol,
                    cost: crate::profile::analysis::Cost {
                        direct: if row.depth == 0 { row.weight } else { 0 },
                        total: row.weight,
                    },
                    selected: s
                        .focus
                        .is_some_and(|f| f.bar.stack == stack && f.leaf == leaf),
                    expand: row.expandable.then_some(row.expanded),
                    indent: (row.depth as f32 * 15.).min((cols.direct - 250.).max(0.)),
                }
            }
            Entry::Site(id) | Entry::Node(id, _) => {
                let n = p.node(id).unwrap();
                let (expand, indent) = match entry {
                    Entry::Node(_, expanded) => (
                        (!s.costs.children(id).is_empty()).then_some(expanded),
                        (f32::from(n.depth - 1) * 15.).min((cols.direct - 250.).max(0.)),
                    ),
                    _ => (None, 18.),
                };
                Row {
                    action: Action::site(id),
                    symbol: n.symbol,
                    cost: s.costs.cost(id),
                    selected: s.focus.is_some_and(|f| f.bar.stack == id),
                    expand,
                    indent,
                }
            }
        }
    }

    fn site_label(&self, canvas: &mut Canvas, id: StackId, x: f32, y: f32, w: f32) {
        let end = x + w;
        let mut x = canvas.text(x, y, Small, DIM, "via") + 7.;
        let mut callers = self.profile.callers(id).skip(1).peekable();
        if callers.peek().is_none() {
            canvas.fit(x, y, end - x, Normal, MUTED, "(root)");
        }
        while let Some(sym) = callers.next() {
            let name = &self.profile.symbol(sym).name;
            x = canvas.fit_end(x, y, end - x, Normal, TEXT, name) + 6.;
            if x + 24. > end || callers.peek().is_none() {
                break;
            }
            x = canvas.text(x, y, Small, DIM, "<") + 6.;
        }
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
                super::time::timestamp(&mut buf, m.at),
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
                if self.selection.costs.records.is_empty() && !self.selection.costs.marks.is_empty()
                {
                    "Select a marker to see its details."
                } else {
                    "Select a function to inspect its callers."
                },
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
            let r = self.record_in_range(i);
            canvas.fit(
                left + 62.,
                area.y + 23.,
                width - 125.,
                Small,
                super::BLUE,
                super::time::timestamp(&mut buf, r.at),
            );
        }
        self.stack_details(canvas, focus);
    }

    fn stack_details(&mut self, canvas: &mut Canvas, focus: Focus) {
        let stack = focus.bar.stack;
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
        let unit = self.active().unit;
        for (i, (name, cost)) in [
            ("Function", stats.symbol(symbol)),
            ("This path", stats.cost(stack)),
        ]
        .into_iter()
        .enumerate()
        {
            let y = area.y + 111. + i as f32 * 20.;
            canvas.text(left, y, Small, if i == 0 { MUTED } else { MINT }, name);
            for (j, (title, value)) in [("Self", cost.direct), ("Total", cost.total)]
                .into_iter()
                .enumerate()
            {
                let right = left + width * (0.66 + j as f32 * 0.34);
                if i == 0 {
                    canvas.right(right, area.y + 93., Small, DIM, title);
                }
                canvas.right(right, y, Small, TEXT, amount(&mut buf, unit, value));
            }
        }
        canvas.fill(Rect::new(left, area.y + 140., width, 1.), LINE, 0.);
        self.callers(canvas, focus);
    }

    fn callers(&mut self, canvas: &mut Canvas, focus: Focus) {
        let area = self.layout.detail;
        let left = area.x + 17.;
        let width = area.w - 34.;
        let mut buf = Label::new();
        let depth = usize::from(self.profile.node(focus.leaf).unwrap().depth);
        let max = self.layout.stack_page();
        self.selection.stack_scroll = self
            .selection
            .stack_scroll
            .min(depth.saturating_sub(max) as f32);
        let skip = self.selection.stack_scroll as usize;
        let end = (skip + max).min(depth);
        canvas.text(left, area.y + 162., Bold, TEXT, "Call stack");
        canvas.text(
            left + 84.,
            area.y + 162.,
            Small,
            DIM,
            buf.format(format_args!("{}-{end} / {depth}", skip + 1)),
        );
        self.button(
            canvas,
            Rect::new(area.max().x - 108., area.y + 145., 92., 22.),
            "Copy stack",
            Action::CopyStack,
        );
        let mut cursor = focus.leaf;
        for _ in 0..skip {
            cursor = self.profile.node(cursor).unwrap().parent;
        }
        scrollbar(
            canvas,
            Rect::new(area.max().x - 8., area.y + 172., 4., area.h - 176.),
            self.selection.stack_scroll,
            depth,
            max,
        );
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
                if cursor == focus.bar.stack {
                    TEXT
                } else {
                    MUTED
                },
                name,
            );
            // Only resolve the exact call site when this row is clicked.
            self.hits.push((
                rect,
                Action::Caller {
                    stack: cursor,
                    leaf: focus.leaf,
                },
            ));
            cursor = node.parent;
        }
    }
}
