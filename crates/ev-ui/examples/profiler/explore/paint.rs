use super::{
    ACCENT, Action, BG, BLUE, Bold, Brush, Canvas, DIM, Explorer, FOCUS, Kind, LINE, Label, Layout,
    MINT, MUTED, Normal, PAD, PANEL, RAISED, Rect, Small, TEXT, Title, Unit, amount, fraction,
};

impl Explorer {
    pub fn draw(&mut self, canvas: &mut Canvas) {
        self.layout = Layout::new(canvas.area);
        self.hits.clear();
        canvas.fill(canvas.area, BG, 0.);
        self.header(canvas);
        self.activity(canvas);
        self.chart(canvas);
        self.table(canvas);
        self.details(canvas);
        self.footer(canvas);
        if self.tracks.is_some() {
            self.hits.clear();
            self.track_menu(canvas);
        } else {
            self.tooltip(canvas);
        }
    }

    pub(super) fn button(&mut self, canvas: &mut Canvas, r: Rect, label: &str, action: Action) {
        let hot = self.over(r);
        canvas.fill(r, if hot { FOCUS } else { RAISED }, 5.);
        let x = r.x + (r.w - canvas.width(Bold, label)) * 0.5;
        canvas.text(
            x,
            r.y + r.h * 0.5 + 4.,
            Bold,
            if hot { TEXT } else { MUTED },
            label,
        );
        self.hits.push((r, action));
    }

    fn header(&mut self, canvas: &mut Canvas) {
        let w = canvas.area.w;
        canvas.fill(Rect::new(0., 0., w, 52.), PANEL, 0.);
        canvas.fill(Rect::new(0., 51., w, 1.), LINE, 0.);
        for (i, height) in [9., 20., 14., 25., 8.].into_iter().enumerate() {
            canvas.fill(
                Rect::new(PAD + 5. * i as f32, 26. - height * 0.5, 3., height),
                ACCENT,
                1.5,
            );
        }
        canvas.text(PAD + 36., 32., Title, TEXT, "Profiler");
        canvas.fill(Rect::new(141., 16., 1., 21.), LINE, 0.);
        let source = self.profile.source;
        let badge = Rect::new(159., 15., canvas.width(Small, source) + 18., 22.);
        canvas.fill(badge, 0x18332f, 5.);
        canvas.text(badge.x + 9., 30., Small, MINT, source);
        let rect = Rect::new(
            w - PAD - (w * 0.31).clamp(300., 448.),
            10.,
            (w * 0.31).clamp(300., 448.),
            32.,
        );
        let x = badge.max().x + 13.;
        canvas.fit(x, 31., rect.x - x - 20., Bold, TEXT, &self.file);
        let mut buf = Label::new();
        canvas.fill(rect, if self.over(rect) { FOCUS } else { RAISED }, 6.);
        let n = self.profile.tracks.len();
        let label = buf.format(format_args!("{}/{}", self.track + 1, n));
        let left = canvas.text(rect.x + 12., 30., Small, ACCENT, label) + 12.;
        canvas.fit(
            left,
            31.,
            rect.max().x - left - 32.,
            Normal,
            TEXT,
            &self.active().name,
        );
        let end = rect.max().x - 17.;
        canvas.line((end - 4., 24.), (end, 28.), 1.5, MUTED);
        canvas.line((end, 28.), (end + 4., 24.), 1.5, MUTED);
        self.hits.push((rect, Action::Tracks));
    }

