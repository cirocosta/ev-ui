//! C2a local-measurement proof; the initial API scaffold is not an old API bug.

use ev_draw::geom::{Point, Rect};
use ev_ui::Id;

use crate::logical_flow_support::*;

#[test]
fn local_geometry_retains_a_lower_child_outside_the_page_clip() {
    for scale in [1.0, 2.0] {
        let mut w = Window::new(16_777_216.5, scale);
        let app = w.script.handler_mut().app_mut();
        app.immediate_height = 400.0;
        app.lower_field_top = Some(280.0);
        app.focus_field = true;
        app.cache = true;
        w.frame();
        // programmatic focus changed after that declaration; refresh its cache
        w.script.handler_mut().app_mut().cache_key += 1;
        w.frame();
        assert_eq!(
            w.script.handler().app().local_field_top,
            Some((MIDDLE, 280.0))
        );
        assert!(w.script.handler().app().drawn_caret.is_none());
        let app = w.script.handler_mut().app_mut();
        app.flow.set_offset(app.flow.offset() + 200.0);
        w.frame();
        assert!(w.script.handler().stats().nodes_cached > 0);
        let field = Id::within(Id::within(PAGE, MIDDLE), FIELD);
        let rect = w.script.handler().geometry().rect(field).unwrap();
        assert_eq!(rect.y, 120.0);
        assert_eq!(
            w.script
                .handler()
                .geometry()
                .hit(Point::new(10.0, 130.0))
                .unwrap()
                .id(),
            field
        );
        let caret = w
            .script
            .handler()
            .app()
            .drawn_caret
            .expect("lower caret now visible");
        assert!(caret.y >= 120.0 && caret.y + caret.h <= 240.0);
        let host = w
            .script
            .window(w.id)
            .unwrap()
            .text_input()
            .expect("host input")
            .rect;
        assert_eq!(Rect::new(host.x, host.y, host.width, host.height), caret);
        let geometry = w.script.handler().geometry();
        let start = geometry.get(Id::within(PAGE, MIDDLE)).unwrap().index();
        let end = geometry.get(Id::within(PAGE, SECOND)).unwrap().index();
        assert!(start < end);
        #[cfg(feature = "probe")]
        for node in geometry
            .iter()
            .filter(|n| (start..end).contains(&n.index()))
        {
            let children = geometry.iter().any(|c| c.parent() == Some(node.index()));
            assert_eq!(
                w.script.handler().position_children_calls(node.id()),
                Some(u32::from(children)),
                "node {:?} is positioned locally once, not again at finalize",
                node.id()
            );
        }
    }
}

#[test]
fn work_width_and_final_span_share_edge_snapping() {
    for scale in [1.0, 2.0] {
        let mut w = Window::new(16_777_216.5, scale);
        let app = w.script.handler_mut().app_mut();
        app.flow_size = Some((299.5, 240.0));
        w.frame();
        for _ in 0..2 {
            w.frame();
            let app = w.script.handler().app();
            let expected = (299.5 * scale).round() / scale;
            assert_eq!(app.work_widths, [Some(expected), Some(expected)]);
            assert_eq!(app.spans[0].unwrap().full_width, expected);
        }
    }
}

#[test]
fn work_width_uses_both_fractional_edges_not_rounded_width_alone() {
    for scale in [1.0, 2.0] {
        let mut w = Window::new(16_777_216.5, scale);
        let app = w.script.handler_mut().app_mut();
        app.ancestor_clip = Some((320.0, 240.0));
        app.ancestor_pad = 0.5;
        app.flow_size = Some((299.5, 240.0));
        w.frame();
        let expected = (300.0 * scale).round() / scale - (0.5 * scale).round() / scale;
        assert_eq!(
            w.script.handler().app().work_widths,
            [Some(expected), Some(expected)]
        );
        assert_eq!(
            w.script.handler().app().spans[0].unwrap().full_width,
            expected
        );
    }
}

#[test]
fn an_ordinary_to_floating_transition_has_no_current_work_area() {
    let mut w = Window::new(16_777_216.5, 2.0);
    assert!(
        w.script
            .handler()
            .app()
            .work_widths
            .iter()
            .all(Option::is_some)
    );
    w.script.handler_mut().app_mut().floating = true;
    w.frame();
    assert_eq!(w.script.handler().app().work_widths, [None, None]);
}

#[test]
fn live_span_extent_can_replace_declared_estimate_before_one_resolution() {
    let mut w = Window::new(32_000.0, 2.0);
    let app = w.script.handler_mut().app_mut();
    app.first_from_work = Some(16_777_216.5);
    app.anchor = Some(ev_ui::FlowAnchor {
        block: MIDDLE,
        within: 0.0,
        viewport_y: 40.0,
    });
    w.frame();
    assert_eq!(
        w.script.handler().app().flow.block_top(MIDDLE),
        Some(16_777_248.5)
    );
    assert_eq!(w.rect(MIDDLE).y, 40.0);
}
