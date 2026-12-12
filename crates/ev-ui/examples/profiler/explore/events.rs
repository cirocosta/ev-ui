//! A virtual merge of the active track's two ordered streams. Keep
//! coincident readings and markers distinct even below one pixel.
use super::{
    ACCENT, Action, BLUE, Canvas, DIM, Explorer, FOCUS, Kind, Label, MINT, MUTED, Normal, PAD,
    RAISED, ROW, Rect, Small, TEXT, Tab, Track, amount, time::timestamp, tint,
};
use std::ops::Range;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Item {
    Record(usize),
    Mark(usize),
}

struct Page {
    data: Range<usize>,
    flags: Range<usize>,
}

impl Page {
    // Split the first k rows between the inputs in log(min(m, n)) time.
    // On ties a marker precedes all observations at that instant.
    fn seek(t: &Track, mut data: Range<usize>, mut flags: Range<usize>, k: usize) -> Self {
        let mut lo = k.saturating_sub(flags.len());
        let mut hi = k.min(data.len());
        while lo < hi {
            let i = lo + (hi - lo) / 2;
            let before = t.marks[flags.start + k - i - 1].at;
            if t.records[data.start + i].at < before {
                lo = i + 1;
            } else {
                hi = i;
            }
        }
        data.start += lo;
        flags.start += k - lo;
        Self { data, flags }
    }

    fn take(&mut self, t: &Track) -> Item {
        if !self.flags.is_empty()
            && (self.data.is_empty()
                || t.marks[self.flags.start].at <= t.records[self.data.start].at)
        {
            Item::Mark(self.flags.next().unwrap())
        } else {
            Item::Record(self.data.next().unwrap())
        }
    }
}

impl Explorer {
    fn event_index(&self, item: Item) -> usize {
        let t = self.active();
        let s = &self.selection;
        let flags = s.costs.marks.clone();
        let data = s.costs.records.clone();
        match item {
            Item::Record(i) => {
                i - data.start + t.marks[flags].partition_point(|m| m.at <= t.records[i].at)
            }
            Item::Mark(i) => {
                i - flags.start + t.records[data].partition_point(|r| r.at < t.marks[i].at)
            }
        }
    }

    pub(super) fn reveal_event(&mut self, item: Item) {
        if self.selection.rows.tab != Tab::Events {
            return;
        }
        let row = self.event_index(item);
        let page = self.layout.page();
        let first = self.selection.rows.scroll as usize;
        if row < first || row >= first + page {
            self.selection.rows.scroll = row.saturating_sub(page / 2) as f32;
        }
    }

    pub(super) fn step_event(&mut self, direction: i8) {
        let s = &self.selection;
        let costs = &s.costs;
        let len = costs.records.len() + costs.marks.len();
        if len == 0 {
            return;
        }
        let selection = s
            .mark
            .map(Item::Mark)
            .or_else(|| s.record.map(Item::Record));
        let index = selection
            .map_or(s.rows.scroll as usize, |item| {
                self.event_index(item)
                    .saturating_add_signed(isize::from(direction))
            })
            .min(len - 1);
        let t = self.active();
        let item = Page::seek(t, costs.records.clone(), costs.marks.clone(), index).take(t);
        self.choose_event(item, false);
    }

    pub(super) fn choose_event(&mut self, item: Item, zoom: bool) {
        self.set_chart(super::Chart::Time);
        match item {
            Item::Record(i) => self.choose_record(i, self.active().records[i].stack, zoom),
            Item::Mark(i) => self.choose_mark(i, zoom),
        }
    }

