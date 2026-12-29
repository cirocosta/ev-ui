//! Each burst reuses the same launch data. Sample one trail at a time and
//! submit it immediately, with no per-frame particle array or integration.
use super::{PAPER, fade, glow, mix};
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

const SPARK_COUNT: usize = 4_096;
const TIME_SCALE: f32 = 1.18;
const MAX_DELAY: f32 = 0.055;
const MIN_LIFE: f32 = 0.27;
const LIFE_RANGE: f32 = 0.39;
const TRAIL_SECONDS: f32 = 0.010;
const DRAG: f32 = 5.;
const TERMINAL_SPEED: f32 = 175.;
const UPWARD_BIAS: f32 = 90.;

struct Seed {
    vx: f32,
    vy_relative: f32,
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
            (0..SPARK_COUNT)
                .map(|_| {
                    let (y, x) = (TAU * sample()).sin_cos();
                    let delay = sample();
                    let speed = 95. + sample().powi(2) * 515.;
                    let weight = sample();
                    let hot = weight.powi(8);
                    Seed {
                        vx: speed * x,
                        vy_relative: speed * y - (UPWARD_BIAS + TERMINAL_SPEED),
                        delay: delay * MAX_DELAY,
                        life: MIN_LIFE + weight * LIFE_RANGE,
                        size: 0.83 * (0.75 + 1.85 * hot),
                        tint: mix(mix(EDGE, COLOR, delay), PAPER, hot),
                        intensity: ENERGY + (1. - ENERGY) * hot,
                        glows: weight > 0.975,
                    }
                })
                .collect(),
        )
    }
}

struct Trail {
    head: Point,
    tail: Point,
    opacity: f32,
}

impl Seed {
    // with y down, v(t) = v_terminal + (v_initial - v_terminal) exp(-drag * t).
    // integrate once analytically, then evaluate at both ends of the exposure.
    fn position(&self, center: Point, t: f32) -> Point {
        let travel = (1. - (-DRAG * t).exp()) / DRAG;
        Point::new(
            center.x + self.vx * travel,
            center.y + self.vy_relative * travel + TERMINAL_SPEED * t,
        )
    }

    fn sample(&self, center: Point, age: f32, checked: bool) -> Option<Trail> {
        let t = age - self.delay;
        if !(0. ..self.life).contains(&t) {
            return None;
        }
        let elapsed = if checked { t } else { self.life - t };
        Some(Trail {
            head: self.position(center, elapsed),
            tail: self.position(center, (elapsed - TRAIL_SECONDS).max(0.)),
            opacity: (1. - t / self.life).min(t * 45.),
        })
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
        now.since(self.start).as_secs_f32() * TIME_SCALE
    }

    pub fn expired(&self, now: Time) -> bool {
        // last launch plus the longest flight, in simulation seconds.
        self.age(now) >= MAX_DELAY + MIN_LIFE + LIFE_RANGE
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
        for seed in &seeds.0 {
            let Some(trail) = seed.sample(center, age, self.checked) else {
                continue;
            };
            let size = seed.size;
            let ink = fade(seed.tint, trail.opacity * seed.intensity);
            if seed.glows {
                glow(
                    frame,
                    slot,
                    trail.head,
                    size * 2.4,
                    COLOR,
                    trail.opacity * ENERGY * 0.28,
                );
            }
            // at launch, the shutter interval can collapse to a single point.
            let mark = if trail.head == trail.tail {
                let radius = size * 0.5;
                let rect = Rect::new(trail.head.x - radius, trail.head.y - radius, size, size);
                Instance::quad(rect, ink.into()).radius(radius)
            } else {
                Instance::segment(trail.head, trail.tail, size, ink.into())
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
    fn the_peak_has_one_mark_per_spark_in_both_directions() {
        use ev_ui::draw::frame::Slot;

        let seeds = Seeds::default();
        let start = Time::default();
        for checked in [true, false] {
            let mut burst = Burst::new(start, checked);
            for tick in 3..=13 {
                let mut frame = Frame::new();
                let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.));
                let now = start + Duration::from_nanos(16_666_667) * tick;
                burst.draw(&mut frame, slot, &seeds, now, Point::default());
                // lights go in mid, only the spark marks go in over.
                assert_eq!(frame.over_instances().len(), 4096);
            }
        }
    }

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
                .filter(|p| p.sample(Point::default(), age, true).is_some())
                .count()
        };
        assert_eq!(active(at(50)), 4096);
        assert!(!burst.expired(at(605)));
        assert_eq!(active(at(606)), 0);
        assert!(burst.expired(at(606)));
    }
}
