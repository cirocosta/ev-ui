//! The experimental SDL2/X11 single-window launcher.
//! Input and redraw deadlines stay on the calling thread. GL stays on
//! the retained rendering worker and the UI never waits on its queue.
mod host;
mod input;
mod paste;
#[cfg(feature = "probe")]
mod probe;
pub(crate) use paste::Paste;

use std::cell::RefCell;
use std::ffi::CString;
use std::rc::Rc;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use ev_draw::arena::Arena;
use ev_draw::atlas::Atlas;
use ev_draw::color::Palette;
use ev_draw::frame::Frame;
use ev_draw::image::ImageStore;
use ev_draw::linux_egl::{
    CaptureTooLarge, DiscardCause, GraphicsConfig, GraphicsWorker, Readback, RetainedBlocks,
    SdlEvent, SdlStamped, SubmissionReport,
};
use ev_draw::render::RenderStats;
use ev_draw::text::{DEFAULT_CACHE_BYTES, LinuxShaper, ShapeCache, Shaper};
use ev_host::{Command, Event, FrameKind, FrameTime, Handler, Host, Time, Waker, Window};

use crate::driver::AtlasRetry;
use crate::surface::Pool;
use crate::window::register_fonts;
use crate::{App, Context, Driver, Presenter, Theme, WindowConfig};
use host::{Desktop, Graphics, NativeWindow, WINDOW};
use input::Input;

const INPUT_BATCH: usize = 64;

struct OpenGl {
    graphics: Graphics,
    serial: u64,
    stalled: bool,
    error: Option<String>,
    atlas: Atlas,
    demand: (u64, u32),
    capture: Option<u64>,
}

impl OpenGl {
    // Reaping is the only way to free a packet. Keep dispatching input
    // and timers until the worker wakes us, without consuming a frame
    // request or waking on a clock deadline we cannot use.
    fn ready(&self) -> bool {
        !self.stalled && self.graphics.borrow().has_free_packet()
    }
}

impl Presenter for OpenGl {
    fn queue_capture(&mut self, tag: u64) -> bool {
        self.capture = Some(tag);
        true
    }

    fn retains_output(&self) -> bool {
        true
    }

    fn reuse_frame(&mut self, frame: &mut Frame, _: &mut dyn Window) -> bool {
        self.capture.is_none() && self.graphics.borrow().reuse_frame(frame)
    }

    fn present(
        &mut self,
        frame: &Frame,
        palette: &Palette,
        _: &mut dyn Window,
        _: &FrameTime,
    ) -> RenderStats {
        let submitted =
            self.graphics
                .borrow_mut()
                .try_submit_with_capture(frame, palette, self.capture);
        self.stalled = matches!(submitted, Ok(None));
        match submitted {
            Ok(Some(serial)) => {
                self.capture = None;
                self.serial = serial;
                self.demand = (self.atlas.epoch(), frame.atlas_slot_limit());
                RenderStats::default()
            }
            Ok(None) => RenderStats {
                skipped: true,
                ..RenderStats::default()
            },
            Err(error) => {
                self.error = Some(error);
                RenderStats {
                    skipped: true,
                    ..RenderStats::default()
                }
            }
        }
    }

    fn serial(&self) -> u64 {
        self.serial
    }
    fn images_need_retry(&self) -> bool {
        self.graphics.borrow().images_need_retry()
    }
}

pub(super) fn pixel_size((w, h): (f32, f32)) -> Option<(i32, i32)> {
    fn axis(v: f32) -> Option<i32> {
        #[allow(clippy::cast_possible_truncation)] // bounded SDL window dimensions
        ((1.0..=4096.0).contains(&v)).then_some(v.round() as i32)
    }
    Some((axis(w)?, axis(h)?))
}

