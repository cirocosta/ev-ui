//! Draw the spring-driven progress arc and its short-lived moving highlight.
//! The CPU places the geometry. The GPU shades soft shadows under the strokes.
use super::{MINT, PAPER, fade, mix};
use ev_ui::draw::{
    color::Rgba,
    frame::{Frame, SlotId},
    geom::{Point, Rect},
    instance::Instance,
};
use std::f32::consts::TAU;

const TICKS: u16 = 48;
const TAIL_SEGMENTS: u16 = 36;

pub(super) fn draw(
    frame: &mut Frame,
    slot: SlotId,
    center: Point,
    progress: f32,
    clockwise: bool,
    age: Option<f32>,
) {
    let extent = progress.clamp(0., 1.);
    let comet = age
        .map(|seconds| Comet::sample(extent, clockwise, seconds))
        .unwrap_or_default();
    for tick in 0..TICKS {
        let phase = (f32::from(tick) + 0.5) / f32::from(TICKS);
        let lit = ((extent - phase) * f32::from(TICKS) + 0.5).clamp(0., 1.);
        let (x, y) = (TAU * phase).sin_cos();
        let point = |radius: f32| Point::new(center.x + x * radius, center.y - y * radius);

        let mut color = Rgba::hex(0x393C_45FF);
        let mut outer = 32.;
        if lit > 0. {
            let hot = comet.highlight(phase);
            let tint = mix(MINT, PAPER, hot);
            let power = (0.1 + 0.92 * hot) * lit;
            light(frame, slot, point(29.), 10., tint, power * 0.48);
            light(frame, slot, point(29.), 5., tint, power * 0.65);
            color = mix(color, tint, lit);
            outer += 3. * hot * lit;
        }
        frame.over(
            Instance::segment(point(25.), point(outer), 2.2, color.into()),
            slot,
        );
    }

    if extent > 0.01 && comet.strength > 0. {
        comet.draw_tail(frame, slot, center);
    }
}

// angles are turns clockwise from twelve o'clock.
#[derive(Default)]
struct Comet {
    head: f32,
    tail_offset_turns: f32,
    strength: f32,
}

impl Comet {
    fn sample(extent: f32, clockwise: bool, age: f32) -> Self {
        // exponential drag along the lit arc. keep the tail inside that arc.
        let travel = 1. - (-10. * age).exp();
        let head = extent * if clockwise { travel } else { 1. - travel };
        let tail = if clockwise {
            -head.min(0.22)
        } else {
            (extent - head).min(0.22)
        };
        let attack = (age * 30.).min(1.);
        let fade_out = ((0.55 - age) * 8.).clamp(0., 1.);
        let strength = attack * (-4.2 * age).exp() * fade_out;
        Self {
            head,
            tail_offset_turns: tail,
            strength,
        }
    }

    fn highlight(&self, phase: f32) -> f32 {
        if self.strength == 0. {
            return 0.;
        }
        // Gaussian falloff with a standard deviation of 0.06 turns.
        let offset = (phase - self.head) / 0.06;
        self.strength * (-0.5 * offset * offset).exp()
    }

    fn draw_tail(&self, frame: &mut Frame, slot: SlotId, center: Point) {
        let polar = |turn: f32, radius: f32| {
            let (x, y) = (TAU * turn).sin_cos();
            Point::new(center.x + x * radius, center.y - y * radius)
        };
        let power = (self.strength * 1.6).min(1.);
        let tip = polar(self.head, 37.);
        let mut last = tip;
        for i in 1..=TAIL_SEGMENTS {
            let u = f32::from(i) / f32::from(TAIL_SEGMENTS);
            let p = polar(self.head + self.tail_offset_turns * u, 37. - 2. * u);
            let strength = (1. - u) * power;
            light(frame, slot, p, 6., MINT, 0.11 * strength);
            let ink = fade(mix(PAPER, MINT, u), strength);
            frame.over(
                Instance::segment(last, p, 0.5 + 1.6 * strength, ink.into()),
                slot,
            );
            last = p;
        }
        light(frame, slot, tip, 13., MINT, 0.65 * power);
        light(frame, slot, tip, 6., PAPER, power);
        let dot = Rect::new(tip.x - 2.1, tip.y - 2.1, 4.2, 4.2);
        frame.over(
            Instance::quad(dot, fade(PAPER, power).into()).radius(2.1),
            slot,
        );
    }
}

// with blur = 2r, the shadow shader fades from the center to 3r.
fn light(frame: &mut Frame, slot: SlotId, p: Point, radius: f32, color: Rgba, power: f32) {
    let r = radius / 3.;
    let rect = Rect::new(p.x - r, p.y - r, 2. * r, 2. * r);
    frame.mid(
        Instance::shadow(rect, fade(color, power).into(), r, 2. * r),
        slot,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comet_reverses_on_undo_and_stays_on_the_lit_arc() {
        for extent in [0.01, 0.25, 0.5, 1.] {
            for age in [0.03, 0.1, 0.4] {
                let forward = Comet::sample(extent, true, age);
                let reverse = Comet::sample(extent, false, age);
                assert!(forward.tail_offset_turns < 0. && reverse.tail_offset_turns > 0.);
                assert!(forward.head + forward.tail_offset_turns >= 0.);
                assert!(reverse.head + reverse.tail_offset_turns <= extent);
                assert!((forward.head + reverse.head - extent).abs() < 1e-6);
            }
        }
    }

    #[test]
    fn comet_fades_before_the_sparks_expire() {
        let peak = Comet::sample(0.5, true, 0.034);
        let fading = Comet::sample(0.5, true, 0.2);
        assert!(peak.strength > fading.strength && fading.strength > 0.);
        assert_eq!(Comet::sample(0.5, true, 0.55).strength, 0.);
    }
}
