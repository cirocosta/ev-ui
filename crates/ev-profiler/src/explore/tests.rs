use super::*;
use crate::{Session, bench, profile::Builder};
use ev_host::{
    Button, Event, Key, KeyEvent, KeyState, Modifiers, Pointer, PointerKind, Script, WindowId,
};
use ev_ui::NullPresenter;

type Rig = Script<Session<NullPresenter>>;

fn inspect() -> (Rig, WindowId) {
    let mut b = Builder::new("test");
    let app = b.symbol("app", "").unwrap();
    let hot = b.symbol("描画", "paint.rs:8").unwrap();
    let other = b.symbol("input", "event.rs:5").unwrap();
    let hot = b.stack(&[app, hot]).unwrap();
    let other = b.stack(&[app, other]).unwrap();
    let pt = b.track("main", Kind::Points, Unit::Time).unwrap();
    let t = b.track("worker", Kind::Intervals, Unit::Time).unwrap();
    b.point(pt, 0, 3, hot).unwrap();
    b.point(pt, 30, 2, hot).unwrap();
    b.point(pt, 99, 4, other).unwrap();
    b.span(t, 0..10, other).unwrap();
    b.span(t, 80..100, hot).unwrap();
    b.mark(t, 42, app).unwrap();
    let profile = b.finish().unwrap();
    let mut script = bench::headless(2);
    let window = script.windows()[0];
    script.handler_mut().0.app_mut().explorer =
        Some(Box::new(Explorer::new(profile, "sample".into(), 0, 0..100)));
    draw(&mut script, window);
    (script, window)
}

fn inspect_view(script: &Rig) -> &Explorer {
    script.handler().0.app().explorer.as_deref().unwrap()
}

fn draw(script: &mut Rig, w: WindowId) {
    assert!(script.frame(w));
    assert!(
        !script.frame(w),
        "static recordings should sleep after paint"
    );
    assert!(script.handler().0.app().history.samples.is_empty());
}

fn key(key: Key) -> Event {
    Event::Key(KeyEvent::new(KeyState::Down, key))
}

fn click(script: &mut Rig, w: WindowId, x: f32, y: f32, times: u8) {
    for kind in [PointerKind::Down, PointerKind::Up] {
        script.send(
            w,
            Event::Pointer(
                Pointer::new(kind, (x, y))
                    .with_button(Button::Left)
                    .with_clicks(times),
            ),
        );
    }
    draw(script, w);
}

fn activate(rig: &mut Rig, w: WindowId, action: Action) {
    let target = inspect_view(rig)
        .hits
        .iter()
        .find(|(_, a)| *a == action)
        .unwrap_or_else(|| panic!("missing {action:?}"))
        .0;
    click(
        rig,
        w,
        target.x + target.w * 0.5,
        target.y + target.h * 0.5,
        1,
    );
}

#[test]
fn tint_groups_only_the_first_24_bytes_at_a_character_boundary() {
    let angles = "<".repeat(65_535);
    assert_eq!(tint(&format!("{angles}a")), tint(""));
    let prefix = "a".repeat(23);
    assert_eq!(tint(&format!("{prefix}描画")), tint(&prefix));
    assert_eq!(tint("<core::fmt"), tint("core"));
}

