use std::sync::Arc;
use std::time::Duration;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::color::{Paint, Palette};
use ev_draw::frame::Frame;
use ev_draw::geom::{Point, Size};
use ev_draw::render::RenderStats;
use ev_draw::text::{FixedShaper, FontId, Lines, StyleRun, TextStyle, shape};
use ev_host::{Button, Event, Host, PointerKind, Script, Window, WindowOptions};

use super::*;
use crate::surface::{Change, Pool, Prepare, PrepareCx, Prepared, Row, RowList, Surface};
use crate::{App, Driver, PaintCx, Presentation, Sizing, Style, SurfaceView, Theme, Ui};

const SURFACE: Id = Id::new("selection");
const RANGE: Extent = [(1, 0, 0), (1, 0, 4)];

struct AppWithSelection {
    visible: bool,
}

impl App for AppWithSelection {
    fn build(&mut self, _: &mut Ui) {}

    fn paint(&mut self, cx: &mut PaintCx) {
        if self.visible && observing(cx.window(), Some(SURFACE)) {
            painted(cx.window(), RANGE);
        }
    }
}

#[derive(Default)]
struct Tracking {
    serial: u64,
    calls: u64,
    measured_calls: usize,
    reuse_calls: Option<usize>,
    skip: bool,
    available: Vec<(u64, Time)>,
    dropped: u64,
}

impl Presenter for Tracking {
    fn retains_output(&self) -> bool {
        true
    }

    fn reuse_frame(&mut self, frame: &mut Frame, _: &mut dyn Window) -> bool {
        if let Some(calls) = &mut self.reuse_calls {
            *calls += 1;
        }
        // Preserve the default Presenter reuse policy.
        frame.image_draws().is_empty()
    }

    fn present(
        &mut self,
        _: &Frame,
        _: &Palette,
        _: &mut dyn Window,
        _: &FrameTime,
    ) -> RenderStats {
        self.calls += 1;
        if std::mem::take(&mut self.skip) {
            return RenderStats {
                skipped: true,
                ..RenderStats::default()
            };
        }
        self.serial += 1;
        RenderStats::default()
    }

    fn serial(&self) -> u64 {
        self.serial
    }

    fn present_measured(
        &mut self,
        frame: &Frame,
        palette: &Palette,
        window: &mut dyn Window,
        time: &FrameTime,
    ) -> (RenderStats, Option<RenderTiming>) {
        self.measured_calls += 1;
        let stats = self.present(frame, palette, window, time);
        (
            stats,
            Some(RenderTiming {
                atlas_uploaded_bytes: self.measured_calls,
                ..RenderTiming::default()
            }),
        )
    }

    fn presented_at(&self, serial: u64) -> Option<Time> {
        self.available.iter().find(|p| p.0 == serial).map(|p| p.1)
    }

    fn was_dropped(&self, serial: u64) -> bool {
        self.dropped == serial
    }
}

fn tracking_script() -> Script<Driver<AppWithSelection, Tracking>> {
    tracking_script_with(Tracking::default())
}

fn tracking_script_with(presenter: Tracking) -> Script<Driver<AppWithSelection, Tracking>> {
    let shaper = Arc::new(FixedShaper);
    let theme = Theme::dark(&*shaper);
    let mut script = Script::new(Driver::new(
        AppWithSelection { visible: true },
        presenter,
        shaper,
        Atlas::default(),
        Arena::new(Arc::new(HeapBlocks::new()), 1 << 14),
        WindowOptions::default(),
        theme,
    ));
    let window = script.windows()[0];
    while script.frame(window) {}
    script
}

#[test]
fn drain_matches_late_reports_without_drawing() {
    let mut script = tracking_script();
    let window = script.windows()[0];
    let previous = script.handler().presenter().serial();
    assert!(previous > 0);
    start(window, SURFACE);
    let pointer = Pointer::new(PointerKind::Moved, (10.0, 10.0));
    applied(window, pointer, None, Some(RANGE));
    script.handler_mut().presenter_mut().skip = true;
    for (visible, outcome) in [
        (true, Presentation::Unavailable),
        (true, Presentation::Submitted),
        (false, Presentation::Submitted),
        (true, Presentation::Submitted),
    ] {
        script.handler_mut().app_mut().visible = visible;
        script.host_mut().window(window).unwrap().request_frame();
        assert!(script.frame(window));
        assert_eq!(script.handler().last_presentation(), Some(outcome));
    }
    let late = Time::from_nanos(30);
    let early = Time::from_nanos(20);
    script.handler_mut().presenter_mut().available = vec![(previous + 3, late)];
    poll(window, script.handler().presenter(), || {
        unreachable!("single probe never asks for host identity")
    });
    script.handler_mut().presenter_mut().available = vec![(previous + 1, early)];

    let calls = script.handler().presenter().calls;
    let frames = script.frames_delivered(window);
    let due = script.host_mut().now() + Duration::from_millis(10);
    script.host_mut().set_timer(due, DRAIN_TIMER);
    script.advance(Duration::from_millis(10));
    assert!(!script.window(window).unwrap().frame_requested());
    assert_eq!(script.handler().presenter().calls, calls);
    assert_eq!(script.frames_delivered(window), frames);

    let report = stop().unwrap();
    assert_eq!(report.draws.len(), 4);
    assert_eq!(report.draws[0].serial, None);
    assert!(report.draws[0].skipped);
    assert_eq!(report.draws[0].presented, None);
    assert_eq!(
        report.draws[0].render_timing.unwrap().atlas_uploaded_bytes,
        1
    );
    assert_eq!(report.draws[0].highlight.unwrap().generation, 1);
    assert!(report.draws[2].highlight.is_none());
    let first = report.first_presentations();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].serial, Some(previous + 1));
    assert_eq!(first[0].presented, Some(early));
    assert_eq!(first[0].render_timing.unwrap().atlas_uploaded_bytes, 2);

    let due = script.host_mut().now() + Duration::from_millis(10);
    script.host_mut().set_timer(due, DRAIN_TIMER);
    script.advance(Duration::from_millis(10));
    assert!(!script.window(window).unwrap().frame_requested());
    script.host_mut().window(window).unwrap().request_frame();
    assert!(script.frame(window));
    assert_eq!(script.handler().presenter().calls, calls + 1);
    assert_eq!(script.handler().presenter().measured_calls, 4);
}

#[test]
fn a_draw_only_trace_joins_a_serial_without_selection_or_idle_work() {
    let mut script = tracking_script();
    let window = script.windows()[0];
    let previous = script.handler().presenter().serial();
    start_draws(window);
    let pointer = Pointer::new(PointerKind::Moved, (10.0, 10.0));
    script.send(window, Event::Pointer(pointer));
    script.host_mut().window(window).unwrap().request_frame();
    assert!(script.frame(window));
    let serial = script.handler().presenter().serial();
    let at = script.host().now() + Duration::from_millis(1);
    script
        .handler_mut()
        .presenter_mut()
        .available
        .push((serial, at));

    let frames = script.frames_delivered(window);
    script.command(ev_host::Command::Timer(DRAIN_TIMER));
    assert!(!script.frame(window));
    assert_eq!(script.frames_delivered(window), frames);
    let report = stop().unwrap();
    assert_eq!(report.received.len(), 0);
    assert_eq!(report.applied.len(), 0);
    assert_eq!(report.edge_changes, 0);
    let [draw] = report.draws.as_slice() else {
        panic!("expected one measured draw");
    };
    assert!(draw.highlight.is_none());
    assert!(!draw.skipped, "a visible repeated draw was skipped");
    assert_eq!(draw.serial, Some(previous + 1));
    assert_eq!(draw.phases.render, script.handler().stats().phases.render);
    assert_eq!(draw.render_timing.unwrap().atlas_uploaded_bytes, 1);
    assert_eq!(draw.presented, Some(at));
}

