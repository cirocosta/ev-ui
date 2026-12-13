//! Measure at the driver boundary. An app building the next frame can see
//! the previous frame's timings but the next frame's cause.

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

use ev_host::{Event, Handler, Host, WindowId};
use ev_ui::{App, Driver, Presentation, Presenter};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

// Keep the profiler's file format independent of the toolkit's public types.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    Submitted,
    Covered,
    Unavailable,
    Deferred,
    Failed,
    #[default]
    Unreported,
}

impl From<Option<Presentation>> for Outcome {
    fn from(value: Option<Presentation>) -> Self {
        match value {
            Some(Presentation::Submitted) => Self::Submitted,
            Some(Presentation::Covered) => Self::Covered,
            Some(Presentation::Unavailable) => Self::Unavailable,
            Some(Presentation::Deferred) => Self::Deferred,
            Some(Presentation::Failed) => Self::Failed,
            None => Self::Unreported,
        }
    }
}

/// input routed before the callback of a scripted explorer frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Interaction {
    Hover,
    Zoom,
    Pan,
    Scroll,
    Fit,
    Chart,
    Range,
    Track,
}

/// Heap requests on the event thread while dispatching one scripted input.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Heap {
    pub requests: u64,
    pub bytes: u64,
}

impl Heap {
    pub fn during(dispatch: impl FnOnce()) -> Self {
        let before = ev_gauge::alloc::thread_counts();
        dispatch();
        let after = ev_gauge::alloc::thread_counts();
        Self {
            requests: after.0.wrapping_sub(before.0),
            bytes: after.1.wrapping_sub(before.1),
        }
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sample {
    pub number: u64,
    pub ns: [u64; Scope::ALL.len()],
    pub allocs: u64,
    pub bytes: u64,
    pub presentation: Outcome,
    pub viewport: [f32; 3],
    pub interval_ns: u64,
    pub instructions: u64,
    pub instances: u32,
    pub draws: u32,
    pub input_ns: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interaction: Option<Interaction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_heap: Option<Heap>,
    pub gpu_ns: Option<u64>,
}

impl Sample {
    pub fn submitted(&self) -> bool {
        self.presentation == Outcome::Submitted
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
        presentation: driver.last_presentation().into(),
        viewport: [0.; 3],
        interval_ns: time.interval,
        instructions: cost.instructions,
        instances: stats.render.instances,
        draws: stats.render.draw_calls,
        input_ns: p.input,
        interaction: None,
        input_heap: None,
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

    pub fn explorer(&self) -> bool {
        self.samples
            .front()
            .is_some_and(|s| s.interaction.is_some())
    }

    pub fn scope_count(&self) -> usize {
        if self.explorer() {
            // the seven view scopes only run while drawing frame history.
            Scope::Analyze as usize
        } else {
            Scope::ALL.len()
        }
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
