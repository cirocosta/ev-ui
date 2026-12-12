//! The `latency` mode: how long from a stimulus to the frame that shows it
//! reaching the screen, as `presentedTime` reports it.
//!
//! Each run configures the window (frame lead, display sync, whether the
//! clock keeps running or goes idle between stimuli), sends 100 stimuli at
//! random times, and waits for the presented handlers. A stimulus is a
//! `Waker::wake` from a thread, or a synthesized key event posted to the
//! application. The latency of a stimulus is `presentedTime` of the first
//! frame drawn after it minus the time the stimulus was made. A missed
//! refresh is a frame presented later than its `target` plus half an
//! interval, counted over every frame of the run.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use ev_host::mac::on_presented;
use ev_host::{Event, FrameTime, Host, KeyState, Time, WindowId};
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSEvent, NSEventModifierFlags, NSEventType};
use objc2_foundation::{NSPoint, NSString};
use objc2_quartz_core::CACurrentMediaTime;

use crate::demo::Demo;

const SAMPLES: u32 = 100;
/// Timer tokens, above the demo's own.
const T_STIMULUS: u64 = 100;
const T_START: u64 = 101;
const T_DRAIN: u64 = 102;
const SETTLE: Duration = Duration::from_millis(400);
const DRAIN: Duration = Duration::from_millis(400);

#[derive(Clone, Copy, PartialEq)]
enum Stimulus {
    /// `Waker::wake` from another thread.
    Wake,
    /// A key down posted to the application.
    Key,
}

/// One configuration to measure.
struct Config {
    name: &'static str,
    lead: Option<Duration>,
    sync: bool,
    /// The handler asks for a frame on every frame, so the clock runs,
    /// instead of only after a stimulus, which leaves the clock idle.
    continuous: bool,
}

const CONFIGS: [Config; 6] = [
    Config {
        name: "clock frames",
        lead: None,
        sync: true,
        continuous: true,
    },
    Config {
        name: "immediate after idle",
        lead: None,
        sync: true,
        continuous: false,
    },
    Config {
        name: "frame_lead 2 ms",
        lead: Some(Duration::from_millis(2)),
        sync: true,
        continuous: true,
    },
    Config {
        name: "frame_lead 3 ms",
        lead: Some(Duration::from_millis(3)),
        sync: true,
        continuous: true,
    },
    Config {
        name: "frame_lead 4 ms",
        lead: Some(Duration::from_millis(4)),
        sync: true,
        continuous: true,
    },
    Config {
        name: "display sync off",
        lead: None,
        sync: false,
        continuous: false,
    },
];

/// What the presented handler records for one frame.
struct Rec {
    presented: Option<Time>,
    /// When the stimulus this frame shows was made, if any.
    stimulus: Option<u64>,
    target: Time,
    interval: u64,
}

/// State of the latency mode; the demo calls into it.
pub struct Latency {
    /// Index of the current config times two plus the stimulus kind.
    run: usize,
    window: Option<WindowId>,
    recs: Arc<Mutex<Vec<Rec>>>,
    /// The oldest stimulus not yet drawn, in nanoseconds of the host's
    /// timebase.
    pending: Option<u64>,
    /// Stimulus time from the sender thread; 0 when none.
    slot: Arc<AtomicU64>,
    sender_done: Arc<AtomicBool>,
    sent: u32,
    active: bool,
    rng: u64,
    /// Stimulus to handler, per stimulus.
    reach: Vec<u64>,
}

fn stimulus_of(run: usize) -> Stimulus {
    if run.is_multiple_of(2) {
        Stimulus::Wake
    } else {
        Stimulus::Key
    }
}

fn now_ns() -> u64 {
    // the clock never reads negative.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let ns = (CACurrentMediaTime() * 1e9) as u64;
    ns
}

impl Latency {
    pub fn new() -> Self {
        Self {
            run: 0,
            window: None,
            recs: Arc::new(Mutex::new(Vec::with_capacity(2048))),
            pending: None,
            slot: Arc::new(AtomicU64::new(0)),
            sender_done: Arc::new(AtomicBool::new(false)),
            sent: 0,
            active: false,
            rng: 0x9e37_79b9_7f4a_7c15,
            reach: Vec::with_capacity(256),
        }
    }

    /// A gap between stimuli, random between `lo` and `hi` milliseconds.
    fn gap(&mut self, lo: u64, hi: u64) -> Duration {
        // xorshift: the spread matters, the quality does not.
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        let micros = lo * 1000 + self.rng % ((hi - lo) * 1000);
        Duration::from_micros(micros)
    }