impl WindowConfig {
    /// Run one experimental SDL2/X11 window on Linux. Use the same app
    /// and theme factories as macOS. Requires X11 or `XWayland` and
    /// a thread-enabled libX11.
    ///
    /// Committed text, pointer, keyboard, scroll, resize and close are
    /// supported. Secret fields mask text by default, but the preview
    /// does not enable OS-level secure keyboard input. It also lacks native
    /// clipboard images, accessibility, browser views, a menu bar and
    /// multi-window support.
    ///
    /// The launcher ignores `transparent_titlebar`, `frame_lead`,
    /// `drawable_count` and requests to change display sync. Input events
    /// carry SDL queue timestamps at millisecond resolution. A software
    /// timer paces redraws without display presentation feedback.
    ///
    /// Startup rejects an existing SDL event filter. Installing the
    /// launcher's filter clears pending SDL events.
    ///
    /// # Safety
    ///
    /// Call on the process's initial thread before any use of SDL video
    /// or Xlib. Until this returns, no other code (including app callbacks
    /// and other threads) may use SDL video, the SDL event queue or filter,
    /// the native window or its GL context. Startup checks cannot detect
    /// prior Xlib calls or concurrent SDL users.
    #[allow(unsafe_code)]
    pub unsafe fn run<A: App + 'static>(
        self,
        app: impl FnOnce(&Context) -> A + 'static,
        theme: impl FnOnce(&Context) -> Theme + 'static,
    ) -> Result<(), String> {
        // SAFETY: the caller guarantees fresh, exclusive video startup.
        unsafe { self.run_with(app, theme, None, desktop_loop) }
    }

    /// Run with an additional caller-owned close notification stream. Data
    /// on the stream becomes ordinary `CloseRequested` input; EOF detaches it.
    /// The reader is made nonblocking and must not have other consumers.
    ///
    /// This does not install signal handlers or change process signal masks.
    /// Standalone callers translating signals must select their own signal
    /// policy (including SDL's `SDL_NO_SIGNAL_HANDLERS` hint) before startup.
    ///
    /// # Safety
    /// Same startup and ownership requirements as [`Self::run`].
    #[allow(unsafe_code)]
    pub unsafe fn run_with_close_source<A: App + 'static>(
        self,
        app: impl FnOnce(&Context) -> A + 'static,
        theme: impl FnOnce(&Context) -> Theme + 'static,
        reader: std::os::unix::net::UnixStream,
    ) -> Result<(), String> {
        // SAFETY: the caller guarantees fresh, exclusive video startup.
        unsafe { self.run_with(app, theme, Some(reader), desktop_loop) }
    }

    // Safety: the caller and loop must uphold the video contract of run.
    #[allow(
        unsafe_code,
        clippy::too_many_lines,
        reason = "keep native startup and its ownership handoff together"
    )]
    unsafe fn run_with<A: App + 'static>(
        self,
        app: impl FnOnce(&Context) -> A + 'static,
        theme: impl FnOnce(&Context) -> Theme + 'static,
        close_source: Option<std::os::unix::net::UnixStream>,
        run_loop: impl FnOnce(
            &mut Driver<A, OpenGl>,
            &mut Desktop,
            &Graphics,
            &AtomicBool,
        ) -> Result<(), String>,
    ) -> Result<(), String> {
        check_initial_thread()?;
        let Self {
            options,
            fonts,
            arena_block_instances,
            prepare_threads,
        } = self;
        let size =
            pixel_size(options.size).ok_or("X11 window dimensions must be within 1..=4096")?;
        let min =
            pixel_size(options.min_size).ok_or("X11 minimum dimensions must be within 1..=4096")?;
        let title = CString::new(options.title.as_str()).map_err(|_| "invalid SDL title")?;
        let blocks = Arc::new(RetainedBlocks::default());
        let arena = Arena::new(blocks.clone(), arena_block_instances.get());
        let atlas = Atlas::default();
        let images = ImageStore::process();
        let signal = Arc::new(std::sync::OnceLock::<ev_draw::linux_egl::SdlWake>::new());
        let notify = signal.clone();
        // establish the host epoch before SDL can enqueue window input.
        let started = Instant::now();
        // SAFETY: the caller guarantees initial-thread startup before Xlib
        // or SDL video use and exclusive ownership until the worker drops.
        let mut graphics = unsafe {
            GraphicsWorker::start_x11_with_options(
                GraphicsConfig {
                    blocks,
                    arena: arena.clone(),
                    atlas: atlas.clone(),
                    pixel_size: size,
                    images: images.clone(),
                },
                &title,
                min,
                options.resizable,
                move || {
                    if let Some(signal) = notify.get() {
                        signal.signal();
                    }
                },
            )?
        };
        let wake = graphics.native_events()?;
        if let Some(reader) = close_source {
            graphics.native_close_source(reader)?;
        }
        let _ = signal.set(wake.clone());
        let paste_wake = wake.clone();
        let paste = Paste::new(move || paste_wake.signal())?;
        let pending = Arc::new(AtomicBool::new(false));
        let waker = Waker::new(pending.clone(), Arc::new(move || wake.signal()));
        let image_wake = waker.clone();
        let graphics = Rc::new(RefCell::new(graphics));
        let shaper: Arc<dyn Shaper> = Arc::new(LinuxShaper::new());
        register_fonts(&*shaper, &fonts);
        let pool = Arc::new(
            Pool::try_for_window(
                prepare_threads.get(),
                shaper.clone(),
                atlas.clone(),
                arena.clone(),
                waker.clone(),
            )
            .map_err(|e| format!("unable to start surface preparation workers ({e})"))?,
        );
        let mut host = Desktop {
            window: NativeWindow {
                graphics: graphics.clone(),
                size: options.size,
                scale: 1.0,
                visible: true,
                focused: false,
                frames: host::FrameRequests::default(),
                interval_ns: interval_ns(graphics.borrow().refresh_rate()),
            },
            quit: false,
            timers: Vec::new(),
            shortcuts: Vec::new(),
            started,
            waker,
        };
        let actual = graphics.borrow().native_dimensions();
        if !host.window.resized(actual)?.valid {
            return Err("X11 has no initial drawable".into());
        }
        let context = Context {
            shaper: shaper.clone(),
            shapes: Arc::new(ShapeCache::new(DEFAULT_CACHE_BYTES)),
            atlas: atlas.clone(),
            arena: arena.clone(),
            pool,
            scale: host.window.scale,
            waker: host.waker(),
            appearance: host.appearance(),
        };
        let mut driver = Driver::new(
            app(&context),
            OpenGl {
                graphics: graphics.clone(),
                serial: 0,
                stalled: false,
                error: None,
                atlas: atlas.clone(),
                demand: (0, 0),
                capture: None,
            },
            shaper,
            atlas,
            arena,
            options,
            theme(&context),
        );
        driver.paste = Some(Box::new(paste));
        driver.draft_pool = Some(context.pool);
        driver.adopt_window(WINDOW);
        sized(&mut driver, &mut host);
        images.set_waker(Arc::new(move || image_wake.wake()));
        let result = run_loop(&mut driver, &mut host, &graphics, &pending);
        images.set_waker(Arc::new(|| {}));
        result
    }
}