#[test]
fn a_measured_repeat_records_reuse_eligibility_without_reusing() {
    let mut script = tracking_script_with(Tracking {
        reuse_calls: Some(0),
        ..Tracking::default()
    });
    let window = script.windows()[0];
    // Verify this unchanged content is actually elided without a trace.
    let before = script.handler().presenter().calls;
    script.host_mut().window(window).unwrap().request_frame();
    assert!(script.frame_now(window));
    assert!(script.handler().stats().render.skipped);
    assert_eq!(script.handler().presenter().calls, before);
    let reuse_calls = script.handler().presenter().reuse_calls;
    assert!(reuse_calls.is_some_and(|calls| calls > 0));

    start_draws(window);
    // Recording still submits even when the driver's reuse gate passes.
    for _ in 0..2 {
        script.host_mut().window(window).unwrap().request_frame();
        assert!(script.frame_now(window));
        assert!(!script.handler().stats().render.skipped);
    }
    // Resize is never eligible; subsequent identical frames are again.
    assert!(script.resize(window, (800.0, 600.0), 1.0));
    script.host_mut().window(window).unwrap().request_frame();
    assert!(script.frame_now(window));

    script.handler_mut().set_theme(Theme::light(&FixedShaper));
    script.host_mut().window(window).unwrap().request_frame();
    assert!(script.frame_now(window));
    script.host_mut().window(window).unwrap().request_frame();
    assert!(script.frame_now(window));

    let report = stop().unwrap();
    assert_eq!(report.draws.len(), 6);
    assert_eq!(script.handler().presenter().calls, before + 6);
    assert_eq!(script.handler().presenter().reuse_calls, reuse_calls);
    assert!(
        report
            .draws
            .iter()
            .all(|draw| !draw.skipped && draw.serial.is_some())
    );
    let mut trace = Vec::new();
    report.write_chrome_trace(&mut trace).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&trace).unwrap();
    let repeats: Vec<_> = json["traceEvents"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| {
            event["name"]
                .as_str()
                .is_some_and(|name| name.ends_with(" dispatch"))
        })
        .map(|event| event["args"]["repeats"].clone())
        .collect();
    assert_eq!(
        repeats,
        [true, true, false, true, false, true].map(serde_json::Value::Bool)
    );
}

#[test]
fn draw_capacity_is_reserved_once_and_keeps_late_feedback() {
    let mut script = tracking_script();
    let id = script.windows()[0];
    start_draws(id);
    script.host_mut().window(id).unwrap().request_frame();
    assert!(script.frame_now(id));
    let sample = stop().unwrap().draws[0];
    let shown = Time::from_nanos(10);
    for limit in [0, 1, RECORDS + 1] {
        start_draws_with_capacity(id, limit);
        let storage = ACTIVE.with(|active| {
            let active = active.borrow();
            let draws = &active.as_ref().unwrap().probe(id).unwrap().report.draws;
            assert!(draws.capacity() >= limit);
            draws.as_ptr()
        });
        for i in 0..=limit {
            draw(
                id,
                &Draw {
                    serial: (i == 0 || i == limit).then_some(u64::try_from(i).unwrap() + 1),
                    ..sample
                },
            );
        }
        let presenter = Tracking {
            available: vec![(1, shown)],
            ..Tracking::default()
        };
        poll(id, &presenter, || {
            unreachable!("single probe never asks for host identity")
        });
        let report = stop().unwrap();
        assert_eq!(report.draws.len(), limit);
        assert_eq!(report.draws.as_ptr(), storage);
        assert_eq!(report.overflow, 1);
        assert_eq!(report.evicted, 0);
        if limit > 0 {
            assert_eq!(report.draws[0].presented, Some(shown));
        }
    }
}

#[derive(Clone)]
struct SelectionRow(u64);

impl Row for SelectionRow {
    fn id(&self) -> u64 {
        self.0
    }

    fn rev(&self) -> u32 {
        0
    }

    fn depth(&self) -> u8 {
        0
    }
}

#[derive(Clone)]
struct SelectionRows(usize);

impl RowList for SelectionRows {
    type Row = SelectionRow;

    fn len(&self) -> usize {
        self.0
    }

    fn get(&self, index: usize) -> Option<Self::Row> {
        (index < self.0).then(|| SelectionRow(u64::try_from(index).unwrap() + 1))
    }
}

const TEXT: &str = "abcdefghijkl";

impl Prepare for SelectionRows {
    type Row = SelectionRow;

    fn estimate(&self, _: &Self::Row, _: f32) -> f32 {
        32.0
    }

    fn prepare(&self, _: &Self::Row, cx: &mut PrepareCx<'_>) -> Prepared {
        let style = TextStyle {
            font: FontId(0),
            size: 10.0,
            line_height: 16.0,
            paint: Paint::indexed(2),
            underline: false,
            strike: false,
            background: None,
        };
        let runs = [StyleRun { len: 12, style }];
        let shaped = Arc::new(shape(cx.shaper, TEXT, &runs));
        let mut lines = Lines::default();
        shaped.wrap(None, &mut lines);
        cx.builder.text(
            Point::new(80.0, 8.0),
            &shaped,
            &Arc::new(lines),
            cx.shaper,
            cx.atlas,
            cx.scale,
        );
        cx.builder.select_last_text(0);
        let chunk = cx.builder.finish(Size::new(cx.width, 32.0), cx.arena);
        Prepared {
            height: 32.0,
            chunk,
        }
    }
}

const VIEWPORT: Id = Id::new("viewport");
const BODY: Id = Id::new("body");

struct ClippedView {
    view: SurfaceView<SelectionRows, SelectionRows>,
    width: f32,
}

impl App for ClippedView {
    fn build(&mut self, ui: &mut Ui) {
        ui.container(
            VIEWPORT,
            &Style::column()
                .size(Sizing::Fixed(self.width), Sizing::GROW)
                .clip(),
            |ui| {
                ui.container(
                    BODY,
                    &Style::row().size(Sizing::Fixed(400.0), Sizing::GROW),
                    |ui| {
                        self.view.declare(ui);
                    },
                );
            },
        );
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        self.view.paint(cx);
    }
}

