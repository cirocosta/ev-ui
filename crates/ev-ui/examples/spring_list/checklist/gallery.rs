//! Run with `--gallery` to compare particle responses on the same list.
use super::{COUNTS, Effect, INK, List, MUTED, PAPER, Rows, TASKS, glow};
use ev_ui::draw::{color::Rgba, frame::Slot, geom::Point, instance::Instance, text::TextStyle};
use ev_ui::host::{Cursor, Time, WindowOptions};
use ev_ui::{Align, Anchor, Edges, Id, PaintCx, Role, Sizing, Sizing::Fixed, Style, Ui};
use std::{f32::consts::TAU, time::Duration};

pub(super) const WIDTH: f32 = 272.;
const HEIGHT: f32 = 464.;
pub(super) const PANEL: Id = Id::new("presets");
const BAR: Id = Id::new("density");
const REPLAY: Id = Id::new("replay");
const RESET: Id = Id::new("reset");

pub fn options() -> WindowOptions {
    WindowOptions {
        title: "Particle gallery".into(),
        size: (super::WIDTH + WIDTH, HEIGHT),
        ..super::options()
    }
}

fn at(x: f32, y: f32) -> Anchor {
    Anchor::window(Align::Start, Align::Start, Point::new(x, y))
}

fn label(ui: &mut Ui, text: &str, size: f32, color: Rgba, bold: bool) {
    let style = TextStyle {
        size,
        line_height: size + 4.,
        paint: color.into(),
        ..if bold {
            ui.theme().heading
        } else {
            ui.theme().body
        }
    };
    ui.label(
        Id::new(if bold { "name" } else { "hint" }),
        text,
        &style,
        false,
    );
}

impl List {
    pub(super) fn controls(&self, ui: &mut Ui) {
        let panel = Style::column()
            .size(Fixed(WIDTH), Fixed(HEIGHT))
            .padding(Edges::xy(18., 24.))
            .fill(Rgba::hex(0x1718_1EFF));
        let button_style = Style::row()
            .align(Align::Center, Align::Center)
            .cursor(Cursor::PointingHand)
            .radius(9.);
        ui.floating(PANEL, at(0., 0.), &panel, |ui| {
            label(ui, "Particle gallery", 21., PAPER, true);
            ui.spacer(Fixed(0.), Fixed(4.));
            label(ui, "Pick an effect or click a task.", 13., MUTED, false);
            ui.spacer(Fixed(0.), Fixed(22.));
            for effect in Effect::ALL {
                let (name, hint, tint) = effect.details();
                let selected = effect == self.selected;
                let style = button_style
                    .size(Sizing::GROW, Fixed(66.))
                    .align(Align::Start, Align::Center)
                    .fill(if selected {
                        tint.with_alpha(24)
                    } else {
                        Rgba::hex(0x2122_2AFF)
                    })
                    .border(
                        1.,
                        if selected {
                            tint.with_alpha(154)
                        } else {
                            Rgba::hex(0x3031_3AFF)
                        },
                    );
                ui.clickable(effect.id(), Role::Button, name, &style, |ui, _| {
                    ui.spacer(Fixed(54.), Fixed(0.));
                    ui.container(Id::new("labels"), &Style::column().gap(3.), |ui| {
                        label(ui, name, 15., if selected { tint } else { PAPER }, true);
                        label(ui, hint, 12., if selected { PAPER } else { MUTED }, false);
                    });
                });
                ui.spacer(Fixed(0.), Fixed(8.));
            }
            ui.spacer(Fixed(0.), Sizing::GROW);
            let actions = Style::row().size(Sizing::GROW, Fixed(36.)).gap(8.);
            ui.container(Id::new("actions"), &actions, |ui| {
                for (id, name, background, color) in [
                    (REPLAY, "Replay", PAPER, INK),
                    (RESET, "Reset", Rgba::hex(0x2A2C_35FF), PAPER),
                ] {
                    ui.clickable(
                        id,
                        Role::Button,
                        name,
                        &button_style.grow().fill(background),
                        |ui, _| {
                            label(ui, name, 13., color, true);
                        },
                    );
                }
            });
        });
        let bar = Style::row()
            .size(Fixed(532.), Fixed(36.))
            .align(Align::Start, Align::Center);
        ui.floating(BAR, at(WIDTH + 34., 404.), &bar, |ui| {
            label(ui, "Particles per action", 13., MUTED, false);
            ui.spacer(Sizing::GROW, Fixed(0.));
            for (index, name) in ["256", "1,024", "4,096"].into_iter().enumerate() {
                ui.spacer(Fixed(6.), Fixed(0.));
                let active = index == self.density;
                let style = button_style.size(Fixed(76.), Fixed(34.)).fill(if active {
                    PAPER
                } else {
                    Rgba::hex(0x2224_2BFF)
                });
                ui.clickable(
                    Id::new("count").with(index as u64),
                    Role::Button,
                    name,
                    &style,
                    |ui, _| {
                        label(ui, name, 13., if active { INK } else { PAPER }, true);
                    },
                );
            }
        });
    }

