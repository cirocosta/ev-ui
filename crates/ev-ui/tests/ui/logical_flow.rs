//! Static logical-flow regressions with explicitly driven host frames.

use crate::common::events;
use crate::logical_flow_support::*;
use ev_draw::geom::Rect;
use ev_host::{Event, ScrollPhase};
use ev_ui::Id;

#[test]
fn exact_global_prefixes_place_bounded_chrome_without_giant_nodes() {
    for extent in [10_000_032.0, 16_777_216.5] {
        let w = Window::new(extent, 2.0);
        let app = w.script.handler().app();
        assert_eq!(app.layouts, 1, "measurement hook must precede paint");
        assert_eq!(app.flow.block_top(MIDDLE), Some(extent + 32.0));
        assert_eq!(
            app.flow.extent(),
            extent + 32.0 + 96.0 + 16_777_216.5 + 64.0
        );
        assert_eq!(app.flow.offset(), extent + 32.0 - 40.0);
        assert_eq!(w.rect(MIDDLE).y, 40.0);
        let first = app.spans[0].expect("final first span");
        assert_eq!(first.clip, w.rect(FIRST));
        assert_eq!(first.clip, Rect::new(0.0, 0.0, 320.0, 40.0));
        assert_eq!(first.content_offset, extent - 40.0);
        let long = Id::within(
            Id::within(Id::within(PAGE, MIDDLE), DETAILS),
            Id::new("long"),
        );
        assert!(
            w.script
                .handler()
                .geometry()
                .iter()
                .all(|node| node.rect().h <= if node.id() == long { 400.0 } else { 240.0 })
        );
    }
}

#[test]
fn half_point_above_two_to_23_uses_local_pixel_snapping() {
    for scale in [1.0, 2.0] {
        let mut w = Window::new(8_388_608.0, scale);
        w.script.handler_mut().app_mut().first += 0.5;
        w.frame();
        assert_eq!(
            w.script.handler().app().flow.block_top(MIDDLE),
            Some(8_388_640.5)
        );
        assert_eq!(w.script.handler().app().flow.offset(), 8_388_600.0);
        assert_eq!(w.rect(MIDDLE).y, (40.5 * scale).round() / scale);
    }
}

#[test]
fn half_point_anchor_correction_above_two_to_23_keeps_immediate_content_still() {
    for scale in [1.0, 2.0] {
        let mut w = Window::new(8_388_608.0, scale);
        let old_rect = w.rect(MIDDLE);
        let old_offset = w.script.handler().app().flow.offset();
        let app = w.script.handler_mut().app_mut();
        app.first += 0.5;
        app.anchor = Some(ev_ui::FlowAnchor {
            block: MIDDLE,
            within: 0.0,
            viewport_y: 40.0,
        });
        w.frame();
        assert_eq!(w.script.handler().app().flow.offset(), old_offset + 0.5);
        assert_eq!(w.rect(MIDDLE), old_rect);
        assert_eq!(
            w.script.handler().app().spans[0].unwrap().clip,
            w.rect(FIRST)
        );
    }
}

#[test]
fn global_span_size_does_not_create_geometry_nodes() {
    let small = Window::new(32.0 * 1_000.0, 1.0);
    let large = Window::new(32.0 * 1_000_000.0, 1.0);
    assert_eq!(
        small.script.handler().stats().nodes,
        large.script.handler().stats().nodes
    );
    assert!(large.script.handler().stats().nodes < 25);
}

fn host_caret(w: &Window) -> Rect {
    let rect = w
        .script
        .window(w.id)
        .unwrap()
        .text_input()
        .expect("input description")
        .rect;
    Rect::new(rect.x, rect.y, rect.width, rect.height)
}

#[test]
fn host_caret_rebases_after_offset_only_movement_in_the_same_frame() {
    for scale in [1.0, 2.0] {
        let mut w = Window::new(16_777_216.5, scale);
        w.focus();
        for delta in [0.5, 1.0, 17.0] {
            let app = w.script.handler_mut().app_mut();
            app.flow.set_offset(app.flow.offset() - delta);
            w.frame();
            assert_eq!(
                host_caret(&w),
                w.script.handler().app().drawn_caret.expect("painted caret")
            );
        }
    }
}