#[test]
fn a_frame_carries_only_its_own_annotations() {
    let mut script = tracking_script();
    let id = script.windows()[0];
    start_draws(id);
    script.host_mut().window(id).unwrap().request_frame();
    assert!(script.frame_now(id));
    let sample = stop().unwrap().draws[0];
    let at = Time::from_nanos;
    start_draws(id);
    frame_start(
        id,
        || at(5),
        || unreachable!("single probe never asks for host identity"),
    );
    annotate(id, "rows", 3);
    draw(id, &sample);
    frame_start(
        id,
        || at(20),
        || unreachable!("single probe never asks for host identity"),
    );
    draw(id, &sample);
    let report = stop().unwrap();
    let frames: Vec<_> = report
        .draws
        .iter()
        .map(|d| (d.build_begin, d.annotations))
        .collect();
    assert_eq!(
        frames,
        [(at(5), [Some(("rows", 3)), None]), (at(20), [None, None])]
    );
}

fn selection_script(rows: usize, options: WindowOptions) -> Script<Driver<ClippedView, Tracking>> {
    let shaper = Arc::new(FixedShaper);
    let theme = Theme::dark(&*shaper);
    let atlas = Atlas::default();
    let arena = Arena::new(Arc::new(HeapBlocks::new()), 1 << 14);
    let pool = Pool::inline(shaper.clone(), atlas.clone(), arena.clone());
    let mut surface = Surface::new(Arc::new(SelectionRows(rows)), &pool);
    surface.set_rows(
        SelectionRows(rows),
        &[Change {
            old: 0..0,
            new: 0..rows,
        }],
    );
    surface.scroll_to_top();
    let mut view = SurfaceView::new(SURFACE, surface);
    view.enable_selection(Paint::indexed(3), |_, previous, range, _, _, out| {
        if previous.is_some() {
            out.push('\n');
        }
        out.push_str(&TEXT[range.start as usize..(range.end as usize).min(TEXT.len())]);
        true
    });
    let mut script = Script::new(Driver::new(
        ClippedView { view, width: 400.0 },
        Tracking::default(),
        shaper,
        atlas,
        arena,
        options,
        theme,
    ));
    let window = script.windows()[0];
    while script.frame(window) {
        pool.run_pending(rows);
    }
    script
}

#[test]
fn clipped_selection_only_matches_the_revealed_serial() {
    let mut script = selection_script(1, WindowOptions::default());
    let window = script.windows()[0];
    start(window, Id::within(Id::within(VIEWPORT, BODY), SURFACE));
    for (stamp, kind, x) in [
        (1, PointerKind::Down, 86.1),
        (2, PointerKind::Moved, 98.1),
        (3, PointerKind::Moved, 110.1),
        (4, PointerKind::Moved, 122.1),
        (5, PointerKind::Up, 122.1),
    ] {
        let pointer = Pointer::new(kind, (x, 16.0))
            .with_button(Button::Left)
            .with_time(Time::from_nanos(stamp));
        script.send(window, Event::Pointer(pointer));
    }
    script.handler_mut().app_mut().width = 40.0;
    assert!(script.frame(window));
    let hidden = script.handler().presenter().serial();
    script.handler_mut().app_mut().width = 400.0;
    script.host_mut().window(window).unwrap().request_frame();
    assert!(script.frame(window));
    let reveal = script.handler().presenter().serial();
    script.handler_mut().presenter_mut().available = vec![
        (hidden, Time::from_nanos(20)),
        (reveal, Time::from_nanos(30)),
    ];
    script.command(ev_host::Command::Timer(DRAIN_TIMER));
    let report = stop().unwrap();
    assert_eq!(report.applied.iter().filter(|r| r.changed).count(), 3);
    assert_eq!(
        script
            .handler_mut()
            .app_mut()
            .view
            .measured_selection()
            .as_deref(),
        Some("bcdefg")
    );
    assert!(report.draws[0].presented.is_some());
    assert!(report.draws[0].highlight.is_none());
    let first = report.first_presentations();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].serial, Some(reveal));
    assert_eq!(
        first[0].highlight.unwrap().source,
        Source::Pointer(Time::from_nanos(4))
    );
    assert_eq!(first[0].presented, Some(Time::from_nanos(30)));
}

#[test]
fn a_held_surface_drag_reports_scrolled_extents_and_stops_on_release() {
    let mut script = selection_script(
        12,
        WindowOptions {
            size: (400.0, 128.0),
            ..WindowOptions::default()
        },
    );
    script.set_refresh_interval(Duration::from_millis(20));
    let window = script.windows()[0];
    start(window, Id::within(Id::within(VIEWPORT, BODY), SURFACE));
    let pointer = |kind, position, stamp| {
        Event::Pointer(
            Pointer::new(kind, position)
                .with_button(Button::Left)
                .with_time(Time::from_nanos(stamp)),
        )
    };
    script.send(window, pointer(PointerKind::Down, (86.1, 16.0), 1));
    assert!(script.frame(window));
    // hold 70 points beyond the clip: the scroll advances one 32-point
    // row per 20 ms refresh, exposing a new last caret without any Move
    let outside = (200.0, 198.0);
    script.send(window, pointer(PointerKind::Moved, outside, 2));
    assert!(script.frame(window));
    let mut reports = Vec::new();
    for offset in [32.0, 64.0] {
        assert!(script.frame(window));
        let scroll = script.handler().app().view.layout().unwrap().scroll;
        assert!((scroll - offset).abs() < 0.01, "scroll at {scroll}");
        let presented = script.host().now() + Duration::from_millis(1);
        reports.push((script.handler().presenter().serial(), presented));
    }

    // release before the content limit, while another frame is requested
    script.send(window, pointer(PointerKind::Up, outside, 3));
    assert!(script.frame(window));
    assert!((script.handler().app().view.layout().unwrap().scroll - 64.0).abs() < 0.01);
    assert!(!script.frame(window));
    let expected = format!("bcdefghijkl{}", "\nabcdefghijkl".repeat(5));
    assert_eq!(
        script
            .handler_mut()
            .app_mut()
            .view
            .measured_selection()
            .as_deref(),
        Some(expected.as_str())
    );

    script
        .handler_mut()
        .presenter_mut()
        .available
        .clone_from(&reports);
    script.command(ev_host::Command::Timer(DRAIN_TIMER));
    assert!(!script.frame(window));
    let report = stop().unwrap();
    assert_eq!(report.applied.len(), 3);
    assert_eq!(report.edge_changes, 2);
    let first = report.first_presentations();
    assert_eq!(first.len(), 2);
    for (index, (draw, (serial, presented))) in first.iter().zip(reports).enumerate() {
        assert_eq!(draw.serial, Some(serial));
        assert_eq!(draw.presented, Some(presented));
        assert_eq!(draw.highlight.unwrap().source, Source::Edge(index + 1));
    }
    assert_ne!(
        first[0].highlight.unwrap().generation,
        first[1].highlight.unwrap().generation
    );
    assert_eq!(
        report.draws.last().unwrap().highlight.unwrap().generation,
        first[1].highlight.unwrap().generation
    );
}

