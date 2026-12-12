use super::{Action, BAND, Brush, Chart, Explorer, Focus, Point, ROW, ratio};
use super::{Tab, events::Item};
use ev_host::{Button, Event, Key, KeyEvent, KeyState, PointerKind, Scroll, ScrollUnit};
use ev_ui::EventCx;

impl Explorer {
    pub fn input(&mut self, cx: &mut EventCx, event: &Event) -> bool {
        match event {
            Event::Key(k) if k.state == KeyState::Down => return self.key(cx, k),
            Event::Pointer(e) => {
                let p = Point::new(e.position.0, e.position.1);
                self.pointer = (e.kind != PointerKind::Left).then_some(p);
                if e.kind == PointerKind::Down && e.button == Some(Button::Left) {
                    if let Some(action) = self.hit(p) {
                        self.action(cx, action, e.clicks > 1);
                    } else if self.tracks.take().is_none() && self.layout.overview.contains(p) {
                        self.brush = Some(Brush::new(
                            self.domain(),
                            self.selection.range.clone(),
                            self.layout.overview,
                            p.x,
                        ));
                    }
                }
                if let Some(brush) = &mut self.brush {
                    brush.update(p.x);
                    if e.kind == PointerKind::Up && e.button == Some(Button::Left) {
                        let range = brush.range();
                        self.brush = None;
                        if !range.is_empty() && range != self.selection.range {
                            self.select_range(range);
                        }
                    }
                }
            }
            Event::Scroll(e) => self.scroll(e),
            Event::Magnify(m)
                if self.tracks.is_none()
                    && self
                        .layout
                        .chart
                        .contains(Point::new(m.position.0, m.position.1)) =>
            {
                let anchor = ratio(m.position.0, self.layout.chart);
                self.axis_mut()
                    .move_by(anchor, f64::from(-m.amount * 2.).exp(), 0.);
            }
            Event::Focus(false) => {
                self.brush = None;
                self.tracks = None;
                self.pointer = None;
                return false;
            }
            _ => return false,
        }
        true
    }

    fn scroll(&mut self, e: &Scroll) {
        let p = Point::new(e.position.0, e.position.1);
        let unit = if e.unit == ScrollUnit::Lines { 24. } else { 1. };
        let (dx, dy) = (e.delta.0 * unit, e.delta.1 * unit);
        let view = self.layout;
        if let Some(offset) = &mut self.tracks {
            *offset = (*offset - dy / 30.).clamp(
                0.,
                self.profile.tracks.len().saturating_sub(view.menu_rows()) as f32,
            );
        } else if view.chart.contains(p) {
            if e.modifiers.meta() || e.modifiers.ctrl() {
                self.axis_mut()
                    .move_by(ratio(p.x, view.chart), f64::from(-dy * 0.008).exp(), 0.);
            } else if dx.abs() > dy.abs() || e.modifiers.shift() {
                let delta = if dx.abs() > dy.abs() { dx } else { dy };
                self.axis_mut()
                    .move_by(0.5, 1., f64::from(-delta / view.chart.w.max(1.)));
            } else {
                let limit = self
                    .selection
                    .costs
                    .depth
                    .saturating_sub(self.chart_depth());
                self.selection.depth = (self.selection.depth - dy / BAND).clamp(0., limit as f32);
            }
        } else if view.table.contains(p) {
            let s = &mut self.selection;
            let last = s.rows.len(&s.costs).saturating_sub(view.page());
            s.rows.scroll = (s.rows.scroll - dy / ROW).clamp(0., last as f32);
        } else if view.detail.contains(p) {
            let s = &mut self.selection;
            if let Some(node) = s.focus.and_then(|f| self.profile.node(f.leaf)) {
                let last = usize::from(node.depth).saturating_sub(view.stack_page());
                s.stack_scroll = (s.stack_scroll - dy / 22.).clamp(0., last as f32);
            }
        }
    }

    fn key(&mut self, cx: &mut EventCx, k: &KeyEvent) -> bool {
        let action = match k.key {
            Key::Escape => {
                if self.tracks.take().is_some() || self.brush.take().is_some() {
                    return true;
                }
                if self.chart == Chart::Time {
                    if self.selection.time.shown == self.selection.time.full {
                        Action::All
                    } else {
                        Action::Fit
                    }
                } else if self.history.is_empty()
                    && self.selection.axis.shown == self.selection.axis.full
                {
                    Action::All
                } else {
                    Action::Back
                }
            }
            Key::Char { base: 'c', .. } if k.modifiers.meta() || k.modifiers.ctrl() => Action::Copy,
            _ if k.modifiers.meta() || k.modifiers.ctrl() || k.modifiers.alt() => return false,
            Key::Char { base: '[', .. } => Action::Track(self.track.saturating_sub(1)),
            Key::Char { base: ']', .. } => {
                Action::Track((self.track + 1).min(self.profile.tracks.len() - 1))
            }
            Key::Char { base: 't', .. } => Action::Tracks,
            Key::Char {
                base: '=' | '+', ..
            } => Action::In,
            Key::Char { base: '-', .. } => Action::Out,
            Key::Char { base: '0', .. } => Action::Fit,
            Key::Char { base: 'g', .. } => Action::Chart(match self.chart {
                Chart::Time => Chart::Flame,
                Chart::Flame => Chart::Time,
            }),
            Key::Enter if self.chart == Chart::Time => Action::UseRange,
            Key::Enter => Action::Focus,
            Key::Left | Key::Right if self.chart == Chart::Time && !k.modifiers.shift() => {
                Action::Step(if k.key == Key::Left { -1 } else { 1 })
            }
            Key::Left | Key::Right => {
                self.axis_mut()
                    .move_by(0.5, 1., if k.key == Key::Left { -0.15 } else { 0.15 });
                return true;
            }
            Key::Up | Key::Down => {
                let limit = self
                    .selection
                    .costs
                    .depth
                    .saturating_sub(self.chart_depth()) as f32;
                let s = &mut self.selection;
                s.depth = (s.depth + if k.key == Key::Up { -1. } else { 1. }).clamp(0., limit);
                return true;
            }
            _ => return false,
        };
        self.action(cx, action, false);
        true
    }

