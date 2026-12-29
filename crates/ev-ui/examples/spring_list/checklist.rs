//! `List::build` advances the springs, reads input by stable task ID and
//! declares rows at their new positions. After layout, the paint callbacks
//! use the resolved rectangles for the dial, checkmarks and sparks.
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

mod dial;
mod particles;
#[cfg(test)]
mod tests;

use particles::{Burst, Seeds};

const WIDTH: f32 = 600.;
const HEIGHT: f32 = 408.;
const HEADER_HEIGHT: f32 = 114.;
const ROW_WIDTH: f32 = 532.;
const ROW_HEIGHT: f32 = 56.;
const ROW_PITCH: f32 = ROW_HEIGHT + 10.;

const TASKS: [(&str, &str, u32); 4] = [
    ("Profile the frame loop", "Performance", 0xB9A3_FFFF),
    ("Verify the Metal shaders", "Rendering", 0x75CF_FFFF),
    ("Test keyboard navigation", "Input", 0xFFB9_88FF),
    ("Write release notes", "Docs", 0xFF95_BFFF),
];

const MINT: Rgba = Rgba::hex(0x8DFB_D9FF);
const LIME: Rgba = Rgba::hex(0xC0F9_78FF);
const PAPER: Rgba = Rgba::hex(0xF4F6_FAFF);
const MUTED: Rgba = Rgba::hex(0x9396_A3FF);
const INK: Rgba = Rgba::hex(0x1011_15FF);

pub(super) const OVERLAY: Id = Id::new("particles");
const PAGE: Id = Id::new("page");
const HEADER: Id = Id::new("header");
const DIAL: Id = Id::new("dial");
const BUTTON: Id = Id::new("button");
const TITLE: Id = Id::new("title");

#[derive(Default)]
pub struct List {
    pub(super) rows: Rows,
    seeds: Seeds,
    bursts: [Option<Burst>; TASKS.len()],
}

impl App for List {
    fn build(&mut self, ui: &mut Ui) {
        let now = ui.frame_time().now;
        // advance before toggling so a new target never inherits idle time.
        let moving = self.rows.advance(now);

        for (i, burst) in self.bursts.iter_mut().enumerate() {
            // multiple clicks can arrive between frames. pairs cancel out.
            if ui.response_full(button(i)).clicks() % 2 == 1 {
                self.rows.toggle(i);
                *burst = Some(Burst::new(now, self.rows.tasks[i].done));
            } else if burst.as_ref().is_some_and(|b| b.expired(now)) {
                *burst = None;
            }
        }

        self.rows.header(ui);
        for i in self.rows.paint_order() {
            self.rows.card(ui, i);
        }

        let emitting = self.bursts.iter().any(Option::is_some);
        if emitting {
            // paint above moving cards without intercepting input.
            let overlay = Style::row().size(Fixed(WIDTH), Fixed(HEIGHT));
            let anchor = Anchor::window(Align::Start, Align::Start, Point::default());
            ui.floating_decoration(OVERLAY, anchor, &overlay, |_| {});
        }
        if moving || emitting {
            ui.request_frame();
        }
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        self.rows.paint_dial(cx);
    }

    fn paint_float(&mut self, cx: &mut PaintCx, id: Id) {
        if id != OVERLAY {
            self.rows.paint_row(cx, id);
            return;
        }
        let Some(clip) = cx.visible_rect(id) else {
            return;
        };
        let slot = cx.frame().slot(Slot::new(Point::default(), clip, 1.));
        let now = cx.now();
        for (i, burst) in self.bursts.iter_mut().enumerate() {
            let Some(burst) = burst else { continue };
            let Some(card) = cx.rect(row(i)) else {
                continue;
            };
            let check = checkbox_center(card);
            burst.draw(cx.frame(), slot, &self.seeds, now, check);
        }
    }
}

// key by task index so the button keeps its identity when the row moves.
fn row(i: usize) -> Id {
    Id::new("row").with(i as u64)
}