#[test]
fn a_stationary_edge_drag_attributes_new_extents_without_pointer_packets() {
    let window = WindowId(1);
    let pointer = Pointer::new(PointerKind::Moved, (0.0, 0.0));
    let extended = [RANGE[0], (2, 0, 5)];
    let contracted = [RANGE[0], (2, 0, 2)];
    start(window, SURFACE);
    applied(window, pointer, None, Some(RANGE));
    // The outside move is coalesced with the first scroll update.
    edge(window, Some(RANGE), Some(extended));
    painted(window, extended);
    let first = ACTIVE.with(|active| {
        active
            .borrow()
            .as_ref()
            .unwrap()
            .probe(window)
            .unwrap()
            .frame
            .unwrap()
    });
    edge(window, Some(extended), Some(extended));
    painted(window, extended);
    let still = ACTIVE.with(|active| {
        active
            .borrow()
            .as_ref()
            .unwrap()
            .probe(window)
            .unwrap()
            .frame
            .unwrap()
    });
    edge(window, Some(extended), Some(contracted));
    painted(window, contracted);
    let last = ACTIVE.with(|active| {
        active
            .borrow()
            .as_ref()
            .unwrap()
            .probe(window)
            .unwrap()
            .frame
            .unwrap()
    });
    let report = stop().unwrap();

    assert_eq!(report.applied.len(), 1);
    assert_eq!(report.edge_changes, 2);
    assert_eq!(first.source, Source::Edge(1));
    assert_eq!(first.generation, still.generation);
    assert_eq!(last.source, Source::Edge(2));
    assert_eq!(first.generation + 1, last.generation);
}

#[test]
fn explicit_drops_leave_room_for_delayed_presentations() {
    let mut script = tracking_script();
    let window = script.windows()[0];
    start_draws(window);
    for n in 0..=PENDING + 1 {
        script.host_mut().window(window).unwrap().request_frame();
        assert!(script.frame(window));
        let p = script.handler_mut().presenter_mut();
        if n > 0 {
            p.dropped = p.serial;
        }
        script.command(ev_host::Command::Timer(DRAIN_TIMER));
    }
    let shown = Time::from_nanos(10);
    let p = script.handler_mut().presenter_mut();
    p.available
        .push((p.serial - u64::try_from(PENDING + 1).unwrap(), shown));
    script.command(ev_host::Command::Timer(DRAIN_TIMER));
    let report = stop().unwrap();
    assert_eq!(report.evicted, 0);
    assert_eq!(report.draws.len(), PENDING + 2);
    assert_eq!(report.draws[0].presented, Some(shown));
    assert!(!report.draws[0].dropped);
    assert!(
        report.draws[1..]
            .iter()
            .all(|draw| draw.dropped && draw.presented.is_none())
    );
}

#[test]
fn trace_preserves_submicrosecond_stages_and_real_presentation_gaps() {
    use ev_draw::render::RenderInterval;
    use serde_json::{Value, json};

    let origin = Time::from_nanos(8_000_000_000_000_000_000);
    let at = |ns| origin + Duration::from_nanos(ns);
    let stage = |a, b| {
        Some(RenderInterval {
            begin: Duration::from_nanos(at(a).as_nanos()),
            end: Duration::from_nanos(at(b).as_nanos()),
        })
    };
    let window = WindowId(1);
    start_draws(window);
    let mut report = stop().unwrap();
    let parse = |r: &Report| {
        let mut data = Vec::new();
        r.write_chrome_trace(&mut data).unwrap();
        let value: Value = serde_json::from_slice(&data).unwrap();
        value["traceEvents"].as_array().unwrap().clone()
    };
    assert!(parse(&report).iter().all(|e| e["ph"] == "M"));
    assert!(report.write_chrome_trace(&mut [0; 2][..]).is_err());
    let draw = |n, presented| Draw {
        time: FrameTime::new(at(n), at(n + 10_000), 10_000),
        phases: PhaseTimes::default(),
        begin: at(n + 77),
        end: at(n + 2_016),
        serial: Some(n + 1),
        skipped: false,
        repeats: false,
        dropped: false,
        render_timing: None,
        highlight: None,
        presented,
        browser_placement_ns: None,
        driver_ns: None,
        build_begin: at(n),
        cause: Cause::default(),
        next: None,
        render_stats: RenderStats::default(),
        annotations: [None; 2],
    };
    report.draws = vec![
        Draw {
            render_timing: Some(RenderTiming {
                drawable: stage(89, 114),
                command_buffer: stage(114, 151),
                // a scripted draw can have native stage timestamps.
                commit: stage(100_000, 110_000),
                ..RenderTiming::default()
            }),
            ..with_phases(&draw(0, Some(at(12_999))), at(60))
        },
        // phases that would run into the render call are left out.
        Draw {
            dropped: true,
            phases: PhaseTimes {
                build: 100,
                ..PhaseTimes::default()
            },
            ..draw(3_000, None)
        },
        Draw {
            skipped: true,
            serial: None,
            ..draw(6_000, None)
        },
        draw(9_000, None),
        draw(12_000, Some(at(16_102))),
    ];
    let events = parse(&report);
    let times = |name: &str| {
        events
            .iter()
            .filter(|e| e["name"] == name)
            .map(|e| json!([e["tid"], e["ts"], e["dur"]]))
            .collect::<Vec<_>>()
    };
    assert_eq!(times("render").len(), 5);
    assert_eq!(times("render")[0], json!([1, 0.077, 1.939]));
    assert_eq!(times("nextDrawable"), [json!([1, 0.089, 0.025])]);
    assert_eq!(times("command buffer"), [json!([1, 0.114, 0.037])]);
    assert_eq!(times("commit"), Vec::<Value>::new());
    check_trace_phases(&events, times);
    assert_eq!(
        times("presented"),
        [json!([2, 12.999, null]), json!([2, 16.102, null])]
    );
    assert_eq!(times("presentation interval"), [json!([2, 12.999, 3.103])]);
    // replay can pair a receipt with its dispatch even after drops or
    // reordering. an expired target may precede the capture origin.
    report.draws[0].time.target = Time::from_nanos(origin.as_nanos() - 13);
    report.draws.push(draw(15_000, Some(at(31_102))));
    report.draws.push(draw(18_000, Some(at(31_102))));
    let events = parse(&report);
    check_trace_feedback(&events);
    // a duplicate from a slower display is still a single presentation.
    report.draws.last_mut().unwrap().time.interval = 20_000;
    assert!(
        !parse(&report)
            .iter()
            .any(|e| e["name"] == "long presentation gap")
    );
    report.draws[1].end = origin;
    assert!(report.write_chrome_trace(std::io::sink()).is_err());
}

// what one frame did: its phases, its counters, its cause and annotations.
fn with_phases(draw: &Draw, build_begin: Time) -> Draw {
    let kind = |kind| Cause { kind, at: None };
    Draw {
        phases: PhaseTimes {
            input: 5,
            build: 3,
            layout: 2,
            hash: 1,
            paint: 4,
            render: 0,
        },
        build_begin,
        cause: kind("input"),
        next: Some(kind("build")),
        render_stats: RenderStats {
            draw_calls: 3,
            instances: 40,
            index_bytes: 96,
            index_list_reused: true,
            slot_bytes: 64,
            ..RenderStats::default()
        },
        annotations: [Some(("version", 7)), None],
        ..*draw
    }
}