    fn action(&mut self, cx: &mut EventCx, action: Action, zoom: bool) {
        match action {
            Action::All if self.selection.range == self.domain() => {
                self.action(cx, Action::Fit, false);
            }
            Action::All => self.select_range(self.domain()),
            Action::Chart(chart) => self.set_chart(chart),
            Action::UseRange => {
                let range = self.selection.time.shown.clone();
                if range != self.selection.range {
                    self.select_range(range);
                }
            }
            Action::Step(direction)
                if self.selection.rows.tab == Tab::Events
                    || self.selection.mark.is_some()
                    || self.selection.costs.records.is_empty() =>
            {
                self.step_event(direction);
            }
            Action::Step(direction) => self.step_record(direction),
            Action::Observation(i, stack) => self.choose_record(i, stack, zoom),
            Action::Mark(i) => self.choose_mark(i, zoom),
            Action::Event(item) => self.choose_event(item, zoom),
            Action::Fit if self.chart == Chart::Time => {
                let s = &mut self.selection;
                s.time.show(s.time.full.clone());
                s.depth = 0.;
            }
            Action::Fit => {
                self.history.clear();
                let s = &mut self.selection;
                s.axis.show(s.axis.full.clone());
                s.depth = 0.;
            }
            Action::Back => {
                let s = &mut self.selection;
                if let Some(camera) = self.history.pop() {
                    s.axis = camera.axis;
                    s.depth = camera.depth;
                    s.focus = camera.focus;
                    s.stack_scroll = 0.;
                    s.record = None;
                    s.mark = None;
                } else {
                    s.axis.show(s.axis.full.clone());
                }
            }
            Action::In => self.axis_mut().move_by(0.5, 0.5, 0.),
            Action::Out => self.axis_mut().move_by(0.5, 2., 0.),
            Action::Focus => {
                if let Some(focus) = self.selection.focus {
                    self.zoom_into(focus);
                }
            }
            Action::Select(bar) => self.select(bar.into(), zoom),
            Action::Caller { stack, leaf } => {
                if let Some(bar) =
                    self.selection
                        .graph
                        .locate(&self.profile, &self.selection.costs, stack)
                {
                    self.select(Focus { bar, leaf }, zoom);
                }
            }
            Action::Tab(tab) => self.show_tab(tab),
            Action::Sort(sort) => {
                let s = &mut self.selection;
                let reversed = s.rows.sort == sort && !s.rows.reversed;
                s.rows.order(sort, reversed, &self.profile, &s.costs);
                self.hits.clear();
            }
            Action::Toggle(i, entry) => {
                let s = &mut self.selection;
                s.rows.toggle(i, entry, &self.profile, &s.costs);
                self.hits.clear();
            }
            Action::Function(sym) => {
                if let Some(bar) = self.selection.graph.heaviest(sym) {
                    self.select(bar.into(), zoom);
                }
            }
            Action::Tracks => {
                if self.tracks.take().is_none() {
                    self.tracks =
                        Some(self.track.saturating_sub(self.layout.menu_rows() / 2) as f32);
                }
            }
            Action::Track(i) => self.choose_track(i),
            Action::CopyStack | Action::Copy => self.copy(cx, action == Action::CopyStack),
        }
    }

    fn select(&mut self, focus: Focus, zoom: bool) {
        self.selection.stack_scroll = 0.;
        self.selection.record = None;
        self.selection.mark = None;
        if zoom {
            self.set_chart(Chart::Flame);
            self.zoom_into(focus);
        } else {
            self.selection.focus = Some(focus);
        }
    }

    fn show_tab(&mut self, tab: Tab) {
        self.preferred_tab = tab;
        let s = &mut self.selection;
        s.rows.select(tab, &self.profile, &s.costs);
        if let Some(focus) = s.focus
            && tab == Tab::Tree
            && s.mark.is_none()
        {
            s.rows
                .reveal(&self.profile, &s.costs, focus.bar.stack, self.layout.page());
        }
        if tab == Tab::Events {
            let item = s
                .mark
                .map(Item::Mark)
                .or_else(|| s.record.map(Item::Record));
            self.set_chart(Chart::Time);
            if let Some(item) = item {
                self.reveal_event(item);
            }
        }
        self.hits.clear();
    }

    fn copy(&self, cx: &mut EventCx, stack: bool) {
        if stack {
            if let Some(focus) = self.selection.focus {
                let mut text = String::new();
                for symbol in self.profile.callers(focus.leaf) {
                    let f = self.profile.symbol(symbol);
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(&f.name);
                    if !f.detail.is_empty() {
                        text.push_str("  ");
                        text.push_str(&f.detail);
                    }
                }
                cx.host().set_clipboard_text(&text);
            }
        } else {
            let symbol = self
                .selection
                .mark
                .map(|i| self.active().marks[i].symbol)
                .or_else(|| self.selection.focus_symbol(&self.profile));
            if let Some(sym) = symbol {
                let func = self.profile.symbol(sym);
                let mut text = func.name.clone();
                if !func.detail.is_empty() {
                    text.push('\n');
                    text.push_str(&func.detail);
                }
                cx.host().set_clipboard_text(&text);
            }
        }
    }
}