    fn activity(&mut self, canvas: &mut Canvas) {
        let area = self.layout.overview;
        let full = self.domain();
        let preview = self.brush.as_ref().map(Brush::range);
        let range = preview
            .as_ref()
            .filter(|r| !r.is_empty())
            .unwrap_or(&self.selection.range);
        self.histogram(canvas, area, range);
        let mut buf = Label::new();
        let active = self.active();
        let mut x = PAD;
        for at in [range.start, range.end] {
            if at == range.end {
                x = canvas.text(x + 6., 134., Small, DIM, "-") + 6.;
            }
            let label = if active.kind == Kind::Aggregate {
                amount(&mut buf, active.unit, at)
            } else {
                super::time::timestamp(&mut buf, at)
            };
            x = canvas.text(x, 134., Small, BLUE, label);
        }
        if self.brush.is_some() {
            canvas.text(
                x + 16.,
                134.,
                Small,
                DIM,
                "Release to apply     Esc to cancel",
            );
            return;
        }
        let costs = &self.selection.costs;
        let x = if active.records.is_empty() || !costs.marks.is_empty() {
            canvas.text(
                x + 16.,
                134.,
                Small,
                ACCENT,
                buf.format(format_args!("{} markers", costs.marks.len())),
            )
        } else {
            x
        };
        let x = if active.records.is_empty() {
            x
        } else {
            let label = buf.format(format_args!(
                "{} {}",
                costs.records.len(),
                active.kind.label()
            ));
            let x = canvas.text(x + 16., 134., Small, MUTED, label);
            let desc = match (active.kind, active.unit) {
                (Kind::Points, Unit::Time) => "sample weight",
                (Kind::Aggregate, Unit::Time) => "recorded time",
                (Kind::Intervals, _) => "active time",
                (_, unit) => unit.label(),
            };
            let x = canvas.text(
                x + 16.,
                134.,
                Small,
                TEXT,
                amount(&mut buf, active.unit, costs.total()),
            );
            canvas.text(x + 7., 134., Small, MUTED, desc)
        };
        let w = canvas.area.w;
        self.button(
            canvas,
            Rect::new(w - PAD - 73., 118., 73., 23.),
            "All data",
            Action::All,
        );
        let hint = if self.selection.range == full {
            "Drag to select a range"
        } else {
            "Drag center or edges"
        };
        if x + 12. + canvas.width(Small, hint) < w - PAD - 87. {
            canvas.right(w - PAD - 87., 134., Small, DIM, hint);
        }
    }

    fn histogram(&self, canvas: &mut Canvas, area: Rect, range: &std::ops::Range<u64>) {
        let full = self.domain();
        let project = |at| area.x + area.w * fraction(&full, at) as f32;
        let left = project(range.start);
        let right = project(range.end);
        canvas.fill(area, 0x1a222c, 3.);
        let step = area.w / self.overview.bins.len() as f32;
        for (i, &weight) in self.overview.bins.iter().enumerate() {
            if weight == 0 {
                continue;
            }
            let h = (area.h - 7.) * (weight as f32 / self.overview.peak as f32).max(0.04);
            canvas.fill(
                Rect::new(area.x + i as f32 * step, area.max().y - h, step.max(1.), h),
                0x487e9e,
                0.,
            );
        }
        for i in 1..10 {
            canvas.fill(
                Rect::new(area.x + area.w * i as f32 / 10., area.y, 1., area.h),
                0x263747,
                0.,
            );
        }
        canvas.shade(Rect::new(area.x, area.y, left - area.x, area.h), BG, 165);
        canvas.shade(
            Rect::new(right, area.y, area.max().x - right, area.h),
            BG,
            165,
        );
        canvas.shade(Rect::new(left, area.y, right - left, area.h), BLUE, 28);
        canvas.outline(
            Rect::new(left, area.y, (right - left).max(2.), area.h),
            BLUE,
            1.,
            2.,
        );
        for x in [left, right] {
            canvas.fill(
                Rect::new(x - 2.5, area.y + 11., 5., area.h - 22.),
                BLUE,
                2.5,
            );
        }
    }

    fn track_menu(&mut self, canvas: &mut Canvas) {
        let area = self.layout.menu;
        let n = self.profile.tracks.len();
        let rows = self.layout.menu_rows();
        let at = self.tracks.unwrap().min(n.saturating_sub(rows) as f32);
        self.tracks = Some(at);
        let menu = Rect {
            h: 49. + 30. * rows.min(n) as f32,
            ..area
        };
        canvas.shade(canvas.area, BG, 127);
        canvas.fill(menu, RAISED, 8.);
        canvas.outline(menu, 0x404a58, 1., 8.);
        canvas.text(menu.x + 16., menu.y + 25., Bold, TEXT, "Tracks");
        canvas.right(
            menu.max().x - 17.,
            menu.y + 25.,
            Small,
            MUTED,
            "observations / weight",
        );
        let mut buf = Label::new();
        for (i, t) in self
            .profile
            .tracks
            .iter()
            .enumerate()
            .skip(at as usize)
            .take(rows)
        {
            let r = Rect::new(
                menu.x + 7.,
                menu.y + 37. + 30. * (i - at as usize) as f32,
                menu.w - 14.,
                29.,
            );
            let selected = i == self.track;
            if selected || self.over(r) {
                canvas.fill(r, if selected { FOCUS } else { LINE }, 4.);
            }
            canvas.right(
                r.x + 36.,
                r.y + 18.,
                Small,
                if selected { ACCENT } else { DIM },
                buf.format(format_args!("{}", i + 1)),
            );
            canvas.fit(r.x + 48., r.y + 19., r.w - 191., Normal, TEXT, &t.name);
            let markers = t.records.is_empty();
            let count = if markers {
                t.marks.len()
            } else {
                t.records.len()
            };
            canvas.right(
                r.max().x - 95.,
                r.y + 18.,
                Small,
                MUTED,
                buf.format(format_args!("{count}")),
            );
            canvas.right(
                r.max().x - 10.,
                r.y + 18.,
                Small,
                if markers { ACCENT } else { BLUE },
                if markers {
                    "markers"
                } else {
                    amount(&mut buf, t.unit, t.total)
                },
            );
            self.hits.push((r, Action::Track(i)));
        }
        scrollbar(
            canvas,
            Rect::new(menu.max().x - 8., menu.y + 37., 4., menu.h - 48.),
            at,
            n,
            rows,
        );
    }

