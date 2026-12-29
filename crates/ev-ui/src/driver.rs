//! The driver joins a host window, a [`Presenter`] and an [`App`]: it
//! implements `ev_host::Handler`.
//!
//! A frame, in order: **input** (pointer, wheel and Tab are resolved the
//! moment they arrive against the geometry table of the frame on screen;
//! [`Ui::events`] describes the frame's ordered queue), **build**
//! (`App::build` declares nodes; widgets consume the events they use),
//! **layout**, **hover** (re-resolved against the new layout, so the
//! frame shows the right one), **paint** (layer 0: the tree's retained
//! chunks and transients, then `App::paint`; then one layer per float, in
//! float order; see the `paint` module), **commit** (the geometry
//! table is replaced by this frame's), the presenter draws or reuses it,
//! and last the events nobody consumed go to `App::event`.
//!
//! Scheduling (an idle window draws nothing). The driver asks the host
//! for a frame only when something can change pixels:
//!
//! - an input event changed interaction state (hover, press, focus, a
//!   drag, a click, a scroll offset) or is queued for the application
//!   (a primary press or release on nothing is queued without asking, so
//!   an idle window stays idle; the next frame lists it);
//! - a visible row or glyph completed, cold glyph work remains,
//!   `App::wake` returned true, or `App::command` ran.
//! - the last frame called `Ui::request_frame` or `PaintCx::request_frame`;
//! - a time asked for with `request_frame_at` arrived: the driver keeps
//!   the earliest and arms one host timer ([`Driver::frame_timer`]), so tooltips,
//!   caret blink and delays do not spin frames;
//! - the window was resized, changed scale, or became visible, or the
//!   appearance changed;
//! - a required atlas upload made progress and needs another frame;
//! - a visible scene missed its drawable. Retry once on the next host
//!   frame, then wait for fresh demand. Visibility and size changes
//!   renew the retry allowance;
//! - the display explicitly dropped the latest visible submission. its
//!   callback wakes one retry on a fresh display tick, even if later
//!   frames reused the same pixels. only consecutive drops of the first
//!   draw and its retry request a second tick. fresh work keeps its normal
//!   timing.
//! - a layout change moved a different node under a stationary pointer
//!   (that frame already shows the new hover; a focus or press change
//!   asks for one more, as does a control or drag handle that gains or
//!   loses hover, since the application draws it).
//!
//! A pointer move that changes no hover state requests nothing, and a
//! frame with none of these reasons requests no next frame. The cursor
//! follows the hovered node's `Style::cursor` on every pointer move
//! without a frame.
//!
//! labels and fields rasterize at most 128 absent glyphs per frame on
//! the UI thread. a label or field block missing a glyph defers its ink.
//! the driver asks for another frame when the budget runs out. if another
//! thread owns the glyph, the visible content waits for a completion wake.
//! the visible working set must fit in the atlas. if a callback keeps
//! displacing the same glyphs without making progress, the driver stops
//! requesting retries. a later frame or glyph wake gets a fresh attempt.
//! uploads can span arbitrarily many frames for a fixed set of slots.
//! if rebuilding keeps replacing those slots or adding new ones, retries
//! pause after eight restarts and wait for independent demand.
//!
//! Limits: one window; the first `Resized` event of the window starts the
//! first frame.

use std::collections::VecDeque;
use std::num::NonZeroU64;
use std::panic::Location;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ev_draw::arena::Arena;
use ev_draw::atlas::Atlas;
use ev_draw::color::Palette;
use ev_draw::frame::Frame;
use ev_draw::geom::{Scale, Size};
use ev_draw::render::RenderStats;
use ev_draw::text::{Lines, Shaped, Shaper};
use ev_host::{
    Button, Command, Cursor, Event, FrameKind, FrameTime, Handler, Host, PointerKind, Scroll,
    ScrollPhase, Time, Window, WindowId, WindowOptions,
};

use crate::core::Core;
use crate::frame_wake::FrameWakes;
use crate::geometry::Geometry;
use crate::id::Id;
use crate::input::UiEvent;
use crate::interact::{Interaction, Routed};
use crate::latency::{Latency, LatencyCounts};
use crate::layout::{self, Env};
use crate::node::flag;
use crate::paint::{PaintCx, PaintEnv, Painter, Scope};
use crate::present::{Capture, Presentation, Presenter};
use crate::scene_guard::SelectionHit;
use crate::signpost;
use crate::theme::Theme;
use crate::ui::Ui;

/// Upper bound of the host timer tokens reserved for the driver.
/// The built-in hosts assign small increasing window ids. Use small
/// application tokens and route driver timers by [`Driver::frame_timer`].
pub const FRAME_TIMER: u64 = u64::MAX;

/// How many events a window keeps while no frame drains them (it is
/// hidden, say). stationary wheel samples yield first.
const EVENT_LIMIT: usize = 4096;

fn next_event_order(events: &VecDeque<UiEvent>) -> usize {
    events.back().map_or(0, |event| event.order + 1)
}

/// What the application implements.
pub trait App {
    /// Declares this frame's chrome. [`Ui::window`] names the window.
    fn build(&mut self, ui: &mut Ui);

    /// Flushes deferred host requests after declaration and before layout.
    /// Runs once per requested frame; resolved geometry is not available yet.
    /// The default schedules no additional frame.
    fn after_build(&mut self, _cx: &mut EventCx) {}

    /// Synchronizes native browser placement with the committed geometry.
    /// Include every visible browser and omit any covered by app chrome.
    fn place_native_browsers(&mut self, _cx: &mut EventCx) {}

    /// observes pointer, scroll, magnify, key and text input before routing,
    /// clipboard reads or queuing; also notifies of `Focus(false)`.
    /// `target` names the presented node at the event's position, or the
    /// focused node for keys/text. Call `EventCx::handled` to own input:
    /// it is not routed or delivered again and cancels existing toolkit
    /// presses and field drags, preserving actual and requested focus.
    /// [`EventCx::handled_preserving_press`] owns only scroll without ending
    /// capture; a normal handled claim always cancels.
    /// A field observes cancellation on its next declaration, even if hidden
    /// now. Visible press cancellation requests a frame; otherwise only the
    /// callback can request one. A handled event that requests a visible frame
    /// retains its timestamp for input-to-present latency.
    /// Taking marked text or its terminal callback ends the field's
    /// composition as typed on the next frame. Implicit updates of
    /// a mark taken here cannot edit a field.
    /// focus loss is notification only: press cancellation and ordinary
    /// `App::event` delivery still run even if this callback handles it.
    fn pre_input(&mut self, _cx: &mut EventCx, _target: Option<Id>, _event: &Event) {}

    /// A previously admitted primary gesture ended without an actionable
    /// release in the app. Clear app-owned captures; do not activate a
    /// target. The toolkit may still complete a private text selection.
    fn pointer_gesture_canceled(&mut self, _cx: &mut EventCx) {}

    /// Resolves one opt-in logical page after measurement and before paint.
    /// Runs once per page in declaration order. The context names its root.
    /// No call is made for ordinary chrome; existing applications need no hook.
    fn logical_layout(&mut self, _cx: &mut crate::LogicalLayoutCx) {}

    /// Draws custom content (surfaces) into the rectangles `build`
    /// reserved. It runs after the toolkit's tree and before floating
    /// layers.
    fn paint(&mut self, _cx: &mut PaintCx) {}

    /// Draws custom content into the layer of a floating layer, after
    /// the layer's own nodes, so it lies above their fills: an icon in a
    /// float's button, which `paint` would draw under the float. `float`
    /// is the id the float was declared with, in full scoped form, as
    /// `PaintCx::rect` takes it. Called once for each float, in float
    /// order.
    fn paint_float(&mut self, _cx: &mut PaintCx, _float: Id) {}

    /// An event nobody consumed during the build (keys with no widget
    /// that wants them, scroll over a reserved node, magnify, files dropped,
    /// text from the input method, appearance changes), with the id of the node
    /// under the pointer or holding focus. Of the pointer events only
    /// button downs and ups come here (a middle click, a secondary click
    /// on a surface, a press on nothing), unless the toolkit used them: a
    /// primary press or release on an interactive node, or anything a
    /// modal float swallowed; moves never do. It runs after the frame is
    /// on its way, so what it changes shows in the next frame, which
    /// delivering an event requests, except for a pointer event, which
    /// the frame already showed: call `cx.request_frame()` for those.
    fn event(&mut self, _cx: &mut EventCx, _target: Option<Id>, _event: &Event) {}

    /// Another thread woke the UI: check published state and return true
    /// if application state needs a frame. visible rows and glyphs request
    /// their own frame even when this returns false.
    fn wake(&mut self) -> bool {
        false
    }

    /// Whether to resolve pending input before processing a wake.
    fn drain_input_before_wake(&self) -> bool {
        false
    }

    /// Process a wake with access to the host, even with no visible window.
    fn host_wake(&mut self, _host: &mut dyn Host) -> bool {
        self.wake()
    }

    /// Runs once, after the window exists and before the first frame, with
    /// the host in reach: install menus here (`cx.host().set_menus`),
    /// focus a node, or ask for a first frame.
    fn start(&mut self, _cx: &mut EventCx) {}

    /// A menu item (`Command::Menu(id)`), a timer, or a system request
    /// (`QuitRequested`, `Reopen`, `OpenUrls`). By default a quit request
    /// is accepted. An override owns that decision. Save outstanding work
    /// before calling `cx.host().quit()`, or omit the call to veto quitting.
    /// The driver's own frame timer is not delivered here.
    fn command(&mut self, cx: &mut EventCx, command: Command) {
        if command == Command::QuitRequested {
            cx.host().quit();
        }
    }

    /// The pixels of a frame that `Ui::capture` or `PaintCx::capture`
    /// asked for, with the tag given there. Only a presenter that can
    /// read pixels back delivers it, even when the window is covered.
    fn captured(&mut self, _tag: u64, _capture: &Capture) {}

