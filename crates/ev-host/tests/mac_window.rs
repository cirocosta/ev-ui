//! Opens a real window and checks what only a real window shows: layer
//! sizes agree with the view, frames come only on request and of the right
//! kind, a late latch lands near its lead, the frame path allocates
//! nothing, external resize bursts wait for the clock, and
//! synthesized key, text and pointer events reach the handler as the
//! contract says. It has its own `main` because a window needs the process
//! main thread, which the default test harness does not give. It skips,
//! exiting 0, when there is no window server.
//!
//! Nothing here asserts a rate or a latency, because a loaded machine
//! fails those without a bug: a check asks for N frames and waits (up to
//! `MAX_POLLS` polls of 50 ms) for N deliveries, then asserts their count,
//! order and kinds; an idle period must deliver none. The rates, the
//! lead to the refresh target and the wake latency are measured by
//! `examples/host_demo.rs`.
//! The missing-clock coalescing check bounds callbacks from below by their
//! requested delay; machine load can increase that gap without failing it.

#[cfg(target_os = "macos")]
#[path = "mac_window/probes.rs"]
mod probes;

#[cfg(target_os = "macos")]
mod window_test {
    use std::cell::{Cell, RefCell};
    use std::thread;
    use std::time::Duration;

    use dispatch2::DispatchQueue;
    use ev_gauge::alloc::{Counting, thread_counts};
    use ev_host::mac::{is_confirmed_occluded, metal_layer, run};
    use ev_host::{
        Appearance, Command, Event, FrameKind, FrameTime, Handler, Host, KeyState, Modifiers, Rect,
        TextEvent, TextInput, Time, Waker, WindowId, WindowOptions,
    };
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSScreen};
    use objc2_foundation::NSSize;
    use objc2_metal::{MTLCreateSystemDefaultDevice, MTLDrawable};

    use super::probes::{self, Env};

    #[global_allocator]
    static ALLOC: Counting = Counting;

    /// Frames the free-running phase draws before it stops asking.
    const RUN_TARGET: u64 = 30;
    /// Polls of 50 ms a waiting step makes before it gives up.
    const MAX_POLLS: u32 = 200;
    const SETTLE: Duration = Duration::from_millis(50);
    const IDLE: Duration = Duration::from_millis(250);
    const POLL: Duration = Duration::from_millis(50);
    const TIMEOUT: Duration = Duration::from_secs(60);
    /// The frame lead the late-latch check runs with.
    const LEAD: Duration = Duration::from_millis(3);
    pub const PRIMARY_TITLE: &str = "ev-host mac_window";
    pub const WHEEL_PEER_TITLE: &str = "ev-host wheel peer";

    /// Everything the handler saw while recording.
    pub struct Logged {
        pub window: Option<WindowId>,
        pub event: Option<Event>,
        /// The layer's `presentsWithTransaction` when a frame arrived.
        pub tx: bool,
    }

    thread_local! {
        pub static LOG: RefCell<Vec<Logged>> = RefCell::new(Vec::with_capacity(4096));
        static FAILS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
        static RECORD: Cell<bool> = const { Cell::new(false) };
        /// What the handler does to the text input when text arrives.
        pub static REACT: Cell<React> = const { Cell::new(React::Off) };
    }

    /// A handler's reaction to a text event, run inside the dispatch.
    #[derive(Clone, Copy, PartialEq)]
    pub enum React {
        Off,
        EndInput,
        ReplaceInput,
    }

    pub fn fail(what: String) {
        FAILS.with(|f| f.borrow_mut().push(what));
    }

    pub fn log_len() -> usize {
        LOG.with(|log| log.borrow().len())
    }

    /// The events logged after `mark`.
    pub fn since(mark: usize) -> Vec<Event> {
        LOG.with(|log| {
            log.borrow()[mark..]
                .iter()
                .filter_map(|l| l.event.clone())
                .collect()
        })
    }

    pub fn frames_since(mark: usize) -> Vec<FrameTime> {
        since(mark)
            .into_iter()
            .filter_map(|e| match e {
                Event::Frame(f) => Some(f),
                _ => None,
            })
            .collect()
    }

    pub fn frame_modes_since(mark: usize) -> Vec<(FrameKind, bool)> {
        LOG.with(|log| {
            log.borrow()[mark..]
                .iter()
                .filter_map(|entry| match &entry.event {
                    Some(Event::Frame(frame)) => Some((frame.kind, entry.tx)),
                    _ => None,
                })
                .collect()
        })
    }

    pub fn frame_routes_since(mark: usize) -> Vec<(WindowId, FrameKind)> {
        LOG.with(|log| {
            log.borrow()[mark..]
                .iter()
                .filter_map(|entry| match (entry.window, &entry.event) {
                    (Some(id), Some(Event::Frame(frame))) => Some((id, frame.kind)),
                    _ => None,
                })
                .collect()
        })
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Phase {
        Running,
        Idle,
        OneFrame,
        Waking,
        Wheel,
        WheelIdle,
        WheelPeerOpening,
        WheelScope,
        WheelQuiet,
        WheelHide,
        WheelStale,
        WheelRequeued,
        Probing,
    }

    #[derive(Clone, Copy, Debug)]
    enum InputKind {
        Key,
        Commit,
        CommitReplacing,
        Compose,
        CancelCompose,
    }

    #[derive(Clone, Copy)]
    struct InputSample {
        after_frame: u64,
        event_time: Time,
        arrival_time: Time,
        allocations: u64,
        kind: InputKind,
        code: Option<u16>,
        state: Option<KeyState>,
        modifiers: Modifiers,
        text_bytes: usize,
    }

    struct Test {
        window: Option<WindowId>,
        wheel_peer: Option<WindowId>,
        phase: Phase,
        frames: u64,
        mark: u64,
        sizes_checked: bool,
        /// The drag and the scripted sweep may keep a larger drawable.
        resizing: bool,
        last_resize: Option<((f32, f32), f32)>,
        /// Allocation count at the end of the last frame callback.
        alloc_end: Option<u64>,
        alloc_gaps: u32,
        alloc_measured: u32,
        /// Where the gaps' allocations came from, for the failure message:
        /// the wide trap is armed as a callback returns and read when the
        /// next one starts.
        alloc_sites: Vec<String>,
        /// scalar diagnostics only: recording input must not allocate in a gap.
        input_samples: [Option<InputSample>; 128],
        input_samples_used: usize,
        input_samples_overflow: usize,
        /// Frames the handler still asks for after each frame.
        animate: u32,
        step: usize,
        /// Sizes the handler still sets, one per frame, in the sweep.
        sweep: u32,
        log_mark: usize,
        quit_requests: u32,
        /// Retries of the current polling step.
        polls: u32,
    }

    impl Test {
        fn sample_input(&mut self, host: &dyn Host, event: &Event) {
            if self.phase != Phase::Running {
                return;
            }
            let (kind, event_time, code, state, modifiers, text_bytes) = match event {
                Event::Key(key) => (
                    InputKind::Key,
                    key.time,
                    Some(key.code),
                    Some(key.state),
                    key.modifiers,
                    key.text.as_ref().map_or(0, String::len),
                ),
                Event::Text(text, time) => {
                    let (kind, bytes) = match text {
                        TextEvent::Commit(text) => (InputKind::Commit, text.len()),
                        TextEvent::CommitReplacing { text, .. } => {
                            (InputKind::CommitReplacing, text.len())
                        }
                        TextEvent::Compose { text, .. } => (InputKind::Compose, text.len()),
                        TextEvent::CancelCompose => (InputKind::CancelCompose, 0),
                    };
                    (kind, *time, None, None, Modifiers::NONE, bytes)
                }
                _ => return,
            };
            if let Some(slot) = self.input_samples.get_mut(self.input_samples_used) {
                *slot = Some(InputSample {
                    after_frame: self.frames,
                    event_time,
                    arrival_time: host.now(),
                    allocations: thread_counts().0,
                    kind,
                    code,
                    state,
                    modifiers,
                    text_bytes,
                });
                self.input_samples_used += 1;
            } else {
                self.input_samples_overflow += 1;
            }
        }

        fn request(&self, host: &mut dyn Host) {
            if let Some(window) = self.window.and_then(|id| host.window(id)) {
                window.request_frame();
            }
        }

        fn wheel_event(&self, host: &mut dyn Host, window: WindowId, event: &Event) -> bool {
            match event {
                Event::Scroll(_) if self.phase == Phase::WheelScope => {
                    if let Some(peer) = self.wheel_peer.and_then(|id| host.window(id)) {
                        peer.request_frame();
                    }
                    if self.window == Some(window) {
                        self.request(host);
                    }
                }
                Event::Scroll(_) if matches!(self.phase, Phase::Wheel | Phase::WheelHide) => {
                    self.request(host);
                }
                Event::Scroll(scroll)
                    if matches!(self.phase, Phase::WheelStale | Phase::WheelRequeued) =>
                {
                    self.request(host);
                    match (self.phase, scroll.phase) {
                        (Phase::WheelStale, ev_host::ScrollPhase::Changed) => {
                            probes::queue_resize_then_wheel_fallback(405.0, false);
                        }
                        (Phase::WheelRequeued, ev_host::ScrollPhase::Changed) => {
                            probes::queue_resize_then_wheel_fallback(410.0, true);
                        }
                        (Phase::WheelRequeued, ev_host::ScrollPhase::None) => {
                            probes::queue_resize_then_wheel_fallback(415.0, false);
                        }
                        _ => {}
                    }
                }
                Event::Frame(frame)
                    if self.phase == Phase::WheelStale && frame.kind == FrameKind::Resize =>
                {
                    // the obsolete callback must not consume this fresh demand.
                    self.request(host);
                }
                _ => return self.wheel_peer == Some(window),
            }
            true
        }

        fn open_wheel_peer(&mut self, host: &mut dyn Host) {
            let peer = host.open_window(WindowOptions {
                title: WHEEL_PEER_TITLE.into(),
                size: (240.0, 160.0),
                ..WindowOptions::default()
            });
            // the initial size alone should schedule the first frame.
            self.wheel_peer = Some(peer);
        }

        /// The viewport is always exact. Return whether the pool is exact too.
        fn check_sizes(
            &self,
            host: &mut dyn Host,
            event_size: (f32, f32),
            event_scale: f32,
        ) -> bool {
            let Some(window) = self.window.and_then(|id| host.window(id)) else {
                return false;
            };
            let (size, scale) = (window.size(), window.scale());
            let layer = metal_layer(window);
            check(
                size == event_size && (scale - event_scale).abs() < 1e-6,
                || {
                    format!(
                        "window reports {size:?} @{scale}, event said {event_size:?} @{event_scale}"
                    )
                },
            );
            let Some(layer) = layer else {
                check(false, || "no metal layer".into());
                return false;
            };
            let viewport = layer.bounds().size;
            check(
                viewport == NSSize::new(f64::from(size.0), f64::from(size.1)),
                || format!("layer bounds {viewport:?}, view {size:?}"),
            );
            let drawable = layer.drawableSize();
            let want = NSSize::new(
                f64::from(size.0 * scale).round(),
                f64::from(size.1 * scale).round(),
            );
            check(
                drawable == want
                    || (self.resizing
                        && drawable.width >= want.width
                        && drawable.height >= want.height),
                || format!("drawable {drawable:?}, viewport {want:?}"),
            );
            check(
                (layer.contentsScale() - f64::from(scale)).abs() < 1e-6,
                || format!("contentsScale {}, scale {scale}", layer.contentsScale()),
            );
            drawable == want
        }

        fn finish(&mut self, host: &mut dyn Host) {
            if let Some(id) = self.wheel_peer.take() {
                host.close_window(id);
            }
            if let Some(id) = self.window.take() {
                host.close_window(id);
            }
            host.quit();
        }

        fn react(&mut self, host: &mut dyn Host) {
            let react = REACT.with(Cell::get);
            if react == React::Off {
                return;
            }
            if react == React::ReplaceInput {
                self.text_input(host, "replaced", (1, 1));
            } else if let Some(w) = self.window_of(host) {
                w.set_text_input(None);
            }
        }

        fn window_of<'a>(&self, host: &'a mut dyn Host) -> Option<&'a mut dyn ev_host::Window> {
            self.window.and_then(|id| host.window(id))
        }

        /// Runs the current step again in 50 ms, up to `MAX_POLLS` times
        /// (the OS answers when it answers); false once the tries are
        /// used up.
        fn poll(&mut self, host: &mut dyn Host) -> bool {
            if self.polls >= MAX_POLLS {
                return false;
            }
            self.polls += 1;
            self.step -= 1;
            host.set_timer(host.now() + POLL, 100);
            true
        }

        /// Runs the next step soon; it polls for what this step started.
        fn wait(&mut self, host: &mut dyn Host) {
            self.polls = 0;
            host.set_timer(host.now() + POLL, 100);
        }

        fn awaiting_wheel_frame(&mut self, host: &mut dyn Host, ready: bool) -> bool {
            if ready || self.polls >= MAX_POLLS {
                return false;
            }
            self.polls += 1;
            host.set_timer(host.now() + POLL, 100);
            true
        }

        fn wheel_frames_arrived(&mut self, host: &mut dyn Host, want: &[FrameKind]) -> bool {
            let frames = frames_since(self.log_mark);
            if self.awaiting_wheel_frame(host, frames.len() >= want.len()) {
                return false;
            }
            check(
                frames.iter().map(|f| f.kind).eq(want.iter().copied()),
                || format!("wheel frames: {frames:?}, wanted {want:?}"),
            );
            true
        }

        /// Runs `probe` from the main queue, outside any callback, then
        /// wakes the handler for the next step.
        fn probe(host: &dyn Host, probe: impl FnOnce(&Env) + Send + 'static) {
            let waker: Waker = host.waker();
            DispatchQueue::main().exec_async(move || {
                match Env::new() {
                    Some(env) => probe(&env),
                    None => fail("no window to probe".into()),
                }
                waker.wake();
            });
        }

        fn text_input(&mut self, host: &mut dyn Host, text: &str, selection: (usize, usize)) {
            let input = TextInput {
                rect: Rect {
                    x: 10.0,
                    y: 10.0,
                    width: 2.0,
                    height: 16.0,
                },
                text: text.into(),
                selection,
            };
            if let Some(w) = self.window_of(host) {
                w.set_text_input(Some(input));
            }
        }

        // a flat script of steps, one arm each, reads better than helpers.
        #[allow(clippy::too_many_lines)]
        /// The steps after the basic phases. Each one checks what the
        /// previous one set going and starts the next; a probe step
        /// returns after queueing its block, and `wake` calls `step` again.
        fn step(&mut self, host: &mut dyn Host) {
            let n = self.step;
            self.step += 1;
            match n {
                // idle -> a request gives one immediate frame, at once.
                0 => {
                    RECORD.with(|r| r.set(true));
                    self.log_mark = log_len();
                    self.request(host);
                    self.wait(host);
                }
                1 => {
                    let frames = frames_since(self.log_mark);
                    if frames.is_empty() && self.poll(host) {
                        return;
                    }
                    check(
                        frames.len() == 1 && frames[0].kind == FrameKind::Immediate,
                        || format!("first request after idle: {frames:?}"),
                    );
                    if let Some(f) = frames.first() {
                        check(f.target > f.now, || {
                            format!("immediate target not ahead: {f:?}")
                        });
                    }
                    // then the clock: immediate first, clock frames after.
                    self.animate = 4;
                    self.log_mark = log_len();
                    self.request(host);
                    self.wait(host);
                }
                2 => {
                    let frames = frames_since(self.log_mark);
                    if frames.len() < 5 && self.poll(host) {
                        return;
                    }
                    let kinds: Vec<FrameKind> = frames.iter().map(|f| f.kind).collect();
                    let want = [
                        FrameKind::Immediate,
                        FrameKind::Clock,
                        FrameKind::Clock,
                        FrameKind::Clock,
                        FrameKind::Clock,
                    ];
                    check(kinds == want, || format!("animation kinds {kinds:?}"));
                    for f in frames.iter().filter(|f| f.kind == FrameKind::Clock) {
                        // a real refresh interval: between 240 Hz and 24 Hz.
                        check((4_000_000..=42_000_000).contains(&f.interval), || {
                            format!("interval {} ns", f.interval)
                        });
                        // whether the frame came before its target is how
                        // busy the machine is, not what the clock does
                    }
                    // late latch.
                    if let Some(w) = self.window_of(host) {
                        w.set_frame_lead(Some(LEAD));
                    }
                    self.animate = 40;
                    self.log_mark = log_len();
                    self.request(host);
                    self.wait(host);
                }
                3 => {
                    let clock = frames_since(self.log_mark)
                        .iter()
                        .filter(|f| f.kind == FrameKind::Clock)
                        .count();
                    if clock < 40 && self.poll(host) {
                        return;
                    }
                    let mut leads: Vec<u64> = frames_since(self.log_mark)
                        .iter()
                        .filter(|f| f.kind == FrameKind::Clock)
                        .map(|f| f.target.since(f.now).as_nanos().try_into().unwrap_or(0))
                        .collect();
                    leads.sort_unstable();
                    let median = leads.get(leads.len() / 2).copied().unwrap_or(0);
                    // how close the latch lands to its lead is a timing
                    // measure (host_demo); here the lead only has to be
                    // inside one refresh
                    let interval = frames_since(self.log_mark).last().map_or(0, |f| f.interval);
                    check(leads.len() >= 40 && median <= interval, || {
                        format!(
                            "lead median {median} ns of {} frames, interval {interval}",
                            leads.len()
                        )
                    });
                    if let Some(w) = self.window_of(host) {
                        w.set_frame_lead(None);
                    }
                    // sync off and on.
                    let mut layers = Vec::new();
                    if let Some(w) = self.window_of(host) {
                        w.set_display_sync(false);
                        layers.push(metal_layer(w).is_some_and(|l| !l.displaySyncEnabled()));
                        w.set_display_sync(true);
                        layers.push(metal_layer(w).is_some_and(|l| l.displaySyncEnabled()));
                    }
                    check(layers == [true, true], || {
                        format!("display sync: {layers:?}")
                    });
                    // Queue an immediate frame before the resize. The size
                    // change must defer that old frame as well.
                    self.log_mark = log_len();
                    self.request(host);
                    if let Some(mtm) = MainThreadMarker::new() {
                        let app = NSApplication::sharedApplication(mtm);
                        if let Some(window) = app.windows().firstObject() {
                            window.setContentSize(NSSize::new(380.0, 280.0));
                        }
                    }
                    let inside = log_len() - self.log_mark;
                    check(inside == 0, || {
                        format!("{inside} events inside the callback")
                    });
                    self.wait(host);
                }
                4 => {
                    let events = since(self.log_mark);
                    let frame_seen = events
                        .iter()
                        .any(|e| matches!(e, Event::Frame(f) if f.kind == FrameKind::Clock));
                    if !frame_seen && self.poll(host) {
                        return;
                    }
                    let shape: Vec<&str> = events
                        .iter()
                        .filter_map(|e| match e {
                            Event::Resized { .. } => Some("resized"),
                            Event::Frame(f) if f.kind == FrameKind::Clock => Some("clock"),
                            _ => None,
                        })
                        .collect();
                    check(shape == ["resized", "clock"], || {
                        format!("queued resize: {shape:?}")
                    });
                    let frames = frames_since(self.log_mark);
                    check(
                        frames.len() == 1 && frames[0].kind == FrameKind::Clock,
                        || format!("queued resize frames: {frames:?}"),
                    );
                    let tx = LOG.with(|l| {
                        l.borrow()[self.log_mark..]
                            .iter()
                            .any(|x| matches!(x.event, Some(Event::Frame(_))) && x.tx)
                    });
                    check(!tx, || "non-live resize used a transaction frame".into());
                    let off = self
                        .window_of(host)
                        .and_then(metal_layer)
                        .is_some_and(|l| !l.presentsWithTransaction());
                    check(off, || "presentsWithTransaction stayed on".into());
                    self.log_mark = log_len();
                    Self::probe(host, probes::plain_resize);
                }
                5 => {
                    let frames = frames_since(self.log_mark);
                    if frames.is_empty() && self.poll(host) {
                        return;
                    }
                    check(
                        frames.len() == 1 && frames[0].kind == FrameKind::Clock,
                        || format!("external resize burst frame: {frames:?}"),
                    );
                    self.log_mark = log_len();
                    self.resizing = true;
                    Self::probe(host, |env| {
                        probes::hidden_resize(env);
                        probes::pending_resize_then_hide(env);
                        probes::live_resize_start(env);
                    });
                }
                6 => {
                    let frames = frame_modes_since(self.log_mark);
                    if frames.last() != Some(&(FrameKind::Clock, false)) && self.poll(host) {
                        return;
                    }
                    check(frames.last() == Some(&(FrameKind::Clock, false)), || {
                        format!("live resize did not draw on the clock: {frames:?}")
                    });
                    // refine the held size on demand, without a new size event.
                    self.log_mark = log_len();
                    self.request(host);
                    self.wait(host);
                }
                7 => {
                    let frames = frame_modes_since(self.log_mark);
                    if frames.is_empty() && self.poll(host) {
                        return;
                    }
                    check(frames == [(FrameKind::Clock, false)], || {
                        format!("held-size redraw: {frames:?}")
                    });
                    check(
                        !since(self.log_mark)
                            .iter()
                            .any(|e| matches!(e, Event::Resized { .. })),
                        || "the held-size redraw reported a resize".into(),
                    );
                    self.log_mark = log_len();
                    host.set_timer(host.now() + IDLE, 100);
                }
                8 => {
                    let frames = frames_since(self.log_mark);
                    check(frames.is_empty(), || {
                        format!("frames during an idle hold: {frames:?}")
                    });
                    self.log_mark = log_len();
                    self.polls = 0;
                    self.resizing = false;
                    Self::probe(host, probes::live_resize_move_and_end);
                }
                9 => {
                    let frames = frame_modes_since(self.log_mark);
                    if frames.is_empty() && self.poll(host) {
                        return;
                    }
                    check(frames == [(FrameKind::Clock, false)], || {
                        format!("frames on resize and release: {frames:?}")
                    });
                    let off = self
                        .window_of(host)
                        .and_then(metal_layer)
                        .is_some_and(|l| !l.presentsWithTransaction());
                    check(off, || {
                        "presentsWithTransaction stayed on after the resize".into()
                    });
                    Self::probe(host, probes::pointer_time);
                }
                // keys with the input method off.
                10 => Self::probe(host, |env| {
                    probes::plain_keys(env);
                    probes::flags_changed_unnamed_key(env);
                    probes::accessibility_group(env);
                }),
                11 => {
                    let mark = log_len();
                    if let Some(w) = self.window_of(host) {
                        probes::retained_semantic_actions(w);
                        w.set_semantics(Some(std::sync::Arc::new(probes::semantic_snapshot())));
                    }
                    Self::probe(host, move |env| {
                        // actions posted inside the callback have now drained.
                        check(
                            !since(mark)
                                .iter()
                                .any(|e| matches!(e, Event::Semantic { .. })),
                            || {
                                format!(
                                    "stale accessibility actions reached the handler {:?}",
                                    since(mark)
                                )
                            },
                        );
                        probes::semantic_elements(env);
                        probes::command_key_up(env);
                    });
                }
                // the input method on.
                12 => {
                    if let Some(w) = self.window_of(host) {
                        w.set_semantics(None);
                    }
                    self.text_input(host, "hello", (4, 1));
                    Self::probe(host, |env| probes::selection_range(env, (1, 3)));
                }
                13 => {
                    self.text_input(host, "hello", (9, 2));
                    Self::probe(host, |env| probes::selection_range(env, (2, 3)));
                }
                14 => {
                    self.text_input(host, "hello world", (0, 0));
                    Self::probe(host, probes::marked_replacement);
                }
                15 => Self::probe(host, probes::arrow_is_a_key),
                16 => Self::probe(host, probes::consumed_letter),
                17 => {
                    // text input off while the key is still down.
                    if let Some(w) = self.window_of(host) {
                        w.set_text_input(None);
                    }
                    Self::probe(host, probes::press_after_lost_up);
                }
                // a program that resizes its own window every frame
                18 => {
                    self.log_mark = log_len();
                    self.resizing = true;
                    // Two requests in one callback exercise the pool even
                    // when the display clock is slow during the sweep.
                    if let Some(w) = self.window_of(host)
                        && let Some(layer) = metal_layer(w)
                    {
                        w.set_size(440., 300.);
                        let before = layer.drawableSize();
                        w.set_size(400., 260.);
                        let after = layer.drawableSize();
                        let (width, height) = w.size();
                        check(
                            before == after
                                && after.width > f64::from(width * w.scale())
                                && after.height > f64::from(height * w.scale()),
                            || {
                                format!(
                                    "no spare pixels in the resized pool {before:?} -> {after:?}"
                                )
                            },
                        );
                    } else {
                        fail("missing layer for the programmatic resize burst".into());
                    }
                    self.sweep = 40;
                    self.request(host);
                    self.wait(host);
                }
                19 => {
                    // a starved drawable queue would stall the sweep for
                    // good, which the poll limit catches; how long each
                    // frame takes is not asserted
                    if self.sweep > 0 && self.poll(host) {
                        return;
                    }
                    let settled = self
                        .last_resize
                        .is_some_and(|(size, scale)| self.check_sizes(host, size, scale));
                    if !settled && self.poll(host) {
                        return;
                    }
                    check(settled, || "spare drawable pixels after the sweep".into());
                    self.resizing = false;
                    let frames = frames_since(self.log_mark);
                    self.sweep = 0;
                    check(frames.len() >= 40, || {
                        format!("{} frames for 40 sizes", frames.len())
                    });
                    // handlers that change the text input from inside a text event.
                    self.text_input(host, "hello", (0, 0));
                    Self::probe(host, probes::commit_ends_input);
                }
                20 => {
                    self.text_input(host, "hello", (0, 0));
                    Self::probe(host, probes::compose_changes_input);
                }
                21 => {
                    self.text_input(host, "hello", (0, 0));
                    Self::probe(host, probes::cancel_and_insert_end_input);
                }
                // a second launch asks the running app to come forward
                22 => {
                    if let Some(w) = self.window_of(host) {
                        w.minimize();
                    }
                    self.wait(host);
                }
                23 => {
                    let hidden = self.window_of(host).is_some_and(is_confirmed_occluded);
                    if !hidden && self.poll(host) {
                        return;
                    }
                    check(hidden, || "the window did not minimize".into());
                    host.activate();
                    self.wait(host);
                }
                24 => {
                    let up = self
                        .window_of(host)
                        .is_some_and(|w| w.is_visible() && w.is_focused());
                    if !up && self.poll(host) {
                        return;
                    }
                    check(up, || "activate left the window hidden or not key".into());
                    if let Some(w) = self.window_of(host) {
                        check(!is_confirmed_occluded(w), || {
                            "the revealed window still suppresses presentation".into()
                        });
                        w.set_traffic_lights((20.0, 24.0));
                        w.set_appearance(Appearance::Dark);
                    }
                    Self::probe(host, probes::traffic_lights_stay);
                }
                25 => {
                    Self::probe(host, |env| probes::appearance_is_forced(env, true));
                }
                26 => {
                    if let Some(w) = self.window_of(host) {
                        w.set_appearance(Appearance::Light);
                    }
                    Self::probe(host, |env| probes::appearance_is_forced(env, false));
                }
                27 => {
                    Self::probe(host, |env| {
                        probes::application_menu(env);
                        probes::terminate_later(env);
                    });
                }
                28 => {
                    if self.quit_requests < 1 && self.poll(host) {
                        return;
                    }
                    check(self.quit_requests == 1, || {
                        format!(
                            "direct delegate: {} QuitRequested commands, wanted 1",
                            self.quit_requests
                        )
                    });
                    Self::probe(host, probes::no_clock_resize);
                }
                29 => {
                    self.log_mark = log_len();
                    self.animate = 1;
                    self.request(host);
                    self.wait(host);
                }
                30 => {
                    let frames = frames_since(self.log_mark);
                    if frames.len() < 2 && self.poll(host) {
                        return;
                    }
                    check(frames.len() == 2, || {
                        format!("no-clock follow-up: {} frames, wanted 2", frames.len())
                    });
                    check(
                        frames.iter().all(|f| f.kind == FrameKind::Immediate),
                        || format!("no-clock follow-up kinds: {frames:?}"),
                    );
                    self.log_mark = log_len();
                    self.request(host);
                    self.wait(host);
                }
                31 => {
                    let frames = frames_since(self.log_mark);
                    if frames.is_empty() && self.poll(host) {
                        return;
                    }
                    check(
                        frames.len() == 1 && frames[0].kind == FrameKind::Immediate,
                        || format!("no-clock later request: {frames:?}"),
                    );
                    self.log_mark = log_len();
                    self.wait(host);
                }
                32 => {
                    check(frames_since(self.log_mark).is_empty(), || {
                        "no-clock fallback drew without a request".into()
                    });
                    self.log_mark = log_len();
                    // finite even with a broken synchronous fallback: the
                    // timer must interrupt before all these requests drain.
                    self.animate = 10_000;
                    self.request(host);
                    Self::probe(host, probes::no_clock_resize_burst);
                }
                33 => {
                    self.wait(host);
                }
                34 => {
                    let events = since(self.log_mark);
                    let from = events
                        .iter()
                        .rposition(|e| matches!(e, Event::Frame(f) if f.kind == FrameKind::Resize))
                        .map_or(0, |at| at + 1);
                    let frames: Vec<_> = events[from..]
                        .iter()
                        .filter_map(|e| match e {
                            Event::Frame(f) if f.kind == FrameKind::Immediate => Some(*f),
                            _ => None,
                        })
                        .collect();
                    if frames.len() < 2 && self.poll(host) {
                        return;
                    }
                    check(self.animate > 0, || {
                        "no-clock animation drained before its stop timer".into()
                    });
                    self.animate = 0;
                    check(frames.len() >= 2, || {
                        "no-clock animation did not progress".into()
                    });
                    for pair in frames.windows(2) {
                        let gap = pair[1].now.since(pair[0].now);
                        let interval = Duration::from_nanos(pair[0].interval);
                        check(gap + Duration::from_millis(1) >= interval, || {
                            format!(
                                "parallel no-clock callbacks: gap {gap:?}, interval {interval:?}"
                            )
                        });
                    }
                    self.log_mark = log_len();
                    self.wait(host);
                }
                35 => {
                    // the final requested frame may land after the stop.
                    let frames = frames_since(self.log_mark);
                    if frames.is_empty() && self.poll(host) {
                        return;
                    }
                    check(frames.len() == 1, || {
                        format!("no-clock animation's final requested frame: {frames:?}")
                    });
                    self.log_mark = log_len();
                    self.wait(host);
                }
                36 => {
                    check(frames_since(self.log_mark).is_empty(), || {
                        "no-clock animation kept drawing after its stop".into()
                    });
                    self.wait(host);
                }
                37 => Self::probe(host, probes::quit_key),
                38 => {
                    if self.quit_requests < 2 && self.poll(host) {
                        return;
                    }
                    check(self.quit_requests == 2, || {
                        format!(
                            "Cmd-Q: {} QuitRequested commands, wanted 2",
                            self.quit_requests
                        )
                    });
                    self.finish(host);
                }
                _ => self.finish(host),
            }
        }
    }

    fn check(ok: bool, what: impl FnOnce() -> String) {
        if !ok {
            fail(what());
        }
    }

    fn record_event(host: &mut dyn Host, window: WindowId, event: &Event) {
        if !RECORD.with(Cell::get) {
            return;
        }
        let tx = matches!(event, Event::Frame(_))
            && host
                .window(window)
                .and_then(metal_layer)
                .is_some_and(|l| l.presentsWithTransaction());
        LOG.with(|log| {
            log.borrow_mut().push(Logged {
                window: Some(window),
                event: Some(event.clone()),
                tx,
            });
        });
    }

    impl Handler for Test {
        fn start(&mut self, host: &mut dyn Host) {
            let id = host.open_window(WindowOptions {
                title: PRIMARY_TITLE.into(),
                size: (400.0, 300.0),
                ..WindowOptions::default()
            });
            self.window = Some(id);
            if let Some(layer) = host.window(id).and_then(metal_layer) {
                layer.setDevice(MTLCreateSystemDefaultDevice().as_deref());
            }
            self.request(host);
            host.set_timer(host.now() + TIMEOUT, 99);
        }

        fn event(&mut self, host: &mut dyn Host, window: WindowId, event: Event) {
            self.sample_input(host, &event);
            if let Event::Frame(_) = event {
                self.frames += 1;
                if self.phase == Phase::Running {
                    // the allocation counter between frame callbacks sees
                    // the host's own path: the link tick, the post, the
                    // dispatch. Frames 8 to 24 are steady state.
                    let now = thread_counts().0;
                    let traces = ev_gauge::alloc::take_trace();
                    if let (Some(end), true) = (self.alloc_end, (8..24).contains(&self.frames)) {
                        self.alloc_measured += 1;
                        // objc2 checks the encoding of every message it sends
                        // in a debug build (`verify_method_signature`), and
                        // that parse allocates. AppKit asks for the cursor
                        // rects (`resetCursorRects`) whenever it likes, so
                        // such a gap comes and goes with the machine's load;
                        // a release build does not make it. Every other
                        // allocation between two callbacks is ours.
                        let ours: Vec<&String> = traces
                            .iter()
                            .filter(|t| !t.contains("verify_method_signature"))
                            .collect();
                        let missed = now - end != traces.len() as u64;
                        if !ours.is_empty() || missed {
                            self.alloc_gaps += 1;
                            self.alloc_sites.push(format!(
                                "gap {} -> {}: allocation counts {end}..{now}",
                                self.frames - 1,
                                self.frames
                            ));
                            if missed {
                                self.alloc_sites.push(format!(
                                    "{} allocations, {} traced",
                                    now - end,
                                    traces.len()
                                ));
                            }
                            self.alloc_sites.extend(ours.into_iter().cloned());
                        }
                    }
                    if self.frames >= RUN_TARGET {
                        // enough frames: stop asking, and move on once
                        // this callback returns
                        host.set_timer(host.now(), 1);
                        return;
                    }
                    self.request(host);
                    ev_gauge::alloc::arm_trace();
                    self.alloc_end = Some(thread_counts().0);
                    return;
                }
            }
            if let Event::Text(..) = event {
                self.react(host);
            }
            record_event(host, window, &event);
            if self.wheel_event(host, window, &event) {
                return;
            }
            if self.phase == Phase::Probing
                && matches!(event, Event::Frame(_))
                && let Some((size, scale)) = self.last_resize
            {
                self.check_sizes(host, size, scale);
            }
            match event {
                Event::Resized { size, scale } => {
                    self.last_resize = Some((size, scale));
                    if !self.sizes_checked {
                        check(size == (400.0, 300.0), || {
                            format!("content size {size:?}, wanted 400x300")
                        });
                        self.check_sizes(host, size, scale);
                        self.sizes_checked = true;
                    }
                    if self.phase == Phase::Probing {
                        // The real UI requests a frame on every size event.
                        self.request(host);
                    }
                }
                Event::Frame(_) if self.sweep > 0 => {
                    self.sweep -= 1;
                    let k = f32::from(u8::try_from(self.sweep % 20).unwrap_or(0));
                    let width = 300.0 + 6.0 * k;
                    if let Some(w) = self.window_of(host) {
                        // what a renderer does: take the frame's drawable
                        // (this blocks when both are still in flight) and
                        // present it
                        if let Some(drawable) = metal_layer(w).and_then(|l| l.nextDrawable()) {
                            drawable.present();
                        }
                        w.set_size(width, 240.0 + 3.0 * k);
                    }
                    self.request(host);
                }
                Event::Frame(_) if self.animate > 0 => {
                    self.animate -= 1;
                    self.request(host);
                }
                _ => {}
            }
        }

        fn wake(&mut self, host: &mut dyn Host) {
            match self.phase {
                Phase::Waking => {
                    self.phase = Phase::Wheel;
                    self.polls = 0;
                    RECORD.with(|record| record.set(true));
                    self.log_mark = log_len();
                    Self::probe(host, probes::overdue_wheel_burst);
                }
                Phase::Wheel => {
                    if !self.wheel_frames_arrived(host, &[FrameKind::Immediate, FrameKind::Clock]) {
                        return;
                    }
                    self.phase = Phase::WheelIdle;
                    self.log_mark = log_len();
                    host.set_timer(host.now() + IDLE, 100);
                }
                Phase::WheelIdle => {
                    check(frames_since(self.log_mark).is_empty(), || {
                        "the display link kept drawing after the final wheel frame".into()
                    });
                    self.phase = Phase::WheelPeerOpening;
                    self.log_mark = log_len();
                    self.open_wheel_peer(host);
                    self.wait(host);
                }
                Phase::WheelPeerOpening => {
                    let primary = self.window.expect("the primary window");
                    let peer = self.wheel_peer.expect("the peer window");
                    let mut startup = frame_routes_since(self.log_mark);
                    startup.retain(|&(id, _)| id == peer);
                    if self.awaiting_wheel_frame(host, !startup.is_empty()) {
                        return;
                    }
                    check(startup == [(peer, FrameKind::Clock)], || {
                        format!("expected one startup tick for the peer, got {startup:?}")
                    });
                    self.phase = Phase::WheelScope;
                    self.log_mark = log_len();
                    self.polls = 0;
                    Self::probe(host, move |env| {
                        probes::wheel_frame_scope(env, primary, peer);
                    });
                }
                Phase::WheelScope => {
                    let primary = self.window.expect("the primary window");
                    let peer = self.wheel_peer.expect("the peer window");
                    let frames = frame_routes_since(self.log_mark);
                    if self.awaiting_wheel_frame(host, frames.len() >= 5) {
                        return;
                    }
                    check(
                        frames
                            == [
                                (peer, FrameKind::Immediate),
                                (peer, FrameKind::Immediate),
                                (primary, FrameKind::Immediate),
                                (peer, FrameKind::Immediate),
                                (primary, FrameKind::Clock),
                            ],
                        || format!("cross-window wheel frames: {frames:?}"),
                    );
                    self.phase = Phase::WheelQuiet;
                    self.log_mark = log_len();
                    host.set_timer(host.now() + IDLE, 100);
                }
                Phase::WheelQuiet => {
                    check(frames_since(self.log_mark).is_empty(), || {
                        "a wheel window kept drawing without demand".into()
                    });
                    if let Some(id) = self.wheel_peer.take() {
                        host.close_window(id);
                    }
                    self.phase = Phase::WheelHide;
                    Self::probe(host, probes::pending_wheel_then_hide_during_live_resize);
                }
                Phase::WheelHide => {
                    self.phase = Phase::WheelStale;
                    self.log_mark = log_len();
                    self.polls = 0;
                    Self::probe(host, |env| {
                        probes::stale_wheel_fallback(env, &[FrameKind::Resize]);
                    });
                }
                Phase::WheelStale => {
                    let want = [FrameKind::Immediate, FrameKind::Resize, FrameKind::Clock];
                    if !self.wheel_frames_arrived(host, &want) {
                        return;
                    }
                    self.phase = Phase::WheelRequeued;
                    Self::probe(host, |env| {
                        probes::stale_wheel_fallback(env, &[FrameKind::Resize, FrameKind::Resize]);
                    });
                }
                Phase::WheelRequeued => {
                    self.phase = Phase::Probing;
                    self.step(host);
                }
                Phase::Probing => self.step(host),
                _ => {}
            }
        }

        fn command(&mut self, host: &mut dyn Host, command: Command) {
            if command == Command::QuitRequested {
                // the test says no: the answer to the system is "cancel".
                self.quit_requests += 1;
                let mode = objc2_core_foundation::CFRunLoop::current()
                    .and_then(|loop_| loop_.current_mode())
                    .map(|mode| {
                        <_ as AsRef<objc2_foundation::NSString>>::as_ref(&*mode).to_string()
                    });
                eprintln!("QuitRequested #{} mode: {mode:?}", self.quit_requests);
                if self.quit_requests == 2 {
                    check(mode.as_deref() == Some("NSModalPanelRunLoopMode"), || {
                        format!("real AppKit terminate delivered in {mode:?}")
                    });
                }
                return;
            }
            let Command::Timer(token) = command else {
                return;
            };
            match token {
                // the frames flowed on request; none is pending now.
                1 => {
                    // measurement has ended; formatting cannot enter a sampled gap.
                    eprintln!(
                        "running input samples: {}, overflow: {}",
                        self.input_samples_used, self.input_samples_overflow
                    );
                    for sample in self.input_samples.iter().flatten() {
                        eprintln!(
                            "input after_frame={} event_time={:?} arrival_time={:?} allocations={} kind={:?} code={:?} state={:?} modifiers={:?} text_bytes={}",
                            sample.after_frame,
                            sample.event_time,
                            sample.arrival_time,
                            sample.allocations,
                            sample.kind,
                            sample.code,
                            sample.state,
                            sample.modifiers,
                            sample.text_bytes
                        );
                    }
                    let (gaps, measured) = (self.alloc_gaps, self.alloc_measured);
                    check(measured >= 8, || format!("only {measured} frames measured"));
                    // a per-frame allocation would show in every gap
                    check(gaps == 0, || {
                        format!(
                            "{gaps} of {measured} frames allocated between callbacks:\n{}",
                            self.alloc_sites.join("\n--\n")
                        )
                    });
                    self.phase = Phase::Idle;
                    host.set_timer(host.now() + SETTLE, 2);
                }
                // the frame already in flight has landed: nothing more may come.
                2 => {
                    self.mark = self.frames;
                    host.set_timer(host.now() + IDLE, 3);
                }
                3 => {
                    let extra = self.frames - self.mark;
                    check(extra == 0, || format!("{extra} frames while idle"));
                    self.phase = Phase::OneFrame;
                    self.request(host);
                    self.polls = 0;
                    host.set_timer(host.now() + POLL, 4);
                }
                4 => {
                    let extra = self.frames - self.mark;
                    if extra == 0 && self.polls < MAX_POLLS {
                        self.polls += 1;
                        host.set_timer(host.now() + POLL, 4);
                        return;
                    }
                    check(extra == 1, || format!("{extra} frames after one request"));
                    self.phase = Phase::Waking;
                    let waker = host.waker();
                    thread::spawn(move || waker.wake());
                }
                100 => self.wake(host),
                99 => {
                    check(false, || format!("timed out in phase {}", self.phase as u8));
                    self.finish(host);
                }
                _ => {}
            }
        }
    }

    pub fn main() {
        let Some(mtm) = MainThreadMarker::new() else {
            println!("skip: not on the main thread");
            return;
        };
        if NSScreen::screens(mtm).is_empty() {
            println!("skip: no window server (NSScreen.screens is empty)");
            return;
        }
        if MTLCreateSystemDefaultDevice().is_none() {
            println!("skip: no Metal device");
            return;
        }
        run(Test {
            window: None,
            wheel_peer: None,
            phase: Phase::Running,
            frames: 0,
            mark: 0,
            sizes_checked: false,
            resizing: false,
            last_resize: None,
            alloc_end: None,
            alloc_gaps: 0,
            alloc_measured: 0,
            alloc_sites: Vec::new(),
            input_samples: [None; 128],
            input_samples_used: 0,
            input_samples_overflow: 0,
            animate: 0,
            step: 0,
            sweep: 0,
            log_mark: 0,
            quit_requests: 0,
            polls: 0,
        });
        let failures = FAILS.with(|f| f.borrow().clone());
        if failures.is_empty() {
            println!("ok");
        } else {
            for failure in &failures {
                eprintln!("FAIL: {failure}");
            }
            std::process::exit(1);
        }
    }
}

#[cfg(target_os = "macos")]
use window_test::{LOG, REACT, React, fail, log_len, since};

#[cfg(target_os = "macos")]
fn main() {
    window_test::main();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("skip: macOS only");
}