    fn gap_range(&self) -> (u64, u64) {
        if CONFIGS[self.run / 2].continuous {
            (17, 40)
        } else {
            // long enough for the clock to have gone idle again.
            (40, 90)
        }
    }

    /// The window is open: start the first run.
    pub fn begin(&mut self, host: &mut dyn Host, window: WindowId) {
        self.window = Some(window);
        println!(
            "latency: {} runs of {SAMPLES} stimuli, about a minute; keep the window visible",
            CONFIGS.len() * 2
        );
        println!("stimulus to presented, ms. offset = presented - target (p50);");
        println!("reach = stimulus to the handler (p50).");
        println!("late = presented after target + interval/2; slipped = more than half an");
        println!("interval later than the run's best offset, that is a refresh missed.");
        println!(
            "{:<22} {:<5} {:>4} {:>7} {:>7} {:>7} {:>7} {:>7} {:>11} {:>11} {:>7}",
            "config",
            "stim",
            "n",
            "p50",
            "p90",
            "max",
            "offset",
            "reach",
            "late",
            "slipped",
            "dropped"
        );
        self.start_run(host);
    }

    fn start_run(&mut self, host: &mut dyn Host) {
        let config = &CONFIGS[self.run / 2];
        self.recs.lock().map(|mut r| r.clear()).ok();
        self.pending = None;
        self.reach.clear();
        self.sent = 0;
        self.active = false;
        self.slot.store(0, Ordering::Release);
        self.sender_done.store(false, Ordering::Release);
        if let Some(window) = self.window.and_then(|id| host.window(id)) {
            window.set_frame_lead(config.lead);
            window.set_display_sync(config.sync);
            if config.continuous {
                window.request_frame();
            }
        }
        host.set_timer(host.now() + SETTLE, T_START);
    }

    fn start_stimuli(&mut self, host: &mut dyn Host) {
        self.active = true;
        match stimulus_of(self.run) {
            Stimulus::Key => {
                let gap = self.gap_range();
                let delay = self.gap(gap.0, gap.1);
                host.set_timer(host.now() + delay, T_STIMULUS);
            }
            Stimulus::Wake => {
                let (lo, hi) = self.gap_range();
                let gaps: Vec<Duration> = (0..SAMPLES).map(|_| self.gap(lo, hi)).collect();
                let (waker, slot, done) = (
                    host.waker(),
                    Arc::clone(&self.slot),
                    Arc::clone(&self.sender_done),
                );
                thread::spawn(move || {
                    for gap in gaps {
                        thread::sleep(gap);
                        // keep the oldest stamp, as coalescing does.
                        let _ =
                            slot.compare_exchange(0, now_ns(), Ordering::AcqRel, Ordering::Acquire);
                        waker.wake();
                    }
                    thread::sleep(Duration::from_millis(50));
                    done.store(true, Ordering::Release);
                    waker.wake();
                });
            }
        }
    }

    pub fn on_timer(&mut self, host: &mut dyn Host, token: u64) {
        match token {
            T_START => self.start_stimuli(host),
            T_STIMULUS => {
                Self::post_key();
                self.sent += 1;
                if self.sent < SAMPLES {
                    let (lo, hi) = self.gap_range();
                    let delay = self.gap(lo, hi);
                    host.set_timer(host.now() + delay, T_STIMULUS);
                } else {
                    self.finish_stimuli(host);
                }
            }
            T_DRAIN => self.finish_run(host),
            _ => {}
        }
    }

    fn finish_stimuli(&mut self, host: &mut dyn Host) {
        self.active = false;
        host.set_timer(host.now() + DRAIN, T_DRAIN);
    }

