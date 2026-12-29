use ev_ui::draw::{
    color::Rgba,
    frame::{Frame, Slot, SlotId},
    geom::{Point, Rect},
    instance::Instance,
    text::TextStyle,
};
use ev_ui::host::{Cursor, Time, WindowOptions};
use ev_ui::{
    Align, Anchor, App, Edges, FocusRing, Id, PaintCx, Role, Shadow, Sizing, Sizing::Fixed, Style,
    Theme, Ui,
};
use std::f32::consts::TAU;

pub fn theme(shaper: &dyn ev_ui::draw::text::Shaper) -> Theme {
    Theme {
        focus_ring: FocusRing::Keyboard,
        ..Theme::dark(shaper)
    }
}

pub fn options() -> WindowOptions {
    WindowOptions {
        title: "Release checklist".into(),
        size: (600.0, 408.0),
        resizable: false,
        ..WindowOptions::default()
    }
}

const TASKS: [(&str, &str, u32); 4] = [
    ("Profile the frame loop", "Performance", 0xB9A3_FFFF),
    ("Verify the Metal shaders", "Rendering", 0x75CF_FFFF),
    ("Test keyboard navigation", "Input", 0xFFB9_88FF),
    ("Write release notes", "Docs", 0xFF95_BFFF),
];

const LIME: Rgba = Rgba::hex(0xC0F9_78FF);
const PAPER: Rgba = Rgba::hex(0xF4F6_FAFF);
const MUTED: Rgba = Rgba::hex(0x9396_A3FF);
const INK: Rgba = Rgba::hex(0x1011_15FF);
const PAGE: Id = Id::new("page");
const DIAL: Id = Id::new("dial");
const BUTTON: Id = Id::new("button");
const TITLE: Id = Id::new("title");
const COPY: Id = Id::new("copy");
// match the dial's first peak at pi / (15 * 0.75) seconds.
const TRAVEL: f32 = 0.28;

fn row(i: usize) -> Id {
    Id::new("row").with(i as u64)
}

pub fn button(i: usize) -> Id {
    Id::within(row(i), BUTTON)
}

#[derive(Default, Clone, Copy)]
struct Spring {
    x: f32,
    v: f32,
}

impl Spring {
    // exact solution of x'' + 2a x' + (a² + b²)(x - target) = 0.
    // retargeting changes neither position nor velocity at the click.
    fn step(&mut self, target: f32, dt: f32) -> bool {
        let (a, b) = (12.0, 15.0);
        let d = self.x - target;
        let (sin, cos) = (b * dt).sin_cos();
        let decay = (-a * dt).exp();
        let wave = (self.v + a * d) / b;
        self.x = target + decay * (d * cos + wave * sin);
        self.v = decay * (self.v * cos - (b * d + a * wave) * sin);
        if (self.x - target).abs() < 0.0005 && self.v.abs() < 0.01 {
            self.x = target;
            self.v = 0.0;
            return false;
        }
        true
    }
}

#[derive(Default)]
struct Task {
    done: bool,
    lifted: bool,
    position: Spring,
    check: Spring,
}

#[derive(Default)]
pub struct List {
    tasks: [Task; TASKS.len()],
    dial: Spring,
    last: Option<Time>,
    front: usize,
    since_toggle: Option<f32>,
}

impl List {
    fn toggle(&mut self, i: usize) {
        self.tasks[i].done = !self.tasks[i].done;
        self.tasks[i].lifted = true;
        self.front = i;
        self.since_toggle = Some(0.);
    }

    fn completed(&self) -> usize {
        self.tasks.iter().filter(|task| task.done).count()
    }