#[test]
fn cached_keep_retains_composition_and_updates_final_host_geometry() {
    let mut w = Window::new(16_777_216.5, 2.0);
    w.focus();
    w.send(events::compose("marked", (6, 6), None));
    w.script.handler_mut().app_mut().cache = true;
    w.frame();
    let ends = w.script.window(w.id).unwrap().composition_ends();
    let selection = w.script.handler().app().input.selection();
    let app = w.script.handler_mut().app_mut();
    app.flow.set_offset(app.flow.offset() - 0.5);
    w.frame();
    assert!(w.script.handler().stats().nodes_cached > 0);
    assert_eq!(w.script.handler().app().input.composition(), Some((0, 6)));
    assert_eq!(w.script.handler().app().input.selection(), selection);
    assert_eq!(w.script.window(w.id).unwrap().composition_ends(), ends);
    assert_eq!(
        host_caret(&w),
        w.script
            .handler()
            .app()
            .drawn_caret
            .expect("cached painted caret")
    );
}

#[test]
fn a_claimed_terminal_cannot_leave_a_cached_mark_live() {
    for suppress in [false, true] {
        let mut w = Window::new(16_777_216.5, 2.0);
        w.focus();
        w.send(events::compose("k", (1, 1), None));
        let app = w.script.handler_mut().app_mut();
        app.cache = true;
        app.suppress_field = suppress;
        w.frame();
        w.frame();
        assert!(w.script.handler().stats().nodes_cached > 0);
        assert_eq!(w.script.handler().app().input.composition(), Some((0, 1)));
        let key = w.script.handler().app().cache_key;
        let ends = w.script.window(w.id).unwrap().composition_ends();
        w.script.handler_mut().app_mut().intercept_commit = true;
        w.script.send(w.id, events::text_commit("か"));
        w.frame();
        assert_eq!(w.script.handler().app().cache_key, key);
        let mark = w.script.window(w.id).unwrap().marked_range();
        assert_eq!(w.script.window(w.id).unwrap().composition_ends(), ends + 1);
        w.frame();
        assert!(w.script.handler().stats().nodes_cached > 0);
        w.script.handler_mut().app_mut().suppress_field = false;
        w.send(events::text_commit("!"));
        assert_eq!(
            w.script.handler().app().input.text(),
            "k!",
            "suppress={suppress} previous mark={mark:?}"
        );
        assert_eq!(mark, None);
    }
}

#[test]
fn a_crossed_terminal_retires_the_cached_mark_on_a_focus_round_trip() {
    use ev_host::{Key, Modifiers};

    let mut w = Window::new(16_777_216.5, 2.0);
    w.focus();
    w.send(events::compose("k", (1, 1), None));
    w.script.handler_mut().app_mut().cache = true;
    w.frame();
    w.frame();
    assert!(w.script.handler().stats().nodes_cached > 0);
    let key = w.script.handler().app().cache_key;
    let ends = w.script.window(w.id).unwrap().composition_ends();
    w.script.send(w.id, events::key_down(Key::Tab));
    w.script.send(w.id, events::text_commit("か"));
    w.send(events::key_down_with(Key::Tab, Modifiers::SHIFT));
    assert_eq!(w.script.handler().app().cache_key, key);
    assert_eq!(w.script.handler().app().other.text(), "");
    let mark = w.script.window(w.id).unwrap().marked_range();
    w.send(events::text_commit("!"));
    assert_eq!(w.script.handler().app().input.text(), "k!", "mark={mark:?}");
    assert_eq!(mark, None);
    assert_eq!(w.script.window(w.id).unwrap().composition_ends(), ends + 1);
}

#[test]
fn clipped_cached_secret_keeps_actual_focus_and_secure_input_until_removed() {
    let mut w = Window::new(16_777_216.5, 2.0);
    w.script.handler_mut().app_mut().input.set_secret(true);
    w.focus();
    w.script.handler_mut().app_mut().cache = true;
    w.frame();
    let ends = w.script.window(w.id).unwrap().composition_ends();
    let app = w.script.handler_mut().app_mut();
    app.flow.set_offset(app.flow.offset() + 1_000.0);
    w.frame();
    assert!(w.script.host().secure_input().active());
    assert_eq!(
        w.script.handler().app().focused,
        Some(Id::within(Id::within(PAGE, MIDDLE), FIELD))
    );
    assert_eq!(w.script.window(w.id).unwrap().composition_ends(), ends);
    assert!(w.script.window(w.id).unwrap().text_input().is_some());
    let caret = host_caret(&w);
    assert!(caret.y >= 0.0 && caret.y + caret.h <= 240.0);
    let app = w.script.handler_mut().app_mut();
    app.field_visible = false;
    app.cache_key += 1;
    w.frame();
    assert!(w.script.window(w.id).unwrap().text_input().is_none());
    assert!(!w.script.host().secure_input().active());
}