    pub(super) fn event_rows(&mut self, canvas: &mut Canvas, rows: Range<usize>, right: f32) {
        let selected_view = &self.selection;
        let top = self.layout.table.y;
        let track = &self.profile.tracks[self.track];
        let intervals = track.kind == Kind::Intervals && !track.records.is_empty();
        let mut stream = Page::seek(
            track,
            selected_view.costs.records.clone(),
            selected_view.costs.marks.clone(),
            rows.start,
        );
        let when = PAD + 164.;
        let weight = right - 62.;
        let name = when + 87.;
        let start = if intervals {
            "Start in range"
        } else {
            "Timestamp"
        };
        let value = if intervals {
            "Duration in range"
        } else {
            "Weight"
        };
        for (x, label) in [(PAD, start), (when, "Type"), (name, "Name")] {
            canvas.text(x, top + 52., Small, MUTED, label);
        }
        if !track.records.is_empty() {
            canvas.right(weight, top + 52., Small, MUTED, value);
        }
        let mut buf = Label::new();
        for (index, _) in rows.enumerate() {
            let y = top + 63. + ROW * index as f32;
            let rect = Rect::new(0., y, self.layout.table.w, ROW);
            let item = stream.take(track);
            let (at, label, id, cost, selected, color, rank) = match item {
                Item::Record(i) => {
                    let obs = track.records[i];
                    let id = self.profile.node(obs.stack).unwrap().symbol;
                    (
                        obs.at.max(selected_view.range.start),
                        if intervals { "Span" } else { "Sample" },
                        id,
                        Some(track.weight(obs, &selected_view.range)),
                        selected_view.record == Some(i),
                        tint(&self.profile.symbol(id).name),
                        i,
                    )
                }
                Item::Mark(i) => {
                    let mark = track.marks[i];
                    (
                        mark.at,
                        "Marker",
                        mark.symbol,
                        None,
                        selected_view.mark == Some(i),
                        ACCENT,
                        i,
                    )
                }
            };
            if selected || self.over(rect) {
                canvas.fill(rect, if selected { FOCUS } else { RAISED }, 0.);
            }
            self.hits.push((rect, Action::Event(item)));
            canvas.text(PAD, y + 16., Small, BLUE, timestamp(&mut buf, at, 1));
            canvas.fill(Rect::new(when, y + 9., 8., 8.), color, 2.);
            canvas.text(when + 14., y + 16., Small, MUTED, label);
            canvas.fit(
                name,
                y + 17.,
                weight - name - 105.,
                Normal,
                TEXT,
                &self.profile.symbol(id).name,
            );
            if let Some(n) = cost {
                canvas.right(
                    weight,
                    y + 16.,
                    Small,
                    MINT,
                    amount(&mut buf, track.unit, n),
                );
            }
            canvas.right(
                right,
                y + 16.,
                Small,
                DIM,
                buf.format(format_args!("#{}", rank + 1)),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::{Builder, Unit};

    #[test]
    fn every_seek_matches_a_stable_merge_with_coincident_times() {
        let mut b = Builder::new("collisions");
        let t = b.track("ui", Kind::Points, Unit::Samples).unwrap();
        let a = b.symbol("a", "").unwrap();
        let stack = b.stack(&[a]).unwrap();
        for i in 0..77 {
            b.point(t, i / 3, 1, stack).unwrap();
        }
        for i in 0..57 {
            b.mark(t, i / 2, a).unwrap();
        }
        let p = b.finish().unwrap();
        let t = &p.tracks[0];
        for window in [0..1, 0..42, 3..17, 25..30, 27..29, 50..55] {
            let data = t.inside(&window);
            let flags = t.marks_inside(&window);
            let mut expected: Vec<_> = flags
                .clone()
                .map(Item::Mark)
                .chain(data.clone().map(Item::Record))
                .collect();
            expected.sort_by_key(|item| match *item {
                Item::Record(i) => t.records[i].at,
                Item::Mark(i) => t.marks[i].at,
            });
            for k in 0..=expected.len() {
                let mut page = Page::seek(t, data.clone(), flags.clone(), k);
                for item in &expected[k..] {
                    assert_eq!(*item, page.take(t));
                }
                assert!(page.data.is_empty() && page.flags.is_empty());
            }
        }
    }
}
