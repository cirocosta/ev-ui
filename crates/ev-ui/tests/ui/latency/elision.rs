//! input continues to reach the application when an unchanged scene can stay visible.

use super::*;
use ev_draw::atlas::{GlyphKey, GlyphSlot};
use ev_draw::frame::Slot;
use ev_draw::geom::{Point, Rect};
use ev_draw::instance::Instance;
use ev_draw::text::FontId;

fn surface(ui: &mut Ui) {
    ui.reserve(
        Id::new("surface"),
        Role::List,
        Sizing::GROW,
        Sizing::Fixed(100.0),
    );
    let style = Style::row().size(Sizing::Fixed(100.0), Sizing::Fixed(40.0));
    ui.clickable(Id::new("button"), Role::Button, "button", &style, |_, _| {});
}

#[test]
fn a_presenter_without_opt_in_still_receives_each_frame() {
    let mut rig = common::Rig::new(240.0, 160.0, 1.0, surface);
    rig.send(pointer_move(10.0, 20.0));
    assert!(rig.frame());
    assert_eq!(rig.driver().elided_frames(), 0);
    assert_eq!(
        rig.driver().last_presentation(),
        Some(Presentation::Submitted)
    );
}

#[test]
fn motion_builds_every_frame_but_only_changed_hover_submits() {
    let mut script = script_with(true, Atlas::default());
    let window = script.windows()[0];
    script.handler_mut().app_mut().build = Box::new(surface);
    assert!(script.frame(window));
    let builds = script.handler().app().builds;
    let serial = script.handler().presenter().serial();
    for x in 1..=64_u16 {
        let moved = pointer_move(f32::from(x), 40.0);
        script.send(window, at(moved, 1_100_000_000 + u64::from(x)));
        assert!(script.frame(window));
    }
    assert_eq!(script.handler().app().builds, builds + 64);
    assert_eq!(script.handler().presenter().serial(), serial);
    assert_eq!(script.handler().elided_frames(), 64);
    assert_eq!(script.handler().last_presentation(), None);
    assert_eq!(script.handler().latency().samples, 0);
    assert!(!script.frame(window));

    script.send(window, at(pointer_move(10.0, 110.0), 1_500_000_000));
    assert!(script.frame(window));
    assert_eq!(script.handler().presenter().serial(), serial + 1);
    assert_eq!(
        script.handler().last_presentation(),
        Some(Presentation::Submitted)
    );
    assert_eq!(script.handler().latency().samples, 1);
    assert_eq!(script.handler().latency().max, Duration::from_millis(500));
}

#[test]
fn an_elided_frame_routes_clicks_to_the_new_button_id() {
    use common::events::{pointer_down, pointer_up};
    use std::rc::Rc;

    let mut script = script_with(true, Atlas::default());
    let window = script.windows()[0];
    let clicked = Rc::new(Cell::new(None));
    let seen = clicked.clone();
    let first = Id::new("first");
    let second = Id::new("second");
    let mut id = first;
    script.handler_mut().app_mut().build = Box::new(move |ui| {
        let style = Style::row().size(Sizing::Fixed(100.0), Sizing::Fixed(40.0));
        if ui
            .clickable(id, Role::Button, "go", &style, |_, _| {})
            .clicked()
        {
            seen.set(Some(id));
        }
        if id == first {
            id = second;
            ui.request_frame();
        }
    });
    // keep the draw identical even when the hit target changes.
    script.handler_mut().app_mut().paint = Some(Box::new(move |cx| {
        let rect = cx.rect(first).or_else(|| cx.rect(second)).unwrap();
        let frame = cx.frame();
        let slot = frame.slot(Slot::new(Point::default(), rect, 1.0));
        frame.over(Instance::quad(rect, Paint::indexed(1)), slot);
    }));
    assert!(script.frame(window));
    let rect = script.handler().geometry().rect(first).unwrap();
    assert!(script.frame(window));
    assert_eq!(script.handler().geometry().rect(second), Some(rect));
    assert_eq!(script.handler().elided_frames(), 1);
    assert_eq!(script.handler().presenter().serial(), 1);

    script.send(window, pointer_down(rect.x + 1.0, rect.y + 1.0));
    script.send(window, pointer_up(rect.x + 1.0, rect.y + 1.0));
    assert!(script.frame(window));
    assert_eq!(clicked.get(), Some(second));
}