#[test]
fn popup_follows_current_anchor_and_clipped_parent_has_no_stale_hit() {
    let mut w = Window::new(16_777_216.5, 2.0);
    w.script.handler_mut().app_mut().popup = true;
    w.frame();
    let popup = Id::within(Id::within(PAGE, MIDDLE), POPUP);
    let old = w.script.handler().geometry().rect(popup).unwrap();
    let app = w.script.handler_mut().app_mut();
    app.flow.set_offset(app.flow.offset() - 0.5);
    w.frame();
    assert_eq!(
        w.script.handler().geometry().rect(popup).unwrap().y,
        old.y + 0.5
    );
    let app = w.script.handler_mut().app_mut();
    app.flow.set_offset(app.flow.offset() + 1_000.0);
    w.frame();
    let hit = w
        .script
        .handler()
        .geometry()
        .hit(ev_draw::geom::Point::new(old.x + 4.0, old.y + 4.0))
        .unwrap();
    assert_ne!(hit.id(), Id::within(popup, Id::new("action")));
}

#[test]
fn page_wheel_is_consumed_once_and_inner_details_keep_their_wheel() {
    let mut w = Window::new(16_777_216.5, 2.0);
    let old = w.script.handler().app().flow.offset();
    w.send(events::scroll(20.0, 20.0, 0.0, 0.5));
    // match ordinary scroll: positive wheel moves content down
    assert_eq!(w.script.handler().app().flow.offset(), old - 0.5);
    let details = Id::within(Id::within(PAGE, MIDDLE), DETAILS);
    let rect = w.script.handler().geometry().rect(details).unwrap();
    let long = Id::within(details, Id::new("long"));
    let old_long = w.script.handler().geometry().rect(long).unwrap();
    w.send(events::scroll(rect.x + 3.0, rect.y + 35.0, 0.0, -10.0));
    assert_eq!(
        w.script.handler().geometry().rect(long).unwrap().y,
        old_long.y - 10.0
    );
    let wide = Id::within(Id::within(long, Id::new("horizontal")), Id::new("wide"));
    let old_wide = w.script.handler().geometry().rect(wide).unwrap();
    w.send(events::scroll(rect.x + 3.0, rect.y + 3.0, -12.0, 0.0));
    assert_eq!(
        w.script.handler().geometry().rect(wide).unwrap().x,
        old_wide.x - 12.0
    );
    assert_eq!(w.script.handler().app().flow.offset(), old - 0.5);
    assert_eq!(w.script.handler().app().delivered_scrolls, 0);
}

#[test]
fn an_offset_above_the_page_anchors_to_its_top() {
    let mut w = Window::new(1000.0, 1.0);
    let app = w.script.handler_mut().app_mut();
    // a page up from here asks for a position above the first block
    app.flow.set_offset(30.0);
    for offset in [30.0 - 240.0, f64::NEG_INFINITY] {
        let anchor = app.flow.anchor_at(offset).unwrap();
        assert_eq!((anchor.block, anchor.within), (BEFORE, 0.0), "{offset}");
    }
    let end = app.flow.extent() + 10.0;
    assert_eq!(app.flow.anchor_at(end).unwrap().block, AFTER);
    app.anchor = app.flow.anchor_at(30.0 - 240.0);
    w.frame();
    assert_eq!(w.script.handler().app().flow.offset(), 0.0);
}

#[test]
fn same_frame_wheel_steps_clamp_in_arrival_order_against_presented_extent() {
    let mut w = Window::new(16_777_216.5, 2.0);
    let max = w.script.handler().app().flow.extent() - 240.0;
    w.script.handler_mut().app_mut().flow.set_offset(max - 1.0);
    w.frame();
    w.script.send(w.id, events::scroll(20.0, 20.0, 0.0, -100.0));
    w.script.send(w.id, events::scroll(20.0, 20.0, 0.0, 10.0));
    assert!(w.script.frame(w.id));
    assert_eq!(w.script.handler().app().flow.offset(), max - 10.0);
    assert_eq!(w.script.handler().app().delivered_scrolls, 0);
}