#[test]
fn functions_and_call_tree_keep_the_exact_site_and_copy_path() {
    let mut b = Builder::new("callers");
    let t = b.track("ui", Kind::Points, Unit::Time).unwrap();
    let f = b.symbol("paint", "ui.rs:8").unwrap();
    let shared = b.symbol("描画", "").unwrap();
    let a = b.symbol("main", "").unwrap();
    let c = b.symbol("tick", "").unwrap();
    let heavy = b.stack(&[a, shared, f]).unwrap();
    let parent = b.stack(&[c]).unwrap();
    let caller = b.stack(&[c, shared]).unwrap();
    let light = b.stack(&[c, shared, f]).unwrap();
    b.point(t, 0, 8, heavy).unwrap();
    b.point(t, 20, 3, light).unwrap();
    let mut rig = bench::headless(2);
    let w = rig.windows()[0];
    rig.handler_mut().0.app_mut().explorer = Some(Box::new(Explorer::new(
        b.finish().unwrap(),
        "sites".into(),
        0,
        0..21,
    )));
    draw(&mut rig, w);
    let focused = |rig: &Rig| inspect_view(rig).selection.focus.unwrap().bar.stack;
    assert_eq!(focused(&rig), heavy);
    activate(&mut rig, w, Action::Toggle(0, Entry::Function(0, f)));
    activate(&mut rig, w, Action::site(light));
    assert_eq!(focused(&rig), light);
    activate(&mut rig, w, Action::CopyStack);
    assert_eq!(
        rig.host().clipboard.as_deref(),
        Some("paint  ui.rs:8\n描画\ntick")
    );
    let top = inspect_view(&rig).layout.table.y;
    let mut hover = |row: f32| {
        rig.send(
            w,
            Event::Pointer(Pointer::new(
                PointerKind::Moved,
                (100., top + 70. + row * ROW),
            )),
        );
        draw(&mut rig, w);
    };
    for i in 0..6 {
        hover((i % 3) as f32);
    }
    let before = ev_gauge::alloc::thread_counts();
    for i in 0..30 {
        hover((i % 3) as f32);
    }
    assert_eq!(ev_gauge::alloc::thread_counts(), before);
    activate(&mut rig, w, Action::Tab(Tab::Tree));
    for action in [
        Action::Toggle(1, Entry::Node(parent, true)),
        Action::Toggle(2, Entry::Node(caller, true)),
        Action::site(light),
    ] {
        assert!(
            inspect_view(&rig).hits.iter().any(|(_, a)| *a == action),
            "{action:?}"
        );
    }
    activate(&mut rig, w, Action::site(parent));
    assert_eq!(focused(&rig), parent);
    activate(&mut rig, w, Action::site(light));
    assert_eq!(focused(&rig), light);
    assert_eq!(inspect_view(&rig).selection.costs.cost(light).direct, 3);
}

#[test]
fn sortable_functions_and_inverted_rows_link_to_concrete_stacks() {
    let (mut rig, w) = inspect();
    let s = &inspect_view(&rig).selection;
    let heavy = s.focus.unwrap().bar.stack;
    let app = inspect_view(&rig).profile.node(heavy).unwrap().parent;
    activate(&mut rig, w, Action::Sort(Sort::Total));
    let top = |rig: &Rig| {
        let v = inspect_view(rig);
        v.selection.rows.get(0, &v.profile, &v.selection.costs)
    };
    let symbol = inspect_view(&rig).profile.node(app).unwrap().symbol;
    assert_eq!(top(&rig), Entry::Function(0, symbol));
    activate(&mut rig, w, Action::Function(symbol));
    assert_eq!(inspect_view(&rig).selection.focus.unwrap().bar.stack, app);
    activate(&mut rig, w, Action::Sort(Sort::Total));
    assert_ne!(top(&rig), Entry::Function(0, symbol));
    activate(&mut rig, w, Action::Tab(Tab::Inverted));
    assert_eq!(top(&rig), Entry::Inverted(0, heavy, heavy));
    let row = top(&rig);
    activate(&mut rig, w, Action::Toggle(0, row));
    let caller = inspect_view(&rig).selection.rows.caller(1);
    assert_eq!((caller.stack, caller.weight), (app, 5));
    activate(&mut rig, w, Action::site(heavy));
    activate(
        &mut rig,
        w,
        Action::Caller {
            stack: caller.stack,
            leaf: heavy,
        },
    );
    activate(&mut rig, w, Action::Copy);
    assert_eq!(rig.host().clipboard.as_deref(), Some("app"));
    activate(&mut rig, w, Action::Tab(Tab::Functions));
    let rows = &inspect_view(&rig).selection.rows;
    assert!(rows.reversed && rows.sort == Sort::Total);
}