    fn advance(&mut self, now: Time) -> bool {
        let previous = self.last.replace(now);
        let dt = previous.map_or(0.0, |t| now.since(t).as_secs_f32());
        let progress = [0., 0.25, 0.5, 0.75, 1.][self.completed()];
        let mut moving = self.dial.step(progress, dt * 0.75);
        // fill from both ends without reordering the tasks or their IDs.
        let mut slots = [0., 1., 2., 3.].into_iter();
        for task in &mut self.tasks {
            let target = if task.done {
                slots.next_back()
            } else {
                slots.next()
            }
            .expect("one slot per task");
            if previous.is_none() {
                task.position.x = target;
            }
            let sliding = task.position.step(target, dt * 0.68);
            task.lifted &= sliding;
            moving |= sliding;
            moving |= task.check.step(f32::from(task.done), dt * 1.5);
        }
        let duration = if self.completed() == TASKS.len() {
            TRAVEL + 0.68
        } else {
            TRAVEL + 0.1
        };
        self.since_toggle = self
            .since_toggle
            .map(|age| age + dt)
            .filter(|&age| age < duration);
        moving || self.since_toggle.is_some()
    }

    fn header(&self, ui: &mut Ui) {
        let count = self.completed();
        let page = Style::column()
            .grow()
            .fill(INK)
            .align(Align::Start, Align::Center);
        let header = Style::row()
            .size(Fixed(532.), Fixed(114.))
            .align(Align::Start, Align::Center);
        ui.container(PAGE, &page, |ui| {
            ui.container(Id::new("header"), &header, |ui| {
                ui.container(COPY, &Style::column().gap(4.), |ui| {
                    let title = TextStyle {
                        size: 26.,
                        line_height: 32.,
                        paint: PAPER.into(),
                        ..ui.theme().heading
                    };
                    ui.label(TITLE, "Release checklist", &title, false);
                    let caption = TextStyle {
                        size: 14.,
                        line_height: 20.,
                        paint: if count == TASKS.len() { LIME } else { MUTED }.into(),
                        ..ui.theme().body
                    };
                    ui.label(
                        Id::new("status"),
                        [
                            "4 tasks left",
                            "3 tasks left",
                            "2 tasks left",
                            "1 task left",
                            "Ready to ship",
                        ][count],
                        &caption,
                        false,
                    );
                });
                ui.spacer(Sizing::GROW, Fixed(0.));
                let dial = Style::row()
                    .size(Fixed(76.), Fixed(76.))
                    .align(Align::Center, Align::Center);
                ui.container(DIAL, &dial, |ui| {
                    let percent = TextStyle {
                        size: 15.,
                        paint: LIME.into(),
                        ..ui.theme().heading
                    };
                    ui.label(
                        Id::new("percent"),
                        ["0%", "25%", "50%", "75%", "100%"][count],
                        &percent,
                        false,
                    );
                });
            });
        });
    }

    fn order(&self) -> [usize; TASKS.len()] {
        // declaration order is also Tab order. raise the active card only
        // while it crosses other rows, then restore visual order.
        let mut order = [0, 1, 2, 3];
        let depth = |i: usize| {
            if i == self.front && self.tasks[i].lifted {
                f32::INFINITY
            } else {
                self.tasks[i].position.x
            }
        };
        order.sort_by(|&a, &b| depth(a).total_cmp(&depth(b)));
        order
    }