// the phases run end to end inside the first draw's frame span. the draw
// whose phases would run into its render call has no frame span.
fn check_trace_phases(
    events: &[serde_json::Value],
    times: impl Fn(&str) -> Vec<serde_json::Value>,
) {
    use serde_json::json;

    let frames = times("frame");
    assert_eq!(frames.len(), 4);
    assert_eq!(frames[0], json!([1, 0.060, 1.956]));
    assert_eq!(
        ["build", "layout", "hash", "paint"].map(&times),
        [
            [json!([1, 0.060, 0.003])],
            [json!([1, 0.063, 0.002])],
            [json!([1, 0.065, 0.001])],
            [json!([1, 0.066, 0.004])],
        ]
    );
    let render = events.iter().find(|e| e["name"] == "render").unwrap();
    assert_eq!(
        render["args"],
        json!({"draw_calls": 3, "instances": 40, "index_bytes": 96,
               "index_list_reused": true, "slot_bytes": 64, "atlas_bytes": 0})
    );
}

fn check_trace_feedback(events: &[serde_json::Value]) {
    use serde_json::{Value, json};

    let args: Vec<_> = events
        .iter()
        .filter(|e| e["name"] == "Clock dispatch")
        .map(|e| &e["args"])
        .collect();
    assert_eq!(
        args[0],
        &json!({"serial": 1, "target_ns": -13, "interval_ns": 10_000,
                "presented_ns": 12_999, "skipped": false, "dropped": false, "repeats": false,
                "cause": "input", "next": "build", "input_ns": 5,
                "annotations": {"version": 7}})
    );
    assert_eq!(args[1]["dropped"], true);
    assert_eq!(
        (&args[1]["next"], &args[1]["annotations"]),
        (&Value::Null, &json!({}))
    );
    assert_eq!(args[1]["presented_ns"], Value::Null);
    assert_eq!(args[2]["skipped"], true);
    assert_eq!(args[2]["serial"], Value::Null);
    assert_eq!(args[3]["presented_ns"], Value::Null);
    assert_eq!(args[3]["dropped"], false);
    assert_eq!(args[4]["presented_ns"], 16_102);
    let gaps: Vec<_> = events
        .iter()
        .filter(|e| e["name"] == "long presentation gap")
        .map(|e| json!([e["tid"], e["ts"], e["dur"]]))
        .collect();
    assert_eq!(gaps, [json!([2, 16.102, 15.0])]);
}

#[test]
fn display_age_colors_only_unambiguous_intervals() {
    use serde_json::{Value, json};

    let at = Time::from_nanos;
    let shown = |serial, now, end, interval| Draw {
        time: FrameTime::new(at(now), at(now), interval),
        phases: PhaseTimes::default(),
        begin: at(now),
        end: at(now + 20),
        serial: Some(serial),
        skipped: false,
        repeats: false,
        dropped: false,
        render_timing: None,
        highlight: None,
        presented: Some(at(end)),
        browser_placement_ns: None,
        driver_ns: None,
        build_begin: at(now),
        cause: Cause::default(),
        next: None,
        render_stats: RenderStats::default(),
        annotations: [None; 2],
    };
    start_draws_with_capacity(WindowId(1), 0);
    let mut report = stop().unwrap();
    report.draws = vec![
        shown(1, 1_000, 3_099, 1_000),
        shown(2, 2_000, 6_200, 2_000),
        shown(3, 4_000, 7_200, 1_000),
    ];
    let ages = |r: &Report| {
        let mut bytes = Vec::new();
        r.write_chrome_trace_with_budget(&mut bytes, 2_100).unwrap();
        let data: Value = serde_json::from_slice(&bytes).unwrap();
        let events = data["traceEvents"].as_array().unwrap();
        assert!(
            events
                .iter()
                .any(|e| e["tid"] == 2 && e["name"] == "presented")
        );
        assert!(
            events
                .iter()
                .any(|e| e["tid"] == 3 && e["args"]["name"] == "Age at display (<2.100 refreshes)")
        );
        events
            .iter()
            .filter(|e| e["tid"] == 3 && e["ph"] == "X")
            .map(|e| json!([e["name"], e["ts"], e["dur"], e["args"]]))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        ages(&report),
        [
            json!(["Within budget", 2.099, 3.101, {"serial": 1, "age_ns": 2099, "interval_ns": 1000}]),
            json!(["Over budget", 5.200, 1.000, {"serial": 2, "age_ns": 4200, "interval_ns": 2000}]),
        ]
    );
    report.draws[1].presented = None;
    assert_eq!(ages(&report), Vec::<Value>::new());
    report.draws[1].dropped = true;
    assert_eq!(ages(&report)[0][2], 4.101);
    report.draws[1] = shown(2, 2_000, 3_099, 2_000);
    assert_eq!(ages(&report), Vec::<Value>::new());
    report.draws[1] = shown(2, 2_000, 7_800, 2_000);
    assert_eq!(ages(&report), Vec::<Value>::new());
    report.draws[1] = shown(2, 2_000, 6_200, 0);
    assert_eq!(ages(&report).len(), 1);
    report.draws[0].time.interval = 0;
    assert_eq!(ages(&report), Vec::<Value>::new());
}

#[test]
fn record_limits_preserve_coverage_counts() {
    let window = WindowId(1);
    start(window, SURFACE);
    let stamp = |n| Time::from_nanos(u64::try_from(n).unwrap());
    let record = |serial: Option<usize>| Draw {
        time: FrameTime::new(stamp(0), stamp(0), 0),
        phases: PhaseTimes::default(),
        begin: stamp(0),
        end: stamp(0),
        serial: serial.map(|n| stamp(n).as_nanos()),
        skipped: false,
        repeats: false,
        render_timing: None,
        highlight: None,
        presented: None,
        dropped: false,
        browser_placement_ns: None,
        driver_ns: None,
        build_begin: stamp(0),
        cause: Cause::default(),
        next: None,
        render_stats: RenderStats::default(),
        annotations: [None; 2],
    };
    for n in 1..=PENDING + 2 {
        draw(window, &record(Some(n)));
    }
    let shown_at = stamp(10);
    let mut presenter = Tracking {
        available: (1..=PENDING + 2)
            .map(|n| (stamp(n).as_nanos(), shown_at))
            .collect(),
        ..Tracking::default()
    };
    poll(window, &presenter, || {
        unreachable!("single probe never asks for host identity")
    });
    draw(window, &record(Some(PENDING + 3)));
    presenter.available = vec![(stamp(PENDING + 3).as_nanos(), shown_at)];
    poll(window, &presenter, || {
        unreachable!("single probe never asks for host identity")
    });
    for index in PENDING + 4..=RECORDS + 3 {
        draw(window, &record(None));
        frame_finished(window, stamp(0), 1, 2, u64::try_from(index).unwrap(), None);
    }
    for n in 1..=RECORDS + 2 {
        let pointer = Pointer::new(PointerKind::Moved, (0.0, 0.0)).with_time(stamp(n));
        if n <= RECORDS + 1 {
            received(window, pointer, || pointer.time);
        }
        applied(window, pointer, None, None);
    }
    let report = stop().unwrap();
    assert_eq!(report.evicted, 2);
    assert_eq!(report.overflow, 6);
    assert_eq!(report.draws.len(), RECORDS);
    // scripted frames can share a timestamp. overflow must leave the
    // final retained frame's timing intact.
    assert_eq!(
        report.draws.last().unwrap().driver_ns,
        Some(u64::try_from(RECORDS).unwrap())
    );
    assert_eq!(report.received.len(), RECORDS);
    assert_eq!(report.applied.len(), RECORDS);
    assert!(
        report.draws[..2]
            .iter()
            .all(|draw| draw.presented.is_none())
    );
    assert!(
        report.draws[2..PENDING + 3]
            .iter()
            .all(|draw| draw.presented == Some(shown_at))
    );
    assert_eq!(report.received[RECORDS - 1].pointer.time, stamp(RECORDS));
    assert_eq!(report.applied[RECORDS - 1].pointer.time, stamp(RECORDS));
}