    fn begin(&mut self, now: Time, play: bool) {
        self.rows = Rows::default();
        self.bursts.fill(None);
        self.replay = play.then_some((now + Duration::from_millis(180), 0));
    }

    pub(super) fn input(&mut self, ui: &mut Ui, now: Time) {
        let pressed = |id| ui.response_full(id).clicked();
        let actions = Id::within(PANEL, Id::new("actions"));
        let reset = pressed(Id::within(actions, RESET));
        let mut restart = self.rows.last.is_none() || pressed(Id::within(actions, REPLAY));
        for effect in Effect::ALL {
            if pressed(Id::within(PANEL, effect.id())) {
                self.selected = effect;
                restart = true;
            }
        }
        for i in 0..COUNTS.len() {
            if pressed(Id::within(BAR, Id::new("count").with(i as u64))) {
                self.density = i;
                restart = true;
            }
        }
        if restart || reset {
            self.begin(now, !reset);
        }
    }

    pub(super) fn play(&mut self, ui: &mut Ui, now: Time) {
        // use the same timing in every preset. a stalled frame must not
        // deliver a backlog of clicks all at once.
        let Some((due, step)) = self.replay else {
            return;
        };
        if now < due {
            ui.request_frame_at(due);
            return;
        }
        self.trigger(step % TASKS.len(), now);
        let delay = if step == TASKS.len() - 1 { 990 } else { 610 };
        self.replay =
            (step + 1 < 2 * TASKS.len()).then_some((now + Duration::from_millis(delay), step + 1));
        ui.request_frame();
    }
}