    // sample a twisted ribbon between the shaped text and the dial.
    // the spring drives the twist, the click sends a single wave along it.
    fn ribbon(&self, frame: &mut Frame, slot: SlotId, copy: Rect, dial: Rect) {
        const STEPS: u16 = 56;
        const STRANDS: u16 = 11;
        const { assert!(STEPS > 0 && STRANDS >= 2) }
        let left = copy.x + copy.w + 15.;
        let span = dial.x - left - 2.;
        if span < 20. {
            return;
        }
        let y = dial.y + dial.h * 0.5;
        let accent = Rgba::hex(TASKS[self.front].2);
        let head = self.since_toggle.map_or(-1., |age| {
            let u = age / TRAVEL;
            if self.tasks[self.front].done {
                u
            } else {
                1. - u
            }
        });
        let mut last = [Point::new(left, y); STRANDS as usize];
        for step in 1..=STEPS {
            let u = f32::from(step) / f32::from(STEPS);
            let x = left + span * u;
            let envelope = (u * TAU * 0.5).sin().max(0.);
            // smooth at both the crest and the edges of the pulse.
            let pulse = (1. - ((head - u) * 5.).powi(2)).max(0.).powi(3);
            let angle = TAU * (1.45 * u - self.dial.x - 0.12);
            let center = y + envelope * (13. + 10. * pulse) * angle.sin();
            let spread = envelope * (14. + 4. * pulse) * (angle * 0.72).cos();
            let base = mix(
                Rgba::hex(0xB171_FFFF),
                Rgba::hex(0x31CE_FFFF),
                (u * 1.9 - 0.32).clamp(0., 1.),
            );
            let color = mix(mix(base, LIME, u.powi(3)), accent, pulse);
            if pulse > 0. && step % 2 == 0 {
                glow(frame, slot, Point::new(x, center), 10., color, 0.25 * pulse);
            }
            for (prev, lane) in last.iter_mut().zip(0..STRANDS) {
                let v = 2. * f32::from(lane) / f32::from(STRANDS - 1) - 1.;
                let next = Point::new(x, center + v * spread);
                let light = (envelope * (0.68 + 0.24 * v + pulse)).min(1.);
                let glint = mix(color, PAPER, pulse.powi(2) * (1. - v.abs()));
                let paint = mix(glint.with_alpha(0), glint, light);
                frame.mid(Instance::segment(*prev, next, 0.9, paint.into()), slot);
                *prev = next;
            }
        }
    }

    fn lift(&self, i: usize) -> f32 {
        let task = &self.tasks[i];
        if task.lifted {
            task.position.v.abs() / (task.position.v.abs() + 8.)
        } else {
            0.
        }
    }

