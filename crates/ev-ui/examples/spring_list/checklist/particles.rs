use super::{COUNTS, Effect, PAPER, glow, mix};
use ev_ui::draw::{
    color::Rgba,
    frame::{Frame, SlotId},
    geom::{Point, Rect},
    instance::Instance,
};
use ev_ui::host::Time;
use std::{f32::consts::TAU, time::Duration};

// sample directions and launch parameters once. lower densities use the same
// prefix so a replay at another density keeps the original trajectories.
struct Seed {
    x: f32,
    y: f32,
    delay: f32,
    speed: f32,
    size: f32,
}

pub(super) struct Seeds(Vec<Seed>);

impl Default for Seeds {
    fn default() -> Self {
        let mut state = 3_u32;
        let mut sample = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            f32::from((state >> 16) as u16) / 65_536.
        };
        Self(
            (0..COUNTS[COUNTS.len() - 1])
                .map(|_| {
                    let (y, x) = (TAU * sample()).sin_cos();
                    Seed {
                        x,
                        y,
                        delay: sample(),
                        speed: sample(),
                        size: sample(),
                    }
                })
                .collect(),
        )
    }
}

pub(super) struct Scene<'a> {
    pub frame: &'a mut Frame,
    pub slot: SlotId,
    pub ring: Point,
    pub now: Time,
    pub density: usize,
    pub seeds: &'a Seeds,
    pub effect: Effect,
}

#[derive(Clone, Copy)]
pub(super) struct Burst {
    start: Time,
    checked: bool,
    quarter: f32,
    origin: Option<Point>,
    landing: Option<Rect>,
}

impl Burst {
    pub fn new(start: Time, checked: bool, quarter: usize) -> Self {
        Self {
            start,
            checked,
            quarter: [0., 1., 2., 3.][quarter],
            origin: None,
            landing: None,
        }
    }

    pub fn expired(&self, now: Time, effect: Effect) -> bool {
        // last launch delay plus the longest flight in each preset.
        let end = match effect {
            Effect::Magnet => 530,
            Effect::Sparks => 715,
            Effect::Dust => 770,
            Effect::Orbit => 700,
        };
        now.since(self.start) >= Duration::from_millis(end)
    }

    // solve for the velocity that lands each particle on one dial tick.
    // for constant acceleration, position = lerp(a,b,t/T) + acceleration*t*(t-T)/2.
    fn magnet(&self, p: &Seed, age: f32, from: Point, ring: Point) -> Option<(Point, Point, f32)> {
        let duration = 0.34 + 0.065 * p.speed;
        let t = age - 0.125 * p.delay;
        if !(0. ..duration).contains(&t) {
            return None;
        }
        let angle = (self.quarter + p.delay) * TAU * 0.25;
        let (sx, sy) = angle.sin_cos();
        let to = Point::new(ring.x + sx * 29., ring.y - sy * 29.);
        let u = if self.checked {
            t / duration
        } else {
            1. - t / duration
        };
        // aim right first so the arc clears the heading.
        let ax = -1350. + 560. * p.x;
        let ay = 540. + p.y * 660. + (from.y - to.y - 100.) * 7.;
        let path = |f: f32| {
            let arc = 0.5 * duration * duration * f * (f - 1.);
            Point::new(
                from.x + (to.x - from.x) * f + ax * arc,
                from.y + (to.y - from.y) * f + ay * arc,
            )
        };
        let tail = if self.checked {
            (u - 0.006).max(0.)
        } else {
            (u + 0.006).min(1.)
        };
        Some((path(u), path(tail), (u * (1. - u) * 12.).min(1.)))
    }

    fn sparks(&self, p: &Seed, age: f32, center: Point) -> Option<(Point, Point, f32)> {
        let t = age - p.delay * 0.055;
        let life = 0.27 + p.size * 0.39;
        if !(0. ..life).contains(&t) {
            return None;
        }
        // exact solution for linear air drag and downward gravity.
        let speed = 95. + p.speed.powi(2) * 515.;
        let flight = |time: f32| {
            let travel = (1. - (-5. * time).exp()) / 5.;
            Point::new(
                center.x + speed * p.x * travel,
                center.y + (speed * p.y - 265.) * travel + 175. * time,
            )
        };
        let elapsed = if self.checked { t } else { life - t };
        Some((
            flight(elapsed),
            flight((elapsed - 0.01).max(0.)),
            (1. - t / life).min(t * 45.),
        ))
    }