pub fn button(i: usize) -> Id {
    Id::within(row(i), BUTTON)
}

pub fn checkbox_center(card: Rect) -> Point {
    Point::new(card.x + 29., card.y + card.h * 0.5)
}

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

#[derive(Default, Clone, Copy)]
struct Spring {
    x: f32,
    v: f32,
}

impl Spring {
    // exact solution of x'' + 2a x' + (a² + b²)(x - target) = 0.
    // changing the target preserves position and velocity, even mid-flight.
    fn step(&mut self, target: f32, dt: f32) -> bool {
        let (a, b) = (12., 15.);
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
    position: Spring, // row index, converted to logical pixels during layout
    check: Spring,    // 0 = open, 1 = checked
}

#[derive(Default)]
pub(super) struct Rows {
    tasks: [Task; TASKS.len()],
    dial: Spring,
    last_toggle: Option<Time>,
    last_frame: Option<Time>,
    active_task: usize,
}

impl Rows {
    fn toggle(&mut self, i: usize) {
        self.tasks[i].done = !self.tasks[i].done;
        self.tasks[i].lifted = true;
        self.active_task = i;
        self.last_toggle = self.last_frame;
    }

    pub(super) fn completed(&self) -> usize {
        self.tasks.iter().filter(|task| task.done).count()
    }

    fn advance(&mut self, now: Time) -> bool {
        let previous = self.last_frame.replace(now);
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
        moving
    }

    fn header(&self, ui: &mut Ui) {
        let count = self.completed();
        let page = Style::column()
            .grow()
            .fill(INK)
            .align(Align::Start, Align::Center);
        let header = Style::row()
            .size(Fixed(ROW_WIDTH), Fixed(HEADER_HEIGHT))
            .align(Align::Start, Align::Center);
        ui.container(PAGE, &page, |ui| {
            ui.container(HEADER, &header, |ui| {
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
                        paint: MINT.into(),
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

    fn paint_order(&self) -> [usize; TASKS.len()] {
        // declaration order is also Tab order. raise the active card only
        // while it crosses other rows, then restore visual order.
        let mut order = [0, 1, 2, 3];
        let depth = |i: usize| {
            if i == self.active_task && self.tasks[i].lifted {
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

    fn card(&self, ui: &mut Ui, i: usize) {
        let task = &self.tasks[i];
        let (name, category, color) = TASKS[i];
        let t = task.check.x.clamp(0., 1.);
        let lift = self.lift(i);
        let at = Anchor::window(
            Align::Center,
            Align::Start,
            Point::new(12. * lift, HEADER_HEIGHT + ROW_PITCH * task.position.x),
        );
        let layer = Style::row().size(Fixed(ROW_WIDTH), Fixed(ROW_HEIGHT));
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
    let tint = fade(color, strength);
    frame.mid(Instance::shadow(rect, tint.into(), r, r), slot);
}

// straight-alpha colors keep their RGB channels as opacity changes.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn fade(color: Rgba, opacity: f32) -> Rgba {
    color.with_alpha((f32::from(color.a) * opacity).round() as u8)
}

impl Rows {
    fn paint_dial(&self, cx: &mut PaintCx) {
        let header = Id::within(PAGE, HEADER);
        let Some(rect) = cx.rect(Id::within(header, DIAL)) else {
            return;
        };
        let Some(clip) = cx.visible_rect(PAGE) else {
            return;
        };
        let center = Point::new(rect.x + rect.w * 0.5, rect.y + rect.h * 0.5);
        let age = self
            .last_toggle
            .map(|start| cx.now().since(start).as_secs_f32());
        let frame = cx.frame();
        let slot = frame.slot(Slot::new(Point::default(), clip, 1.));
        dial::draw(
            frame,
            slot,
            center,
            self.dial.x,
            self.tasks[self.active_task].done,
            age,
        );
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
        let Point { x, y } = checkbox_center(rect);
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
