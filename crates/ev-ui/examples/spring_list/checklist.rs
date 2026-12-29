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

pub mod gallery;
mod particles;
use particles::{Burst, Seeds};

const WIDTH: f32 = 600.;
const HEIGHT: f32 = 408.;
const OVERLAY: Id = Id::new("particles");

pub fn theme(shaper: &dyn ev_ui::draw::text::Shaper) -> Theme {
    Theme {
        focus_ring: FocusRing::Keyboard,
        ..Theme::dark(shaper)
    }
}

pub fn options() -> WindowOptions {
    WindowOptions {
        title: "Release checklist".into(),
        size: (WIDTH, HEIGHT),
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
// match the dial's first peak at pi / (15 * 0.75) seconds.
const DIAL_PEAK: f32 = 0.28;

fn row(i: usize) -> Id {
    Id::new("row").with(i as u64)
}

pub fn button(i: usize) -> Id {
    Id::within(row(i), BUTTON)
}

const COUNTS: [usize; 3] = [256, 1024, 4096];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Effect {
    Magnet,
    Sparks,
    Dust,
    Orbit,
}

impl Effect {
    const ALL: [Self; 4] = [Self::Magnet, Self::Sparks, Self::Dust, Self::Orbit];

    fn id(self) -> Id {
        Id::new("effect").with(self as u64)
    }

    fn details(self) -> (&'static str, &'static str, Rgba) {
        match self {
            Self::Magnet => (
                "Magnet",
                "Carry each check to the dial",
                Rgba::hex(0x63EC_C3FF),
            ),
            Self::Sparks => (
                "Sparks",
                "Scatter from the checkbox",
                Rgba::hex(0xFFB5_69FF),
            ),
            Self::Dust => ("Dust", "Lift off the struck text", Rgba::hex(0x78CA_FFFF)),
            Self::Orbit => (
                "Orbit",
                "Spiral into the progress ring",
                Rgba::hex(0xC6A1_FFFF),
            ),
        }
    }
}

pub struct List {
    rows: Rows,
    selected: Effect,
    density: usize,
    seeds: Seeds,
    bursts: [Option<Burst>; TASKS.len()],
    gallery: bool,
    replay: Option<(Time, usize)>,
}

impl Default for List {
    fn default() -> Self {
        Self {
            rows: Rows::default(),
            selected: Effect::Sparks,
            density: COUNTS.len() - 1,
            seeds: Seeds::default(),
            bursts: [None; TASKS.len()],
            gallery: false,
            replay: None,
        }
    }
}

impl List {
    pub fn with_gallery() -> Self {
        Self {
            gallery: true,
            ..Self::default()
        }
    }

    fn trigger(&mut self, i: usize, now: Time) {
        let before = self.rows.completed();
        self.rows.toggle(i);
        self.bursts[i] = Some(Burst::new(
            now,
            self.rows.tasks[i].done,
            before.min(self.rows.completed()),
        ));
    }
}

impl App for List {
    fn build(&mut self, ui: &mut Ui) {
        let now = ui.frame_time().now;
        if self.gallery {
            self.input(ui, now);
        }
        // integrate the old targets first, including any time spent idle.
        let moving = self.rows.advance(now);
        for i in 0..TASKS.len() {
            if self.bursts[i].is_some_and(|b| b.expired(now, self.selected)) {
                self.bursts[i] = None;
            }
            let response = ui.response_full(button(i));
            if response.pressed() || response.clicked() {
                self.replay = None;
            }
            if response.clicks() % 2 == 1 {
                self.trigger(i, now);
            }
        }
        let sidebar = if self.gallery {
            self.play(ui, now);
            self.controls(ui);
            gallery::WIDTH
        } else {
            0.
        };
        self.rows.content(ui, sidebar);
        let emitting = self.bursts.iter().any(Option::is_some);
        if emitting {
            // paint above moving cards without intercepting input.
            let height = if self.gallery { 396. } else { HEIGHT };
            let overlay = Style::row().size(Fixed(WIDTH), Fixed(height));
            let anchor = Anchor::window(Align::Start, Align::Start, Point::new(sidebar, 0.));
            ui.floating_decoration(OVERLAY, anchor, &overlay, |_| {});
        }
        if moving || emitting {
            ui.request_frame();
        }
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        self.rows.paint_header(cx);
    }

    fn paint_float(&mut self, cx: &mut PaintCx, id: Id) {
        if id == gallery::PANEL {
            gallery::icons(cx);
        } else if id == OVERLAY {
            let header = Id::within(PAGE, Id::new("header"));
            let (Some(clip), Some(dial)) = (cx.visible_rect(id), cx.rect(Id::within(header, DIAL)))
            else {
                return;
            };
            let slot = cx.frame().slot(Slot::new(Point::default(), clip, 1.));
            let ring = Point::new(dial.x + dial.w * 0.5, dial.y + dial.h * 0.5);
            for (i, burst) in self.bursts.iter_mut().enumerate() {
                let Some(burst) = burst else { continue };
                let Some(title) = cx.rect(Id::within(button(i), TITLE)) else {
                    continue;
                };
                let Some(card) = cx.rect(row(i)) else {
                    continue;
                };
                let check = Point::new(card.x + 29., card.y + 28.);
                let now = cx.now();
                let mut scene = particles::Scene {
                    frame: cx.frame(),
                    slot,
                    ring,
                    now,
                    density: self.density,
                    seeds: &self.seeds,
                    effect: self.selected,
                };
                burst.draw(&mut scene, check, title);
            }
        } else {
            self.rows.paint_row(cx, id);
        }
    }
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
struct Rows {
    tasks: [Task; TASKS.len()],
    dial: Spring,
    last: Option<Time>,
    front: usize,
    since_toggle: Option<f32>,
}

impl Rows {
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
        self.since_toggle = self
            .since_toggle
            .map(|age| age + dt)
            .filter(|&age| age < DIAL_PEAK + 0.1);
        moving || self.since_toggle.is_some()
    }

    fn content(&self, ui: &mut Ui, sidebar: f32) {
        let count = self.completed();
        let page = Style::column()
            .grow()
            .padding(Edges {
                left: sidebar,
                ..Edges::default()
            })
            .fill(INK)
            .align(Align::Start, Align::Center);
        let header = Style::row()
            .size(Fixed(532.), Fixed(114.))
            .align(Align::Start, Align::Center);
        ui.container(PAGE, &page, |ui| {
            ui.container(Id::new("header"), &header, |ui| {
                ui.container(Id::new("copy"), &Style::column().gap(4.), |ui| {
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
        for i in self.order() {
            self.card(ui, i, sidebar);
        }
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

    fn lift(&self, i: usize) -> f32 {
        let task = &self.tasks[i];
        if task.lifted {
            task.position.v.abs() / (task.position.v.abs() + 8.)
        } else {
            0.
        }
    }

    fn card(&self, ui: &mut Ui, i: usize, sidebar: f32) {
        let task = &self.tasks[i];
        let (name, category, color) = TASKS[i];
        let t = task.check.x.clamp(0., 1.);
        let lift = self.lift(i);
        let at = Anchor::window(
            Align::Center,
            Align::Start,
            Point::new(sidebar * 0.5 + 12. * lift, 114. + 66. * task.position.x),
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

impl Rows {
    fn paint_header(&self, cx: &mut PaintCx) {
        let header = Id::within(PAGE, Id::new("header"));
        let Some(rect) = cx.rect(Id::within(header, DIAL)) else {
            return;
        };
        let Some(clip) = cx.visible_rect(PAGE) else {
            return;
        };
        let frame = cx.frame();
        let slot = frame.slot(Slot::new(Point::default(), clip, 1.));
        if let Some(age) = self.since_toggle {
            let arrival = if self.tasks[self.front].done {
                DIAL_PEAK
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
    }

    fn paint_row(&self, cx: &mut PaintCx, id: Id) {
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
    fn dial_flash_ends_and_undo_restarts_it() {
        let mut list = Rows::default();
        let start = Time::default();
        list.advance(start);
        for i in 0..TASKS.len() {
            list.toggle(i);
        }
        let arrival = start + std::time::Duration::from_secs_f32(DIAL_PEAK);
        assert!(list.advance(arrival));
        assert!(list.since_toggle.is_some_and(|age| age >= DIAL_PEAK));
        assert!(!list.advance(Time::from_nanos(2_000_000_000)));
        assert!(list.since_toggle.is_none());
        list.toggle(0);
        assert_eq!(list.since_toggle, Some(0.));
        assert!(!list.tasks[0].done);
    }

    #[test]
    fn settled_tab_order_follows_the_rows() {
        let mut list = Rows::default();
        list.advance(Time::default());
        assert_eq!(list.order(), [0, 1, 2, 3]);
        list.toggle(1);
        list.advance(Time::from_nanos(2_000_000_000));
        assert_eq!(list.order(), [0, 2, 3, 1]);
    }

    #[test]
    fn switching_rows_does_not_drop_the_previous_card() {
        let mut list = Rows::default();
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
        let mut list = Rows::default();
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