pub(super) fn icons(cx: &mut PaintCx) {
    for effect in Effect::ALL {
        let Some(rect) = cx.rect(Id::within(PANEL, effect.id())) else {
            continue;
        };
        let center = Point::new(rect.x + 27., rect.y + rect.h / 2.);
        let color = effect.details().2;
        let frame = cx.frame();
        let slot = frame.slot(Slot::new(Point::default(), rect, 1.));
        glow(frame, slot, center, 13., color, 0.1);
        for i in 0..24_u16 {
            let u = f32::from(i) / 24.;
            let (x, y) = (u * TAU).sin_cos();
            let scatter = f32::from(i * 7 % 13) / 13.;
            let point = |tail: f32| {
                let (dx, dy) = match effect {
                    Effect::Magnet => (
                        26. * u - 13. - tail,
                        5. * y + scatter * 6. - 3. - 7. * u + 3.5,
                    ),
                    Effect::Sparks => (
                        (4. + scatter * 10. - tail) * x,
                        (4. + scatter * 10. - tail) * y,
                    ),
                    Effect::Dust => (26. * u - 13., 9. - scatter * 17. * u - 5. * scatter - tail),
                    Effect::Orbit => ((10. + 3. * x) * x - tail * y, (10. + 3. * x) * y + tail * x),
                };
                Point::new(center.x + dx, center.y + dy)
            };
            frame.over(
                Instance::segment(point(0.), point(1.6), 1.7, color.into()),
                slot,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{OVERLAY, button};
    use super::*;
    use ev_ui::draw::{
        arena::{Arena, HeapBlocks},
        atlas::Atlas,
        render::NullRenderer,
        text::FixedShaper,
    };
    use ev_ui::host::{Button, Event, Modifiers, Pointer, PointerKind, Script};
    use ev_ui::{Driver, NullPresenter};
    use std::sync::Arc;

    type Demo = Script<Driver<List, NullPresenter>>;

    fn demo(list: List, options: WindowOptions) -> Demo {
        let blocks = Arc::new(HeapBlocks::new());
        let arena = Arena::new(blocks.clone(), 1 << 16);
        let atlas = Atlas::default();
        let presenter = NullPresenter(NullRenderer::new(arena.clone(), blocks, atlas.clone()));
        Script::new(Driver::new(
            list,
            presenter,
            Arc::new(FixedShaper),
            atlas,
            arena,
            options,
            super::super::theme(&FixedShaper),
        ))
    }

    fn step(s: &mut Demo, millis: u64) {
        let window = s.windows()[0];
        s.advance(Duration::from_millis(millis));
        s.frame_now(window);
    }

    fn click(s: &mut Demo, id: Id) {
        let window = s.windows()[0];
        let rect = s.handler().geometry().rect(id).unwrap();
        for kind in [PointerKind::Down, PointerKind::Up] {
            s.send(
                window,
                Event::Pointer(Pointer {
                    kind,
                    position: (rect.x + 25., rect.y + 15.),
                    button: Some(Button::Left),
                    clicks: 1,
                    modifiers: Modifiers::NONE,
                    time: Time::default(),
                }),
            );
        }
        step(s, 0);
    }

    #[test]
    fn default_list_only_emits_sparks_on_input() {
        let mut script = demo(List::default(), super::super::options());
        let window = script.windows()[0];
        step(&mut script, 0);
        step(&mut script, 2000);
        let list = script.handler().app();
        assert!(list.selected == Effect::Sparks);
        assert_eq!(COUNTS[list.density], 4096);
        assert_eq!(list.rows.completed(), 0);
        assert!(script.handler().geometry().rect(PANEL).is_none());
        assert!(script.handler().geometry().rect(OVERLAY).is_none());
        assert!(!script.window(window).unwrap().frame_requested());

        click(&mut script, button(0));
        step(&mut script, 100);
        assert!(script.handler().geometry().rect(OVERLAY).is_some());
        assert_eq!(script.handler().app().rows.completed(), 1);
        click(&mut script, button(0));
        assert_eq!(script.handler().app().rows.completed(), 0);
        step(&mut script, 2000);
        assert!(script.handler().geometry().rect(OVERLAY).is_none());
        assert!(!script.window(window).unwrap().frame_requested());
    }

    #[test]
    fn presets_replay_and_particles_do_not_block_the_moving_task() {
        let mut script = demo(List::with_gallery(), options());
        let window = script.windows()[0];
        step(&mut script, 0);
        for effect in Effect::ALL {
            click(&mut script, Id::within(PANEL, effect.id()));
            assert!(script.handler().app().selected == effect);
            step(&mut script, 200);
            step(&mut script, 100);
            assert_eq!(script.handler().app().rows.completed(), 1);
            assert!(script.handler().geometry().rect(OVERLAY).is_some());
            click(&mut script, button(0));
            assert!(script.handler().app().replay.is_none());
            assert_eq!(script.handler().app().rows.completed(), 0);
            step(&mut script, 2000);
            assert!(script.handler().geometry().rect(OVERLAY).is_none());
        }
        for i in 0..COUNTS.len() {
            click(
                &mut script,
                Id::within(BAR, Id::new("count").with(i as u64)),
            );
            assert_eq!(script.handler().app().density, i);
        }
        let actions = Id::within(PANEL, Id::new("actions"));
        click(&mut script, Id::within(actions, RESET));
        assert!(script.handler().app().replay.is_none());
        click(&mut script, Id::within(actions, REPLAY));
        for _ in 0..360 {
            step(&mut script, 17);
        }
        let gallery = script.handler().app();
        assert_eq!(gallery.rows.completed(), 0);
        assert!(gallery.replay.is_none());
        assert!(gallery.bursts.iter().all(Option::is_none));
        assert!(!script.window(window).unwrap().frame_requested());
    }
}