    fn footer(&self, canvas: &mut Canvas) {
        let y = canvas.area.max().y - 28.;
        canvas.fill(Rect::new(0., y, canvas.area.w, 28.), PANEL, 0.);
        canvas.fill(Rect::new(0., y, canvas.area.w, 1.), LINE, 0.);
        let label = match self.active().kind {
            _ if self.active().records.is_empty() => "Markers",
            Kind::Points => "Sampled stacks",
            Kind::Aggregate => "Unclocked stacks",
            Kind::Intervals => "Exclusive spans",
        };
        let right = canvas.area.w - PAD;
        canvas.right(right, y + 18., Small, MINT, label);
        let mut edge = right - canvas.width(Small, label);
        if !self.profile.notes.is_empty() {
            edge = self.import_notes(canvas, edge - 16., y);
        }
        canvas.fit(
            PAD,
            y + 18.,
            edge - PAD - 12.,
            Small,
            MUTED,
            if self.active().records.is_empty() {
                "Pinch to zoom     Left / right marker     Enter use range     [ ] track"
            } else if self.chart == super::Chart::Time {
                "Scroll depth     Pinch to zoom     Left / right step     Enter use range     G flame graph"
            } else if self.active().kind == Kind::Aggregate {
                "Scroll depth     Pinch to zoom     Double-click to focus     Esc back     [ ] track"
            } else {
                "Scroll depth     Pinch to zoom     Double-click to focus     Esc back     G timeline     [ ] track"
            },
        );
    }

    fn import_notes(&self, canvas: &mut Canvas, right: f32, y: f32) -> f32 {
        let notes = &self.profile.notes;
        let mut buf = Label::new();
        let label = buf.format(format_args!("Import notes ({})", notes.len()));
        let width = canvas.width(Small, label) + 16.;
        let badge = Rect::new(right - width, y + 3., width, 22.);
        let hot = self.tracks.is_none() && self.brush.is_none() && self.over(badge);
        canvas.fill(badge, if hot { FOCUS } else { RAISED }, 5.);
        canvas.text(badge.x + 8., y + 18., Small, ACCENT, label);
        if hot {
            let text = notes
                .iter()
                .map(|s| canvas.width(Small, s))
                .fold(0., f32::max);
            let width = (text + 28.).min(canvas.area.w - 2. * PAD);
            let height = 16. + 19. * notes.len() as f32;
            let panel = Rect::new(canvas.area.w - PAD - width, y - height - 4., width, height);
            canvas.fill(panel, PANEL, 6.);
            canvas.outline(panel, 0x485463, 1., 6.);
            for (i, note) in notes.iter().enumerate() {
                canvas.fit(
                    panel.x + 13.,
                    panel.y + 21. + 19. * i as f32,
                    width - 26.,
                    Small,
                    TEXT,
                    note,
                );
            }
        }
        badge.x
    }
}

pub(super) fn scrollbar(canvas: &mut Canvas, bar: Rect, at: f32, len: usize, page: usize) {
    if len > page {
        let h = (bar.h * page as f32 / len as f32).max(18.).min(bar.h);
        let y = bar.y + (bar.h - h) * at / (len - page) as f32;
        canvas.fill(Rect::new(bar.x, y, bar.w, h), 0x556172, 2.);
    }
}
