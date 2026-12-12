//! Host-facing regressions for partially clipped and copied input owners.

use ev_draw::geom::Rect;
use ev_host::Key;
use ev_ui::Id;

use crate::common::events;
use crate::logical_flow_support::*;

fn root(ancestor: bool) -> Id {
    if ancestor {
        Id::within(ANCESTOR, PAGE)
    } else {
        PAGE
    }
}

fn field(ancestor: bool, id: Id) -> Id {
    Id::within(Id::within(root(ancestor), MIDDLE), id)
}

fn composing(scale: f32, ancestor: Option<(f32, f32)>, text: &str) -> Window {
    let mut w = Window::new(16_777_216.5, scale);
    let app = w.script.handler_mut().app_mut();
    app.input.set_secret(true);
    app.ancestor_clip = ancestor;
    app.flow_size = ancestor.map(|_| (320.0, 240.0));
    w.frame();
    w.focus();
    w.send(events::compose(text, (text.len(), text.len()), None));
    w.script.handler_mut().app_mut().cache = true;
    w.frame();
    w
}

fn contains(clip: Rect, rect: ev_host::Rect) -> bool {
    rect.x >= clip.x
        && rect.y >= clip.y
        && rect.x + rect.width <= clip.x + clip.w
        && rect.y + rect.height <= clip.y + clip.h
}

fn assert_owner(w: &Window, ancestor: bool, text: &str, ends: u32, clip: Rect) {
    let app = w.script.handler().app();
    assert_eq!(app.focused, Some(field(ancestor, FIELD)));
    assert_eq!(app.input.text(), text);
    assert_eq!(app.input.composition(), Some((0, text.len())));
    assert_eq!(app.input.selection(), (text.len(), text.len()));
    assert!(w.script.handler().stats().nodes_cached > 0);
    assert!(w.script.host().secure_input().active());
    let window = w.script.window(w.id).unwrap();
    assert_eq!(window.composition_ends(), ends);
    let input = window
        .text_input()
        .expect("actual focused owner still publishes");
    assert!(
        contains(clip, input.rect),
        "host {:?} escapes final visible page {clip:?}",
        input.rect
    );
}

fn partial_strip(target_y: f64) {
    for scale in [1.0, 2.0] {
        let mut w = composing(scale, None, "marked");
        let ends = w.script.window(w.id).unwrap().composition_ends();
        let app = w.script.handler_mut().app_mut();
        app.flow.set_offset(app.flow.offset() + 40.0 - target_y);
        w.frame();
        assert_owner(&w, false, "marked", ends, Rect::new(0.0, 0.0, 320.0, 240.0));
    }
}

#[test]
fn composing_cached_caret_in_partial_top_strip_stays_inside_page() {
    partial_strip(-10.0);
}

#[test]
fn composing_cached_caret_in_partial_bottom_strip_stays_inside_page() {
    partial_strip(230.0);
}

#[test]
fn composing_cached_caret_projects_to_actual_vertical_ancestor_clip() {
    for scale in [1.0, 2.0] {
        let mut w = composing(scale, Some((320.0, 120.0)), "marked");
        let ends = w.script.window(w.id).unwrap().composition_ends();
        let app = w.script.handler_mut().app_mut();
        app.flow.set_offset(app.flow.offset() - 160.0);
        w.frame();
        assert_owner(&w, true, "marked", ends, Rect::new(0.0, 0.0, 320.0, 120.0));
    }
}

#[test]
fn composing_cached_caret_projects_both_axes_to_actual_ancestor_clip() {
    for scale in [1.0, 2.0] {
        let text = "a".repeat(30);
        let mut w = composing(scale, Some((80.0, 120.0)), &text);
        let ends = w.script.window(w.id).unwrap().composition_ends();
        w.frame();
        assert_owner(&w, true, &text, ends, Rect::new(0.0, 0.0, 80.0, 120.0));
    }
}

#[test]
fn copied_wants_tabs_owner_keeps_tab_input_and_releases_it_on_handover_and_removal() {
    let mut w = Window::new(16_777_216.5, 2.0);
    w.script.handler_mut().app_mut().wants_tabs = true;
    w.frame();
    w.focus();
    w.script.handler_mut().app_mut().cache = true;
    w.frame();
    w.frame();
    assert!(w.script.handler().stats().nodes_cached > 0);
    w.send(events::key_down(Key::Tab));
    assert_eq!(w.script.handler().app().input.text(), "\t");
    assert_eq!(w.script.handler().app().focused, Some(field(false, FIELD)));

    let other = w
        .script
        .handler()
        .geometry()
        .rect(field(false, OTHER))
        .unwrap();
    w.send(events::pointer_down(other.x + 8.0, other.y + 4.0));
    w.send(events::pointer_up(other.x + 8.0, other.y + 4.0));
    w.frame();
    w.send(events::key_down(Key::Tab));
    assert_eq!(w.script.handler().app().focused, Some(field(false, FIELD)));
    assert_eq!(w.script.handler().app().other.text(), "");

    let app = w.script.handler_mut().app_mut();
    app.field_visible = false;
    app.cache_key += 1;
    w.frame();
    w.send(events::key_down(Key::Tab));
    assert_eq!(w.script.handler().app().focused, Some(field(false, OTHER)));
    assert_eq!(w.script.handler().app().other.text(), "");
}