#[test]
fn a_wheel_without_a_vertical_part_is_not_page_navigation() {
    let mut w = Window::new(1000.0, 1.0);
    // a sideways swipe, and the empty event that ends a gesture
    for dx in [-12.0, 0.0] {
        w.send(events::scroll(20.0, 20.0, dx, 0.0));
        let app = w.script.handler().app();
        assert_eq!((app.navigations, app.delivered_scrolls), (0, 0), "{dx}");
    }
    // fingers that only rest on the trackpad, and a gesture taken back
    for phase in [ScrollPhase::MayBegin, ScrollPhase::Cancelled] {
        let mut event = events::scroll(20.0, 20.0, 0.0, 5.0);
        if let Event::Scroll(s) = &mut event {
            s.phase = phase;
        }
        w.send(event);
        let app = w.script.handler().app();
        assert_eq!(
            (app.navigations, app.delivered_scrolls),
            (0, 0),
            "{phase:?}"
        );
    }
    w.send(events::scroll(20.0, 20.0, 0.0, 5.0));
    assert_eq!(w.script.handler().app().navigations, 1);
}

#[test]
fn cached_whole_and_fractional_moves_use_final_slots_and_keep_measurements() {
    for scale in [1.0, 2.0] {
        let mut w = Window::new(16_777_216.5, scale);
        w.focus();
        w.script.handler_mut().app_mut().cache = true;
        w.frame();
        for delta in [1.0, 0.25, 0.5, -0.25] {
            let app = w.script.handler_mut().app_mut();
            app.flow.set_offset(app.flow.offset() - delta);
            w.frame();
            let stats = w.script.handler().stats();
            assert!(stats.nodes_cached > 0);
            assert_eq!((stats.texts_shaped, stats.texts_wrapped), (0, 0));
            assert_eq!(
                host_caret(&w),
                w.script
                    .handler()
                    .app()
                    .drawn_caret
                    .expect("final cached slot")
            );
            assert_eq!(
                w.script.handler().app().spans[0].unwrap().clip,
                w.rect(FIRST)
            );
        }
    }
}

#[test]
fn a_real_focus_transfer_retires_composition_and_secure_owner_once() {
    let mut w = Window::new(16_777_216.5, 2.0);
    w.script.handler_mut().app_mut().input.set_secret(true);
    w.focus();
    w.send(events::compose("marked", (6, 6), None));
    w.script.handler_mut().app_mut().cache = true;
    w.frame();
    let ends = w.script.window(w.id).unwrap().composition_ends();
    let other = Id::within(Id::within(PAGE, MIDDLE), OTHER);
    let rect = w.script.handler().geometry().rect(other).unwrap();
    w.send(events::pointer_down(rect.x + 10.0, rect.y + 5.0));
    w.send(events::pointer_up(rect.x + 10.0, rect.y + 5.0));
    assert_eq!(w.script.handler().app().focused, Some(other));
    assert_eq!(w.script.window(w.id).unwrap().composition_ends(), ends + 1);
    assert!(!w.script.host().secure_input().active());
    assert_eq!(
        w.script.window(w.id).unwrap().text_input().unwrap().text,
        ""
    );
    assert_eq!(w.script.handler().app().input.text(), "marked");
    assert_eq!(w.script.handler().app().input.composition(), None);
    w.frame();
    assert_eq!(w.script.window(w.id).unwrap().composition_ends(), ends + 1);
}

#[test]
fn final_spans_and_chrome_share_fractional_parent_snapping_and_intersection() {
    for scale in [1.0, 2.0] {
        let mut w = Window::new(16_777_216.5, scale);
        let app = w.script.handler_mut().app_mut();
        app.outside_height = 0.25;
        app.anchor = Some(ev_ui::FlowAnchor {
            block: MIDDLE,
            within: 0.0,
            viewport_y: 40.0,
        });
        w.frame();
        assert_eq!(w.rect(MIDDLE).y, (40.25 * scale).round() / scale);
        assert_eq!(
            w.script.handler().app().spans[0].unwrap().clip,
            w.rect(FIRST)
        );
        assert_eq!(
            w.script.handler().app().spans[1].unwrap().clip,
            w.rect(SECOND)
        );
        assert!(w.rect(FIRST).y + w.rect(FIRST).h <= w.rect(MIDDLE).y);
    }
}