#[test]
fn a_late_glyph_needs_a_draw_even_with_identical_transients() {
    let atlas = Atlas::with_page_limit(4, 1);
    let mut script = script_with(true, atlas.clone());
    let window = script.windows()[0];
    script.handler_mut().app_mut().paint = Some(Box::new(|cx| {
        let frame = cx.frame();
        let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
        let glyph = Instance::glyph(
            Rect::new(1.0, 1.0, 4.0, 4.0),
            GlyphSlot(0),
            Paint::indexed(1),
        );
        frame.over(glyph, slot);
    }));
    assert!(script.frame(window));
    let rasterize = |glyph| {
        let key = GlyphKey {
            font: FontId(0),
            glyph,
            size_q: 16,
            subpixel: 0,
        };
        atlas.glyph(key, &mut |bitmap| {
            bitmap.width = 4;
            bitmap.height = 4;
            bitmap.data.resize(16, 255);
        })
    };
    assert_eq!(rasterize(1), GlyphSlot(0));
    script.command(Command::Menu(1));
    assert!(script.frame(window));
    assert_eq!(script.handler().presenter().serial(), 2);
    assert!(script.handler().stats().render.atlas_bytes > 0);

    script.command(Command::Menu(1));
    assert!(script.frame(window));
    assert_eq!(script.handler().elided_frames(), 1);
    // resetting the epoch also changes how the old slot is rendered.
    assert_eq!(rasterize(2), GlyphSlot(1));
    assert!(atlas.epoch() > 0);
    script.command(Command::Menu(1));
    assert!(script.frame(window));
    assert_eq!(script.handler().presenter().serial(), 3);
}

#[test]
fn an_elided_animation_tick_still_updates_semantics_cursor_and_demand() {
    let mut script = script_with(true, Atlas::default());
    let window = script.windows()[0];
    let mut tick = 0;
    script.handler_mut().app_mut().build = Box::new(move |ui| {
        surface(ui);
        tick += 1;
        if tick <= 2 {
            ui.request_frame();
        }
        if tick == 2 {
            ui.set_semantics(Some(semantic_button("same pixels", "updated")));
            ui.set_cursor(ev_host::Cursor::Crosshair);
        }
        if tick == 3 {
            let mut palette = ui.theme().palette.clone();
            palette.colors[17] = Rgba::hex(0x1234_56ff);
            ui.set_palette(palette);
        }
    });
    assert!(script.frame(window));
    assert!(script.frame(window));
    assert_eq!(script.handler().presenter().serial(), 1);
    let host = script.window(window).unwrap();
    assert_eq!(host.announcements(), ["updated"]);
    assert_eq!(host.cursor(), ev_host::Cursor::Crosshair);
    assert!(script.frame(window));
    assert_eq!(script.handler().presenter().serial(), 2);
    assert_eq!(script.window(window).unwrap().semantics_updates(), 1);
    assert!(!script.frame(window));
}

#[test]
fn resize_capture_and_reveal_require_a_new_submission() {
    let mut script = script_with(true, Atlas::default());
    let window = script.windows()[0];
    assert!(script.frame(window));
    let resize = FrameTime::new(Time::default(), Time::default(), 0).with_kind(FrameKind::Resize);
    script.send(window, Event::Frame(resize));
    assert_eq!(script.handler().presenter().serial(), 2);
    script.send(window, Event::Visibility(false));
    script.send(window, Event::Frame(resize));
    assert_eq!(script.handler().presenter().serial(), 3);
    script.send(window, Event::Visibility(true));
    assert!(script.frame(window));
    assert_eq!(script.handler().presenter().serial(), 4);
    script.handler_mut().app_mut().paint = Some(Box::new(|cx| cx.capture(7)));
    script.command(Command::Menu(1));
    assert!(script.frame(window));
    assert_eq!(script.handler().presenter().serial(), 5);
}

#[test]
fn misses_never_become_the_reference_for_reuse() {
    for miss in [
        Presentation::Unavailable,
        Presentation::Failed,
        Presentation::Covered,
    ] {
        let mut script = script_with(true, Atlas::default());
        let window = script.windows()[0];
        script.handler_mut().presenter_mut().next = miss;
        assert!(script.frame(window));
        assert_eq!(script.handler().presenter().serial(), 0);
        assert_eq!(script.handler().last_presentation(), Some(miss));
        if miss != Presentation::Unavailable {
            assert!(!script.frame(window));
            script.send(window, Event::Visibility(true));
        }
        assert!(script.frame(window));
        assert_eq!(script.handler().presenter().serial(), 1);
        assert_eq!(script.handler().elided_frames(), 0);
        assert!(!script.frame(window));
    }
}