#[test]
fn inverted_caller_keeps_its_sampled_leaf_and_selects_only_its_row() {
    let p = crate::import::stacks::folded("entry;paint 70\nentry;layout 20\nentry 10\n").unwrap();
    let mut rig = bench::headless(2);
    let w = rig.windows()[0];
    rig.handler_mut().0.app_mut().explorer =
        Some(Box::new(Explorer::new(p, "paths".into(), 0, 0..100)));
    draw(&mut rig, w);
    activate(&mut rig, w, Action::Tab(Tab::Inverted));
    for i in [0, 2] {
        let v = inspect_view(&rig);
        let row = v.selection.rows.get(i, &v.profile, &v.selection.costs);
        activate(&mut rig, w, Action::Toggle(i, row));
    }
    let top = inspect_view(&rig).layout.table.y + 70.;
    click(&mut rig, w, 100., top + ROW, 1);
    let v = inspect_view(&rig);
    assert_eq!(v.selected_rows(), [1]);
    let caller = v.selection.rows.caller(1);
    let frames: Vec<_> = v
        .hits
        .iter()
        .filter_map(|(r, action)| match action {
            Action::Caller { stack, .. } if r.x > v.layout.detail.x => Some(*stack),
            _ => None,
        })
        .collect();
    assert_eq!(frames, [caller.leaf, caller.stack]);
    activate(&mut rig, w, Action::Copy);
    assert_eq!(rig.host().clipboard.as_deref(), Some("entry"));
    activate(&mut rig, w, Action::CopyStack);
    assert_eq!(rig.host().clipboard.as_deref(), Some("paint\nentry"));

    click(&mut rig, w, 100., top + 2. * ROW, 2);
    assert_eq!(inspect_view(&rig).selected_rows(), [2]);
    rig.send(w, key(Key::Escape));
    draw(&mut rig, w);
    assert_eq!(inspect_view(&rig).selected_rows(), [1]);
    activate(&mut rig, w, Action::CopyStack);
    assert_eq!(rig.host().clipboard.as_deref(), Some("paint\nentry"));
    for (row, path) in [(3, "layout\nentry"), (4, "entry")] {
        click(&mut rig, w, 100., top + row as f32 * ROW, 1);
        assert_eq!(inspect_view(&rig).selected_rows(), [row]);
        activate(&mut rig, w, Action::CopyStack);
        assert_eq!(rig.host().clipboard.as_deref(), Some(path));
    }
}

#[test]
fn brush_selects_time_and_graph_zoom_preserves_the_denominator() {
    let (mut rig, w) = inspect();
    let area = inspect_view(&rig).layout.overview;
    for (kind, at) in [(PointerKind::Down, 0.5), (PointerKind::Up, 0.)] {
        rig.send(
            w,
            Event::Pointer(
                Pointer::new(kind, (area.x + area.w * at, area.y + 3.)).with_button(Button::Left),
            ),
        );
    }
    draw(&mut rig, w);
    assert_eq!(inspect_view(&rig).selection.range, 0..50);
    assert_eq!(inspect_view(&rig).selection.costs.total(), 5);
    rig.send(w, key(Key::Escape));
    draw(&mut rig, w);
    let chart = inspect_view(&rig).layout.chart;
    click(&mut rig, w, chart.x + 4., chart.y + BAND + 2., 2);
    assert_eq!(inspect_view(&rig).selection.costs.total(), 9);
    assert_eq!(inspect_view(&rig).selection.axis.shown, 0..5);
    rig.send(w, key(Key::Escape));
    draw(&mut rig, w);
    assert_eq!(inspect_view(&rig).selection.axis.shown, 0..9);
}

#[test]
fn thumb_drag_previews_then_applies_or_cancels() {
    let (mut rig, w) = inspect();
    let area = inspect_view(&rig).layout.overview;
    let send = |rig: &mut Rig, k, at| {
        let at = (area.x + area.w * at, area.y + 12.);
        rig.send(
            w,
            Event::Pointer(Pointer::new(k, at).with_button(Button::Left)),
        );
    };
    let range = |rig: &Rig| inspect_view(rig).selection.range.clone();
    send(&mut rig, PointerKind::Down, 0.25);
    send(&mut rig, PointerKind::Up, 0.75);
    draw(&mut rig, w);
    assert_eq!(range(&rig), 25..75);
    send(&mut rig, PointerKind::Down, 0.25);
    send(&mut rig, PointerKind::Moved, 0.5);
    draw(&mut rig, w);
    assert_eq!(range(&rig), 25..75);
    assert_eq!(inspect_view(&rig).brush.as_ref().unwrap().range(), 50..75);
    rig.send(w, key(Key::Escape));
    send(&mut rig, PointerKind::Up, 0.5);
    draw(&mut rig, w);
    assert_eq!(range(&rig), 25..75);
    send(&mut rig, PointerKind::Down, 0.5);
    send(&mut rig, PointerKind::Up, 1.5);
    draw(&mut rig, w);
    assert_eq!(range(&rig), 50..100);
    assert_eq!(inspect_view(&rig).selection.costs.total(), 4);
}