fn check_initial_thread() -> Result<(), String> {
    // Linux procfs follows the calling thread here, not the thread group.
    let thread = std::fs::read_link("/proc/thread-self")
        .map_err(|_| "X11 preview needs /proc/thread-self for its initial-thread check")?;
    if thread
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|tid| tid.parse::<u32>().ok())
        != Some(std::process::id())
    {
        return Err("WindowConfig::run must be called on the initial thread".into());
    }
    Ok(())
}

fn sized<A: App>(driver: &mut Driver<A, OpenGl>, host: &mut Desktop) {
    let size = host.window.size;
    let scale = host.window.scale;
    driver.event(host, WINDOW, Event::Resized { size, scale });
}

// count raw events, including text paired with a key. poll once per
// event, before delivering a press so even the last press of the batch
// can see its text. a drained queue never delays dispatch.
fn input_batch<T>(
    next: &mut Option<T>,
    mut poll: impl FnMut() -> Result<Option<T>, String>,
    is_press: impl Fn(&T) -> bool,
    mut deliver: impl FnMut(T, Option<&mut T>) -> Result<bool, String>,
) -> Result<(), String> {
    for _ in 0..INPUT_BATCH {
        let Some(event) = next.take() else {
            break;
        };
        let peek = is_press(&event);
        if peek {
            *next = poll()?;
        }
        if !deliver(event, next.as_mut())? {
            break;
        }
        if !peek {
            *next = poll()?;
        }
    }
    Ok(())
}