#[test]
fn ordinary_frames_do_not_call_the_optional_phase_or_lose_their_steady_fast_path() {
    let mut w = Window::new(32.0, 2.0);
    w.script.handler_mut().app_mut().logical = false;
    w.frame();
    let hooks = w.script.handler().app().layouts;
    w.frame();
    assert_eq!(w.script.handler().app().layouts, hooks);
    assert_eq!(
        (
            w.script.handler().stats().texts_wrapped,
            w.script.handler().stats().layers_rebuilt
        ),
        (0, 0)
    );
    assert!(!w.script.frame(w.id));
}

#[test]
#[should_panic(expected = "unsupported immediate flow dimension")]
fn gigantic_immediate_fixed_height_is_rejected_before_style_sanitization() {
    let mut w = Window::new(16_777_216.5, 2.0);
    w.script.handler_mut().app_mut().immediate_height = 16_777_216.0;
    w.frame();
}

#[test]
fn cached_fields_keep_all_marks_for_their_viewport_only() {
    use ev_draw::color::Paint;

    let mut w = Window::new(2048.0, 2.0);
    let app = w.script.handler_mut().app_mut();
    let colors = [Paint::indexed(70), Paint::indexed(71), Paint::indexed(72)];
    app.cache = true;
    app.input.set_text("one two");
    app.input
        .set_marks(&[(0..3, colors[0]), (4..7, colors[1])], 1.0);
    app.other.set_text("three");
    app.other.set_marks(&[(0..5, colors[2])], 1.0);
    for pass in 0..3 {
        w.frame();
        assert_eq!(w.script.handler().stats().nodes_cached > 0, pass > 0);
        let marks: Vec<_> = w
            .script
            .handler()
            .presenter()
            .0
            .resolved()
            .map(|(i, _)| i.fill_paint())
            .filter(|color| colors.contains(color))
            .collect();
        assert_eq!(marks, colors);
    }
}

#[test]
fn a_copied_focused_field_preserves_its_blink_timer_without_continuous_frames() {
    let mut w = Window::new(16_777_216.5, 2.0);
    w.focus();
    let page = w.script.handler_mut().app_mut();
    page.cache = true;
    page.popup = true; // retained spans after the caret
    w.frame();
    assert!(w.script.handler().app().drawn_caret.is_some());
    w.script.advance(std::time::Duration::from_millis(500));
    assert!(w.script.frame(w.id));
    assert!(w.script.handler().stats().nodes_cached > 0);
    assert!(w.script.handler().app().drawn_caret.is_none());
    assert!(w.script.handler().stats().render.index_list_reused);
    assert!(w.script.window(w.id).unwrap().text_input().is_some());
    assert!(!w.script.frame(w.id));
    w.script.advance(std::time::Duration::from_millis(500));
    assert!(w.script.frame(w.id));
    assert!(w.script.handler().app().drawn_caret.is_some());
    assert!(w.script.handler().stats().render.index_list_reused);
    assert!(!w.script.frame(w.id));
}