#[test]
fn track_switch_preserves_the_clock_window_even_when_no_samples_overlap() {
    let (mut rig, w) = inspect();
    let explorer = rig.handler_mut().0.app_mut().explorer.as_mut().unwrap();
    explorer.select_range(30..42);
    assert_eq!(explorer.selection.costs.total(), 2);
    rig.send(w, key(Key::char(']')));
    draw(&mut rig, w);
    let explorer = inspect_view(&rig);
    assert_eq!(explorer.selection.range, 30..42);
    assert_eq!(explorer.selection.costs.total(), 0);
    rig.send(w, key(Key::char('[')));
    draw(&mut rig, w);
    assert_eq!(inspect_view(&rig).selection.costs.total(), 2);
}

#[test]
fn switching_tracks_and_ranges_reuses_timeline_storage_without_stale_hits() {
    let (mut rig, w) = inspect();
    rig.send(w, key(Key::char('g')));
    draw(&mut rig, w);
    let leaf = |rig: &Rig| inspect_view(rig).timeline.at(0, 1);
    let original = leaf(&rig).unwrap();
    for pass in 0..2 {
        for k in [
            Key::char(']'),
            Key::char('['),
            Key::char('+'),
            Key::Enter,
            Key::Escape,
        ] {
            let ((), input) = ev_gauge::measure(|| rig.send(w, key(k)));
            if pass == 1 {
                assert_eq!(input.allocs, 0, "input {k:?}");
            }
            if k != Key::char('+') {
                let timeline = &inspect_view(&rig).timeline;
                assert_eq!(timeline.observation(0), None);
                assert!(timeline.flags.is_empty());
                assert_eq!(leaf(&rig), None);
            }
            let ((), cost) = ev_gauge::measure(|| draw(&mut rig, w));
            if pass == 1 {
                assert_eq!(cost.allocs, 0, "{k:?}");
            }
            if k == Key::char(']') {
                assert_ne!(leaf(&rig).unwrap(), original);
                assert_eq!(inspect_view(&rig).timeline.flags.len(), 1);
            } else if k == Key::Enter {
                assert_eq!(inspect_view(&rig).selection.range, 25..75);
                assert_eq!(leaf(&rig), None);
            } else if k != Key::char('+') {
                assert_eq!(leaf(&rig), Some(original));
            }
        }
    }
}

#[test]
fn switch_tracks_and_copy_the_actual_untruncated_symbol() {
    let (mut rig, w) = inspect();
    rig.send(w, key(Key::char(']')));
    draw(&mut rig, w);
    assert_eq!(inspect_view(&rig).selection.costs.total(), 30);
    rig.send(
        w,
        Event::Key(KeyEvent::new(KeyState::Down, Key::char('c')).with_modifiers(Modifiers::META)),
    );
    draw(&mut rig, w);
    assert_eq!(rig.host().clipboard.as_deref(), Some("描画\npaint.rs:8"));
    rig.send(w, key(Key::char('t')));
    draw(&mut rig, w);
    let area = inspect_view(&rig).layout.menu;
    click(&mut rig, w, area.x + 42., area.y + 42., 1);
    assert_eq!(inspect_view(&rig).track, 0);
}

