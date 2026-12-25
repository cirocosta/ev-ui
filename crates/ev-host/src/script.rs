//! The scripted host: runs a [`Handler`] with a virtual clock and fake
//! windows, no OS and no threads of its own, so tests are deterministic
//! and run on Linux.
//!
//! Contract: nothing happens unless the test makes it happen. Time moves
//! only through [`Script::advance`] and [`Script::frame`]; a frame arrives
//! only if the window asked for one; a wake arrives only through
//! [`Script::wake_pending`]. Like the real host, it delivers events that
//! the handler causes (the first `Resized` and `Focus` of a new window,
//! `Visibility` after a minimize, `Resized` after a full-screen toggle)
//! after the current callback returns, never inside it, and a `Resized`
//! requests a frame.
//!
//! A normal request while idle delivers a [`FrameKind::Immediate`] frame
//! without moving the virtual clock. A visible window can start with a
//! [`FrameKind::Clock`] frame via [`Window::request_clock_frame`]. It and
//! each follow-up frame arrive one refresh interval later, with `target`
//! one interval after `now`. [`Script::resize`] mimics a live resize. The
//! script ignores `frame_lead` and `set_display_sync` beyond recording
//! them.

use std::any::Any;
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use crate::event::{Event, FrameKind, FrameTime};
use crate::types::{Appearance, Command, Cursor, Menu, TextInput, Time, WindowId, WindowOptions};
use crate::waker::Waker;
use crate::{Handler, Host, Window};

/// 120 Hz, in nanoseconds.
const DEFAULT_INTERVAL: u64 = 8_333_333;
/// The scale fake windows report.
const SCALE: f32 = 2.0;
/// The content size of a fake window in full screen.
const SCREEN_SIZE: (f32, f32) = (1512.0, 982.0);

/// A fake window. Its state is what the handler last set, readable by tests.
#[derive(Debug)]
// independent window flags, not a state machine.
#[allow(clippy::struct_excessive_bools)]
pub struct ScriptWindow {
    size: (f32, f32),
    scale: f32,
    title: String,
    cursor: Cursor,
    text_input: Option<TextInput>,
    marked_range: Option<(usize, usize)>,
    text_input_sets: u32,
    semantics: Option<Arc<crate::Semantics>>,
    semantics_sets: u32,
    announcements: Vec<String>,
    composition_ends: u32,
    composition_ended: bool,
    focused: bool,
    visible: bool,
    frame_requested: bool,
    requests_coalesced: bool,
    current_coalesced: Option<bool>,
    /// The last frame asked for another or the window requested a tick.
    clock_running: bool,
    minimized: bool,
    fullscreen: bool,
    windowed_size: (f32, f32),
    display_sync: bool,
    frame_lead: Option<Duration>,
    drags: u32,
    double_clicks: u32,
    traffic_lights: Option<(f32, f32)>,
    window_appearance: Option<Appearance>,
    frames: u64,
    /// Events the window caused through the `Window` trait, which has no
    /// access to the host's queue; the script collects them after each
    /// callback.
    outbox: Vec<Event>,
    /// What the handler asked of secure event input, and whether it is
    /// on now: the system's switch is process-global, so it is counted.
    secure_wanted: bool,
    secure_on: bool,
    secure: Arc<SecureCount>,
}

/// How often the scripted host switched secure event input on and off.
#[derive(Debug, Default)]
pub struct SecureCount {
    enables: AtomicU32,
    disables: AtomicU32,
}

impl SecureCount {
    /// Switches to on.
    pub fn enables(&self) -> u32 {
        self.enables.load(Ordering::Relaxed)
    }

    /// Switches to off.
    pub fn disables(&self) -> u32 {
        self.disables.load(Ordering::Relaxed)
    }

    /// Whether it is on now: more switches on than off.
    pub fn active(&self) -> bool {
        self.enables() > self.disables()
    }
}