fn desktop_loop<A: App>(
    driver: &mut Driver<A, OpenGl>,
    host: &mut Desktop,
    graphics: &Graphics,
    pending: &AtomicBool,
) -> Result<(), String> {
    let mut input = Input::default();
    let mut next_frame = None;
    let mut event: Option<SdlStamped> = None;
    while !host.quit {
        input_batch(
            &mut event,
            || graphics.borrow().window_event(0),
            |sdl| matches!(sdl.event, SdlEvent::Key { down: true, .. }),
            |sdl, next| {
                dispatch(sdl, next, &mut input, driver, host, graphics)?;
                Ok(!host.quit)
            },
        )?;
        if host.quit {
            return Ok(());
        }
        driver.poll_paste(host);
        reap(driver, host, graphics)?;
        if pending.swap(false, Ordering::AcqRel) {
            // a process-wide wake can be unrelated to this window.
            // the driver renews retries when it requests a fresh frame.
            driver.wake(host);
        }
        for _ in 0..64 {
            let now = host.now();
            let Some(i) = host
                .timers
                .iter()
                .enumerate()
                .filter(|(_, t)| t.0 <= now)
                .min_by_key(|(_, t)| t.0)
                .map(|(i, _)| i)
            else {
                break;
            };
            let (_, token) = host.timers.remove(i);
            driver.command(host, Command::Timer(token));
            if host.quit {
                return Ok(());
            }
        }
        if host.quit {
            return Ok(());
        }

        next_frame = drive_frame(driver, host, graphics, next_frame)?;

        if event.is_none() && !host.quit {
            let deadline = if host.window.visible
                && host.window.frames.pending()
                && driver.presenter().ready()
            {
                next_frame.or(Some(host.now()))
            } else {
                None
            };
            let timeout = wait_ms(host.now(), deadline, host.timers.iter().map(|t| t.0).min());
            event = graphics.borrow().window_event(timeout)?;
        }
    }
    Ok(())
}

fn drive_frame<A: App>(
    driver: &mut Driver<A, OpenGl>,
    host: &mut Desktop,
    graphics: &Graphics,
    next_frame: Option<Time>,
) -> Result<Option<Time>, String> {
    if !host.window.visible || !host.window.frames.pending() {
        return Ok(None);
    }
    let now = host.now();
    if !driver.presenter().ready() || next_frame.is_some_and(|deadline| now < deadline) {
        return Ok(next_frame);
    }
    let scheduled = driver.has_frame_cause();
    if host.window.frames.take_owner_request(scheduled) {
        driver.renew_retries();
    }
    let kind = if next_frame.is_none() {
        FrameKind::Immediate
    } else {
        FrameKind::Clock
    };
    let interval = graphics
        .borrow()
        .refresh_interval()
        .unwrap_or(host.window.interval_ns);
    let target = next_target(next_frame, now, interval);
    driver.event(
        host,
        WINDOW,
        Event::Frame(FrameTime {
            now,
            target,
            interval,
            kind,
        }),
    );
    if let Some(error) = &driver.presenter().error {
        return Err(error.clone());
    }
    driver.poll_paste(host);
    Ok(host.window.frames.pending().then_some(target))
}

// retry one stale scene per request. a successful redraw ends that
// sequence even if no input or resource wake arrives between frames.
impl AtlasRetry {
    fn allows(
        &mut self,
        newest: u64,
        (epoch, limit): (u64, u32),
        report: &SubmissionReport,
    ) -> bool {
        if newest != report.serial {
            return false;
        }
        match report.discarded {
            Some(DiscardCause::Atlas) if report.atlas_upload_pending => self.advance(epoch, limit),
            Some(DiscardCause::Atlas) => !std::mem::replace(&mut self.stale_retry_spent, true),
            Some(DiscardCause::Surface) => false,
            None => {
                self.reset();
                report.image_upload_pending
            }
        }
    }
}

fn deliver<A: App>(app: &mut A, capture: Result<Readback, CaptureTooLarge>) {
    match capture {
        Ok(pixels) => app.captured(
            pixels.tag,
            &crate::Capture {
                width: pixels.width,
                height: pixels.height,
                bgra: pixels.bgra,
            },
        ),
        Err(frame) => app.capture_failed(frame.tag, (frame.width, frame.height)),
    }
}

