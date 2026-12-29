use super::{PAPER, glow, mix};
use ev_ui::draw::{
    color::Rgba,
    frame::{Frame, SlotId},
    geom::{Point, Rect},
    instance::Instance,
};
use ev_ui::host::Time;
use std::f32::consts::TAU;

const COLOR: Rgba = Rgba::hex(0xFFB5_69FF);
const EDGE: Rgba = Rgba::hex(0xFF55_25FF);
const ENERGY: f32 = 0.26;

struct Seed {
    vx: f32,
    vy: f32,
    delay: f32,
    life: f32,
    size: f32,
    tint: Rgba,
    intensity: f32,
    glows: bool,
}

pub(super) struct Seeds(Vec<Seed>);

impl Default for Seeds {
    fn default() -> Self {
        // share one deterministic set of launch and paint parameters across bursts.
        let mut state = 3_u32;
        let mut sample = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            f32::from((state >> 16) as u16) / 65_536.
        };
        Self(
            (0..4096)
                .map(|_| {
                    let (y, x) = (TAU * sample()).sin_cos();
                    let delay = sample();
                    let speed = 95. + sample().powi(2) * 515.;
                    let size = sample();
                    let hot = size.powi(8);
                    Seed {
                        vx: speed * x,
                        vy: speed * y - 265.,
                        delay: delay * 0.055,
                        life: 0.27 + size * 0.39,
                        size: 0.83 * (0.75 + 1.85 * hot),
                        tint: mix(mix(EDGE, COLOR, delay), PAPER, hot),
                        intensity: ENERGY + (1. - ENERGY) * hot,
                        glows: size > 0.975,
                    }
                })
                .collect(),
        )
    }
}

pub(super) struct Burst {
    start: Time,
    checked: bool,
    origin: Option<Point>,
}

impl Burst {
    pub fn new(start: Time, checked: bool) -> Self {
        Self {
            start,
            checked,
            origin: None,
        }
    }

    // advance the burst clock faster without changing the flight paths.
    fn age(&self, now: Time) -> f32 {
        now.since(self.start).as_secs_f32() * 1.18
    }

    pub fn expired(&self, now: Time) -> bool {
        // last launch plus the longest flight, in simulation seconds.
        self.age(now) >= 0.055 + 0.66
    }

    fn sparks(&self, p: &Seed, age: f32, center: Point) -> Option<(Point, Point, f32)> {
        let t = age - p.delay;
        if !(0. ..p.life).contains(&t) {
            return None;
        }
        // exact solution for linear air drag and downward gravity.
        let flight = |time: f32| {
            let travel = (1. - (-5. * time).exp()) / 5.;
            Point::new(
                center.x + p.vx * travel,
                center.y + p.vy * travel + 175. * time,
            )
        };
        let elapsed = if self.checked { t } else { p.life - t };
        Some((
            flight(elapsed),
            flight((elapsed - 0.01).max(0.)),
            (1. - t / p.life).min(t * 45.),
        ))
    }

    pub fn draw(
        &mut self,
        frame: &mut Frame,
        slot: SlotId,
        seeds: &Seeds,
        now: Time,
        check: Point,
    ) {
        let age = self.age(now);
        // launch from the original position. on undo, converge on the moving check.
        let center = if self.checked {
            *self.origin.get_or_insert(check)
        } else {
            check
        };
        for p in &seeds.0 {
            let Some((point, trail, light)) = self.sparks(p, age, center) else {
                continue;
            };
            let size = p.size;
            let ink = mix(p.tint.with_alpha(0), p.tint, light * p.intensity);
            if p.glows {
                glow(frame, slot, point, size * 2.4, COLOR, light * ENERGY * 0.28);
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
            frame.over(mark, slot);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn all_sparks_launch_and_expire_within_the_burst() {
        let seeds = Seeds::default();
        let start = Time::default();
        let burst = Burst::new(start, true);
        let at = |ms| start + Duration::from_millis(ms);
        let active = |now| {
            let age = burst.age(now);
            seeds
                .0
                .iter()
                .filter(|p| burst.sparks(p, age, Point::default()).is_some())
                .count()
        };
        assert_eq!(active(at(50)), 4096);
        assert!(!burst.expired(at(605)));
        assert_eq!(active(at(606)), 0);
        assert!(burst.expired(at(606)));
    }
}