impl ScriptWindow {
    /// Brings the system's switch in line with the window: on while the
    /// handler wants it and the window is key.
    fn sync_secure(&mut self) {
        let want = self.secure_wanted && self.focused;
        if want != self.secure_on {
            self.secure_on = want;
            let count = if want {
                &self.secure.enables
            } else {
                &self.secure.disables
            };
            count.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The title the handler set.
    pub fn title(&self) -> &str {
        &self.title
    }

    /// The cursor the handler set.
    pub fn cursor(&self) -> Cursor {
        self.cursor
    }

    /// The input method description the handler set, if enabled.
    pub fn text_input(&self) -> Option<&TextInput> {
        self.text_input.as_ref()
    }

    /// the accepted marked range in UTF-16 units of the current description.
    pub fn marked_range(&self) -> Option<(usize, usize)> {
        self.marked_range
    }

    /// The screen reader snapshot the handler last set.
    pub fn semantics(&self) -> Option<&Arc<crate::Semantics>> {
        self.semantics.as_ref()
    }

    /// What the snapshots set so far asked to say, in order.
    pub fn announcements(&self) -> &[String] {
        &self.announcements
    }

    /// How many times the handler called `set_semantics`.
    pub fn semantics_updates(&self) -> u32 {
        self.semantics_sets
    }

    /// How many times the handler called `set_text_input`.
    pub fn text_input_updates(&self) -> u32 {
        self.text_input_sets
    }

    /// How many times the handler called `end_composition`.
    pub fn composition_ends(&self) -> u32 {
        self.composition_ends
    }

    /// Whether a frame is requested and not yet delivered.
    pub fn frame_requested(&self) -> bool {
        self.frame_requested
    }

    /// Whether the handler minimized the window.
    pub fn is_minimized(&self) -> bool {
        self.minimized
    }

    /// Whether the handler toggled full screen an odd number of times.
    pub fn is_fullscreen(&self) -> bool {
        self.fullscreen
    }

    /// Whether vertical sync is on; true until the handler turns it off.
    pub fn display_sync(&self) -> bool {
        self.display_sync
    }

    /// The frame lead the window was opened with or the handler set.
    pub fn frame_lead(&self) -> Option<Duration> {
        self.frame_lead
    }

    /// How many times the handler called `start_drag`.
    pub fn drags_started(&self) -> u32 {
        self.drags
    }

    /// How many times the handler called `titlebar_double_click`.
    pub fn double_clicks(&self) -> u32 {
        self.double_clicks
    }

    /// Where the handler put the traffic lights, if it did.
    pub fn traffic_lights(&self) -> Option<(f32, f32)> {
        self.traffic_lights
    }

    /// The appearance the handler forced on the window, if it did.
    pub fn window_appearance(&self) -> Option<Appearance> {
        self.window_appearance
    }
}

impl Window for ScriptWindow {
    fn size(&self) -> (f32, f32) {
        self.size
    }

    fn scale(&self) -> f32 {
        self.scale
    }

    fn set_title(&mut self, title: &str) {
        title.clone_into(&mut self.title);
    }

    fn set_size(&mut self, width: f32, height: f32) {
        // the real window reports what the system made of the size; the
        // script takes it as it is
        self.size = (width.max(0.0), height.max(0.0));
        self.request_frame();
        self.outbox.push(Event::Resized {
            size: self.size,
            scale: self.scale,
        });
    }

    fn request_frame(&mut self) {
        self.requests_coalesced = std::mem::replace(&mut self.frame_requested, true);
    }

    fn request_clock_frame(&mut self) {
        if !self.frame_requested && self.is_visible() {
            self.clock_running = true;
        }
        self.request_frame();
    }

    fn frame_requests_coalesced(&self) -> Option<bool> {
        self.current_coalesced
    }

    fn set_cursor(&mut self, cursor: Cursor) {
        self.cursor = cursor;
    }

    fn set_text_input(&mut self, input: Option<TextInput>) {
        self.text_input_sets += 1;
        if input.is_none() {
            self.composition_ended = false;
        }
        self.text_input = input;
        self.marked_range = None;
    }

    fn set_text_input_with_mark(&mut self, input: TextInput, mark: Option<(usize, usize)>) {
        self.set_text_input(Some(input));
        self.marked_range = mark;
        if mark.is_none() {
            self.composition_ended = false;
        }
    }

    fn set_semantics(&mut self, semantics: Option<Arc<crate::Semantics>>) {
        self.semantics_sets += 1;
        if let Some(said) = semantics.as_ref().filter(|s| !s.announcement.is_empty()) {
            self.announcements.push(said.announcement.clone());
        }
        self.semantics = semantics;
    }

    fn end_composition(&mut self) {
        self.composition_ends += 1;
        self.marked_range = None;
        self.composition_ended = false;
    }

    fn take_composition_end(&mut self) -> bool {
        std::mem::take(&mut self.composition_ended)
    }

    fn set_secure_input(&mut self, on: bool) {
        self.secure_wanted = on;
        self.sync_secure();
    }

    fn is_focused(&self) -> bool {
        self.focused
    }

    fn is_visible(&self) -> bool {
        self.visible && !self.minimized
    }

    fn hide(&mut self) {
        if self.focused {
            self.focused = false;
            self.sync_secure();
            self.outbox.push(Event::Focus(false));
        }
        if self.visible {
            self.visible = false;
            self.outbox.push(Event::Visibility(false));
        }
    }

    fn set_display_sync(&mut self, enabled: bool) {
        self.display_sync = enabled;
    }

    fn set_frame_lead(&mut self, lead: Option<Duration>) {
        self.frame_lead = lead;
    }

    fn minimize(&mut self) {
        if !self.minimized {
            self.minimized = true;
            self.outbox.push(Event::Visibility(false));
        }
    }

    fn toggle_fullscreen(&mut self) {
        self.fullscreen = !self.fullscreen;
        if self.fullscreen {
            self.windowed_size = self.size;
            self.size = SCREEN_SIZE;
        } else {
            self.size = self.windowed_size;
        }
        self.request_frame();
        self.outbox.push(Event::Resized {
            size: self.size,
            scale: self.scale,
        });
    }

    fn start_drag(&mut self) {
        self.drags += 1;
    }

    fn titlebar_double_click(&mut self) {
        self.double_clicks += 1;
    }

    fn set_traffic_lights(&mut self, position: (f32, f32)) {
        self.traffic_lights = Some(position);
    }

    fn set_appearance(&mut self, appearance: Appearance) {
        self.window_appearance = Some(appearance);
    }

    fn as_any(&mut self) -> &mut dyn Any {
        self
    }
}

#[derive(Debug)]
struct Timer {
    at: Time,
    seq: u64,
    token: u64,
}

/// The [`Host`] a scripted handler talks to. Tests read what the handler
/// did through the public fields and getters.
pub struct ScriptHost {
    now: Time,
    interval: u64,
    windows: BTreeMap<WindowId, ScriptWindow>,
    next_window: u64,
    timers: Vec<Timer>,
    next_seq: u64,
    wake_pending: Arc<AtomicBool>,
    waker: Waker,
    queue: VecDeque<(WindowId, Event)>,
    appearance: Appearance,
    /// The clipboard's text; tests may set it before the handler reads it.
    pub clipboard: Option<String>,
    clipboard_writes: u64,
    /// How many times the handler asked for the clipboard's text.
    pub clipboard_text_reads: u32,
    /// The clipboard's image, as encoded bytes; tests may set it.
    pub clipboard_image: Option<Vec<u8>>,
    /// How many times the handler asked for the clipboard's image.
    pub clipboard_image_reads: u32,
    /// The last menus the handler set.
    pub menus: Vec<Menu>,
    pending_quit_key: bool,
    installed_quit_key: bool,
    /// URLs the handler asked to open, in order.
    pub opened_urls: Vec<String>,
    /// Whether the handler called `quit`.
    pub quit_called: bool,
    activations: u32,
    secure: Arc<SecureCount>,
}

impl ScriptHost {
    /// Text writes through Host, including repeated writes of identical
    /// text. Diagnostic native hosts use the edge rather than the value.
    pub fn clipboard_writes(&self) -> u64 {
        self.clipboard_writes
    }

    /// The counts of switches of secure event input, across windows.
    pub fn secure_input(&self) -> &SecureCount {
        &self.secure
    }

    /// The command of the menu item whose key equivalent `event` is: a
    /// press with the Command key down that matches an item's key and
    /// modifiers exactly. Of the bar's own application menu, which comes
    /// first, only Quit is modeled: its key asks to quit.
    fn claimed_by_menu(&self, event: &Event) -> Option<Command> {
        let Event::Key(key) = event else {
            return None;
        };
        if key.state != crate::KeyState::Down || !key.modifiers.meta() {
            return None;
        }
        let base = key.key.base_char()?.to_lowercase().next()?;
        let holds = |shortcut: &crate::Shortcut| {
            shortcut.key.to_lowercase().next() == Some(base) && shortcut.modifiers == key.modifiers
        };
        if self.installed_quit_key && holds(&crate::types::QUIT) {
            return Some(Command::QuitRequested);
        }
        self.menus
            .iter()
            .flat_map(|menu| &menu.items)
            .find_map(|item| match item {
                crate::MenuItem::Item {
                    command,
                    shortcut: Some(shortcut),
                    ..
                } if holds(shortcut) => Some(Command::Menu(*command)),
                _ => None,
            })
    }

    fn new(signal: Arc<dyn Fn() + Send + Sync>) -> Self {
        let wake_pending = Arc::new(AtomicBool::new(false));
        let waker = Waker::new(Arc::clone(&wake_pending), signal);
        Self {
            now: Time::from_nanos(0),
            interval: DEFAULT_INTERVAL,
            windows: BTreeMap::new(),
            next_window: 1,
            timers: Vec::new(),
            next_seq: 0,
            wake_pending,
            waker,
            queue: VecDeque::new(),
            appearance: Appearance::Light,
            clipboard: None,
            clipboard_writes: 0,
            clipboard_text_reads: 0,
            clipboard_image: None,
            clipboard_image_reads: 0,
            menus: Vec::new(),
            pending_quit_key: true,
            installed_quit_key: true,
            opened_urls: Vec::new(),
            quit_called: false,
            activations: 0,
            secure: Arc::default(),
        }
    }

    /// Pending timers as `(time, token)`, in firing order.
    pub fn timers(&self) -> Vec<(Time, u64)> {
        let mut all: Vec<&Timer> = self.timers.iter().collect();
        all.sort_by_key(|t| (t.at, t.seq));
        all.into_iter().map(|t| (t.at, t.token)).collect()
    }

    /// How many times the handler called `activate`.
    pub fn activations(&self) -> u32 {
        self.activations
    }

    /// The fake window with this id, for reading its state.
    pub fn script_window(&self, id: WindowId) -> Option<&ScriptWindow> {
        self.windows.get(&id)
    }
}

impl Host for ScriptHost {
    fn open_window(&mut self, options: WindowOptions) -> WindowId {
        let id = WindowId(self.next_window);
        self.next_window += 1;
        // the first `Resized` comes first, as `open` reports the size
        // before the window becomes key; then the new window becomes key
        // and the old key window resigns.
        self.queue.push_back((
            id,
            Event::Resized {
                size: options.size,
                scale: SCALE,
            },
        ));
        for (other, w) in &mut self.windows {
            if w.focused {
                w.focused = false;
                w.sync_secure();
                self.queue.push_back((*other, Event::Focus(false)));
            }
        }
        let window = ScriptWindow {
            size: options.size,
            scale: SCALE,
            title: options.title,
            cursor: Cursor::Arrow,
            text_input: None,
            marked_range: None,
            text_input_sets: 0,
            semantics: None,
            semantics_sets: 0,
            announcements: Vec::new(),
            composition_ends: 0,
            composition_ended: false,
            focused: true,
            secure_wanted: false,
            secure_on: false,
            secure: Arc::clone(&self.secure),
            visible: true,
            // the first `Resized` asks for a frame, as on the real host.
            frame_requested: true,
            requests_coalesced: false,
            current_coalesced: None,
            clock_running: false,
            minimized: false,
            fullscreen: false,
            windowed_size: options.size,
            display_sync: true,
            frame_lead: options.frame_lead,
            drags: 0,
            double_clicks: 0,
            traffic_lights: None,
            window_appearance: None,
            frames: 0,
            outbox: Vec::new(),
        };
        self.queue.push_back((id, Event::Focus(true)));
        self.windows.insert(id, window);
        id
    }

    fn close_window(&mut self, window: WindowId) {
        let was_key = self.windows.remove(&window).is_some_and(|mut w| {
            // a closed window gives its switch back
            w.secure_wanted = false;
            w.sync_secure();
            w.focused
        });
        self.queue.retain(|(id, _)| *id != window);
        // the next window in line becomes key. one that is hidden or in the
        // Dock stays there.
        let next = self.windows.iter_mut().rev();
        let next = next.into_iter().find(|(_, w)| w.is_visible());
        if let (true, Some((id, w))) = (was_key, next) {
            w.focused = true;
            w.sync_secure();
            self.queue.push_back((*id, Event::Focus(true)));
        }
    }

    fn window(&mut self, window: WindowId) -> Option<&mut dyn Window> {
        self.windows.get_mut(&window).map(|w| w as &mut dyn Window)
    }

    fn waker(&self) -> Waker {
        self.waker.clone()
    }

    fn now(&self) -> Time {
        self.now
    }

    fn set_timer(&mut self, at: Time, token: u64) {
        self.cancel_timer(token);
        self.timers.push(Timer {
            at,
            seq: self.next_seq,
            token,
        });
        self.next_seq += 1;
    }

    fn cancel_timer(&mut self, token: u64) {
        self.timers.retain(|t| t.token != token);
    }

    fn clipboard_text(&mut self) -> Option<String> {
        self.clipboard_text_reads += 1;
        self.clipboard.clone()
    }

    fn set_clipboard_text(&mut self, text: &str) {
        self.clipboard = Some(text.to_owned());
        self.clipboard_writes = self.clipboard_writes.wrapping_add(1);
    }

    fn clipboard_image(&mut self) -> Option<crate::ClipboardImage> {
        self.clipboard_image_reads += 1;
        self.clipboard_image
            .clone()
            .map(crate::ClipboardImage::from_bytes)
    }

    fn set_menus(&mut self, menus: &[Menu]) {
        self.menus = menus.to_vec();
        self.installed_quit_key = self.pending_quit_key;
    }

    fn set_quit_key(&mut self, on: bool) {
        self.pending_quit_key = on;
    }

    fn open_url(&mut self, url: &str) {
        self.opened_urls.push(url.to_owned());
    }

    fn activate(&mut self) {
        self.activations += 1;
        // the key window comes forward, else the newest one
        let target = self
            .windows
            .iter()
            .find(|(_, w)| w.focused)
            .or_else(|| self.windows.iter().next_back())
            .map(|(id, _)| *id);
        if let Some(target) = target {
            self.focus_window(target);
        }
    }

    fn activate_window(&mut self, target: WindowId) {
        self.activations += 1;
        if self.windows.contains_key(&target) {
            self.focus_window(target);
        }
    }

    fn appearance(&self) -> Appearance {
        self.appearance
    }

    fn quit(&mut self) {
        self.quit_called = true;
    }
}

impl ScriptHost {
    fn focus_window(&mut self, target: WindowId) {
        for (id, w) in &mut self.windows {
            if *id != target && w.focused {
                w.focused = false;
                w.sync_secure();
                self.queue.push_back((*id, Event::Focus(false)));
            }
        }
        if let Some(w) = self.windows.get_mut(&target) {
            if w.minimized || !w.visible {
                w.minimized = false;
                w.visible = true;
                self.queue.push_back((target, Event::Visibility(true)));
            }
            if !w.focused {
                w.focused = true;
                w.sync_secure();
                self.queue.push_back((target, Event::Focus(true)));
            }
        }
    }
}

/// A handler running against a [`ScriptHost`].
pub struct Script<H: Handler> {
    handler: H,
    host: ScriptHost,
}

impl<H: Handler> Script<H> {
    /// Starts the handler: calls `Handler::start`, then delivers the
    /// events that it caused.
    pub fn new(handler: H) -> Self {
        Self::with_waker(|_| handler)
    }

    /// Like [`Script::new`], for a handler that needs the host's
    /// [`Waker`] to exist before it does (an application whose data plane
    /// starts threads first). `handler` receives the waker the script
    /// polls: a wake sent through it, even before `Handler::start` runs,
    /// is delivered by the next [`Script::wake_pending`].
    pub fn with_waker(handler: impl FnOnce(Waker) -> H) -> Self {
        Self::with_wake_signal(Arc::new(|| {}), handler)
    }

    /// Runs the scripted handler with a signal for an external event loop.
    /// The signal only wakes the loop; callbacks still run on this thread.
    pub fn with_wake_signal(
        signal: Arc<dyn Fn() + Send + Sync>,
        handler: impl FnOnce(Waker) -> H,
    ) -> Self {
        let host = ScriptHost::new(signal);
        let handler = handler(host.waker.clone());
        let mut script = Self { handler, host };
        script.handler.start(&mut script.host);
        script.drain();
        script
    }

    /// The handler, for assertions.
    pub fn handler(&self) -> &H {
        &self.handler
    }

    /// The handler, for a test that drives it directly.
    pub fn handler_mut(&mut self) -> &mut H {
        &mut self.handler
    }

    /// The host, for reading what the handler did.
    pub fn host(&self) -> &ScriptHost {
        &self.host
    }

    /// The host, for setting up state such as the clipboard.
    pub fn host_mut(&mut self) -> &mut ScriptHost {
        &mut self.host
    }

    /// Borrow both halves for handler operations that need the host.
    pub fn split_mut(&mut self) -> (&mut H, &mut ScriptHost) {
        (&mut self.handler, &mut self.host)
    }

    /// The open windows, by id.
    pub fn windows(&self) -> Vec<WindowId> {
        self.host.windows.keys().copied().collect()
    }

    /// The fake window with this id.
    pub fn window(&self, id: WindowId) -> Option<&ScriptWindow> {
        self.host.windows.get(&id)
    }

    /// How many `Frame` events this window has received.
    pub fn frames_delivered(&self, window: WindowId) -> u64 {
        self.host.windows.get(&window).map_or(0, |w| w.frames)
    }

    /// Changes how far `frame` advances the clock. The default is 120 Hz.
    pub fn set_refresh_interval(&mut self, interval: Duration) {
        self.host.interval = u64::try_from(interval.as_nanos()).unwrap_or(u64::MAX);
    }

    /// Delivers one event. A closed window gets nothing, as on the real
    /// host. `Resized`, `Focus`, `Visibility` and `Appearance` also update
    /// the fake window the way the OS would.
    pub fn send(&mut self, window: WindowId, event: Event) {
        let Some(w) = self.host.windows.get_mut(&window) else {
            return;
        };
        match &event {
            Event::Resized { size, scale } => {
                w.size = *size;
                w.scale = *scale;
                w.request_frame();
            }
            Event::Focus(focused) => {
                w.focused = *focused;
                w.sync_secure();
            }
            Event::Visibility(visible) => w.visible = *visible,
            Event::Appearance(appearance) => self.host.appearance = *appearance,
            _ => {}
        }
        // a menu item that holds the key equivalent runs before the window
        // sees the key, as `AppKit` does (`mac/input.rs` `key_equivalent`)
        if let Some(command) = self.host.claimed_by_menu(&event) {
            self.handler.command(&mut self.host, command);
            self.drain();
            return;
        }
        self.handler.event(&mut self.host, window, event);
        self.drain();
    }

    /// Simulates a discarded native commit ending the published mark.
    /// The next field input or frame can take the notification
    /// through [`Window::take_composition_end`].
    pub fn retire_composition(&mut self, window: WindowId) {
        if let Some(w) = self.host.windows.get_mut(&window)
            && w.marked_range.take().is_some()
        {
            w.composition_ended = true;
            w.request_frame();
        }
    }

    /// Delivers a command, as a menu or the system would.
    pub fn command(&mut self, command: Command) {
        self.handler.command(&mut self.host, command);
        self.drain();
    }

    /// Changes the system appearance and tells every window.
    pub fn set_appearance(&mut self, appearance: Appearance) {
        self.host.appearance = appearance;
        for id in self.windows() {
            self.send(id, Event::Appearance(appearance));
        }
    }

    /// Runs one refresh. If the window requested a frame, delivers
    /// `Event::Frame` and returns true. Otherwise changes nothing and
    /// returns false. A `Clock` frame advances time by one refresh interval
    /// before delivery. An `Immediate` frame leaves the clock where it is.
    pub fn frame(&mut self, window: WindowId) -> bool {
        let Some(w) = self.host.windows.get(&window) else {
            return false;
        };
        if !w.frame_requested {
            return false;
        }
        let kind = if w.clock_running {
            FrameKind::Clock
        } else {
            FrameKind::Immediate
        };
        if kind == FrameKind::Clock {
            self.advance(Duration::from_nanos(self.host.interval));
        }
        self.deliver_frame(window, kind)
    }

    /// Delivers a requested frame at the time set by an external driver.
    /// Unlike `frame`, this does not advance the clock by a synthetic tick.
    pub fn frame_now(&mut self, window: WindowId) -> bool {
        let Some(w) = self.host.windows.get(&window).filter(|w| w.frame_requested) else {
            return false;
        };
        let kind = if w.clock_running {
            FrameKind::Clock
        } else {
            FrameKind::Immediate
        };
        self.deliver_frame(window, kind)
    }

    /// Time until the next pending timer, without allocating a timer list.
    pub fn next_timer_delay(&self) -> Option<Duration> {
        self.host.timers.iter().map(|t| t.at - self.host.now).min()
    }

    /// Mimics a live resize step: the window takes the new size and scale,
    /// the handler gets `Resized` and then, in the same call, a
    /// `FrameKind::Resize` frame, without the clock moving and without a
    /// request. Returns false for a closed window.
    pub fn resize(&mut self, window: WindowId, size: (f32, f32), scale: f32) -> bool {
        let Some(w) = self.host.windows.get_mut(&window) else {
            return false;
        };
        w.size = size;
        w.scale = scale;
        self.handler
            .event(&mut self.host, window, Event::Resized { size, scale });
        self.drain();
        self.deliver_frame(window, FrameKind::Resize)
    }

    /// Delivers one frame of `kind` now. The handler's own request for
    /// another frame keeps the clock running; none stops it.
    fn deliver_frame(&mut self, window: WindowId, kind: FrameKind) -> bool {
        // a timer may have closed the window.
        let Some(w) = self.host.windows.get_mut(&window) else {
            return false;
        };
        w.frame_requested = false;
        w.current_coalesced = Some(std::mem::take(&mut w.requests_coalesced));
        w.frames += 1;
        let interval = self.host.interval;
        let now = self.host.now;
        let frame =
            FrameTime::new(now, now + Duration::from_nanos(interval), interval).with_kind(kind);
        self.handler
            .event(&mut self.host, window, Event::Frame(frame));
        if let Some(w) = self.host.windows.get_mut(&window) {
            w.current_coalesced = None;
            w.clock_running = w.frame_requested;
        }
        self.drain();
        true
    }

    /// Moves the clock forward, firing due timers in order. A timer that
    /// fires sees the clock at its own time, not at the end of the span.
    pub fn advance(&mut self, span: Duration) {
        let end = self.host.now + span;
        loop {
            let due = self
                .host
                .timers
                .iter()
                .enumerate()
                .filter(|(_, t)| t.at <= end)
                .min_by_key(|(_, t)| (t.at, t.seq))
                .map(|(i, _)| i);
            let Some(index) = due else { break };
            let timer = self.host.timers.remove(index);
            self.host.now = self.host.now.max(timer.at);
            self.command(Command::Timer(timer.token));
        }
        self.host.now = self.host.now.max(end);
    }

    /// Delivers `Handler::wake` if a `Waker` fired since the last call, from
    /// any thread. Returns whether it did.
    pub fn wake_pending(&mut self) -> bool {
        if !self.host.wake_pending.swap(false, Ordering::AcqRel) {
            return false;
        }
        self.handler.wake(&mut self.host);
        self.drain();
        true
    }

    /// Delivers the events the handler queued by calling the host.
    fn drain(&mut self) {
        loop {
            for (id, w) in &mut self.host.windows {
                self.host
                    .queue
                    .extend(w.outbox.drain(..).map(|event| (*id, event)));
            }
            let Some((window, event)) = self.host.queue.pop_front() else {
                break;
            };
            if self.host.windows.contains_key(&window) {
                self.handler.event(&mut self.host, window, event);
            }
        }
    }
}

#[cfg(test)]
#[path = "script_tests.rs"]
mod tests;