/// One scripted host owns several ordinary drivers. All callbacks run on
/// its single thread and use the same Script clock; each presenter has
/// its own serials.
struct ManyWindows {
    count: usize,
    drivers: Vec<(WindowId, Driver<AppWithSelection, Tracking>)>,
}

impl ev_host::Handler for ManyWindows {
    fn start(&mut self, host: &mut dyn Host) {
        for _ in 0..self.count {
            let shaper = Arc::new(FixedShaper);
            let theme = Theme::dark(&*shaper);
            let options = WindowOptions::default();
            let id = host.open_window(options.clone());
            let mut driver = Driver::new(
                AppWithSelection { visible: true },
                Tracking::default(),
                shaper,
                Atlas::default(),
                Arena::new(Arc::new(HeapBlocks::new()), 1 << 14),
                options,
                theme,
            );
            driver.adopt_window(id);
            self.drivers.push((id, driver));
        }
    }

    fn event(&mut self, host: &mut dyn Host, window: WindowId, event: Event) {
        self.drivers
            .iter_mut()
            .find(|(id, _)| *id == window)
            .unwrap()
            .1
            .event(host, window, event);
    }

    fn wake(&mut self, host: &mut dyn Host) {
        for (_, driver) in &mut self.drivers {
            driver.wake(host);
        }
    }

    fn command(&mut self, host: &mut dyn Host, command: ev_host::Command) {
        for (_, driver) in &mut self.drivers {
            driver.command(host, command.clone());
        }
    }
}

fn many_windows(count: usize) -> Script<ManyWindows> {
    let mut script = Script::new(ManyWindows {
        count,
        drivers: Vec::with_capacity(count),
    });
    for id in script.windows() {
        while script.frame(id) {}
    }
    script
}

fn request_draw(script: &mut Script<ManyWindows>, window: WindowId) {
    script.host_mut().window(window).unwrap().request_frame();
    assert!(script.frame_now(window));
}

fn drain_one(script: &mut Script<ManyWindows>, index: usize) {
    let (handler, host) = script.split_mut();
    let (window, driver) = &handler.drivers[index];
    drain_window(host, *window, driver.presenter());
}

#[test]
fn windows_share_a_clock_but_not_serials_or_receipts() {
    let mut script = many_windows(3);
    let ids = script.windows();
    // Force colliding serials across distinct presenters after warm-up.
    for (_, driver) in &mut script.handler_mut().drivers {
        driver.presenter_mut().serial = 7;
    }
    start_draws_for_windows(script.host_mut(), &ids[..2], 5);
    assert!(stop().is_none(), "single stop is not a multi stop");
    for id in [ids[0], ids[1], ids[2], ids[0], ids[1]] {
        script.advance(Duration::from_millis(1));
        request_draw(&mut script, id);
    }
    let shown = script.host().now() + Duration::from_millis(1);
    script.handler_mut().drivers[0]
        .1
        .presenter_mut()
        .available
        .push((8, shown));
    script.handler_mut().drivers[1].1.presenter_mut().dropped = 8;
    drain_one(&mut script, 0);
    assert!(stop_window(ids[0]));
    assert!(!stop_window(ids[0]));
    // A receipt that appeared on the stopped presenter must not change
    // that capture and the other window can still receive its own one.
    script.handler_mut().drivers[0]
        .1
        .presenter_mut()
        .available
        .push((9, shown));
    drain_one(&mut script, 0);
    drain_one(&mut script, 1);
    script.advance(Duration::from_millis(2));
    request_draw(&mut script, ids[1]);
    request_draw(&mut script, ids[0]);
    assert_eq!(script.handler().drivers[2].1.presenter().measured_calls, 0);
    let capture = stop_windows().unwrap();
    assert!(!capture.incomplete());
    let [a, b] = capture.windows() else {
        panic!("selected two windows")
    };
    assert!(!a.incomplete && !b.incomplete);
    assert_eq!(a.report.draws.len(), 2);
    assert_eq!(b.report.draws.len(), 3);
    assert_eq!(a.report.draws[0].serial, Some(8));
    assert_eq!(b.report.draws[0].serial, Some(8));
    assert_eq!(a.report.draws[0].presented, Some(shown));
    assert_eq!(a.report.draws[1].presented, None);
    assert!(b.report.draws[0].dropped);
    assert_eq!(b.report.draws[1].presented, None);
    assert_eq!(capture.order, [(0, 0), (1, 0), (0, 1), (1, 1), (1, 2)]);
    assert!(
        capture
            .windows()
            .iter()
            .all(|w| w.report.draws.iter().all(|d| d.driver_ns.is_some()))
    );
    let mut trace = Vec::new();
    capture.write_chrome_trace(&mut trace).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&trace).unwrap();
    let events = json["traceEvents"].as_array().unwrap();
    let rows: Vec<_> = events
        .iter()
        .filter(|e| e["name"] == "ev_ui.multi_frame")
        .collect();
    assert_eq!(rows.len(), 5);
    for (sequence, (row, window)) in rows
        .iter()
        .zip([ids[0], ids[1], ids[0], ids[1], ids[1]])
        .enumerate()
    {
        assert_eq!(row["args"]["frame_seq"], sequence + 1);
        assert_eq!(row["args"]["window_id"], window.0);
        assert_eq!(row["tid"], 1);
        // A Script's clock does not tick DURING a frame, so the real CPU
        // phases don't fit between the host timestamps.
        assert!(row["args"]["build_begin_ns"].is_null());
        assert!(row["args"]["render_end_ns"].is_null());
    }
    let markers: Vec<_> = events
        .iter()
        .filter(|e| e["name"].as_str().is_some_and(|n| n.ends_with(" dispatch")))
        .collect();
    assert!(
        markers.is_empty(),
        "legacy readers must not combine windows"
    );
}

