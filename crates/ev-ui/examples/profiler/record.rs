//! Measure at the driver boundary. An app building the next frame can see
//! the previous frame's timings but the next frame's cause.

use std::collections::VecDeque;

use ev_host::{Event, Handler, Host, WindowId};
use ev_ui::{App, Driver, Presentation, Presenter};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Frame,
    Build,
    Layout,
    Hash,
    Paint,
    Present,
    Analyze,
    Header,
    Timeline,
    Bars,
    Flame,
    Table,
    Footer,
}

impl Scope {
    pub const ALL: [Self; 13] = [
        Self::Frame,
        Self::Build,
        Self::Layout,
        Self::Hash,
        Self::Paint,
        Self::Present,
        Self::Analyze,
        Self::Header,
        Self::Timeline,
        Self::Bars,
        Self::Flame,
        Self::Table,
        Self::Footer,
    ];

    pub fn children(self) -> &'static [Self] {
        match self {
            Self::Frame => &[
                Self::Build,
                Self::Layout,
                Self::Hash,
                Self::Paint,
                Self::Present,
            ],
            Self::Build => &[Self::Analyze],
            Self::Paint => &[
                Self::Header,
                Self::Timeline,
                Self::Flame,
                Self::Table,
                Self::Footer,
            ],
            Self::Timeline => &[Self::Bars],
            _ => &[],
        }
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Sample {
    pub number: u64,
    pub ns: [u64; Scope::ALL.len()],
    pub allocs: u64,
    pub bytes: u64,
    pub presentation: Option<Presentation>,
    pub interval_ns: u64,
    pub instructions: u64,
    pub instances: u32,
    pub draws: u32,
    pub input_ns: u64,
    pub gpu_ns: Option<u64>,
}

impl Sample {
    pub fn submitted(&self) -> bool {
        self.presentation == Some(Presentation::Submitted)
    }

    pub fn elapsed(&self) -> u64 {
        self.ns[Scope::Frame as usize]
    }
}

/// Forward every event once. A frame without an updated report (e.g. for
/// another window) must not duplicate the last sample.
pub fn record<A: App, P: Presenter>(
    driver: &mut Driver<A, P>,
    host: &mut dyn Host,
    window: WindowId,
    event: Event,
) -> Option<Sample> {
    let Event::Frame(time) = event else {
        driver.event(host, window, event);
        return None;
    };
    let before = driver.stats().frames;
    // include a real presentation attempt even for a repeated chart.
    driver.force_present();
    let ((), cost) = ev_gauge::measure(|| driver.event(host, window, event));
    let stats = driver.stats();
    let p = stats.phases;
    let mut ns = [0; Scope::ALL.len()];
    ns[..Scope::Analyze as usize]
        .copy_from_slice(&[cost.nanos, p.build, p.layout, p.hash, p.paint, p.render]);
    (stats.frames != before).then_some(Sample {
        number: stats.frames,
        ns,
        allocs: cost.allocs,
        bytes: cost.alloc_bytes,
        presentation: driver.last_presentation(),
        interval_ns: time.interval,
        instructions: cost.instructions,
        instances: stats.render.instances,
        draws: stats.render.draw_calls,
        input_ns: p.input,
        gpu_ns: stats
            .gpu_time
            .map(|d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)),
    })
}

pub struct History {
    pub samples: VecDeque<Sample>,
    capacity: usize,
}

impl History {
    pub fn new(capacity: usize) -> Self {
        assert!(capacity > 0);
        Self {
            samples: VecDeque::with_capacity(capacity),
            capacity,
        }
    }

    pub fn full(&self) -> bool {
        self.samples.len() == self.capacity
    }

    pub fn push(&mut self, sample: Sample) {
        if self.full() {
            self.samples.pop_front();
        }
        self.samples.push_back(sample);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_keeps_the_last_samples_without_allocating() {
        let mut history = History::new(3);
        ev_gauge::alloc::arm_trap();
        for number in 1..=16 {
            history.push(Sample {
                number,
                ..Sample::default()
            });
        }
        assert_eq!(ev_gauge::alloc::take_trap(), None);
        assert_eq!(history.samples.len(), 3);
        assert_eq!(history.samples[0].number, 14);
        assert_eq!(history.samples[2].number, 16);
    }
}