    fn card(&self, ui: &mut Ui, i: usize) {
        let task = &self.tasks[i];
        let (name, category, color) = TASKS[i];
        let t = task.check.x.clamp(0., 1.);
        let lift = self.lift(i);
        let at = Anchor::window(
            Align::Center,
            Align::Start,
            Point::new(12. * lift, 114. + 66. * task.position.x),
        );
        let layer = Style::row().size(Fixed(532.), Fixed(56.));
        ui.floating(row(i), at, &layer, |ui| {
            let style = Style::row()
                .grow()
                .align(Align::Start, Align::Center)
                .padding(Edges::xy(18., 0.))
                .radius(13.)
                .cursor(Cursor::PointingHand)
                .fill(mix(Rgba::hex(0x2224_2BFF), Rgba::hex(0x191B_20FF), t))
                .border(1., mix(Rgba::hex(0x3335_3CFF), LIME, lift * 0.65))
                .shadow(Shadow {
                    paint: mix(INK.with_alpha(0), Rgba::hex(0x0000_0099), lift).into(),
                    blur: 14.,
                    y: 6.,
                });
            ui.clickable(BUTTON, Role::Button, name, &style, |ui, _| {
                ui.spacer(Fixed(37.), Fixed(0.));
                let text = TextStyle {
                    size: 17.,
                    line_height: 20.,
                    paint: mix(PAPER, MUTED, t).into(),
                    ..ui.theme().body
                };
                ui.label(TITLE, name, &text, false);
                ui.spacer(Sizing::GROW, Fixed(0.));
                let tint = mix(Rgba::hex(color), MUTED, t);
                let badge = Style::row()
                    .height(Fixed(24.))
                    .padding(Edges::xy(9., 0.))
                    .radius(7.)
                    .fill(tint.with_alpha(25))
                    .align(Align::Center, Align::Center);
                ui.container(Id::new("tag"), &badge, |ui| {
                    let label = TextStyle {
                        size: 12.,
                        line_height: 16.,
                        paint: tint.into(),
                        ..ui.theme().heading
                    };
                    ui.label(Id::new("category"), category, &label, false);
                });
            });
        });
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let channel = |x: u8, y: u8| (f32::from(x) * (1. - t) + f32::from(y) * t).round() as u8;
    Rgba::new(
        channel(a.r, b.r),
        channel(a.g, b.g),
        channel(a.b, b.b),
        channel(a.a, b.a),
    )
}

fn glow(frame: &mut Frame, slot: SlotId, p: Point, r: f32, color: Rgba, strength: f32) {
    let rect = Rect::new(p.x - r, p.y - r, 2. * r, 2. * r);
    let tint = mix(color.with_alpha(0), color, strength);
    frame.mid(Instance::shadow(rect, tint.into(), r, r), slot);
}

impl App for List {
    fn build(&mut self, ui: &mut Ui) {
        // integrate the old targets first, including any time spent idle.
        let mut moving = self.advance(ui.frame_time().now);
        for i in 0..TASKS.len() {
            if ui.response_full(button(i)).clicks() % 2 == 1 {
                self.toggle(i);
                moving = true;
            }
        }
        self.header(ui);
        for i in self.order() {
            self.card(ui, i);
        }
        if moving {
            ui.request_frame();
        }
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        let header = Id::within(PAGE, Id::new("header"));
        let Some(rect) = cx.rect(Id::within(header, DIAL)) else {
            return;
        };
        let copy = cx.rect(Id::within(header, COPY));
        let Some(clip) = cx.visible_rect(PAGE) else {
            return;
        };
        let frame = cx.frame();
        let slot = frame.slot(Slot::new(Point::default(), clip, 1.));
        if let Some(copy) = copy {
            self.ribbon(frame, slot, copy, rect);
        }
        if let Some(age) = self.since_toggle {
            let arrival = if self.tasks[self.front].done {
                TRAVEL
            } else {
                0.
            };
            let flash = (1. - (age - arrival).abs() * 10.).max(0.);
            glow(
                frame,
                slot,
                Point::new(rect.x + 38., rect.y + 38.),
                32.,
                LIME,
                0.16 * flash,
            );
        }
        for tick in 0..48_u16 {
            let phase = (f32::from(tick) + 0.5) / 48.;
            let (x, y) = (TAU * phase).sin_cos();
            let point = |r: f32| Point::new(rect.x + 38. + x * r, rect.y + 38. - y * r);
            let delta = self.dial.x - phase;
            let pulse = (1. - delta.abs() * 10.).max(0.) * self.dial.v.abs().min(1.);
            let color = mix(
                Rgba::hex(0x393C_45FF),
                LIME,
                (delta * 48. + 0.5).clamp(0., 1.),
            );
            frame.mid(
                Instance::segment(point(25.), point(32. + 4. * pulse), 2.2, color.into()),
                slot,
            );
        }
        // a fan of short strokes leaves the dial on ballistic trajectories.
        if let Some(age) = self
            .since_toggle
            .filter(|&age| age >= TRAVEL && self.completed() == TASKS.len())
        {
            for i in 0..40_u16 {
                let seed = f32::from(i);
                let t = (age - TRAVEL - 0.003 * seed).max(0.);
                if t == 0. {
                    continue;
                }
                let (dx, dy) = (seed * 2.4).sin_cos();
                let velocity = 95. + f32::from(i * 71 % 240);
                let x = rect.x + 38. + dx * (36. + velocity * t) - 190. * t;
                let y = rect.y + 38. + dy * (36. + 90. * t) - 130. * t + 440. * t * t;
                let (sx, sy) = (seed + t * 12.).sin_cos();
                let color = Rgba::hex(TASKS[usize::from(i) % TASKS.len()].2);
                let fade = (t * 2.).min(1.);
                frame.mid(
                    Instance::segment(
                        Point::new(x, y),
                        Point::new(x + sx * 5., y + sy * 5.),
                        2.8,
                        mix(color, color.with_alpha(0), fade).into(),
                    ),
                    slot,
                );
            }
        }
    }