fn reap<A: App>(
    driver: &mut Driver<A, OpenGl>,
    host: &mut Desktop,
    graphics: &Graphics,
) -> Result<(), String> {
    let mut returned = false;
    let mut graphics = graphics.borrow_mut();
    let newest = driver.presenter().serial;
    let demand = driver.presenter().demand;
    while let Some(report) = graphics.try_reap()? {
        returned = true;
        host.window.frames.worker |= driver.atlas_retry.allows(newest, demand, &report);
        if let Some(capture) = report.capture {
            deliver(driver.app_mut(), capture);
        }
    }
    // The image-capacity wake may precede the worker return that records
    // its deferred image epoch. Recheck after reclaim, not only on App::wake.
    if returned {
        if driver.presenter().stalled {
            driver.presenter_mut().stalled = false;
            host.window.frames.worker = true;
        }
        if host.window.visible && graphics.images_need_retry() {
            host.window.frames.worker = true;
        }
    }
    Ok(())
}

fn dispatch<A: App>(
    mut sdl: SdlStamped,
    mut next: Option<&mut SdlStamped>,
    input: &mut Input,
    driver: &mut Driver<A, OpenGl>,
    host: &mut Desktop,
    graphics: &Graphics,
) -> Result<(), String> {
    let was_visible = host.window.visible;
    let size = match sdl.event {
        SdlEvent::Hide => {
            host.window.visible = false;
            host.window.focused = false;
            if graphics.borrow_mut().native_configure(None)? {
                driver.presenter_mut().stalled = false;
            }
            driver.event(host, WINDOW, Event::Focus(false));
            None
        }
        SdlEvent::Reveal => {
            host.window.visible = true;
            Some(graphics.borrow().native_dimensions())
        }
        SdlEvent::Expose if was_visible => Some(graphics.borrow().native_dimensions()),
        SdlEvent::DisplayChanged => {
            host.window.interval_ns = interval_ns(graphics.borrow().refresh_rate());
            Some(graphics.borrow().native_dimensions())
        }
        SdlEvent::Resize(size) => Some(size),
        SdlEvent::Focus(focused) => {
            host.window.focused = focused;
            None
        }
        _ => None,
    };
    if let Some(size) = size {
        let update = host.window.resized(size)?;
        if update.drawable_changed {
            // only a new drawable makes an earlier admission miss obsolete.
            driver.presenter_mut().stalled = false;
        }
        if update.geometry_changed {
            sized(driver, host);
        } else if host.window.visible
            && update.valid
            && (update.drawable_changed || matches!(sdl.event, SdlEvent::Expose))
        {
            // damage needs a swap even when the scene is unchanged. keep
            // the current submission and its drop watch until then.
            driver.force_present();
            host.window.frames.request();
        }
        if was_visible && matches!(sdl.event, SdlEvent::Reveal) {
            return Ok(());
        }
    }
    let text = next.as_ref().and_then(|next| match &next.event {
        SdlEvent::Text(text) => Some(text.as_str()),
        _ => None,
    });
    if input.keypad(&mut sdl, text)
        && let Some(next) = &mut next
    {
        // like paired text, it still counts against the raw event budget.
        next.event = SdlEvent::Other;
    }
    let press = match sdl.event {
        SdlEvent::Key {
            down: true,
            scancode,
            ..
        } => Some(scancode),
        _ => None,
    };
    let text_focus = press.is_some() && input::text_focus(driver);
    let time = Time::default() + sdl.time.saturating_duration_since(host.started);
    if let Some(mut event) = input.event(sdl, time, text_focus) {
        if let Event::Key(key) = &mut event
            && let Some(next) = next
            && let SdlEvent::Text(text) = next.event
            && input::pair_text(key, text.as_str(), text.shift_symbol())
        {
            // the paired text still counts against the raw event budget.
            next.event = SdlEvent::Other;
        }
        if let (Some(scan), Event::Key(key)) = (press, &event)
            && let Some(id) = input.menu_command(scan, key, &host.shortcuts)
        {
            if let Some(paste) = &mut driver.paste {
                paste.cancel_on(&event);
            }
            driver.command(host, Command::Menu(id));
        } else {
            driver.event(host, WINDOW, event);
        }
    }
    Ok(())
}