#[test]
fn clock_navigation_keeps_real_samples_separate_from_flame_weights() {
    let (mut rig, w) = inspect();
    let chart = inspect_view(&rig).layout.chart;
    rig.send(w, key(Key::char('g')));
    draw(&mut rig, w);
    let view = inspect_view(&rig);
    assert_eq!(view.chart, Chart::Time);
    let y = chart.y + BAND * 2. + 2.;
    assert!(view.hit(Point::new(chart.x + chart.w * 0.5, y)).is_none());
    click(&mut rig, w, chart.x + 0.5, y, 1);
    assert_eq!(inspect_view(&rig).selection.record, Some(0));
    for expected in [1, 2, 2] {
        rig.send(w, key(Key::Right));
        draw(&mut rig, w);
        assert_eq!(inspect_view(&rig).selection.record, Some(expected));
    }
    rig.send(w, key(Key::char('+')));
    draw(&mut rig, w);
    assert_eq!(inspect_view(&rig).selection.time.shown, 25..75);
    rig.send(w, key(Key::char('g')));
    draw(&mut rig, w);
    let view = inspect_view(&rig);
    assert_eq!(view.selection.axis.shown, 0..9);
    assert_eq!(view.selection.costs.total(), 9);
    rig.send(w, key(Key::char('g')));
    draw(&mut rig, w);
    rig.send(w, key(Key::Enter));
    draw(&mut rig, w);
    let view = inspect_view(&rig);
    assert_eq!(view.selection.range, 25..75);
    assert_eq!(view.selection.costs.total(), 2);
    assert_eq!(view.selection.record, None);
    assert_eq!(view.timeline.observation(0), None);
}

#[test]
fn interval_focus_skips_gaps_and_marker_flags_copy_event_names() {
    let (mut rig, w) = inspect();
    rig.send(w, key(Key::char(']')));
    rig.send(w, key(Key::char('g')));
    draw(&mut rig, w);
    let chart = inspect_view(&rig).layout.chart;
    let flag = chart.x + (chart.w * 0.42).floor();
    click(&mut rig, w, flag, chart.y + BAND - 2., 1);
    assert_eq!(inspect_view(&rig).selection.mark, Some(0));
    rig.send(
        w,
        Event::Key(KeyEvent::new(KeyState::Down, Key::char('c')).with_modifiers(Modifiers::META)),
    );
    draw(&mut rig, w);
    assert_eq!(rig.host().clipboard.as_deref(), Some("app"));
    click(&mut rig, w, chart.x + 1., chart.y + BAND * 2. + 2., 2);
    assert_eq!(inspect_view(&rig).selection.time.shown, 0..10);
    assert_eq!(inspect_view(&rig).selection.mark, None);
    rig.send(w, key(Key::Right));
    draw(&mut rig, w);
    let view = inspect_view(&rig);
    assert_eq!(view.selection.record, Some(1));
    assert!(view.selection.time.shown.contains(&80));
    assert_eq!(view.selection.costs.total(), 30);
}

#[test]
fn marker_navigation_starts_from_the_flag_outside_the_event_table() {
    let (mut rig, w) = inspect();
    rig.send(w, key(Key::char(']')));
    rig.send(w, key(Key::char('g')));
    draw(&mut rig, w);
    assert_eq!(inspect_view(&rig).selection.rows.tab, Tab::Functions);
    for (direction, expected) in [(1, 1), (-1, 0)] {
        activate(&mut rig, w, Action::Mark(0));
        activate(&mut rig, w, Action::Step(direction));
        let s = &inspect_view(&rig).selection;
        assert_eq!(s.record, Some(expected));
        assert_eq!(s.mark, None);
    }
    let view = rig.handler_mut().0.app_mut().explorer.as_mut().unwrap();
    view.select_range(20..60);
    rig.send(w, key(Key::Right));
    draw(&mut rig, w);
    assert_eq!(inspect_view(&rig).selection.mark, Some(0));
}