    fn paint_float(&mut self, cx: &mut PaintCx, id: Id) {
        let Some(i) = (0..TASKS.len()).find(|&i| row(i) == id) else {
            return;
        };
        let Some(rect) = cx.rect(id) else { return };
        let Some(text) = cx.rect(Id::within(button(i), TITLE)) else {
            return;
        };
        let check = self.tasks[i].check.x;
        let t = check.clamp(0., 1.);
        let frame = cx.frame();
        let slot = frame.slot(Slot::new(Point::default(), rect, 1.));
        let (x, y) = (rect.x + 29., rect.y + 28.);
        let energy = (self.tasks[i].check.v.abs() * 0.12).min(1.);
        if energy > 0. {
            glow(frame, slot, Point::new(x, y), 13., LIME, 0.32 * energy);
        }
        let radius = 10. + 7. * (check - t);
        let circle = Rect::new(x - radius, y - radius, radius * 2., radius * 2.);
        frame.mid(
            Instance::quad(circle, LIME.with_alpha(0).into())
                .radius(radius)
                .border(1.6 + t * 9., mix(MUTED, LIME, t).into()),
            slot,
        );
        let mut line = |a: Point, b: Point, length: f32, width, color: Rgba| {
            if length > 0. {
                let end = Point::new(
                    a.x + (b.x - a.x) * length.min(1.),
                    a.y + (b.y - a.y) * length.min(1.),
                );
                frame.over(Instance::segment(a, end, width, color.into()), slot);
            }
        };
        let joint = Point::new(x - 1., y + 3.);
        line(
            Point::new(x - 5., y - 0.5),
            joint,
            (t - 0.25) * 4.,
            2.1,
            INK,
        );
        line(joint, Point::new(x + 5., y - 4.), (t - 0.5) * 2., 2.1, INK);
        line(
            Point::new(text.x, y),
            Point::new(text.x + text.w, y),
            t,
            1.6,
            MUTED,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_effect_ends_and_undo_restarts_the_pulse() {
        let mut list = List::default();
        let start = Time::default();
        list.advance(start);
        for i in 0..TASKS.len() {
            list.toggle(i);
        }
        let arrival = start + std::time::Duration::from_secs_f32(TRAVEL);
        assert!(list.advance(arrival));
        assert!(list.since_toggle.is_some_and(|age| age >= TRAVEL));
        assert!(!list.advance(Time::from_nanos(2_000_000_000)));
        assert!(list.since_toggle.is_none());
        list.toggle(0);
        assert_eq!(list.since_toggle, Some(0.));
        assert!(!list.tasks[0].done);
    }

    #[test]
    fn settled_tab_order_follows_the_rows() {
        let mut list = List::default();
        list.advance(Time::default());
        assert_eq!(list.order(), [0, 1, 2, 3]);
        list.toggle(1);
        list.advance(Time::from_nanos(2_000_000_000));
        assert_eq!(list.order(), [0, 2, 3, 1]);
    }

    #[test]
    fn switching_rows_does_not_drop_the_previous_card() {
        let mut list = List::default();
        list.advance(Time::default());
        list.toggle(0);
        list.advance(Time::from_nanos(80_000_000));
        let lift = list.lift(0);
        assert!(lift > 0.);
        list.toggle(1);
        assert!((list.lift(0) - lift).abs() < f32::EPSILON);
    }

    #[test]
    fn equal_elapsed_time_at_60_and_120_hz() {
        let mut slow = Spring::default();
        let mut fast = Spring::default();
        for _ in 0..30 {
            slow.step(1., 1. / 60.);
            fast.step(1., 1. / 120.);
            fast.step(1., 1. / 120.);
            assert!((slow.x - fast.x).abs() < 0.00001);
            assert!((slow.v - fast.v).abs() < 0.0001);
        }
    }

    #[test]
    fn reversing_in_flight_preserves_velocity_then_stops() {
        let mut list = List::default();
        assert!(!list.advance(Time::default()));
        list.toggle(0);
        let now = Time::from_nanos(80_000_000);
        assert!(list.advance(now));
        let before = list.tasks[0].position;
        assert!(before.v > 0. && before.x > 0.);
        list.toggle(0);
        assert!(list.advance(now));
        let after = list.tasks[0].position;
        assert!((after.x - before.x).abs() < 0.00001);
        assert!((after.v - before.v).abs() < 0.0001);
        assert!(!list.advance(Time::from_nanos(2_000_000_000)));
        for (task, slot) in list.tasks.iter().zip([0., 1., 2., 3.]) {
            assert!((task.position.x - slot).abs() < f32::EPSILON);
        }
    }
}