    fn dust(&self, p: &Seed, age: f32) -> Option<(Point, Point, f32)> {
        let at = self.landing?;
        let u = if self.checked { p.delay } else { 1. - p.delay };
        let t = age - 0.23 - 0.12 * p.delay;
        let life = 0.25 + 0.17 * p.speed;
        if !(0. ..life).contains(&t) {
            return None;
        }
        let travel = (1. - (-4. * t).exp()) / 4.;
        let pos = Point::new(
            at.x + at.w * u + p.x * 55. * travel + 40. * t,
            at.y + at.h * 0.5 + p.y * 3. - (48. + 168. * p.speed) * travel - 40. * t * t,
        );
        Some((pos, pos, (1. - t / life).min(t * 55.)))
    }

    fn orbit(&self, p: &Seed, age: f32, ring: Point) -> Option<(Point, Point, f32)> {
        let t = age - p.delay * 0.14;
        if !(0. ..0.56).contains(&t) {
            return None;
        }
        // a damped radial spring and tangential deceleration bring
        // each grain to the quarter added to (or removed from) the dial.
        let u = if self.checked { t } else { 0.56 - t };
        let decay = (-7.5 * u).exp();
        let angle = (self.quarter + p.speed) * TAU * 0.25 - decay * (2.9 + p.x * 0.85);
        let (sx, sy) = angle.sin_cos();
        let radius = 29. + (16. + 8. * p.y) * decay * (10. * u).cos();
        let pos = Point::new(ring.x + sx * radius, ring.y - sy * radius);
        let length = 6. * decay;
        Some((
            pos,
            Point::new(pos.x - sy * length, pos.y - sx * length),
            (t * 20.).min(1.) * (1. - t / 0.56),
        ))
    }

    pub fn draw(&mut self, scene: &mut Scene, check: Point, title: Rect) {
        let age = scene.now.since(self.start).as_secs_f32();
        let source = *self.origin.get_or_insert(check);
        let center = if self.checked { source } else { check };
        let color = scene.effect.details().2;
        let edge = Rgba::hex(match scene.effect {
            Effect::Magnet => 0x3E8F_FFFF,
            Effect::Sparks => 0xFF55_25FF,
            Effect::Dust => 0x8878_FFFF,
            Effect::Orbit => 0xFF76_C4FF,
        });
        let energy = [1., 0.68, 0.26][scene.density];
        let scale = [1.2, 1., 0.83][scene.density];
        // dust separates at the first landing, then moves independently.
        if scene.effect == Effect::Dust {
            if age < 0.23 {
                return;
            }
            self.landing.get_or_insert(title);
        }
        for p in &scene.seeds.0[..COUNTS[scene.density]] {
            let sample = match scene.effect {
                Effect::Magnet => self.magnet(p, age, center, scene.ring),
                Effect::Sparks => self.sparks(p, age, center),
                Effect::Dust => self.dust(p, age),
                Effect::Orbit => self.orbit(p, age, scene.ring),
            };
            let Some((point, trail, light)) = sample else {
                continue;
            };
            let hot = p.size.powi(8);
            let size = scale * (0.75 + 1.85 * hot);
            let tint = mix(mix(edge, color, p.delay), PAPER, hot);
            let ink = mix(
                tint.with_alpha(0),
                tint,
                light * (energy + (1. - energy) * hot),
            );
            if p.size > 0.975 {
                glow(
                    scene.frame,
                    scene.slot,
                    point,
                    size * 2.4,
                    color,
                    light * energy * 0.28,
                );
            }
            let mark = if point == trail {
                Instance::quad(
                    Rect::new(point.x - size * 0.5, point.y - size * 0.5, size, size),
                    ink.into(),
                )
                .radius(size * 0.5)
            } else {
                Instance::segment(point, trail, size, ink.into())
            };
            scene.frame.over(mark, scene.slot);
        }
    }
}