#[test]
fn multi_capacity_and_pending_rings_are_independent() {
    for limit in [0, 1, PENDING + 2] {
        let mut script = many_windows(2);
        let ids = script.windows();
        start_draws_for_windows(script.host_mut(), &ids, limit);
        let storage = ACTIVE.with(|active| {
            let active = active.borrow();
            ids.iter()
                .map(|id| {
                    active
                        .as_ref()
                        .unwrap()
                        .probe(*id)
                        .unwrap()
                        .report
                        .draws
                        .as_ptr()
                })
                .collect::<Vec<_>>()
        });
        for _ in 0..=limit {
            request_draw(&mut script, ids[0]);
        }
        request_draw(&mut script, ids[1]);
        let serial = script.handler().drivers[1].1.presenter().serial();
        let shown = script.host().now() + Duration::from_millis(1);
        script.handler_mut().drivers[1]
            .1
            .presenter_mut()
            .available
            .push((serial, shown));
        drain_one(&mut script, 1);
        let capture = stop_windows().unwrap();
        let [a, b] = capture.windows() else {
            panic!("two windows")
        };
        assert_eq!(a.report.draws.len(), limit);
        assert_eq!(a.report.overflow, 1);
        assert_eq!(a.report.evicted, limit.saturating_sub(PENDING));
        assert_eq!(b.report.draws.len(), usize::from(limit > 0));
        assert_eq!(b.report.overflow, usize::from(limit == 0));
        assert_eq!(b.report.evicted, 0);
        assert_eq!(a.report.draws.as_ptr(), storage[0]);
        assert_eq!(b.report.draws.as_ptr(), storage[1]);
        if limit > 0 {
            assert_eq!(b.report.draws[0].presented, Some(shown));
        }
    }
}

#[test]
fn multi_zero_draws_still_names_every_selected_window() {
    let mut script = many_windows(4);
    let ids = script.windows();
    start_draws_for_windows(script.host_mut(), &ids, 0);
    let capture = stop_windows().unwrap();
    for window in capture.windows() {
        assert!(window.report.draws.is_empty());
    }
    let mut trace = Vec::new();
    capture.write_chrome_trace(&mut trace).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&trace).unwrap();
    let events = json["traceEvents"].as_array().unwrap();
    let metadata = events
        .iter()
        .find(|e| e["name"] == "ev_ui.multi_window")
        .unwrap();
    assert_eq!(metadata["args"]["windows"].as_array().unwrap().len(), 4);
    assert_eq!(metadata["args"]["origin_ns"], 0);
    assert!(
        events
            .iter()
            .any(|e| e["name"] == "ev_ui.multi_capture" && e["ts"] == 0)
    );
}

#[test]
fn multi_rejects_an_independent_host_even_with_the_same_window_ids() {
    let mut a = many_windows(2);
    let mut b = many_windows(2);
    let ids = a.windows();
    assert_eq!(ids, b.windows());
    assert_eq!(a.host().now(), b.host().now());
    start_draws_for_windows(a.host_mut(), &ids, 2);
    request_draw(&mut a, ids[0]);
    request_draw(&mut b, ids[0]);
    let report = stop_windows().unwrap();
    assert!(report.incomplete());
    assert_eq!(report.windows()[0].report.draws.len(), 1);
    assert!(report.write_chrome_trace(std::io::sink()).is_err());

    start_draws_for_windows(a.host_mut(), &ids, 2);
    request_draw(&mut a, ids[0]);
    drain_one(&mut b, 0);
    let report = stop_windows().unwrap();
    assert!(report.incomplete());
    assert!(report.write_chrome_trace(std::io::sink()).is_err());
}

fn synthetic_draw(
    dispatch: u64,
    target: u64,
    build: u64,
    render: u64,
    end: u64,
    serial: u64,
    shown: Option<u64>,
) -> Draw {
    let time = Time::from_nanos;
    Draw {
        time: FrameTime::new(time(dispatch), time(target), 8_000_000),
        phases: PhaseTimes {
            build: (render - build) / 2,
            ..PhaseTimes::default()
        },
        begin: time(render),
        end: time(end),
        serial: Some(serial),
        skipped: false,
        repeats: false,
        dropped: false,
        render_timing: None,
        highlight: None,
        presented: shown.map(time),
        browser_placement_ns: None,
        driver_ns: None,
        build_begin: time(build),
        cause: Cause::default(),
        next: None,
        render_stats: RenderStats::default(),
        annotations: [None; 2],
    }
}

fn synthetic_frame(host: &dyn Host, id: WindowId, sample: &Draw) {
    frame_start(id, || sample.build_begin, || host.waker());
    draw(id, sample);
    frame_finished(
        id,
        sample.time.now,
        sample.end.as_nanos() - sample.begin.as_nanos(),
        0,
        sample.end.as_nanos() - sample.build_begin.as_nanos(),
        None,
    );
}

#[test]
fn multi_trace_preserves_one_shared_origin_and_known_work_hull() {
    let mut script = many_windows(3);
    let ids = script.windows();
    let origin = 40_000_000;
    start_draws_for_windows(script.host_mut(), &ids[..2], 8);
    // Window 1 worked during [1,4]ms relative to origin; window 2's
    // target is 2ms and dispatch 5ms, so observed overlap is exactly 2ms.
    synthetic_frame(
        script.host(),
        ids[0],
        &synthetic_draw(
            origin,
            origin,
            origin + 1_000_000,
            origin + 2_000_000,
            origin + 4_000_000,
            1,
            Some(origin + 6_000_000),
        ),
    );
    synthetic_frame(
        script.host(),
        ids[1],
        &synthetic_draw(
            origin + 5_000_000,
            origin + 2_000_000,
            origin + 5_000_000,
            origin + 5_500_000,
            origin + 6_000_000,
            1,
            Some(origin + 9_000_000),
        ),
    );
    synthetic_frame(
        script.host(),
        ids[0],
        &synthetic_draw(
            origin + 8_000_000,
            origin + 8_000_000,
            origin + 8_000_000,
            origin + 8_500_000,
            origin + 9_000_000,
            2,
            Some(origin + 14_000_000),
        ),
    );
    synthetic_frame(
        script.host(),
        ids[1],
        &synthetic_draw(
            origin + 13_000_000,
            origin + 10_000_000,
            origin + 13_000_000,
            origin + 13_500_000,
            origin + 14_000_000,
            2,
            Some(origin + 17_000_000),
        ),
    );
    let capture = stop_windows().unwrap();
    assert!(!capture.incomplete());
    let mut bytes = Vec::new();
    capture.write_chrome_trace(&mut bytes).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let events = json["traceEvents"].as_array().unwrap();
    let metadata = events
        .iter()
        .find(|e| e["name"] == "ev_ui.multi_window")
        .unwrap();
    assert_eq!(metadata["args"]["origin_ns"], origin);
    let draws: Vec<_> = events
        .iter()
        .filter(|e| e["name"] == "ev_ui.multi_frame")
        .collect();
    assert_eq!(draws[0]["args"]["build_begin_ns"], 1_000_000);
    assert_eq!(draws[0]["args"]["render_end_ns"], 4_000_000);
    assert_eq!(draws[1]["args"]["target_ns"], 2_000_000);
    assert_eq!(draws[1]["ts"], 5_000.0);
    let displays: Vec<_> = events
        .iter()
        .filter(|e| e["name"] == "presented")
        .map(|e| e["tid"].as_u64().unwrap())
        .collect();
    assert_eq!(displays, [2, 2, 3, 3]);
    if let Ok(path) = std::env::var("EV_UI_MULTI_TRACE_FIXTURE") {
        std::fs::write(path, bytes).unwrap();
    }
}

