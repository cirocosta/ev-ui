//! one real input per frame. use the last painted layout and return to the
//! starting track, chart and selection at the end of each cycle.

use super::{BAND, Chart, Explorer, Kind, ROW};
use crate::record::Interaction;
use ev_host::{Event, Key, KeyEvent, KeyState, Pointer, PointerKind, Scroll, ScrollUnit};

pub(crate) struct Workload {
    chart: Chart,
    full: bool,
    switch: Option<(char, char)>,
}

impl Workload {
    pub(crate) fn new(view: &Explorer) -> Self {
        let full = view.selection.range == view.domain();
        let tracks = &view.profile.tracks;
        // crossing to an aggregate loses a custom clock window.
        let available = |i: usize| {
            tracks
                .get(i)
                .is_some_and(|t| full || t.kind != Kind::Aggregate)
        };
        let switch = if available(view.track + 1) {
            Some((']', '['))
        } else if view.track > 0 && available(view.track - 1) {
            Some(('[', ']'))
        } else {
            None
        };
        Self {
            chart: view.chart,
            full,
            switch,
        }
    }

    pub(crate) fn event(&self, view: &Explorer, frame: usize) -> (Interaction, Event) {
        use Interaction::{Fit, Hover, Pan, Range, Scroll as Wheel, Track, Zoom};
        let step = frame % 20;
        let key = |k| Event::Key(KeyEvent::new(KeyState::Down, k));
        let s = &view.selection;
        let axis = match view.chart {
            Chart::Flame => &s.axis,
            Chart::Time => &s.time,
        };
        let zoomed = axis.shown != axis.full;
        let chart = view.layout.chart;
        let table = view.layout.table;
        let wheel =
            |delta, at| Event::Scroll(Scroll::new(delta, ScrollUnit::Pixels).with_position(at));
        match step {
            4 | 11 if axis.shown.end - axis.shown.start > 1 => (Zoom, key(Key::char('+'))),
            5 | 12 if zoomed && axis.shown.end - axis.shown.start >= 4 => {
                let at = (chart.x + chart.w * 0.5, chart.y + chart.h * 0.5);
                (Pan, wheel((-chart.w * 0.2, 0.), at))
            }
            6 | 7 if s.rows.len(&s.costs) > view.layout.page() => {
                let at = (table.x + table.w * 0.5, table.y + table.h * 0.5);
                (Wheel, wheel((0., if step == 6 { -ROW } else { ROW }), at))
            }
            8 | 15 if zoomed => (Fit, key(Key::char('0'))),
            9 if view.chart == Chart::Flame && view.supports_chart(Chart::Time) => {
                (Interaction::Chart, key(Key::char('g')))
            }
            // Escape restores the full domain. keep a custom --range-ms intact.
            13 if self.full && view.chart == Chart::Time && zoomed => (Range, key(Key::Enter)),
            14 if self.full && s.range != view.domain() => (Range, key(Key::Escape)),
            16 | 18 if self.switch.is_some() => {
                let (away, back) = self.switch.unwrap();
                (Track, key(Key::char(if step == 16 { away } else { back })))
            }
            19 if view.chart != self.chart => (Interaction::Chart, key(Key::char('g'))),
            _ => {
                let x = chart.x + chart.w * (step as f32 + 0.5) / 20.;
                let y = chart.y + BAND * if view.chart == Chart::Time { 1.5 } else { 0.5 };
                (
                    Hover,
                    Event::Pointer(Pointer::new(PointerKind::Moved, (x, y))),
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        bench,
        explore::Tab,
        profile::{Builder, Unit},
    };

    fn exercise(view: Explorer, check: impl Fn(usize, Interaction, &Explorer)) {
        let workload = Workload::new(&view);
        let mut script = bench::headless(1);
        let window = script.windows()[0];
        script.handler_mut().0.app_mut().explorer = Some(Box::new(view));
        assert!(script.frame(window));
        for step in 0..40 {
            let view = script.handler().0.app().explorer.as_deref().unwrap();
            let (action, event) = workload.event(view, step);
            script.send(window, event);
            assert!(script.frame(window), "{action:?}");
            let app = script.handler().0.app();
            assert!(app.history.samples.is_empty());
            check(step % 20, action, app.explorer.as_deref().unwrap());
        }
    }

    fn timed(track: usize, range: std::ops::Range<u64>) -> Explorer {
        let mut b = Builder::new("test");
        let main = b.track("main", Kind::Points, Unit::Time).unwrap();
        let worker = b.track("worker", Kind::Points, Unit::Time).unwrap();
        for at in 0..100 {
            let f = b.symbol(&format!("function {}", at % 20), "").unwrap();
            let stack = b.stack(&[f]).unwrap();
            b.point(main, at, 1, stack).unwrap();
            b.point(worker, at, 2, stack).unwrap();
        }
        Explorer::new(b.finish().unwrap(), "test".into(), track, range)
    }

    #[test]
    fn a_marker_only_neighbor_does_not_change_the_benchmarked_table() {
        let mut b = Builder::new("test");
        let main = b.track("main", Kind::Points, Unit::Samples).unwrap();
        let events = b.track("markers", Kind::Points, Unit::Samples).unwrap();
        let f = b.symbol("work", "").unwrap();
        let stack = b.stack(&[f]).unwrap();
        for at in 0..100 {
            b.point(main, at, 1, stack).unwrap();
            b.mark(events, at, f).unwrap();
        }
        let view = Explorer::new(b.finish().unwrap(), "test".into(), 0, 0..100);
        exercise(view, |step, action, view| {
            assert_ne!(action, Interaction::Scroll);
            let away = matches!(step, 16 | 17);
            assert_eq!(view.track, usize::from(away));
            assert_eq!(
                view.selection.rows.tab,
                if away { Tab::Events } else { Tab::Functions }
            );
            if step == 19 {
                assert_eq!(view.chart, Chart::Flame);
                assert_eq!(view.selection.range, 0..100);
            }
        });
    }

    #[test]
    fn actual_inputs_move_the_camera_and_rebuild_only_the_intended_selection() {
        exercise(timed(0, 0..100), |step, action, view| {
            let s = &view.selection;
            assert_eq!(view.track, usize::from(matches!(step, 16 | 17)));
            assert_eq!(s.range, if step == 13 { 35..85 } else { 0..100 });
            assert_eq!(
                s.costs.total(),
                match step {
                    13 => 50,
                    16 | 17 => 200,
                    _ => 100,
                }
            );
            match step {
                0 => assert!(view.hit(view.pointer.unwrap()).is_some()),
                4 => assert_eq!(s.axis.shown, 25..75),
                5 => assert_eq!(s.axis.shown, 35..85),
                6 => assert_eq!(s.rows.scroll.to_bits(), 1_f32.to_bits()),
                7 => assert_eq!(s.rows.scroll.to_bits(), 0_f32.to_bits()),
                8 => assert_eq!(s.axis.shown, 0..100),
                9 => assert_eq!(view.chart, Chart::Time),
                13 | 14 => assert_eq!(action, Interaction::Range),
                16 | 18 => assert_eq!(action, Interaction::Track),
                19 => assert_eq!(view.chart, Chart::Flame),
                _ => {}
            }
        });
    }

    #[test]
    fn last_track_and_explicit_window_survive_each_cycle() {
        let mut view = timed(1, 7..83);
        view.show_time().unwrap();
        exercise(view, |step, action, view| {
            assert_ne!(action, Interaction::Range);
            assert_eq!(view.selection.range, 7..83);
            assert_eq!(view.track, usize::from(!matches!(step, 16 | 17)));
            assert_eq!(view.chart, Chart::Time);
        });
    }
}