fn interval_ns(refresh: Option<u32>) -> u64 {
    let hz = refresh.filter(|hz| (1..=1000).contains(hz)).unwrap_or(60);
    1_000_000_000 / u64::from(hz)
}

// poll rounds deadlines up to milliseconds. absorb that overshoot
// instead of accumulating it every frame. never replay missed ticks.
fn next_target(previous: Option<Time>, now: Time, interval: u64) -> Time {
    let step = Duration::from_nanos(interval);
    let target = previous.unwrap_or(now) + step;
    if target <= now { now + step } else { target }
}

fn wait_ms(now: Time, frame: Option<Time>, timer: Option<Time>) -> i32 {
    frame
        .into_iter()
        .chain(timer)
        .min()
        .map_or(i32::MAX, |deadline| {
            i32::try_from((deadline - now).as_nanos().div_ceil(1_000_000)).unwrap_or(i32::MAX)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn software_clock_tracks_refresh_without_accumulating_poll_rounding() {
        assert_eq!(interval_ns(None), 16_666_666);
        assert_eq!(interval_ns(Some(0)), interval_ns(None));
        let step = interval_ns(Some(144));
        assert_eq!(step, 6_944_444);
        let first = next_target(None, Time::default(), step);
        let late = first + Duration::from_micros(800);
        assert_eq!(next_target(Some(first), late, step).as_nanos(), step * 2);
        let stall = Time::from_nanos(step * 10);
        assert_eq!(next_target(Some(first), stall, step).as_nanos(), step * 11);
    }

    #[test]
    fn an_app_hears_once_about_every_capture_that_ends() {
        #[derive(Default)]
        struct Tool(Vec<(u64, Option<(u32, u32)>)>);
        impl App for Tool {
            fn build(&mut self, _: &mut crate::Ui) {}
            fn captured(&mut self, tag: u64, _: &crate::Capture) {
                self.0.push((tag, None));
            }
            fn capture_failed(&mut self, tag: u64, pixels: (u32, u32)) {
                self.0.push((tag, Some(pixels)));
            }
        }
        let mut app = Tool::default();
        let (tag, width, height) = (7, 8200, 2050);
        deliver(&mut app, Err(CaptureTooLarge { tag, width, height }));
        let small = Readback {
            tag: 8,
            width: 1,
            height: 1,
            bgra: vec![0; 4],
        };
        deliver(&mut app, Ok(small));
        assert_eq!(app.0, [(7, Some((8200, 2050))), (8, None)]);
    }

    #[test]
    fn wait_is_idle_without_timers_or_frames_and_rounds_short_waits_up() {
        let now = Time::from_nanos(9);
        assert_eq!(wait_ms(now, None, None), i32::MAX);
        assert_eq!(
            wait_ms(
                now,
                Some(now + Duration::from_millis(16)),
                Some(Time::from_nanos(10))
            ),
            1
        );
        assert_eq!(wait_ms(now, Some(Time::from_nanos(8)), None), 0);
    }
    #[test]
    fn startup_off_the_initial_thread_is_rejected_before_any_native_calls() {
        let result = std::thread::spawn(check_initial_thread).join().unwrap();
        assert!(result.is_err());
    }

    fn submitted(serial: u64, image_upload_pending: bool) -> SubmissionReport {
        SubmissionReport {
            serial,
            discarded: None,
            atlas_upload_pending: false,
            image_upload_pending,
            capture: None,
        }
    }

    fn atlas(serial: u64, atlas_upload_pending: bool) -> SubmissionReport {
        SubmissionReport {
            discarded: Some(DiscardCause::Atlas),
            atlas_upload_pending,
            ..submitted(serial, false)
        }
    }

    #[test]
    fn a_direct_request_survives_a_worker_retry_once() {
        for driver_requested in [false, true] {
            for owner_requested in [false, true] {
                for worker_first in [false, true] {
                    let mut frames = host::FrameRequests::default();
                    frames.worker |= worker_first;
                    if driver_requested {
                        frames.request();
                    }
                    if owner_requested {
                        frames.request();
                    }
                    frames.worker |= !worker_first;
                    assert!(frames.pending());
                    assert_eq!(frames.take_owner_request(driver_requested), owner_requested);
                    assert!(!frames.pending());
                    frames.worker = true;
                    assert!(!frames.take_owner_request(false));
                }
            }
        }
    }

    #[test]
    fn atlas_progress_retries_until_the_latest_scene_draws() {
        let mut policy = AtlasRetry::default();
        for serial in 1..=7 {
            assert!(
                policy.allows(serial, (0, 1), &atlas(serial, true)),
                "stalled at {serial}"
            );
        }
        assert!(!policy.allows(8, (0, 1), &submitted(8, false)));
    }

    #[test]
    fn only_visible_glyph_progress_is_free_on_the_latest_packet() {
        let mut policy = AtlasRetry::default();
        for serial in 1..=11_u32 {
            let limit = serial * 128;
            let serial = u64::from(serial);
            policy.credit((0, limit));
            assert!(!policy.allows(serial, (0, limit), &submitted(serial - 1, false)));
            assert!(policy.allows(serial, (0, limit), &atlas(serial, true)));
        }
        for serial in 12..=20_u32 {
            let limit = serial * 128;
            let serial = u64::from(serial);
            policy.credit((0, limit));
            assert_eq!(
                policy.allows(serial, (0, limit + 1), &atlas(serial, true)),
                serial < 20
            );
        }
    }

    #[test]
    fn only_the_latest_packet_can_advance_or_renew_uploads() {
        let mut policy = AtlasRetry::default();
        for serial in 1..=9 {
            assert!(policy.allows(serial, (serial, 1), &atlas(serial, true)));
            assert!(!policy.allows(serial, (serial + 1, 1), &atlas(serial - 1, true)));
            assert!(!policy.allows(serial, (serial, 1), &submitted(serial - 1, false)));
        }
        assert!(!policy.allows(10, (10, 1), &atlas(10, true)));
        assert!(!policy.allows(11, (10, 1), &atlas(11, true)));
        assert!(!policy.allows(12, (10, 1), &submitted(12, false)));
        assert!(policy.allows(13, (11, 1), &atlas(13, true)));
    }

    #[test]
    fn stale_atlas_replies_cannot_spin_or_reopen_a_superseded_scene() {
        let mut policy = AtlasRetry::default();
        assert!(!policy.allows(2, (0, 1), &atlas(1, true)));
        assert!(policy.allows(2, (0, 1), &atlas(2, false)));
        assert!(!policy.allows(3, (0, 1), &atlas(3, false)));
        assert!(
            policy.allows(4, (0, 1), &submitted(4, true)),
            "actual partial uploads must continue"
        );
        assert!(policy.allows(5, (0, 1), &atlas(5, false)));
        assert!(!policy.allows(6, (0, 1), &atlas(6, false)));
        policy.reset();
        assert!(policy.allows(7, (0, 1), &atlas(7, false)));
    }

    #[test]
    fn only_a_current_success_restores_the_stale_atlas_retry() {
        let mut policy = AtlasRetry::default();
        assert!(policy.allows(1, (0, 1), &atlas(1, false)));
        assert!(!policy.allows(3, (0, 1), &submitted(2, true)));
        assert!(!policy.allows(3, (0, 1), &atlas(3, false)));
        let resized = SubmissionReport {
            discarded: Some(DiscardCause::Surface),
            ..submitted(4, false)
        };
        assert!(!policy.allows(4, (0, 1), &resized));
        assert!(policy.allows(5, (0, 1), &atlas(5, true)));
        assert!(policy.allows(6, (0, 1), &atlas(6, true)));
        assert!(!policy.allows(7, (0, 1), &atlas(7, false)));

        assert!(!policy.allows(8, (0, 1), &submitted(8, false)));
        assert!(policy.allows(9, (0, 1), &atlas(9, false)));
        assert!(!policy.allows(10, (0, 1), &atlas(10, false)));
    }
}