#[test]
fn marker_only_tracks_open_the_event_list_and_step_coincident_flags() {
    let mut b = Builder::new("markers");
    let t = b.track("flags", Kind::Intervals, Unit::Time).unwrap();
    let f = b.symbol("a", "").unwrap();
    let g = b.symbol("b", "").unwrap();
    b.mark(t, 0, f).unwrap();
    b.mark(t, 0, g).unwrap();
    b.mark(t, 80, f).unwrap();
    let worker = b.track("tasks", Kind::Intervals, Unit::Time).unwrap();
    let stack = b.stack(&[f]).unwrap();
    b.span(worker, 0..80, stack).unwrap();
    let mut rig = bench::headless(2);
    let w = rig.windows()[0];
    rig.handler_mut().0.app_mut().explorer = Some(Box::new(Explorer::new(
        b.finish().unwrap(),
        "flags".into(),
        0,
        0..81,
    )));
    draw(&mut rig, w);
    assert_eq!(inspect_view(&rig).chart, Chart::Time);
    assert_eq!(inspect_view(&rig).selection.rows.tab, Tab::Events);
    let bins = &inspect_view(&rig).overview.bins;
    assert_eq!((bins[0], bins[80 * bins.len() / 81]), (2, 1));
    activate(&mut rig, w, Action::Mark(0));
    activate(&mut rig, w, Action::Step(1));
    assert_eq!(inspect_view(&rig).selection.mark, Some(1));
    rig.send(w, key(Key::Right));
    draw(&mut rig, w);
    assert_eq!(inspect_view(&rig).selection.mark, Some(2));
    activate(&mut rig, w, Action::Step(-1));
    assert_eq!(inspect_view(&rig).selection.mark, Some(1));
    rig.send(w, key(Key::char(']')));
    draw(&mut rig, w);
    activate(&mut rig, w, Action::Tab(Tab::Tree));
    activate(&mut rig, w, Action::Chart(Chart::Flame));
    rig.send(w, key(Key::char('[')));
    rig.send(w, key(Key::char('g')));
    draw(&mut rig, w);
    assert_eq!(inspect_view(&rig).chart, Chart::Time);
    assert_eq!(inspect_view(&rig).selection.rows.tab, Tab::Events);
    rig.send(w, key(Key::char(']')));
    draw(&mut rig, w);
    assert_eq!(inspect_view(&rig).selection.rows.tab, Tab::Tree);
}

#[test]
fn clicking_an_interval_caller_inspects_the_clipped_exclusive_leaf() {
    let (mut rig, w) = inspect();
    let view = rig.handler_mut().0.app_mut().explorer.as_mut().unwrap();
    view.select_range(0..1);
    assert_eq!(view.record_in_range(0).weight, 3);
    view.select_range(8..85);
    rig.send(w, key(Key::char(']')));
    rig.send(w, key(Key::char('g')));
    draw(&mut rig, w);
    let chart = inspect_view(&rig).layout.chart;
    click(&mut rig, w, chart.x + 1., chart.y + BAND + 5., 2);
    let view = inspect_view(&rig);
    assert_eq!(view.selection.record, Some(0));
    assert_eq!(
        view.selection.focus.unwrap().bar.stack,
        view.active().records[0].stack
    );
    let first = view.record_in_range(0);
    let last = view.record_in_range(1);
    assert_eq!((first.at, first.weight), (8, 2));
    assert_eq!((last.at, last.weight), (80, 5));
    assert_eq!(view.selection.time.shown, 8..10);
    assert_eq!(view.selection.costs.total(), 7);
}

#[test]
fn clock_labels_keep_nanoseconds_on_long_recordings() {
    let mut label = Label::new();
    assert_eq!(
        time::timestamp(&mut label, 30_071_999_960),
        "30071.999960 ms"
    );
    assert_eq!(
        time::timestamp(&mut label, 30_071_999_961),
        "30071.999961 ms"
    );
    assert_eq!(time::timestamp(&mut label, 30_071_999_000), "30071.999 ms");
    assert_eq!(time::timestamp(&mut label, 30_071_000_000), "30071 ms");
    assert_eq!(
        time::timestamp(&mut label, u64::MAX),
        "18446744073709.551615 ms"
    );
}