    /// The frame of a capture has more pixels than the presenter reads
    /// back, so [`App::captured`] will not come for `tag`. By default this
    /// is only printed. Ask again once the window is smaller.
    fn capture_failed(&mut self, tag: u64, (width, height): (u32, u32)) {
        eprintln!("ev-ui: capture {tag} of a {width}x{height} pixel window is too large");
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InputDisposition {
    Unhandled,
    PreservePress,
    CancelPress,
    Field(Id),
}

/// What `App::start`, `App::after_build`, `App::event` and `App::command` can do besides
/// reading what they were given.
pub struct EventCx<'a> {
    host: &'a mut dyn Host,
    window: WindowId,
    request: bool,
    request_at: Option<(Time, &'static Location<'static>)>,
    disposition: InputDisposition,
    theme: Option<Theme>,
    focus: Option<FocusRequest>,
    geometry: Geometry<'a>,
    primary_click: Option<Id>,
    tab_destination: Option<Id>,
}

enum FocusRequest {
    NextFrame(Id),
    Presented(Id),
}

impl EventCx<'_> {
    /// The last presented tree, including actual layout ancestry.
    pub fn geometry(&self) -> Geometry<'_> {
        self.geometry
    }

    /// The target a primary release would click if `pre_input` lets it through.
    pub fn primary_click(&self) -> Option<Id> {
        self.primary_click
    }
    /// The host, for the clipboard, timers, menus and the like.
    pub fn host(&mut self) -> &mut dyn Host {
        self.host
    }

    /// The window the call is for: the driver's only window.
    pub fn window(&self) -> WindowId {
        self.window
    }

    /// The host's window, for its title, size and the like.
    pub fn native_window(&mut self) -> Option<&mut dyn Window> {
        self.host.window(self.window)
    }

    /// Sends a command to the window's native browser.
    pub fn browser_command(
        &mut self,
        id: ev_host::BrowserId,
        command: ev_host::BrowserCommand,
    ) -> Result<(), ev_host::BrowserError> {
        self.native_window()
            .ok_or(ev_host::BrowserError::Missing)?
            .browser_command(id, command)
    }

    /// Applies the browser rectangles from the just-committed layout.
    pub fn place_browsers(&mut self, placements: &[ev_host::BrowserPlacement]) {
        if let Some(window) = self.native_window() {
            window.place_browsers(placements);
        }
    }

    /// The host's current time.
    pub fn now(&self) -> Time {
        self.host.now()
    }

    /// Asks for a frame. Delivering an event to the application already
    /// does, so this matters only for state that changes later.
    pub fn request_frame(&mut self) {
        self.request = true;
    }

    /// Asks for a frame at `time`: the driver keeps the earliest such
    /// time and arms one host timer for it.
    #[track_caller]
    pub fn request_frame_at(&mut self, time: Time) {
        if self.request_at.is_none_or(|(t, _)| time < t) {
            self.request_at = Some((time, Location::caller()));
        }
    }

    /// Moves keyboard focus to a node; it takes effect when the next
    /// frame commits, which finds a node declared in that frame too.
    pub fn focus(&mut self, id: Id) {
        self.focus = Some(FocusRequest::NextFrame(id));
    }

    /// The destination of the current Tab key in the committed focus order.
    pub fn tab_destination(&self) -> Option<Id> {
        self.tab_destination
    }

    /// Transfers focus at a native keyboard boundary without waiting for a
    /// frame. The following key must already see the new focus owner.
    pub fn focus_presented(&mut self, id: Id) {
        if self.geometry.get(id).is_some_and(|node| node.focusable()) {
            self.focus = Some(FocusRequest::Presented(id));
            self.request_frame();
        }
    }

    /// Replaces the theme before the next frame: appearance changes are
    /// handled here. A switch of palette alone rebuilds no chunk.
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = Some(theme);
    }

    /// Says the application dealt with the event. For `CloseRequested`
    /// this keeps the window open; without it the driver closes the window
    /// and quits.
    pub fn handled(&mut self) {
        self.disposition = InputDisposition::CancelPress;
    }

    /// Owns a scroll or magnify packet before toolkit routing while retaining
    /// pointer capture. Other input kinds still cancel capture. A normal
    /// [`Self::handled`] claim always wins, in either call order.
    pub fn handled_preserving_press(&mut self) {
        if self.disposition == InputDisposition::Unhandled {
            self.disposition = InputDisposition::PreservePress;
        }
    }

    /// Routes the current key or text event from `pre_input` to a field
    /// that the next frame will declare. The owner still requests focus
    /// and stops forwarding if another control takes input. a forwarded
    /// paste can read an image only for the registered field that already
    /// held focus when the key arrived.
    pub fn forward_field_input(&mut self, field: Id) {
        self.disposition = InputDisposition::Field(field);
    }
}

/// How long each phase of the last frame took, in nanoseconds. Every
/// phase but `input`, which runs as events arrive, is also a signpost
/// interval of the same name over the same stretch (see
/// [`signpost`](crate::signpost)).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct PhaseTimes {
    /// Pointer, wheel, pinch and key routing, including hit testing and interception.
    pub input: u64,
    /// `App::build`.
    pub build: u64,
    /// The layout passes.
    pub layout: u64,
    /// Hashing the paint units.
    pub hash: u64,
    /// Rebuilding chunks, assembling the frame, `App::paint`, commit.
    pub paint: u64,
    /// `Presenter::present`.
    pub render: u64,
}

/// Why the driver drew a frame: the first thing that asked for it since
/// the frame before. A trace line names it, so a window that draws while
/// nothing changes says who keeps asking.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Cause {
    /// What asked: `input`, `wake`, `build` (`Ui::request_frame`), `paint`
    /// (`PaintCx::request_frame`), `hover` (the layout moved a node under
    /// the pointer), `anchor` (a float follows a node of a later float),
    /// `timer`, `event`, `command`, `resize`, `focus`, `visible`,
    /// `retry`, `start`, `pre_input`, or `host` for a frame nobody asked for.
    pub kind: &'static str,
    /// The call that asked, for `build`, `paint` and `timer`.
    pub at: Option<&'static Location<'static>>,
}

impl Cause {
    const fn of(kind: &'static str) -> Self {
        Self { kind, at: None }
    }
}

impl std::fmt::Display for Cause {
    /// The kind, and the file name and line of the call that asked.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.kind)?;
        if let Some(at) = self.at {
            let file = at.file();
            let name = file.rsplit(['/', '\\']).next().unwrap_or(file);
            write!(f, " {name}:{}", at.line())?;
        }
        Ok(())
    }
}

/// What the last frame did.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct FrameStats {
    /// Why this frame was drawn. It is known when the frame starts, so
    /// unlike the other fields the frame being built reads its own.
    pub cause: Cause,
    /// Frames built so far, including those the presenter reused. The
    /// frame being built is number `frames + 1`: the `serial` of its
    /// signpost.
    pub frames: u64,
    /// Nodes declared, the implicit root included.
    pub nodes: u32,
    /// Nodes whose styles exceed the packed style table.
    pub spilled_styles: u32,
    /// texts shaped on the UI thread, excluding worker results.
    pub texts_shaped: u32,
    /// texts wrapped on the UI thread, excluding worker results.
    pub texts_wrapped: u32,
    /// Ids declared twice under one parent. Debug builds stop at the
    /// first; release builds give the later node a derived id and count
    /// it here.
    pub duplicate_ids: u32,
    /// Nodes copied from the frame before by `Ui::cached` instead of
    /// declared.
    pub nodes_cached: u32,
    /// Paint units in the frame.
    pub layers: u32,
    /// Chunks rebuilt because their hash changed or they were new.
    pub layers_rebuilt: u32,
    /// Instances emitted: those of rebuilt chunks and the transients.
    pub instances_emitted: u32,
    /// What the renderer reported. A reused frame has only `skipped` set.
    pub render: RenderStats,
    /// Time per phase.
    pub phases: PhaseTimes,
    /// The host's timestamp of the oldest input this scene carries,
    /// including input from a covered or unavailable attempt. `None` when
    /// no input is pending or the host does not stamp events.
    pub oldest_input: Option<ev_host::Time>,
    /// The GPU time of the newest completed frame, when the presenter
    /// knows it. It lags the frame being drawn.
    pub gpu_time: Option<Duration>,
    /// When the eight frames before this one reached the screen (newest
    /// first), for those whose time is known yet; they lag the draw by a
    /// refresh or two, more with a deeper drawable queue. Only a presenter
    /// that tracks presentation fills them. [`Driver::reset_latency`]
    /// clears this history.
    pub presented: [Option<Time>; 8],
}

/// Rebuild from current state on the next opportunity. A raw frame can
/// name discarded arena ranges and glyphs from an expired atlas epoch.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingSubmission {
    Retry,
    DropRetry,
    // the dropped serial is retired once the retry starts uploading.
    DropUpload,
    Parked,
}

// a paint callback can replace the very upload that requested it.
// remember the highest slot so alternating subsets do not spend retries.
#[derive(Default)]
pub(crate) struct AtlasRetry {
    highest: Option<(u64, u32)>,
    restarts: u8,
    direct: bool,
    #[cfg(all(target_os = "linux", feature = "linux-preview"))]
    pub(crate) stale_retry_spent: bool,
}

impl AtlasRetry {
    // drawing more visible glyphs advances an existing upload. a
    // rollover or new custom image beyond those slots is still a restart.
    pub(crate) fn credit(&mut self, (epoch, limit): (u64, u32)) {
        if let Some((previous, high)) = &mut self.highest
            && *previous == epoch
        {
            *high = (*high).max(limit);
        }
    }

    pub(crate) fn advance(&mut self, epoch: u64, limit: u32) -> bool {
        match self.highest {
            Some((previous, high)) if epoch == previous && limit <= high => (),
            previous => {
                if previous.is_some() {
                    self.restarts = self.restarts.saturating_add(1);
                }
                self.highest = Some((epoch, limit));
            }
        }
        // a quiet follow-up to a late rollover cannot reopen a parked upload.
        self.restarts <= 8
    }

    // the Linux launcher reports provisional success at handoff. only
    // its newest worker reply can complete an asynchronous upload.
    fn complete_direct(&mut self) {
        if self.direct {
            self.reset();
        }
    }

    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }
}

// paint generations and measurement spans can change while the same
// on-screen submission is still awaiting display feedback.
#[derive(Default)]
struct DropWatch {
    signal: Option<Arc<dyn Fn() + Send + Sync>>,
    serial: Option<NonZeroU64>,
    opportunities: u8,
}

impl DropWatch {
    fn eligible(&self, pending: Option<PendingSubmission>) -> bool {
        match pending {
            None | Some(PendingSubmission::Parked) => true,
            // a new window can lose both its first draw and the next
            // tick. only that first retry can request one more tick.
            Some(PendingSubmission::DropRetry) => self.opportunities == 1 && self.serial.is_some(),
            Some(PendingSubmission::DropUpload) => self.opportunities == 1,
            Some(PendingSubmission::Retry) => false,
        }
    }

    // the callback can arrive during present. arm before committing and
    // check the actual submission serial when the host delivers the wake.
    fn arm(&self, presenter: &mut impl Presenter, eligible: bool) -> bool {
        let signal = self.signal.as_ref().filter(|_| eligible);
        presenter.wake_on_drop(signal) && signal.is_some()
    }

    fn commit(&mut self, presenter: &mut impl Presenter, armed: bool, submitted: Option<u64>) {
        self.serial = submitted.filter(|_| armed).and_then(NonZeroU64::new);
        if armed && self.serial.is_none() {
            presenter.wake_on_drop(None);
        }
    }