#[test]
fn nested_frames_make_the_multi_capture_incomplete() {
    let mut script = many_windows(2);
    let ids = script.windows();
    start_draws_for_windows(script.host_mut(), &ids, 4);
    let a = synthetic_draw(10, 10, 10, 12, 20, 1, None);
    let b = synthetic_draw(13, 13, 13, 14, 15, 1, None);
    frame_start(ids[0], || a.build_begin, || script.host().waker());
    synthetic_frame(script.host(), ids[1], &b);
    draw(ids[0], &a);
    frame_finished(ids[0], a.time.now, 8, 0, 10, None);
    let capture = stop_windows().unwrap();
    assert!(capture.incomplete());
    let mut trace = Vec::new();
    capture.write_chrome_trace(&mut trace).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&trace).unwrap();
    let metadata = json["traceEvents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "ev_ui.multi_window")
        .unwrap();
    assert_eq!(metadata["args"]["incomplete"], true);
}

#[test]
fn multi_rejects_invalid_window_lists_before_recording() {
    let mut script = many_windows(5);
    let ids = script.windows();
    for invalid in [
        vec![],
        vec![ids[0]],
        ids.clone(),
        vec![ids[0], ids[0]],
        vec![ids[0], WindowId(u64::MAX)],
    ] {
        let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            start_draws_for_windows(script.host_mut(), &invalid, 1);
        }));
        assert!(failed.is_err());
        assert!(stop_windows().is_none());
    }
    start_draws_for_windows(script.host_mut(), &ids[..4], 1);
    assert_eq!(stop_windows().unwrap().windows().len(), 4);
}

#[test]
fn a_presenter_serial_reset_freezes_only_its_window() {
    let mut script = many_windows(2);
    let ids = script.windows();
    start_draws_for_windows(script.host_mut(), &ids, 4);
    request_draw(&mut script, ids[0]);
    request_draw(&mut script, ids[1]);
    let prior = script.handler().drivers[0].1.presenter().serial();
    script.handler_mut().drivers[0].1.presenter_mut().serial = prior - 1;
    request_draw(&mut script, ids[0]);
    request_draw(&mut script, ids[1]);
    let report = stop_windows().unwrap();
    assert!(!report.incomplete());
    assert!(report.windows()[0].incomplete);
    assert_eq!(report.windows()[0].report.draws.len(), 1);
    assert_eq!(report.windows()[0].report.draws[0].serial, Some(prior));
    assert!(!report.windows()[1].incomplete);
    assert_eq!(report.windows()[1].report.draws.len(), 2);
}

#[test]
fn overflowing_a_same_time_draw_cannot_finish_an_earlier_unfinished_one() {
    let mut script = many_windows(2);
    let ids = script.windows();
    start_draws_for_windows(script.host_mut(), &ids, 1);
    let sample = synthetic_draw(10, 10, 10, 12, 20, 1, None);
    frame_start(ids[0], || sample.build_begin, || script.host().waker());
    draw(ids[0], &sample);
    // Keep the earlier frame unfinished and use the exact same dispatch.
    synthetic_frame(
        script.host(),
        ids[0],
        &Draw {
            serial: Some(2),
            ..sample
        },
    );
    let report = stop_windows().unwrap();
    assert!(report.incomplete());
    let window = &report.windows()[0];
    assert!(window.incomplete);
    assert_eq!(window.report.overflow, 1);
    assert_eq!(window.report.draws[0].driver_ns, None);
}

#[test]
fn multi_immediate_without_refresh_still_records_observed_work() {
    let mut script = many_windows(2);
    let ids = script.windows();
    let origin = 40_000_000;
    let at = |ns| Time::from_nanos(origin + ns);
    start_draws_for_windows(script.host_mut(), &ids, 8);
    let immediate = |n, target, serial, presented| Draw {
        time: FrameTime::new(at(n), at(target), 0).with_kind(ev_host::FrameKind::Immediate),
        ..synthetic_draw(
            origin + n,
            origin + target,
            origin + n,
            origin + n + 1_000_000,
            origin + n + 2_000_000,
            serial,
            presented,
        )
    };
    // The interval is absent but the host work timing is not.
    synthetic_frame(
        script.host(),
        ids[0],
        &immediate(0, 0, 1, Some(origin + 3_000_000)),
    );
    synthetic_frame(
        script.host(),
        ids[1],
        &immediate(3_000_000, 0, 1, Some(origin + 6_000_000)),
    );
    synthetic_frame(
        script.host(),
        ids[0],
        &Draw {
            dropped: true,
            ..immediate(6_000_000, 6_000_000, 2, None)
        },
    );
    synthetic_frame(
        script.host(),
        ids[1],
        &Draw {
            skipped: true,
            serial: None,
            ..immediate(9_000_000, 9_000_000, 2, None)
        },
    );
    synthetic_frame(
        script.host(),
        ids[1],
        &immediate(12_000_000, 12_000_000, 2, None),
    );
    let capture = stop_windows().unwrap();
    let mut bytes = Vec::new();
    capture.write_chrome_trace(&mut bytes).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let events = json["traceEvents"].as_array().unwrap();
    let rows: Vec<_> = events
        .iter()
        .filter(|e| e["name"] == "ev_ui.multi_frame")
        .collect();
    assert!(rows.iter().all(|row| row["args"]["interval_ns"] == 0
        && row["args"]["kind"] == "Immediate"
        && row["args"]["build_begin_ns"].is_number()
        && row["args"]["render_end_ns"].is_number()));
    assert_eq!(rows[0]["args"]["presented_ns"], 3_000_000);
    assert_eq!(rows[2]["args"]["dropped"], true);
    assert_eq!(rows[3]["args"]["skipped"], true);
    assert!(rows[3]["args"]["serial"].is_null());
    assert!(rows[4]["args"]["presented_ns"].is_null());
    if let Ok(path) = std::env::var("EV_UI_MULTI_ZERO_FIXTURE") {
        std::fs::write(path, bytes).unwrap();
    }
}

#[test]
fn multi_writer_refuses_contradictory_receipts_or_clock() {
    let sample = synthetic_draw(100, 100, 100, 102, 104, 1, None);
    for inconsistent in [
        Draw {
            serial: Some(0),
            ..sample
        },
        Draw {
            skipped: true,
            ..sample
        },
        Draw {
            serial: None,
            dropped: true,
            ..sample
        },
        Draw {
            serial: None,
            dropped: true,
            skipped: true,
            ..sample
        },
        Draw {
            dropped: true,
            presented: Some(Time::from_nanos(110)),
            ..sample
        },
        Draw {
            serial: None,
            presented: Some(Time::from_nanos(110)),
            ..sample
        },
        Draw {
            presented: Some(Time::from_nanos(90)),
            ..sample
        },
    ] {
        let mut script = many_windows(2);
        let ids = script.windows();
        start_draws_for_windows(script.host_mut(), &ids, 2);
        synthetic_frame(script.host(), ids[0], &inconsistent);
        let report = stop_windows().unwrap();
        let mut bytes = Vec::new();
        let error = report.write_chrome_trace(&mut bytes).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert!(
            bytes.is_empty(),
            "reject before exporting any misleading records"
        );
    }
}