#[test]
fn event_log_aligns_clipped_intervals_and_includes_the_marker_in_the_gap() {
    use super::events::Item;
    let (mut rig, w) = inspect();
    rig.send(w, key(Key::char(']')));
    draw(&mut rig, w);
    activate(&mut rig, w, Action::Tab(Tab::Events));
    let view = rig.handler_mut().0.app_mut().explorer.as_mut().unwrap();
    view.select_range(8..85);
    assert_eq!(view.selection.costs.total(), 7);
    assert_eq!(view.selection.rows.len(&view.selection.costs), 3);
    view.selection.time.show(8..10);
    rig.send(
        w,
        Event::Pointer(Pointer::new(PointerKind::Moved, (5., 1.))),
    );
    draw(&mut rig, w);
    let log = inspect_view(&rig)
        .hits
        .iter()
        .filter_map(|(_, a)| {
            if let Action::Event(it) = a {
                Some(*it)
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    assert_eq!(log, [Item::Record(0), Item::Mark(0), Item::Record(1)]);
    activate(&mut rig, w, Action::Event(Item::Record(0)));
    rig.send(w, key(Key::Right));
    draw(&mut rig, w);
    assert_eq!(inspect_view(&rig).selection.mark, Some(0));
    assert!(inspect_view(&rig).selection.time.shown.contains(&42));
    rig.send(w, key(Key::Right));
    draw(&mut rig, w);
    assert_eq!(inspect_view(&rig).selection.record, Some(1));
    assert!(inspect_view(&rig).selection.time.shown.contains(&80));
    let area = inspect_view(&rig).layout.table;
    click(&mut rig, w, area.x + 100., area.y + 70. + 2. * ROW, 2);
    assert_eq!(inspect_view(&rig).selection.time.shown, 80..85);
    assert_eq!(inspect_view(&rig).selection.costs.total(), 7);
}

#[test]
fn hovering_the_import_notice_reveals_the_notes_without_steady_allocations() {
    let (mut rig, w) = inspect();
    let view = rig.handler_mut().0.app_mut().explorer.as_mut().unwrap();
    let notes = &mut Arc::get_mut(&mut view.profile).unwrap().notes;
    notes.push("Skipped events with unsupported phases (9702)".into());
    notes.push("Skipped unpaired B/E events (8)".into());
    let footer = view.layout.detail.max();
    let mut hover = |right: f32| {
        let p = (footer.x - right, footer.y + 14.);
        rig.send(w, Event::Pointer(Pointer::new(PointerKind::Moved, p)));
        draw(&mut rig, w);
        rig.handler().0.stats().render.instances
    };
    let closed = hover(40.);
    let open = hover(195.);
    // fixed shaper emits one glyph per non-space character.
    assert!(open >= closed + 60);
    assert_eq!(hover(40.), closed);
    assert_eq!(hover(195.), open);
    let before = ev_gauge::alloc::thread_counts();
    for _ in 0..10 {
        assert_eq!(hover(40.), closed);
        assert_eq!(hover(195.), open);
    }
    assert_eq!(ev_gauge::alloc::thread_counts(), before);
}

#[test]
fn clock_hover_does_not_allocate_after_warmup() {
    let (mut rig, w) = inspect();
    rig.send(w, key(Key::char(']')));
    rig.send(w, key(Key::char('g')));
    draw(&mut rig, w);
    let chart = inspect_view(&rig).layout.chart;
    let mut hover = |i| {
        rig.send(
            w,
            Event::Pointer(Pointer::new(
                PointerKind::Moved,
                (chart.x + i, chart.y + 2. * BAND + 1.),
            )),
        );
        draw(&mut rig, w);
    };
    for i in 1..=8 {
        hover(i as f32);
    }
    let before = ev_gauge::alloc::thread_counts();
    for i in 10..=42 {
        hover(i as f32);
    }
    assert_eq!(ev_gauge::alloc::thread_counts(), before);
}

#[test]
fn warm_hover_uses_no_rust_allocations() {
    let (mut rig, w) = inspect();
    let chart = inspect_view(&rig).layout.chart;
    let mut hover = |i| {
        rig.send(
            w,
            Event::Pointer(Pointer::new(
                PointerKind::Moved,
                (chart.x + i, chart.y + BAND + 2.),
            )),
        );
        draw(&mut rig, w);
    };
    for i in 1..=8 {
        hover(i as f32);
    }
    let before = ev_gauge::alloc::thread_counts();
    for i in 10..=42 {
        hover(i as f32);
    }
    assert_eq!(ev_gauge::alloc::thread_counts(), before);
}