    fn cancel(&mut self, presenter: &mut impl Presenter) {
        if self.serial.take().is_some() {
            presenter.wake_on_drop(None);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Revision {
    serial: u64,
    epoch: u64,
}

/// The old ranges are only comparison keys. Never read or resubmit them.
#[derive(Default)]
struct LastSubmission {
    revision: Option<Revision>,
    frame: Frame,
    palette: Palette,
    elided: u64,
}

impl LastSubmission {
    fn can_reuse(
        &self,
        current: Revision,
        kind: FrameKind,
        frame: &Frame,
        palette: &Palette,
        atlas: &Atlas,
    ) -> bool {
        self.revision == Some(current)
            && kind != FrameKind::Resize
            && frame.same_draws(&self.frame)
            && *palette == self.palette
            && atlas.can_reuse(current.epoch, frame.atlas_slot_limit())
    }
}

/// Joins a host window, a presenter and an application.
pub struct Driver<A: App, P: Presenter> {
    app: A,
    presenter: P,
    shaper: Arc<dyn Shaper>,
    atlas: Atlas,
    arena: Arena,
    options: WindowOptions,
    window: Option<WindowId>,
    /// `App::start` ran.
    started: bool,
    core: Core,
    /// the scroller of the last stationary sample. the pointer hit alone
    /// cannot tell two nested scroll containers apart.
    stationary_scroller: Option<Id>,
    painter: Painter,
    frozen: Vec<bool>,
    laid: layout::Laid,
    frame: Frame,
    last: Option<Box<LastSubmission>>,
    frame_wakes: FrameWakes,
    drop_watch: DropWatch,
    pub(crate) atlas_retry: AtlasRetry,
    #[cfg(all(target_os = "linux", feature = "linux-preview"))]
    pub(crate) paste: Option<Box<crate::linux::Paste>>,
    pub(crate) draft_pool: Option<Arc<crate::surface::Pool>>,
    size: Size,
    scale: Scale,
    stats: FrameStats,
    cursor: Option<Cursor>,
    text_input: Option<ev_host::TextInput>,
    /// What the host was last asked of secure event input.
    secure: bool,
    /// The node that owns the host's text input: the one whose
    /// description the host holds.
    text_owner: Option<Id>,
    /// When the host timer for `request_frame_at` fires, if armed, and
    /// the call that asked for that time.
    timer: Option<(Time, &'static Location<'static>)>,
    /// What first asked for the next frame.
    cause: Option<Cause>,
    /// The frames that late anchors asked for since anything else did. A
    /// change in the tree does not count: it can come from those frames.
    chases: usize,
    input_nanos: u64,
    oldest_input: Option<ev_host::Time>,
    pending: Option<PendingSubmission>,
    last_presentation: Option<Presentation>,
    /// One entry per frame attempt. Captures can advance the serial too.
    submissions: [Option<NonZeroU64>; 8],
    scene_guard: Option<Box<crate::scene_guard::SceneGuard>>,
}

fn nanos(since: Instant) -> u64 {
    u64::try_from(since.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// a hide during this frame can precede its visibility event. use the
/// same startup exception as Metal until `AppKit` confirms occlusion.
fn scene_visible(window: &mut dyn Window) -> bool {
    #[cfg(target_os = "macos")]
    if window.as_any().is::<ev_host::mac::MacWindow>() {
        return !ev_host::mac::is_confirmed_occluded(window);
    }
    window.is_visible()
}

impl<A: App, P: Presenter> Driver<A, P> {
    /// A driver for one window. `atlas` and `arena` must be the ones the
    /// presenter draws from.
    pub fn new(
        app: A,
        presenter: P,
        shaper: Arc<dyn Shaper>,
        atlas: Atlas,
        arena: Arena,
        options: WindowOptions,
        theme: Theme,
    ) -> Self {
        let scene_guard = presenter.has_pointer_scene().then(Box::default);
        // identical pixels cannot prove that app-owned hit targets are
        // still the ones associated with an event-time scene serial.
        let last = (scene_guard.is_none() && presenter.retains_output()).then(Box::default);
        Self {
            app,
            presenter,
            shaper,
            atlas,
            arena,
            options,
            window: None,
            started: false,
            core: Core::new(theme),
            stationary_scroller: None,
            painter: Painter::new(),
            frozen: Vec::new(),
            laid: layout::Laid::default(),
            frame: Frame::new(),
            last,
            frame_wakes: FrameWakes::default(),
            drop_watch: DropWatch::default(),
            atlas_retry: AtlasRetry::default(),
            #[cfg(all(target_os = "linux", feature = "linux-preview"))]
            paste: None,
            draft_pool: None,
            size: Size::default(),
            scale: Scale::default(),
            stats: FrameStats::default(),
            cursor: None,
            text_input: None,
            secure: false,
            text_owner: None,
            timer: None,
            cause: None,
            chases: 0,
            input_nanos: 0,
            oldest_input: None,
            pending: None,
            last_presentation: None,
            submissions: [None; 8],
            scene_guard,
        }
    }

    /// The application.
    pub fn app(&self) -> &A {
        &self.app
    }

    /// Applies text and widget input before the window's owner checks for
    /// unsaved edits. Widgets consume their queued events during a frame.
    pub fn flush_pending_input(&mut self, host: &mut dyn Host) {
        if !self.core.events.is_empty()
            || (self.core.claimed_mark.is_some() && self.marked(self.text_owner))
            || self.take_composition_end(host)
        {
            // even events that never requested a frame must reach the owner now.
            let canceled = self.pending == Some(PendingSubmission::DropRetry)
                && self.drop_watch.serial.is_none();
            self.supersede_retry();
            let now = host.now();
            self.run_frame(host, &FrameTime::new(now, now, 0));
            // a synchronous flush does not consume the queued host callback.
            // keep it cancelable when the window stayed covered and idle.
            if canceled
                && self.cause.is_none()
                && self.last_presentation == Some(Presentation::Covered)
            {
                self.pending = Some(PendingSubmission::DropRetry);
            }
        }
    }

    /// The application, mutably.
    pub fn app_mut(&mut self) -> &mut A {
        &mut self.app
    }

    /// What the last frame did.
    pub fn stats(&self) -> &FrameStats {
        &self.stats
    }

    /// Frames built and painted that reused the previous submission.
    pub fn elided_frames(&self) -> u64 {
        self.last.as_ref().map_or(0, |last| last.elided)
    }

    /// Outcome of the last frame's on-screen attempt, before any capture.
    /// `None` before the first frame and whenever the frame reused the
    /// previous submission without an attempt.
    pub fn last_presentation(&self) -> Option<Presentation> {
        self.last_presentation
    }

    /// Force the next frame through the presenter, even for identical
    /// content. This does not request a frame.
    pub fn force_present(&mut self) {
        if let Some(last) = &mut self.last {
            last.revision = None;
        }
    }

    /// The presenter, for tests that read back what it drew.
    pub fn presenter(&self) -> &P {
        &self.presenter
    }

    /// mutable access cancels drop recovery for the current submission
    /// and forces the next frame through the presenter.
    /// if a replacement reuses submission serials, call [`Self::reset_latency`]
    /// before the next frame or [`Self::poll_latency`].
    ///
    /// keep the same arena, atlas and output retention contract. when
    /// [`Presenter::has_pointer_scene`] is enabled, scene serials must stay
    /// unique across the handoff. resetting latency preserves pointer history.
    pub fn presenter_mut(&mut self) -> &mut P {
        self.drop_watch.cancel(&mut self.presenter);
        self.force_present();
        &mut self.presenter
    }

    /// input-to-present latency over the last 256 collected display times,
    /// measured from the oldest event's OS timestamp in each submission.
    /// use [`Self::latency_counts`] to see how many reports are missing.
    /// this stays empty when the presenter does not track presentation.
    pub fn latency(&self) -> Latency {
        self.core.latency.summary()
    }

    /// input submission counts since [`Self::reset_latency`], through the
    /// last frame or explicit poll. [`Self::latency`] covers only the most
    /// recent 256 samples with a reported display time.
    pub fn latency_counts(&self) -> LatencyCounts {
        self.core.latency.counts
    }

    /// collect available reports once, including those received while
    /// idle. updates [`Self::latency`] without waiting or scheduling a
    /// frame. [`Self::stats`] still describes the last frame.
    /// a pending report may never arrive.
    pub fn poll_latency(&mut self) -> LatencyCounts {
        self.core.latency.poll(
            None,
            |s| self.presenter.presented_at(s),
            |s| self.presenter.was_dropped(s),
        );
        self.latency_counts()
    }

    /// clear samples, submission counts, pending input and [`FrameStats::presented`]
    /// for a new span. this leaves the current frame eligible for reuse.
    pub fn reset_latency(&mut self) {
        self.core.latency.reset();
        self.oldest_input = None;
        self.submissions.fill(None);
        self.stats.presented.fill(None);
    }

    /// Uses a window that the host already opened, instead of opening one
    /// in `Handler::start`: for an owner that needs the window's scale
    /// before it builds the application.
    pub fn adopt_window(&mut self, window: WindowId) {
        self.drop_watch.cancel(&mut self.presenter);
        self.force_present();
        self.frame_wakes.set_visible(true);
        self.window = Some(window);
    }

    /// The current key focus identity, including accepted pointer changes
    /// since the last build.
    pub fn focused_node_id(&self) -> Option<Id> {
        self.core.inter.focus
    }

    /// The nodes of the frame on screen.
    pub fn geometry(&self) -> Geometry<'_> {
        Geometry::new(&self.core.prev)
    }

    /// Calls to the actual child-positioning pass for this node in the frame.
    #[cfg(feature = "probe")]
    pub fn position_children_calls(&self, id: Id) -> Option<u32> {
        let at = self.core.prev.find(id)?;
        Some(self.core.prev.position_calls.get(at).copied().unwrap_or(0))
    }

    /// The frame on screen as JSON, for measuring layout from outside
    /// the process: every node's rectangle, padding, gap and, for text,
    /// its baseline. The format is described in the `dump` module. It
    /// walks the whole table, so call it for a screenshot or a test,
    /// never from a frame.
    pub fn layout_json(&self) -> String {
        let mut out = String::new();
        crate::dump::write(
            &self.core.prev,
            &self.core.texts,
            &self.core.trace_prev,
            self.scale.0,
            &mut out,
        );
        out
    }

    /// Drops every cache the frame pipeline keeps to avoid work: shaped
    /// text, retained chunks, reused layouts and paint hashes, and the
    /// copies `Ui::cached` would make. Interaction, retained state and
    /// the geometry table stay. The next frame is rendered from scratch,
    /// which makes it the reference for tests that compare what the
    /// retained path draws with what a rebuild draws.
    pub fn clear_caches(&mut self) {
        self.force_present();
        self.core.texts = crate::text_cache::TextCache::new();
        self.core.prev.cached.clear();
        self.painter = Painter::new();
        self.laid = layout::Laid::default();
    }

    /// Weak references to the glyph and line payloads of every live text
    /// of the cache, for tests that check what the cache keeps alive.
    pub fn text_payloads(&self) -> Vec<(std::sync::Weak<Shaped>, std::sync::Weak<Lines>)> {
        self.core.texts.payloads()
    }

    /// The theme.
    pub fn theme(&self) -> &Theme {
        &self.core.theme
    }

    /// Replaces the theme; it takes effect at the next frame, which this
    /// does not request (`EventCx::set_theme` does).
    pub fn set_theme(&mut self, theme: Theme) {
        self.core.theme = theme;
    }

    fn want(&mut self, host: &mut dyn Host, cause: Cause) {
        // input and wakes can coalesce with an already queued retry, or
        // with a frame that hover asked for.
        self.renew_retries();
        self.chases = 0;
        self.core.inter.hover_frames = 0;
        self.request_frame(host, cause);
    }

    pub(crate) fn renew_retries(&mut self) {
        self.painter.renew_glyph_retries();
        self.atlas_retry.reset();
        self.supersede_retry();
    }

    fn supersede_retry(&mut self) {
        // independent demand supersedes a queued retry. keep the limit
        // on consecutive misses, but watch the new scene if it submits.
        self.pending = match self.pending {
            Some(PendingSubmission::DropRetry | PendingSubmission::DropUpload) => None,
            Some(PendingSubmission::Retry) => Some(PendingSubmission::Parked),
            other => other,
        };
    }

    pub(crate) fn has_frame_cause(&self) -> bool {
        self.cause.is_some()
    }

    /// preserve the first cause since the previous frame.
    fn request_frame(&mut self, host: &mut dyn Host, cause: Cause) {
        self.cause.get_or_insert(cause);
        if let Some(w) = self.window.and_then(|id| host.window(id)) {
            if self.pending == Some(PendingSubmission::DropRetry) {
                // the display can drop an immediate retry in the same refresh.
                w.request_clock_frame();
            } else {
                w.request_frame();
            }
        }
    }

    /// Timer tokens are process-wide; each native window needs its own.
    pub fn frame_timer(&self) -> u64 {
        // Keep the selection measurement timer at FRAME_TIMER - 1 separate.
        self.window
            .map_or(FRAME_TIMER, |window| FRAME_TIMER - 2 - window.0)
    }

    /// Cancel a deferred frame before parking or closing this window.
    /// This clears the driver's deadline as well as the host timer. Calling
    /// it more than once is harmless. It does not cancel an immediate frame.
    pub fn cancel_frame_timer(&mut self, host: &mut dyn Host) {
        if self.timer.take().is_some() {
            host.cancel_timer(self.frame_timer());
        }
    }

    /// Wakes a frame at `at`, which `from` asked for: now when it is not
    /// in the future, else through the one host timer, kept at the
    /// earliest time asked.
    fn schedule(&mut self, host: &mut dyn Host, (at, from): (Time, &'static Location<'static>)) {
        if at <= host.now() {
            self.want(
                host,
                Cause {
                    kind: "timer",
                    at: Some(from),
                },
            );
        } else if self.timer.is_none_or(|(armed, _)| at < armed) {
            host.set_timer(at, self.frame_timer());
            self.timer = Some((at, from));
        }
    }

    /// Runs `call` with a context for the window and applies what it
    /// asked for; returns whether it said `handled`. A call asks for a
    /// frame by default; `kind` names the call in the frame's cause.
    fn with_cx(
        &mut self,
        host: &mut dyn Host,
        (window, kind): (WindowId, &'static str),
        request: bool,
        call: impl FnOnce(&mut A, &mut EventCx),
    ) -> bool {
        let mut cx = EventCx {
            host,
            window,
            request,
            request_at: None,
            disposition: InputDisposition::Unhandled,
            theme: None,
            focus: None,
            geometry: Geometry::new(&self.core.prev),
            primary_click: None,
            tab_destination: None,
        };
        call(&mut self.app, &mut cx);
        let EventCx {
            request,
            request_at,
            disposition,
            theme,
            focus,
            ..
        } = cx;
        if let Some(theme) = theme {
            self.core.theme = theme;
        }
        match focus {
            Some(FocusRequest::NextFrame(id)) => {
                self.core.inter.pending_focus = Some((id, 1));
            }
            Some(FocusRequest::Presented(id)) => {
                self.core.inter.focus = Some(id);
                self.core.inter.focus_visible = true;
                self.core.inter.pending_focus = None;
            }
            None => {}
        }
        if let Some(at) = request_at {
            self.schedule(host, at);
        }
        if request {
            self.want(host, Cause::of(kind));
        }
        disposition != InputDisposition::Unhandled
    }

    fn deliver(&mut self, host: &mut dyn Host, target: Option<Id>, event: &Event) -> bool {
        let Some(window) = self.window else {
            return false;
        };
        // a pointer event was built into a frame already: the application
        // asks for another one if it changes something
        let request = !matches!(event, Event::Pointer(_));
        self.with_cx(host, (window, "event"), request, |app, cx| {
            app.event(cx, target, event);
        })
    }

    /// Calls `App::start` once, as soon as the window exists. Whoever
    /// opens the window (`Handler::start`, or an owner that adopted one)
    /// reaches this through the first callback.
    fn ensure_started(&mut self, host: &mut dyn Host) {
        if self.started {
            return;
        }
        let Some(window) = self.window else {
            return;
        };
        self.started = true;
        let wake = host.waker();
        self.drop_watch.signal = Some(Arc::new(move || wake.wake()));
        self.with_cx(host, (window, "start"), true, A::start);
    }

    /// Hands the application what nobody consumed, and empties the queue.
    fn deliver_events(&mut self, host: &mut dyn Host) {
        let mut events = std::mem::take(&mut self.core.events);
        for e in &events {
            let moved = matches!(&e.event, Event::Pointer(p)
                if !matches!(p.kind, ev_host::PointerKind::Down | ev_host::PointerKind::Up));
            if !e.consumed() && !moved {
                self.deliver(host, e.target, &e.event);
            }
        }
        events.clear();
        self.core.events = events;
    }

    fn queue(&mut self, event: &Event, target: Option<Id>, consumed: bool) -> &mut UiEvent {
        let events = &mut self.core.events;
        let order = next_event_order(events);
        // compact at most once before a frame. keep arrival orders so
        // activations and clipboard samples still name the same events.
        if order == EVENT_LIMIT {
            events.retain(|event| !event.stationary);
        }
        if events.len() >= EVENT_LIMIT {
            let oldest = events.pop_front().expect("full queue");
            if oldest.claimed_mark.is_some() {
                self.core.evicted_mark = oldest.claimed_mark;
            }
            let marked = self
                .core
                .evicted_mark
                .unwrap_or_else(|| self.marked(self.text_owner));
            if let Some((_, open)) = crate::text_field::ime_binding(&oldest, marked) {
                self.core.evicted_mark = Some(open);
            }
            self.core.clipboard.evict_paste(oldest.order);
        }
        let mut queued = UiEvent::new(event.clone(), order, target, consumed);
        if matches!(event, Event::Key(_) | Event::Text(..)) {
            queued.claimed_mark = self.core.claimed_mark.take();
        }
        self.core.events.push_back_mut(queued)
    }

    #[cfg(all(target_os = "linux", feature = "linux-preview"))]
    fn defer_release(&mut self) -> bool {
        if let Some(paste) = &mut self.paste
            && paste.defer(self.core.events.back().expect("just queued input"))
        {
            let up = self.core.events.pop_back().expect("just queued release");
            self.core.claimed_mark = up.claimed_mark;
            return true;
        }
        false
    }

    fn samples_paste(&self, key: &ev_host::KeyEvent, target: Option<Id>) -> bool {
        use crate::node::ClipboardKeys;
        let paste = crate::text_field::is_paste(key);
        if !key.modifiers.ctrl() {
            return paste;
        }
        let grid_paste = crate::grid::clipboard_key(key) == Some('v');
        if !paste && !grid_paste {
            return false;
        }
        let keys = target
            .and_then(|id| self.core.prev.find(id))
            .map(|i| self.core.prev.decl[i].clipboard_keys);
        match keys {
            Some(ClipboardKeys::Field) => paste,
            Some(ClipboardKeys::Grid) => grid_paste,
            _ => false,
        }
    }

    // sample before the host changes, after queue eviction has released
    // the oldest paste's share of the budget. forwarding can route text
    // to a new field, but cannot grant it access to the clipboard image.
    fn sample_paste(&mut self, host: &mut dyn Host, order: usize, target: Option<Id>) {
        #[cfg(all(target_os = "linux", feature = "linux-preview"))]
        if let Some(paste) = &mut self.paste {
            let press = self.core.events.pop_back().expect("just queued paste");
            self.core.claimed_mark = press.claimed_mark;
            paste.request(press, self.core.inter.focus);
            return;
        }
        let clipboard = &mut self.core.clipboard;
        let text = host.clipboard_text();
        if text.is_none()
            && let Some(owner) = target
            && self.core.inter.focus == Some(owner)
        {
            clipboard.read_image(order, owner, || host.clipboard_image());
        }
        clipboard.pastes.push_back((order, text));
    }

    /// Enable asynchronous X11 text paste for a custom Linux host loop.
    /// Pass the host waker delivered to this driver's `Handler::wake`.
    /// Repeated setup leaves the existing reader and pending input intact.
    ///
    /// # Errors
    /// Returns an error if the clipboard reader thread cannot start.
    #[cfg(all(target_os = "linux", feature = "linux-preview"))]
    pub fn enable_x11_paste(&mut self, wake: ev_host::Waker) -> Result<(), String> {
        if self.paste.is_none() {
            self.paste = Some(Box::new(crate::linux::Paste::new(move || wake.wake())?));
        }
        Ok(())
    }

    #[cfg(all(target_os = "linux", feature = "linux-preview"))]
    pub(crate) fn poll_paste(&mut self, host: &mut dyn Host) {
        let Some((press, release, text)) = self
            .paste
            .as_mut()
            .and_then(|p| p.poll(self.core.inter.focus))
        else {
            return;
        };
        // pre_input already ran. replay only the widget-facing events.
        let queued = self.queue(&press.event, press.target, false);
        queued.forwarded = press.forwarded;
        let order = queued.order;
        self.core.clipboard.pastes.push_back((order, text));
        if let Some(up) = release {
            self.queue(&up.event, up.target, false).forwarded = up.forwarded;
        }
        self.want(host, Cause::of("input"));
        self.note_input(&press.event);
    }

    fn queue_stationary(&mut self, scroll: &Scroll, target: Option<Id>, scroller: Id) {
        let events = &mut self.core.events;
        if self.stationary_scroller == Some(scroller)
            && let Some(last) = events.back_mut()
            && last.stationary
            && last.target == target
            && let Event::Scroll(previous) = &mut last.event
            && previous.phase == scroll.phase
            && previous.unit == scroll.unit
            && previous.modifiers == scroll.modifiers
            && previous.inverted == scroll.inverted
        {
            *previous = *scroll;
            return;
        }
        // once saturated, reserve all slots for ordinary input until drain.
        if next_event_order(events) < EVENT_LIMIT {
            self.queue(&Event::Scroll(*scroll), target, true).stationary = true;
            self.stationary_scroller = Some(scroller);
        }
    }

    /// The cursor for the node under the pointer, from the frame on
    /// screen: its own, else its nearest ancestor's, else the pointing
    /// hand for clickable nodes.
    fn cursor_for(&self, hover: Option<Id>) -> Cursor {
        if let Some(cursor) = self.capture_cursor() {
            return cursor;
        }
        let t = &self.core.prev;
        let mut at = hover.and_then(|id| t.find(id));
        while let Some(i) = at {
            if let Some(c) = t.style(i).cursor {
                return c;
            }
            if t.has(i, flag::HIGHLIGHT) {
                return Cursor::PointingHand;
            }
            let parent = t.decl[i].parent;
            at = (parent != crate::node::NONE).then_some(parent as usize);
        }
        Cursor::Arrow
    }

    fn capture_cursor(&self) -> Option<Cursor> {
        let table = &self.core.prev;
        let mut at = table.find(self.core.inter.pressed?)?;
        if !table.has(at, flag::DRAG_HANDLE) {
            return None;
        }
        loop {
            if let Some(cursor) = table.style(at).cursor {
                return Some(cursor);
            }
            let parent = table.decl[at].parent;
            if parent == crate::node::NONE {
                return None;
            }
            at = parent as usize;
        }
    }

    fn set_cursor(&mut self, host: &mut dyn Host, cursor: Cursor) {
        if self.cursor != Some(cursor) {
            if let Some(w) = self.window.and_then(|id| host.window(id)) {
                w.set_cursor(cursor);
            }
            self.cursor = Some(cursor);
        }
    }

    /// Keeps the time of the oldest input a frame will show.
    fn note_input(&mut self, event: &Event) {
        if let Some(t) = event.time() {
            self.oldest_input = Some(self.oldest_input.map_or(t, |oldest| oldest.min(t)));
        }
    }

    /// Queues a pinch for the node it goes to; it asks for a frame.
    fn magnify(&mut self, event: &Event, m: &ev_host::Magnify, under: Option<Id>) -> bool {
        let target = magnify_target(&mut self.core, m, under);
        self.queue(event, target, false);
        true
    }

    #[allow(
        clippy::too_many_lines,
        reason = "keep routing and frame requests together for each input kind"
    )]
    fn input(
        &mut self,
        host: &mut dyn Host,
        window: WindowId,
        event: &Event,
        selection_scene: Option<SelectionHit>,
    ) {
        let hit = if let Some(selection) = selection_scene {
            Some(selection.node)
        } else {
            let hit = self.input_hit(event);
            if self.pre_input(host, window, event, hit) {
                return;
            }
            hit
        };
        let core = &mut self.core;
        let order = next_event_order(&core.events);
        // whether this event asks for a frame: only then is its time the
        // start of an input-to-present measurement
        let mut wanted = false;
        match event {
            Event::Pointer(p) => {
                let hover = core.inter.hover;
                let pressed_before = core.inter.pressed;
                let threshold = core.theme.drag_threshold;
                let changed =
                    core.inter
                        .pointer(&core.prev, &mut core.input, p, threshold, order, hit);
                let at = core.input.pointer;
                let hover_changed = hover != core.inter.hover;
                // a press may close a menu: with floats about, someone
                // may want to know even when nothing under it changed
                let outside = p.kind == ev_host::PointerKind::Down && !core.prev.floats.is_empty();
                // reserved surfaces track motion so hover and cursor stay
                // current even when a move hits the same node
                let tracked =
                    hit.is_some_and(|i| core.prev.has(i, flag::WHEEL | flag::TRACK_POINTER));
                // every button down and up is listed, whoever uses it: a
                // middle click or a press on nothing is the application's
                let edge = matches!(
                    p.kind,
                    ev_host::PointerKind::Down | ev_host::PointerKind::Up
                );
                let primary = matches!(p.button, Some(ev_host::Button::Left) | None);
                let press_owner = if primary && p.kind == ev_host::PointerKind::Up {
                    pressed_before
                } else {
                    core.inter.pressed
                };
                // the primary press or release an interactive node took
                // is in its response already
                // a modal float swallows what lands outside it
                let blocked = at.is_some() && hit.is_none() && core.prev.modal_root().is_some();
                let used = edge && (blocked || primary && press_owner.is_some());
                let used = used || selection_scene.is_some();
                // a primary press or release on nothing is queued for the
                // next frame without asking for one (an idle window stays
                // idle); the other buttons have no response to wait for
                // on every node, so they ask
                let urgent = changed || outside || tracked || (edge && !primary);
                if edge || urgent {
                    // moves that change nothing are not worth queueing
                    let target = hit.and_then(|i| Interaction::target_for_hit(&core.prev, i));
                    let epoch = core.press_epoch;
                    let dragging = core.inter.dragging(press_owner);
                    // a field can move its selection on this event. a
                    // private selection scene never visits the field.
                    let claimed_mark = if selection_scene.is_none() {
                        core.claimed_mark.take()
                    } else {
                        None
                    };
                    let queued = self.queue(event, target, used);
                    queued.claimed_mark = claimed_mark;
                    queued.pointer_press = press_owner;
                    queued.pointer_dragging = dragging;
                    queued.pointer_epoch = epoch;
                    {
                        queued.selection_scene = selection_scene.map(|selection| selection.token);
                    }
                    wanted |= urgent;
                }
                if hover_changed {
                    let cursor = self.cursor_for(self.core.inter.hover);
                    self.set_cursor(host, cursor);
                }
            }
            Event::Scroll(s) => {
                let under = hit.and_then(|i| Interaction::target_for_hit(&core.prev, i));
                let line = core.theme.scroll_line;
                let routed = core.inter.scroll(
                    &core.prev,
                    &mut core.states,
                    &mut core.input,
                    s,
                    line,
                    under,
                );
                // the scroll hit-tested where the wheel is
                let target = core.inter.under;
                match routed {
                    Routed::Consumed {
                        changed,
                        stationary,
                    } => {
                        if let Some(scroller) = stationary
                            && matches!(
                                s.phase,
                                ScrollPhase::None | ScrollPhase::Changed | ScrollPhase::Momentum
                            )
                        {
                            self.queue_stationary(s, target, scroller);
                        } else {
                            self.queue(event, target, true);
                        }
                        wanted |= changed;
                    }
                    Routed::ToApp { target } => {
                        self.queue(event, target, false);
                        wanted = true;
                    }
                }
            }
            Event::Magnify(m) => {
                let under = hit.and_then(|i| Interaction::target_for_hit(&core.prev, i));
                wanted = self.magnify(event, m, under);
            }
            Event::Key(k) => {
                let routed = core.inter.key(&core.prev, &mut core.input, k, order);
                match routed {
                    Routed::Consumed { changed, .. } => {
                        let focus = self.core.inter.focus;
                        self.queue(event, focus, true);
                        if changed || self.core.inter.dismissed.is_some() {
                            wanted = true;
                        }
                    }
                    Routed::ToApp { target } => {
                        self.queue(event, target, false);
                        #[cfg(all(target_os = "linux", feature = "linux-preview"))]
                        if self.defer_release() {
                            return;
                        }
                        if self.samples_paste(k, target) {
                            self.sample_paste(host, order, target);
                        }
                        wanted = true;
                    }
                }
            }
            _ => {}
        }
        if wanted {
            self.want(host, Cause::of("input"));
            self.note_input(event);
        }
    }

    // interception and routing see the same presented geometry. reuse the
    // hit, including a miss, for this event only. wheel capture is separate.
    fn input_hit(&self, event: &Event) -> Option<usize> {
        let position = match event {
            Event::Pointer(p) if p.kind != PointerKind::Left => p.position,
            Event::Scroll(s) => s.position,
            Event::Magnify(m) => m.position,
            _ => return None,
        };
        self.core.prev.hit(crate::interact::point(position))
    }

    fn pre_input(
        &mut self,
        host: &mut dyn Host,
        window: WindowId,
        event: &Event,
        hit: Option<usize>,
    ) -> bool {
        self.take_composition_end(host);
        let target = match event {
            Event::Key(_) | Event::Text(..) => self.core.inter.focus,
            _ => hit.and_then(|i| Interaction::target_for_hit(&self.core.prev, i)),
        };
        let mut requested = false;
        let mut disposition = InputDisposition::Unhandled;
        let primary_click = match event {
            Event::Pointer(p)
                if p.kind == PointerKind::Up && p.button.is_none_or(|b| b == Button::Left) =>
            {
                self.core.inter.primary_click(
                    target,
                    crate::interact::point(p.position),
                    self.core.theme.drag_threshold,
                )
            }
            _ => None,
        };
        let tab_destination = match event {
            Event::Key(key) => self.core.inter.tab_destination(&self.core.prev, key),
            _ => None,
        };
        let handled = self.with_cx(host, (window, "pre_input"), false, |app, cx| {
            cx.primary_click = primary_click;
            {
                cx.tab_destination = tab_destination;
            }
            app.pre_input(cx, target, event);
            disposition = cx.disposition;
            requested = cx.request || cx.request_at.is_some_and(|(at, _)| at <= cx.now());
        });
        if let InputDisposition::Field(field) = disposition
            && matches!(event, Event::Key(_) | Event::Text(..))
        {
            let queued = self.queue(event, Some(field), false);
            queued.forwarded = true;
            let order = queued.order;
            #[cfg(all(target_os = "linux", feature = "linux-preview"))]
            if self.defer_release() {
                return true;
            }
            if let Event::Key(key) = event
                && crate::text_field::is_paste(key)
            {
                self.sample_paste(host, order, target.filter(|&id| id == field));
            }
            self.want(host, Cause::of("input"));
            self.note_input(event);
            return true;
        }
        if handled && !matches!(event, Event::Focus(false)) {
            if let Event::Text(text, _) = event {
                // keep only the transaction boundary, without queuing
                // the application's text or waking the window.
                self.core.claimed_mark = Some(crate::text_field::opens_mark(text));
            }
            // an intercepted event separates two otherwise identical runs.
            self.stationary_scroller = None;
            let canceled = if disposition == InputDisposition::PreservePress
                && matches!(event, Event::Scroll(_) | Event::Magnify(_))
            {
                false
            } else {
                self.core.cancel_press()
            };
            if canceled {
                self.want(host, Cause::of("input"));
            }
            if requested || canceled {
                self.note_input(event);
            }
            // ownership hides actions, not the latest physical input sample.
            let input = &mut self.core.input;
            match event {
                Event::Pointer(p) => {
                    input.pointer =
                        (p.kind != PointerKind::Left).then(|| crate::interact::point(p.position));
                    input.modifiers = p.modifiers;
                }
                Event::Scroll(s) => {
                    input.pointer = Some(crate::interact::point(s.position));
                    input.modifiers = s.modifiers;
                }
                Event::Magnify(m) => {
                    input.pointer = Some(crate::interact::point(m.position));
                    input.modifiers = m.modifiers;
                }
                Event::Key(k) => input.modifiers = k.modifiers,
                _ => {}
            }
        }
        handled
    }

    fn cancel_async_pointer(&mut self, host: &mut dyn Host, window: WindowId, had_press: bool) {
        if self.core.cancel_press() {
            self.want(host, Cause::of("input-scene-canceled"));
        }
        if had_press {
            self.end_app_pointer_capture(host, window);
        }
    }

    fn end_app_pointer_capture(&mut self, host: &mut dyn Host, window: WindowId) {
        self.with_cx(
            host,
            (window, "input-scene-app-release"),
            false,
            |app, cx| {
                app.pointer_gesture_canceled(cx);
            },
        );
    }

    /// Where a position falls, for events that carry one.
    fn target_at(&self, (x, y): (f32, f32)) -> Option<Id> {
        Interaction::target(&self.core.prev, crate::interact::point((x, y)))
    }

    // the phases of a frame read best in one place, in order.
    #[allow(clippy::too_many_lines)]
    fn run_frame(&mut self, host: &mut dyn Host, time: &FrameTime) {
        let Some(window) = self.window else {
            return;
        };
        self.take_composition_end(host);
        let marked = self.marked(self.text_owner);
        // The owner can wake a parked upload directly. No request joined
        // it in that case. Every driver continuation carries a cause.
        if self.atlas_retry.direct && !self.has_frame_cause() {
            self.renew_retries();
        } else if self.last_presentation == Some(Presentation::Deferred)
            || matches!(
                self.pending,
                Some(PendingSubmission::Retry | PendingSubmission::DropRetry)
            )
        {
            // a retry asks exactly once. the window owner or input method
            // can request the same frame without going through want.
            let (coalesced, visible) = host.window(window).map_or((Some(false), false), |w| {
                (w.frame_requests_coalesced(), scene_visible(w))
            });
            // this frame may consume newly ready work before its host
            // wake runs. begin retires the previous frame's worker ticket.
            if coalesced == Some(true)
                || (marked && self.core.claimed_mark.is_some())
                || (visible && (self.frame_wakes.take() || self.presenter.images_need_retry()))
            {
                self.atlas_retry.reset();
                self.supersede_retry();
            } else if coalesced == Some(false)
                && self.pending == Some(PendingSubmission::DropRetry)
                && (self.drop_watch.serial.is_none() || !visible)
            {
                // only skip a canceled retry when no other request joined it.
                self.pending = None;
                self.cause = None;
                self.drop_watch.cancel(&mut self.presenter);
                return;
            }
        }
        // declared before everything of the frame, so it ends after it
        // on every way out, a panic included. a retry skipped above was
        // no frame: it has no interval and takes no number.
        let _frame = signpost::frame(self.stats.frames + 1);
        self.painter.begin(&self.atlas);
        let frame_wake = self.frame_wakes.begin(host.waker());
        self.core.window_visible = self.frame_wakes.visible();
        #[cfg(feature = "perf")]
        crate::selection_measure::frame_start(window, || host.now(), || host.waker());
        let now = time.now;
        let mut phases = PhaseTimes {
            input: std::mem::take(&mut self.input_nanos),
            ..PhaseTimes::default()
        };
        // each phase's interval opens before its clock starts and ends
        // after the clock is read: `PhaseTimes` never holds the cost of a
        // signpost, and a recording shows the same stretches.
        let span = signpost::interval(c"build");
        let t = Instant::now();
        let frame_start = t;
        // resolve crossed callbacks before deciding which fields a
        // cached declaration can keep without running.
        self.core.ime = crate::text_field::ImeBatch::bind(
            self.core.events.make_contiguous(),
            self.text_owner,
            self.core.text_snapshot.is_some(),
            self.core.inter.focus,
            marked,
            self.core.evicted_mark.take(),
            self.core.claimed_mark,
        );
        self.core.begin(self.size, self.scale, now, window);
        if self.cause.is_none() {
            self.chases = 0;
            self.core.inter.hover_frames = 0;
        }
        self.stats.cause = self.cause.take().unwrap_or(Cause::of("host"));
        self.core.stats = self.stats;
        self.core.frame_time = *time;
        {
            let mut ui = Ui {
                core: &mut self.core,
                shaper: &*self.shaper,
                draft_pool: self.draft_pool.as_ref().map(|pool| (pool, &frame_wake)),
            };
            self.app.build(&mut ui);
        }
        self.with_cx(host, (window, "after build"), false, A::after_build);
        // a driver can adopt a hidden window, or after_build can hide it
        // before the host delivers the visibility event. retire this
        // frame's ticket before paint can lend it to a worker.
        if !host.window(window).is_some_and(scene_visible) {
            self.frame_wakes.set_visible(false);
            self.drop_watch.cancel(&mut self.presenter);
        }
        self.core.finish_build();
        self.core.inter.end_frame();
        phases.build = nanos(t);
        drop(span);

        let span = signpost::interval(c"layout");
        let t = Instant::now();
        let env = Env {
            window: self.size,
            scale: self.scale.0,
        };
        let core = &mut self.core;
        let unchanged = if core.table.flows.active().is_empty() {
            layout::layout(
                &mut core.table,
                &mut core.prev,
                &mut self.frozen,
                &mut core.texts,
                env,
                &mut self.laid,
            )
        } else {
            layout::measure_flow(
                &mut core.table,
                &core.prev,
                &mut self.frozen,
                &mut core.texts,
                env,
                &mut self.laid,
            );
            for index in 0..core.table.flows.active().len() {
                layout::place_flow_float(&mut core.table, &core.prev, env, index);
                self.app.logical_layout(&mut crate::LogicalLayoutCx {
                    table: &mut core.table,
                    index,
                    env,
                    now,
                    target: time.target,
                    started: frame_start,
                    request: &mut core.request,
                    request_from: &mut core.request_from,
                });
                assert!(
                    core.table.flows.active()[index].resolved,
                    "logical page must be resolved before painting"
                );
            }
            layout::finish_flows(&mut core.table, &core.prev, env);
            false
        };
        // every frame settles one more float of a chain. floats that wait for
        // each other may never settle, so they get as many frames as a chain
        let anchors = layout::late_anchors(&core.table) && self.chases < core.table.floats.len();
        // hover follows the new layout before anything is painted
        let moved = core.inter.refresh(&mut core.table, &core.prev, &core.input);
        phases.layout = nanos(t);
        drop(span);

        let span = signpost::interval(c"hash");
        let t = Instant::now();
        let paint_env = PaintEnv {
            frame_wake: &frame_wake,
            table: &core.table,
            texts: &core.texts,
            shaper: &*self.shaper,
            atlas: &self.atlas,
            arena: &self.arena,
            scale: self.scale.0,
        };
        if !unchanged {
            self.painter.hash(&paint_env);
        }
        phases.hash = nanos(t);
        drop(span);

        let span = signpost::interval(c"paint");
        let t = Instant::now();
        let label_progress = self.painter.build(&paint_env);
        let mut row_progress = false;
        self.frame
            .begin(self.size, self.scale, core.theme.clear_color());
        self.painter.assign(&core.table);
        self.painter.draw(&paint_env, &mut self.frame, Scope::Tree);
        self.painter.transients(
            &paint_env,
            &mut self.frame,
            &core.inter,
            &core.theme,
            Scope::Tree,
        );
        let mut paint_request = None;
        let mut paint_at = None;
        core.trace.surfaces.clear();
        if let Some(guard) = &mut self.scene_guard {
            guard.begin_paint();
        }
        self.app.paint(&mut PaintCx {
            frame_wake: &frame_wake,
            row_progress: &mut row_progress,
            table: &core.table,
            frame: &mut self.frame,
            scale: self.scale,
            request: &mut paint_request,
            request_at: &mut paint_at,
            capture: &mut core.capture,
            semantics: &mut core.semantics,
            trace: core.trace.on.then_some(&mut core.trace),
            scene: self.scene_guard.as_deref_mut(),
            window,
            now,
            target: time.target,
            started: frame_start,
        });
        for k in 0..core.table.floats.len() {
            let scope = Scope::Float(k);
            self.frame.layer();
            self.painter.draw(&paint_env, &mut self.frame, scope);
            self.painter
                .transients(&paint_env, &mut self.frame, &core.inter, &core.theme, scope);
            let root = core.table.floats[k].node as usize;
            self.app.paint_float(
                &mut PaintCx {
                    frame_wake: &frame_wake,
                    row_progress: &mut row_progress,
                    table: &core.table,
                    frame: &mut self.frame,
                    scale: self.scale,
                    request: &mut paint_request,
                    request_at: &mut paint_at,
                    capture: &mut core.capture,
                    semantics: &mut core.semantics,
                    trace: None,
                    // Proof is limited to main-tree SurfaceViews.
                    scene: None,
                    window,
                    now,
                    target: time.target,
                    started: frame_start,
                },
                core.table.decl[root].id,
            );
        }
        if let Some(guides) = core.guides {
            crate::guides::paint(
                guides,
                &core.table,
                &core.texts,
                &core.trace.surfaces,
                &mut self.frame,
                self.scale.0,
            );
        }
        if core.trace.on {
            std::mem::swap(&mut core.trace.surfaces, &mut core.trace_prev);
        }
        self.painter.sweep();
        self.stats.nodes = u32::try_from(core.table.len()).unwrap_or(u32::MAX);
        self.stats.spilled_styles =
            u32::try_from(core.table.spilled_styles.len()).unwrap_or(u32::MAX);
        self.stats.texts_shaped = core.texts.shaped;
        self.stats.texts_wrapped = core.texts.wrapped;
        self.stats.duplicate_ids = core.duplicate_ids;
        self.stats.nodes_cached = core.nodes_cached;
        self.stats.layers = u32::try_from(core.table.units.len()).unwrap_or(u32::MAX);
        self.stats.layers_rebuilt = self.painter.rebuilt;
        self.stats.instances_emitted = self.painter.emitted;
        core.commit();
        phases.paint = nanos(t);
        drop(span);

        // a watched row can arrive after begin retired the worker wake.
        // give that receipt the same upload allowance as a delivered wake.
        // fewer missing labels alone can also mean a label disappeared.
        if row_progress {
            self.atlas_retry.reset();
        }
        // progress during build or paint belongs to this submission.
        // image resolution in the presenter clears the previous wait.
        if matches!(
            self.pending,
            Some(
                PendingSubmission::Retry
                    | PendingSubmission::DropRetry
                    | PendingSubmission::DropUpload
            )
        ) && (label_progress || row_progress || self.presenter.images_need_retry())
        {
            self.supersede_retry();
        }
        let span = signpost::interval(c"render");
        let t = Instant::now();
        self.present(
            host,
            window,
            time,
            #[cfg(feature = "perf")]
            phases,
        );
        phases.render = nanos(t);
        drop(span);
        if matches!(
            self.last_presentation,
            Some(Presentation::Submitted | Presentation::Deferred)
        ) {
            self.atlas_retry.credit(self.painter.glyph_progress());
        }
        let uploading = self.last_presentation == Some(Presentation::Deferred)
            && self
                .atlas_retry
                .advance(self.atlas.epoch(), self.frame.atlas_slot_limit());
        // keep explicit requests independent of the painter's own recovery.
        if self.core.request || paint_request.is_some() || moved || anchors {
            self.atlas_retry.reset();
            self.supersede_retry();
        }
        if self.core.request || paint_request.is_some() || self.core.inter.focus_asked {
            self.chases = 0;
            self.core.inter.hover_frames = 0;
        } else if anchors {
            self.chases += 1;
        }
        if self.painter.needs_frame(&self.atlas, &self.frame) && self.frame_wakes.visible() {
            paint_request.get_or_insert(Location::caller());
        }
        #[cfg(feature = "perf")]
        let placement = crate::selection_measure::observing(window, None).then(Instant::now);
        self.with_cx(
            host,
            (window, "native browser placement"),
            false,
            A::place_native_browsers,
        );
        #[cfg(feature = "perf")]
        let placement = placement.map(nanos);
        self.stats.frames += 1;
        self.stats.phases = phases;
        let again = if self.core.request {
            Some(Cause {
                kind: "build",
                at: self.core.request_from,
            })
        } else if paint_request.is_some() {
            Some(Cause {
                kind: "paint",
                at: paint_request,
            })
        } else if moved {
            Some(Cause::of("hover"))
        } else if anchors {
            Some(Cause::of("anchor"))
        } else if uploading {
            Some(Cause::of("atlas"))
        } else {
            (self.pending == Some(PendingSubmission::Retry)
                && self.last_presentation == Some(Presentation::Unavailable))
            .then_some(Cause::of("retry"))
        };
        if let Some(disposition) = self.last_presentation {
            self.capture_requested(disposition);
            self.presenter.finish_frame(&mut self.frame);
            if let Some(last) = &mut self.last
                && last.revision.is_some()
            {
                std::mem::swap(&mut last.frame, &mut self.frame);
            }
        }
        self.after_frame(host, again, paint_at);
        #[cfg(feature = "perf")]
        if let Some(placement) = placement {
            crate::selection_measure::frame_finished(
                window,
                now,
                phases.render,
                placement,
                nanos(frame_start),
                again,
            );
        }
    }

    /// Submit or reuse the frame and record the outcome before capture.
    fn present(
        &mut self,
        host: &mut dyn Host,
        window: WindowId,
        time: &FrameTime,
        #[cfg(feature = "perf")] phases: PhaseTimes,
    ) {
        #[cfg(feature = "perf")]
        let measure_begin = crate::selection_measure::observing(window, None).then(|| {
            crate::selection_measure::poll(window, &self.presenter, || host.waker());
            host.now()
        });
        let palette = &self.core.theme.palette;
        let presenter = &mut self.presenter;
        let previous = presenter.serial();
        // sample before the backend can take uploads. an atlas reset
        // during presentation invalidates the next match.
        let mut revision = self
            .last
            .as_ref()
            .filter(|_| self.core.capture.is_none())
            .map(|_| Revision {
                serial: previous,
                epoch: self.atlas.epoch(),
            });
        let mut elided = false;
        let mut armed = false;
        #[cfg(feature = "perf")]
        let mut render_timing = None;
        #[cfg(feature = "perf")]
        let mut repeats = false;
        let stats = host.window(window).map(|w| {
            // even a successful draw while hidden (such as a resize)
            // cannot stand in for the next visible submission.
            let visible = scene_visible(w);
            if !visible {
                revision = None;
            }
            if let Some(tag) = self.core.capture
                && presenter.queue_capture(tag)
            {
                self.core.capture = None;
            }
            let watch = visible && self.drop_watch.eligible(self.pending);
            // Evaluate the same driver gate for measured and ordinary
            // frames. A trace records eligibility but still attempts a draw.
            let reuse = self.last.as_mut().zip(revision).filter(|(last, current)| {
                last.can_reuse(*current, time.kind, &self.frame, palette, &self.atlas)
            });
            #[cfg(feature = "perf")]
            if measure_begin.is_some() {
                repeats = reuse.is_some();
                armed = self.drop_watch.arm(presenter, watch);
                let (stats, timing) = presenter.present_measured(&self.frame, palette, w, time);
                render_timing = timing;
                return stats;
            }
            if let Some((last, _)) = reuse
                && presenter.reuse_frame(&mut self.frame, w)
            {
                last.elided += 1;
                elided = true;
                return RenderStats {
                    skipped: true,
                    ..RenderStats::default()
                };
            }
            armed = self.drop_watch.arm(presenter, watch);
            presenter.present(&self.frame, palette, w, time)
        });
        // None means there was no attempt to classify.
        let disposition = (!elided).then(|| {
            stats
                .as_ref()
                .map_or(Presentation::Failed, |stats| presenter.disposition(stats))
        });
        self.stats.render = stats.unwrap_or_default();
        let serial = presenter.serial();
        let submitted =
            (disposition == Some(Presentation::Submitted) && serial > previous).then_some(serial);
        if !elided {
            self.drop_watch.commit(presenter, armed, submitted);
        }
        let accepted = submitted.is_some()
            || (disposition == Some(Presentation::Submitted) && previous == 0 && serial == 0);
        if !elided && let Some(last) = &mut self.last {
            last.revision = revision
                .filter(|_| accepted)
                .map(|r| Revision { serial, ..r });
            // native placement may install the next theme before finish_frame.
            if last.revision.is_some() {
                last.palette.clone_from(palette);
            }
        }
        if let Some(guard) = &mut self.scene_guard {
            guard.commit(submitted, &self.core.prev);
        }
        #[cfg(feature = "perf")]
        if let Some(begin) = measure_begin {
            let draw = self.measured(
                time,
                phases,
                (begin, host.now()),
                submitted,
                render_timing,
                repeats,
            );
            crate::selection_measure::draw(window, &draw);
        }
        self.account_frame(host, window, disposition, submitted, accepted || elided);
    }

    /// The draw trace's record of this render call.
    #[cfg(feature = "perf")]
    fn measured(
        &self,
        time: &FrameTime,
        phases: PhaseTimes,
        (begin, end): (Time, Time),
        serial: Option<u64>,
        render_timing: Option<ev_draw::render::RenderTiming>,
        repeats: bool,
    ) -> crate::selection_measure::Draw {
        crate::selection_measure::Draw {
            time: *time,
            phases,
            begin,
            end,
            serial,
            skipped: self.stats.render.skipped,
            repeats,
            render_timing,
            highlight: None,
            presented: None,
            dropped: false,
            browser_placement_ns: None,
            driver_ns: None,
            // the probe fills build_begin and annotations, and next
            // arrives with frame_finished.
            build_begin: begin,
            cause: self.stats.cause,
            next: None,
            render_stats: self.stats.render,
            annotations: [None; 2],
        }
    }

    /// Only new serials enter the latency ring. A reused frame still
    /// consumes pending input and can carry a semantic update.
    fn account_frame(
        &mut self,
        host: &mut dyn Host,
        window: WindowId,
        disposition: Option<Presentation>,
        submitted: Option<u64>,
        scene_current: bool,
    ) {
        // an upload yields before a drawable can be requested. a miss
        // or a reused frame still counts as a display opportunity.
        if disposition != Some(Presentation::Deferred) {
            self.drop_watch.opportunities = self.drop_watch.opportunities.saturating_add(1);
        }
        self.last_presentation = disposition;
        self.stats.oldest_input = self.oldest_input;
        self.pending = match disposition {
            None | Some(Presentation::Submitted | Presentation::Failed) => {
                self.atlas_retry.complete_direct();
                self.oldest_input = None;
                None
            }
            // a fresh upload budget never grants another draw or drop retry.
            Some(Presentation::Deferred) => {
                self.atlas_retry.direct = true;
                match self.pending {
                    Some(PendingSubmission::DropRetry) => Some(PendingSubmission::DropUpload),
                    other => other,
                }
            }
            Some(Presentation::Unavailable) if self.pending.is_none() && self.cause.is_none() => {
                Some(PendingSubmission::Retry)
            }
            Some(Presentation::Covered | Presentation::Unavailable) => {
                Some(PendingSubmission::Parked)
            }
        };
        let (presenter, latency) = (&self.presenter, &mut self.core.latency);
        self.stats.gpu_time = presenter.gpu_time();
        self.stats.presented = self.submissions.map(|s| presenter.presented_at(s?.get()));
        latency.poll(
            submitted.zip(self.stats.oldest_input),
            |serial| {
                // use the same report for the frame history and its sample.
                if Some(serial) != submitted
                    && let Some(i) = self
                        .submissions
                        .iter()
                        .position(|s| *s == NonZeroU64::new(serial))
                {
                    return self.stats.presented[i];
                }
                presenter.presented_at(serial)
            },
            |serial| presenter.was_dropped(serial),
        );
        self.submissions.rotate_right(1);
        self.submissions[0] = submitted.and_then(NonZeroU64::new);
        let Some(update) = &mut self.core.semantics else {
            return;
        };
        if disposition == Some(Presentation::Failed) {
            // a later draw may still show this change. only the one-shot
            // announcement belongs exclusively to the failed attempt.
            if let Some(snapshot) = update
                && !snapshot.announcement.is_empty()
            {
                Arc::make_mut(snapshot).announcement.clear();
            }
        } else if scene_current
            && let Some(w) = host.window(window)
            && scene_visible(w)
        {
            let snapshot = update.take();
            self.core.semantics = None;
            w.set_semantics(snapshot);
        }
    }

    /// Reads the frame back for a capture the application asked for.
    fn capture_requested(&mut self, disposition: Presentation) {
        // even a failed attempt may have spent its upload allowance.
        // keep the newest request without starting a second draw.
        if matches!(disposition, Presentation::Deferred | Presentation::Failed) {
            return;
        }
        let Some(tag) = self.core.capture.take() else {
            return;
        };
        if let Some(pixels) = self
            .presenter
            .capture(&self.frame, &self.core.theme.palette)
        {
            self.app.captured(tag, &pixels);
        } else if disposition == Presentation::Covered {
            // only the capture tried to upload. let reveal or another
            // independent request finish it without waking a hidden window.
            self.core.capture = Some(tag);
        }
    }

    fn apply_window_requests(&mut self, host: &mut dyn Host) {
        let core = &mut self.core;
        if let Some((width, height)) = core.resize.take()
            && let Some(w) = self.window.and_then(|id| host.window(id))
        {
            w.set_size(width, height);
        }
        if let Some(menus) = core.menus.take() {
            host.set_menus(&menus);
        }
    }

    fn marked(&self, owner: Option<Id>) -> bool {
        self.core.text_snapshot.map_or_else(
            || owner.is_some() && self.core.ime.active == owner,
            |(_, snapshot)| snapshot.mark.is_some(),
        )
    }

    // a stale native commit has no public event. order its effect like
    // a commit taken in pre_input, after any keys already in the batch.
    fn take_composition_end(&mut self, host: &mut dyn Host) -> bool {
        if self.marked(self.text_owner)
            && self
                .window
                .and_then(|id| host.window(id))
                .is_some_and(ev_host::Window::take_composition_end)
        {
            self.core.claimed_mark = Some(false);
            return true;
        }
        false
    }

    fn should_end_composition(&self, owner: Option<Id>, ended: Option<Id>) -> bool {
        // the input method already holds the latest mark. ending an
        // older transaction now would discard the new mark's text.
        if self.marked(owner) {
            return false;
        }
        // undo can end marked text without moving its keyboard owner.
        self.core.ime.needs_resync
            || (owner != self.text_owner && self.text_input.is_some())
            || ended.is_some_and(|id| {
                self.text_owner.is_none_or(|owner| owner == id) || self.core.inter.focus == Some(id)
            })
    }

    fn finish_clipboard(&mut self, host: &mut dyn Host) {
        let clipboard = &mut self.core.clipboard;
        #[cfg(all(target_os = "linux", feature = "linux-preview"))]
        if let Some(paste) = &mut self.paste {
            paste.finish_frame(clipboard.pending.as_deref());
        }
        if let Some(text) = clipboard.pending.take() {
            host.set_clipboard_text(&text);
            clipboard.text = Some(text);
        } else if let Some((_, text)) = clipboard.pastes.pop_back() {
            clipboard.text = text;
        }
        clipboard.pastes.clear();
        clipboard.images.clear();
        std::mem::swap(&mut clipboard.accepted, &mut clipboard.accepting);
        clipboard.accepting.clear();
    }

    /// What follows a frame that is on its way to the screen: the next
    /// frame and timer, the cursor, the input method, and the events
    /// nobody consumed.
    fn after_frame(
        &mut self,
        host: &mut dyn Host,
        again: Option<Cause>,
        paint_at: Option<(Time, &'static Location<'static>)>,
    ) {
        self.apply_window_requests(host);
        self.finish_clipboard(host);
        let core = &mut self.core;
        let wake_at = [core.wake_at.take(), paint_at]
            .into_iter()
            .flatten()
            .min_by_key(|(at, _)| *at);
        let override_cursor = core.cursor.take();
        let published = core.text_input.take();
        let kept = core.text_input_keep.take();
        let ended = core.text_input_end.take();
        let focus = core.inter.focus;
        let secret_focus = core.secret_focus;
        let local_rect = core
            .prev
            .text_claim
            .filter(|c| Some(c.owner) == focus)
            .and_then(|claim| {
                crate::logical_flow::text_geometry(&core.prev, claim, self.scale.0, self.size)
            });
        let hover = core.inter.hover;
        let cursor = self
            .capture_cursor()
            .or(override_cursor)
            .unwrap_or_else(|| self.cursor_for(hover));
        self.set_cursor(host, cursor);
        let published = published.filter(|(id, ..)| Some(*id) == focus);
        // only the accepted publication can own the next batch. a cached
        // field can keep its generation even when its caret rectangle moves.
        if let Some((id, _, snapshot)) = &published {
            self.core.text_snapshot = snapshot.map(|s| (*id, s));
        } else if kept.is_none() || kept != focus || kept != self.text_owner {
            self.core.text_snapshot = None;
        }
        let mut wanted = published.map(|(_, input, _)| input);
        // a node that says its description did not change leaves the host's
        // copy alone: nothing is built or compared
        let mut unchanged = wanted.is_none() && kept.is_some() && kept == focus;
        if let Some(rect) = local_rect {
            if let Some(input) = &mut wanted {
                input.rect = rect;
            } else if unchanged
                && self.text_owner == focus
                && let Some(input) = self.text_input.as_ref().filter(|input| input.rect != rect)
            {
                let mut input = input.clone();
                input.rect = rect;
                wanted = Some(input);
                unchanged = false;
            }
        }
        let owner = if wanted.is_some() {
            focus
        } else if unchanged && self.text_input.is_some() {
            self.text_owner
        } else {
            None
        };
        // the old field kept its marked text as typed on blur. the new
        // owner may already have a mark of its own, so even equal
        // descriptions from different nodes must reach the host.
        let handover = owner != self.text_owner;
        if self.should_end_composition(owner, ended)
            && let Some(w) = self.window.and_then(|id| host.window(id))
        {
            w.end_composition();
        }
        // a new field publication can rebase the mark even if its
        // displayed text, selection and rectangle all compare equal.
        if !(unchanged && self.text_input.is_some() && !handover)
            && (self.core.text_snapshot.is_some() || wanted != self.text_input || handover)
        {
            if let Some(w) = self.window.and_then(|id| host.window(id)) {
                if let (Some((_, snapshot)), Some(input)) = (self.core.text_snapshot, &wanted) {
                    w.set_text_input_with_mark(input.clone(), snapshot.mark);
                } else {
                    w.set_text_input(wanted.clone());
                }
            }
            self.text_input = wanted;
        }
        self.text_owner = owner;
        // secure event input follows the keyboard: on while a secret field
        // has it, off the frame after it left (or the field was removed)
        let secure = secret_focus;
        if secure != self.secure
            && let Some(w) = self.window.and_then(|id| host.window(id))
        {
            w.set_secure_input(secure);
            self.secure = secure;
        }
        if let Some(cause) = again {
            self.request_frame(host, cause);
        }
        if let Some(at) = wake_at {
            self.schedule(host, at);
        }
        self.deliver_events(host);
    }
}

impl<A: App, P: Presenter> Handler for Driver<A, P> {
    fn start(&mut self, host: &mut dyn Host) {
        self.force_present();
        self.window = Some(host.open_window(self.options.clone()));
        self.ensure_started(host);
    }

    #[allow(
        clippy::too_many_lines,
        reason = "keep window event ordering and asynchronous routing in one place"
    )]
    fn event(&mut self, host: &mut dyn Host, window: WindowId, event: Event) {
        if self.window != Some(window) {
            return;
        }
        #[cfg(feature = "perf")]
        if let Event::Pointer(pointer) = &event {
            crate::selection_measure::received(window, *pointer, || host.now());
        }
        // an adopted window never passed through `start`
        self.ensure_started(host);
        #[cfg(all(target_os = "linux", feature = "linux-preview"))]
        {
            self.poll_paste(host);
            if let Some(paste) = &mut self.paste {
                paste.cancel_on(&event);
            }
        }
        let mut selection_scene = None;
        if let Some(guard) = &mut self.scene_guard {
            let had_press = guard.has_press();
            if matches!(
                event,
                Event::Focus(false) | Event::Visibility(false) | Event::Resized { .. }
            ) {
                guard.invalidate();
                self.cancel_async_pointer(host, window, had_press);
            } else if let Event::Pointer(p) = &event {
                use crate::scene_guard::Route;
                match guard.route(
                    &self.presenter,
                    &self.core.prev,
                    p,
                    &self.core.inter,
                    self.core.theme.drag_threshold,
                ) {
                    Route::Ordinary => {}
                    Route::Selection(hit) => selection_scene = Some(hit),
                    Route::Reject => {
                        self.cancel_async_pointer(host, window, had_press);
                        return;
                    }
                }
            }
        }
        match &event {
            Event::Frame(time) => self.run_frame(host, time),
            Event::Resized { size, scale } => {
                self.drop_watch.cancel(&mut self.presenter);
                self.force_present();
                let size = Size::new(size.0.max(0.0), size.1.max(0.0));
                let scale = Scale(if *scale > 0.0 { *scale } else { 1.0 });
                self.size = size;
                self.scale = scale;
                self.pending = None;
                self.want(host, Cause::of("resize"));
            }
            Event::Pointer(_) | Event::Scroll(_) | Event::Magnify(_) | Event::Key(_) => {
                let started = Instant::now();
                self.input(host, window, &event, selection_scene);
                self.input_nanos += nanos(started);
                if selection_scene.is_some()
                    && matches!(&event, Event::Pointer(p) if p.kind == ev_host::PointerKind::Up)
                {
                    self.end_app_pointer_capture(host, window);
                }
            }
            Event::Focus(false) => {
                self.pre_input(host, window, &event, None);
                // losing key focus ends the press and any keyboard capture.
                self.core.cancel_press();
                self.queue(&event, None, false);
                self.want(host, Cause::of("focus"));
            }
            Event::Visibility(visible) => {
                self.frame_wakes.set_visible(*visible);
                if *visible {
                    self.pending = None;
                    self.want(host, Cause::of("visible"));
                } else {
                    self.drop_watch.cancel(&mut self.presenter);
                    self.force_present();
                }
            }
            Event::Focus(true) => {}
            Event::Browser(_) => {
                self.with_cx(host, (window, "native browser"), false, |app, cx| {
                    app.event(cx, None, &event);
                });
            }
            Event::FilesDropped { position, .. } | Event::FilesHover { position } => {
                let target = self.target_at(*position);
                self.queue(&event, target, false);
                self.want(host, Cause::of("input"));
            }
            Event::Text(..) => {
                if self.pre_input(host, window, &event, None) {
                    return;
                }
                let target = self.core.inter.focus;
                self.queue(&event, target, false);
                self.note_input(&event);
                self.want(host, Cause::of("input"));
            }
            Event::FilesLeft | Event::Appearance(_) | Event::Semantic { .. } => {
                self.queue(&event, None, false);
                self.want(host, Cause::of("event"));
            }
            Event::CloseRequested => {
                self.flush_pending_input(host);
                if !self.deliver(host, None, &event) {
                    self.drop_watch.cancel(&mut self.presenter);
                    self.frame_wakes.set_visible(false);
                    host.close_window(window);
                    host.quit();
                }
            }
        }
    }

    fn wake(&mut self, host: &mut dyn Host) {
        self.ensure_started(host);
        #[cfg(all(target_os = "linux", feature = "linux-preview"))]
        self.poll_paste(host);
        if self.app.drain_input_before_wake() {
            self.flush_pending_input(host);
        }
        let completed = self.frame_wakes.take();
        // host_wake can hide the window before its visibility event arrives.
        let app = self.app.host_wake(host);
        let dropped = self.pending.is_none()
            && self
                .drop_watch
                .serial
                .is_some_and(|s| self.presenter.was_dropped(s.get()));
        // host wakes coalesce. a fresh update keeps its own retry even
        // when the same wake reports a drop of the previous submission.
        let ready = !app && (completed || self.presenter.images_need_retry());
        let visible = (dropped || ready)
            && self
                .window
                .and_then(|id| host.window(id))
                .is_some_and(scene_visible);
        if dropped {
            self.force_present();
            if !visible {
                self.drop_watch.cancel(&mut self.presenter);
            }
        }
        if app || (ready && visible) {
            self.want(host, Cause::of("wake"));
        } else if dropped && visible && self.cause.is_none() {
            self.pending = Some(PendingSubmission::DropRetry);
            self.request_frame(host, Cause::of("retry"));
        }
    }

    fn command(&mut self, host: &mut dyn Host, command: Command) {
        self.ensure_started(host);
        if matches!(command, Command::Menu(_)) {
            // AppKit delivers menu actions before widgets see earlier key input.
            self.flush_pending_input(host);
        }
        #[cfg(feature = "perf")]
        if command == Command::Timer(crate::selection_measure::DRAIN_TIMER)
            && let Some(window) = self.window
        {
            crate::selection_measure::poll(window, &self.presenter, || host.waker());
            self.with_cx(host, (window, "selection measure"), false, |app, cx| {
                app.command(cx, command);
            });
            return;
        }
        if command == Command::Timer(self.frame_timer()) {
            let at = self.timer.take().map(|(_, from)| from);
            self.want(host, Cause { kind: "timer", at });
        } else if let Some(window) = self.window {
            self.with_cx(host, (window, "command"), true, |app, cx| {
                app.command(cx, command);
            });
        }
    }
}

/// Where a pinch goes: where the wheel would, the node under the pointer
/// that wants the wheel, else what is under it. The pointer moves there.
fn magnify_target(core: &mut Core, m: &ev_host::Magnify, under: Option<Id>) -> Option<Id> {
    let at = crate::interact::point(m.position);
    core.input.pointer = Some(at);
    core.input.modifiers = m.modifiers;
    core.prev
        .wheel_target(at)
        .filter(|&i| core.prev.has(i, crate::node::flag::WHEEL))
        .map(|i| core.prev.id(i))
        .or(under)
}