    /// A key down, then its up, stamped now.
    fn post_key() {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let app = NSApplication::sharedApplication(mtm);
        let Some(window) = app.windows().firstObject() else {
            return;
        };
        let chars = NSString::from_str("a");
        for (kind, time) in [
            (NSEventType::KeyDown, CACurrentMediaTime()),
            (NSEventType::KeyUp, CACurrentMediaTime()),
        ] {
            let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
                kind,
                NSPoint::new(0.0, 0.0),
                NSEventModifierFlags::empty(),
                time,
                window.windowNumber(),
                None,
                &chars,
                &chars,
                false,
                0,
            );
            if let Some(event) = event {
                app.postEvent_atStart(&event, false);
            }
        }
    }

    pub fn on_wake(&mut self, host: &mut dyn Host) {
        let stamp = self.slot.swap(0, Ordering::AcqRel);
        if stamp != 0 && self.active {
            self.reach.push(host.now().as_nanos().saturating_sub(stamp));
            self.pending.get_or_insert(stamp);
            self.request(host);
        }
        if self.sender_done.load(Ordering::Acquire) && self.active {
            self.finish_stimuli(host);
        }
    }

    pub fn on_event(&mut self, host: &mut dyn Host, _window: WindowId, event: &Event) {
        if let Event::Key(key) = event
            && self.active
            && key.state == KeyState::Down
        {
            self.reach
                .push(host.now().as_nanos().saturating_sub(key.time.as_nanos()));
            self.pending.get_or_insert(key.time.as_nanos());
            self.request(host);
        }
    }

    fn request(&self, host: &mut dyn Host) {
        if let Some(window) = self.window.and_then(|id| host.window(id)) {
            window.request_frame();
        }
    }

    /// Draws the frame and records when it reaches the screen.
    pub fn on_frame(
        &mut self,
        demo: &Demo,
        host: &mut dyn Host,
        window: WindowId,
        frame: &FrameTime,
    ) {
        let stimulus = self.pending.take();
        let recs = Arc::clone(&self.recs);
        let (target, interval) = (frame.target, frame.interval);
        demo.draw(host, window, frame, |drawable| {
            on_presented(
                objc2::runtime::ProtocolObject::from_ref(drawable),
                move |presented| {
                    if let Ok(mut recs) = recs.lock() {
                        recs.push(Rec {
                            presented,
                            stimulus,
                            target,
                            interval,
                        });
                    }
                },
            );
        });
        if CONFIGS[self.run / 2].continuous && self.window.is_some() {
            self.request(host);
        }
    }

    fn finish_run(&mut self, host: &mut dyn Host) {
        let config = &CONFIGS[self.run / 2];
        let kind = if stimulus_of(self.run) == Stimulus::Wake {
            "wake"
        } else {
            "key"
        };
        let recs: Vec<Rec> = match self.recs.lock() {
            Ok(mut recs) => std::mem::take(&mut *recs),
            Err(_) => Vec::new(),
        };
        let mut lat: Vec<u64> = recs
            .iter()
            .filter_map(|r| Some(r.presented?.as_nanos().saturating_sub(r.stimulus?)))
            .collect();
        lat.sort_unstable();
        let missed = recs
            .iter()
            .filter(|r| {
                r.presented
                    .is_some_and(|p| p.as_nanos() > r.target.as_nanos() + r.interval / 2)
            })
            .count();
        let dropped = recs.iter().filter(|r| r.presented.is_none()).count();
        // the pipeline puts a frame on screen a fixed number of refreshes
        // after its target; a frame that slips is later than the run's
        // best offset by more than half an interval.
        let mut offsets: Vec<u64> = recs
            .iter()
            .filter_map(|r| Some(r.presented?.as_nanos().saturating_sub(r.target.as_nanos())))
            .collect();
        offsets.sort_unstable();
        let best = pct(&offsets, 0.1);
        let slipped = recs
            .iter()
            .filter(|r| {
                r.presented.is_some_and(|p| {
                    p.as_nanos().saturating_sub(r.target.as_nanos()) > best + r.interval / 2
                })
            })
            .count();
        self.reach.sort_unstable();
        let reach = pct(&self.reach, 0.5);
        let row = format!(
            "{:<22} {:<5} {:>4} {:>7.1} {:>7.1} {:>7.1} {:>7.1} {:>7.2} {:>5}/{:<5} {:>5}/{:<5} {:>7}",
            config.name,
            kind,
            lat.len(),
            ms(pct(&lat, 0.5)),
            ms(pct(&lat, 0.9)),
            ms(pct(&lat, 1.0)),
            ms(pct(&offsets, 0.5)),
            ms(reach),
            missed,
            recs.len(),
            slipped,
            recs.len(),
            dropped,
        );
        println!("{row}");
        self.run += 1;
        if self.run < CONFIGS.len() * 2 {
            self.start_run(host);
        } else {
            host.quit();
        }
    }
}

fn pct(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    let index = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[index]
}

#[allow(clippy::cast_precision_loss)]
fn ms(nanos: u64) -> f64 {
    nanos as f64 / 1e6
}