// Siblings have the same local block IDs, but receive separate geometry and
// navigation. A cached block must rejoin its own page in the next frame.
#[test]
#[allow(
    clippy::too_many_lines,
    reason = "exercise both flows through one continuous sequence"
)]
fn sibling_flows_resolve_and_scroll_independently() {
    use std::sync::Arc;

    use crate::common::path;
    use ev_draw::{
        arena::{Arena, HeapBlocks},
        atlas::Atlas,
        geom::Point,
        render::NullRenderer,
        text::FixedShaper,
    };
    use ev_host::{Script, WindowOptions};
    use ev_ui::{
        App, Driver, LogicalFlow, LogicalLayoutCx, NullPresenter, Role, Sizing, SpanViewport,
        Style, Theme, Ui,
    };

    const CONTAINER: Id = Id::new("sibling-pages");
    const PAGES: [Id; 2] = [Id::new("left"), Id::new("right")];
    const ACTION: Id = Id::new("action");
    const POPUP_X: [f32; 2] = [40.0, 280.0];
    const HEIGHT: f32 = 200.0;

    struct Siblings {
        pages: [Id; 2],
        widths: [f32; 2],
        flows: [LogicalFlow; 2],
        spans: [Option<SpanViewport>; 2],
        discard_left: bool,
        activated: Option<Id>,
    }

    impl App for Siblings {
        fn build(&mut self, ui: &mut Ui) {
            ui.container(CONTAINER, &Style::row().grow(), |ui| {
                for (at, flow) in self.flows.iter_mut().enumerate() {
                    ui.logical_flow(
                        self.pages[at],
                        flow,
                        &Style::column().size(Sizing::Fixed(self.widths[at]), Sizing::GROW),
                        |ui| {
                            let action =
                                ui.response_full(path(&[ui.scoped(BEFORE), POPUP, ACTION]));
                            if action.clicked() && action.focused {
                                self.activated = Some(action.id);
                            }
                            ui.cached(CACHE, 0, |ui| {
                                ui.flow_block(
                                    BEFORE,
                                    &Style::column().size(Sizing::GROW, Sizing::Fixed(24.5)),
                                    |ui| {
                                        ui.floating(
                                            POPUP,
                                            ev_ui::Anchor::Point(Point::new(POPUP_X[at], 40.0)),
                                            &Style::column()
                                                .size(Sizing::Fixed(10.0), Sizing::Fixed(10.0)),
                                            |ui| {
                                                ui.clickable(
                                                    ACTION,
                                                    Role::Button,
                                                    "action",
                                                    &Style::row().grow(),
                                                    |_, _| {},
                                                );
                                            },
                                        );
                                    },
                                );
                            });
                            ui.virtual_span(FIRST, 1000.0, Role::List);
                        },
                    );
                    if at == 0 {
                        // same scoped cache id, different key, outside the discarded page
                        ui.scope(PAGES[0], |ui| {
                            ui.cached(CACHE, 1, |ui| ui.spacer(Sizing::Fixed(0.0), Sizing::GROW));
                        });
                    }
                }
            });
        }

        fn logical_layout(&mut self, cx: &mut LogicalLayoutCx) {
            let at = self
                .pages
                .iter()
                .position(|id| Id::within(CONTAINER, *id) == cx.id())
                .expect("known page");
            if at == 0 && self.discard_left {
                cx.discard();
                self.spans[at] = cx.span(FIRST);
                return;
            }
            assert_eq!(cx.block_extent(BEFORE), Some(24.5));
            cx.resolve(&mut self.flows[at], None);
            assert_eq!(cx.block_extent(BEFORE), Some(24.5));
            self.spans[at] = cx.span(FIRST);
        }
    }

    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 14);
    let atlas = Atlas::default();
    let renderer = NullRenderer::new(arena.clone(), heap, atlas.clone());
    let shaper = Arc::new(FixedShaper);
    let app = Siblings {
        pages: PAGES,
        widths: [159.5, 160.5],
        flows: std::array::from_fn(|_| LogicalFlow::new(&[BEFORE, FIRST])),
        spans: [None, None],
        discard_left: false,
        activated: None,
    };
    let mut script = Script::new(Driver::new(
        app,
        NullPresenter(renderer),
        shaper.clone(),
        atlas,
        arena,
        WindowOptions {
            size: (320.0, HEIGHT),
            ..WindowOptions::default()
        },
        Theme::dark(&*shaper),
    ));
    let window = script.windows()[0];
    script.send(window, events::resized(320.0, HEIGHT, 2.0));
    assert!(script.frame(window));
    let [Some(left), Some(right)] = script.handler().app().spans else {
        panic!("both sibling pages must resolve");
    };
    assert_eq!(left.clip, Rect::new(0.0, 24.5, 159.5, HEIGHT - 24.5));
    assert_eq!(right.clip, Rect::new(159.5, 24.5, 160.5, HEIGHT - 24.5));

    script.send(window, events::scroll(245.0, 80.0, 0.0, -64.0));
    assert!(script.frame(window));
    let app = script.handler().app();
    assert_eq!(app.flows[0].offset(), 0.0);
    assert_eq!(app.flows[1].offset(), 64.0);
    assert_eq!(app.spans[0], Some(left));
    let right = app.spans[1].expect("right span");
    assert_eq!(right.clip, Rect::new(159.5, 0.0, 160.5, HEIGHT));
    assert_eq!(right.content_offset, 39.5);
    assert_eq!(script.handler().stats().nodes_cached, 7);

    // A page closed by an action after declaration has no matching owner
    // at layout time. Its already declared sibling still presents the same
    // reading position.
    script.handler_mut().app_mut().discard_left = true;
    script.send(window, ev_host::Event::Visibility(true));
    assert!(script.frame(window));
    let app = script.handler().app();
    assert!(app.spans[0].is_none());
    assert_eq!(app.spans[1], Some(right));
    assert_eq!(app.flows[1].offset(), 64.0);
    let geometry = script.handler().geometry();
    let retired = geometry.get(Id::within(CONTAINER, PAGES[0])).unwrap();
    assert!(retired.clip().is_empty());
    assert!(!retired.interactive());
    let retired_action = geometry
        .get(path(&[CONTAINER, PAGES[0], BEFORE, POPUP, ACTION]))
        .unwrap();
    assert!(retired_action.clip().is_empty());
    assert!(!retired_action.interactive() && !retired_action.focusable());

    // discarding the left float shifted the right page's float in the
    // previously committed frame, after the cached ranges were recorded
    script.handler_mut().app_mut().discard_left = false;
    script.send(window, ev_host::Event::Visibility(true));
    assert!(script.frame(window));
    assert_eq!(script.handler().app().spans, [Some(left), Some(right)]);
    assert_eq!(
        script.handler().stats().nodes_cached,
        4,
        "right page and spacer"
    );
    let geometry = script.handler().geometry();
    for (page, x) in PAGES.into_iter().zip(POPUP_X) {
        let popup = path(&[CONTAINER, page, BEFORE, POPUP]);
        let action = geometry.get(Id::within(popup, ACTION)).unwrap();
        let rect = Rect::new(x, 40.0, 10.0, 10.0);
        assert_eq!(geometry.rect(popup), Some(rect));
        assert_eq!(action.rect().intersect(action.clip()), rect);
        assert!(action.focusable() && action.interactive());
        assert_eq!(
            geometry.hit(Point::new(x + 5.0, 45.0)).unwrap().id(),
            action.id()
        );
    }
    for (page, x) in PAGES.into_iter().zip(POPUP_X) {
        let id = path(&[CONTAINER, page, BEFORE, POPUP, ACTION]);
        script.send(window, events::pointer_down(x + 5.0, 45.0));
        script.send(window, events::pointer_up(x + 5.0, 45.0));
        assert!(script.frame(window));
        assert_eq!(script.handler().app().activated, Some(id));
        assert_eq!(
            script.handler().stats().nodes_cached,
            7,
            "both pages reusable"
        );
    }

    // a replacement page can cache again in the recycled frame slot
    script.handler_mut().app_mut().discard_left = true;
    script.send(window, ev_host::Event::Visibility(true));
    assert!(script.frame(window));
    let app = script.handler_mut().app_mut();
    app.discard_left = false;
    app.pages[0] = Id::new("replacement");
    app.flows[0] = LogicalFlow::new(&[BEFORE, FIRST]);
    for copied in [4, 7, 7] {
        script.send(window, ev_host::Event::Visibility(true));
        assert!(script.frame(window));
        assert_eq!(script.handler().app().spans, [Some(left), Some(right)]);
        assert_eq!(script.handler().stats().nodes_cached, copied);
    }
}

#[test]
fn a_page_in_a_floating_layer_follows_it_in_the_same_frame() {
    let mut w = Window::new(16_777_216.5, 2.0);
    let settled = |w: &Window, at: Rect| {
        let app = w.script.handler().app();
        let first = app.spans[0].expect("final first span");
        assert_eq!(first.origin_x, at.x);
        assert_eq!(first.clip, Rect::new(at.x, at.y, at.w, 40.0));
        assert_eq!(first.clip, w.rect(FIRST));
        let middle = w.rect(MIDDLE);
        assert_eq!((middle.x, middle.y), (at.x, at.y + 40.0));
    };
    settled(&w, Rect::new(0.0, 0.0, 320.0, 240.0));
    for at in [
        Rect::new(20.0, 30.0, 200.0, 160.0),
        Rect::new(60.0, 10.0, 200.0, 160.0),
    ] {
        let app = w.script.handler_mut().app_mut();
        app.floating = true;
        app.float_rect = at;
        w.frame();
        settled(&w, at);
    }
}
