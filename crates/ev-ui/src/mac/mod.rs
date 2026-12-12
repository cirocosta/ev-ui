//! The macOS presenter and the entry point that opens the first real
//! window. It uses only the safe APIs of `ev_host::mac` and
//! `ev_draw::metal`; it has no unsafe code.
//!
//! [`MetalPresenter`] draws into the window's layer (or, for perf cases,
//! into an offscreen texture). [`run`] builds the whole stack: Metal
//! device and buffers, arena, atlas, CoreText shaper, shape cache, the
//! prepare pool woken through the host's `Waker`, the renderer and the
//! [`Driver`], then runs the host loop.

use std::cell::Cell;
use std::num::{NonZeroU32, NonZeroUsize};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use ev_draw::arena::Arena;
use ev_draw::atlas::Atlas;
use ev_draw::color::Palette;
use ev_draw::frame::Frame;
use ev_draw::image::ImageStore;
use ev_draw::metal::{
    Device, MetalBlocks, MetalError, MetalRenderer, OffscreenTarget, Present, Target,
};
use ev_draw::render::RenderStats;
#[cfg(feature = "perf")]
use ev_draw::render::RenderTiming;
use ev_draw::text::{CoreTextShaper, DEFAULT_CACHE_BYTES, ShapeCache, Shaper};
use ev_host::mac::{MacWindow, is_confirmed_occluded, metal_layer};
use ev_host::{
    Command, Event, FrameKind, FrameTime, Handler, Host, Time, Window, WindowId, WindowOptions,
};

use crate::context::Context;
use crate::present::{Capture, Presentation, Presenter};
use crate::surface::Pool;
use crate::{App, Driver, Theme};

/// How long `capture` waits for the GPU before it gives up.
const CAPTURE_WAIT: Duration = Duration::from_secs(3);

/// Draws frames with Metal.
///
/// The first frame of a window configures its layer once. Confirmed
/// occlusion suppresses ordinary draws. A [`FrameKind::Resize`] frame
/// still draws inside the resize transaction so the new content and
/// window edge move together. It waits until the GPU schedules the work.
/// A successful resize submission takes pending input once. Only
/// [`Presenter::presented_at`] can confirm when it reached the screen.
pub struct MetalPresenter {
    renderer: MetalRenderer,
    /// The address of the layer that was configured.
    layer: Option<usize>,
    /// Draw here instead of into the window: perf cases.
    offscreen: Option<OffscreenTarget>,
    /// The target `capture` reads back, kept while the size holds.
    scratch: Option<OffscreenTarget>,
    disposition: Presentation,
}

impl MetalPresenter {
    /// A presenter that draws into window layers. The device is the
    /// renderer's own; the parameter stays for the callers that pass it.
    pub fn new(_device: Device, mut renderer: MetalRenderer) -> Self {
        renderer.track_presentation(true);
        Self {
            renderer,
            layer: None,
            offscreen: None,
            scratch: None,
            disposition: Presentation::Failed,
        }
    }

    /// A presenter that draws into an offscreen texture of `width` by
    /// `height` device pixels, whatever the window: for perf cases.
    pub fn offscreen(
        device: Device,
        renderer: MetalRenderer,
        width: usize,
        height: usize,
    ) -> Result<Self, MetalError> {
        let target = renderer.create_offscreen(width, height)?;
        let mut presenter = Self::new(device, renderer);
        presenter.offscreen = Some(target);
        Ok(presenter)
    }

    /// The renderer, for its counters.
    pub fn renderer(&self) -> &MetalRenderer {
        &self.renderer
    }

    /// The renderer, mutably.
    pub fn renderer_mut(&mut self) -> &mut MetalRenderer {
        &mut self.renderer
    }

    /// Waits until the GPU has finished every submitted frame, up to
    /// `CAPTURE_WAIT`; returns whether it did.
    pub fn wait_idle(&self) -> bool {
        let started = std::time::Instant::now();
        while self.renderer.completed_serial() < self.renderer.submitted_serial() {
            if started.elapsed() > CAPTURE_WAIT {
                return false;
            }
            std::thread::sleep(Duration::from_micros(200));
        }
        true
    }

    fn draw(
        &mut self,
        frame: &Frame,
        palette: &Palette,
        window: &mut dyn Window,
        time: &FrameTime,
        #[cfg(feature = "perf")] timing: Option<&mut RenderTiming>,
    ) -> RenderStats {
        self.disposition = Presentation::Failed;
        let present = if time.kind == FrameKind::Resize {
            Present::InTransaction
        } else {
            Present::Now
        };
        let layer;
        let mac;
        let target = if let Some(target) = &mut self.offscreen {
            mac = None;
            Target::Offscreen(target)
        } else {
            if time.kind != FrameKind::Resize && is_confirmed_occluded(window) {
                self.disposition = Presentation::Covered;
                return RenderStats {
                    skipped: true,
                    ..RenderStats::default()
                };
            }
            let Some(native) = window.as_any().downcast_mut::<MacWindow>() else {
                return RenderStats::default();
            };
            layer = native.metal_layer();
            mac = Some(native);
            let key = std::ptr::from_ref(&*layer).addr();
            if self.layer != Some(key) {
                self.renderer.configure_layer(&layer);
                self.layer = Some(key);
            }
            Target::Layer(&layer)
        };
        let previous = self.renderer.submitted_serial();
        #[cfg(feature = "perf")]
        let stats = if let Some(timing) = timing {
            let (stats, report) = self
                .renderer
                .render_measured(frame, palette, target, present);
            *timing = report;
            stats
        } else {
            self.renderer.render_to(frame, palette, target, present)
        };
        #[cfg(not(feature = "perf"))]
        let stats = self.renderer.render_to(frame, palette, target, present);
        if stats.skipped {
            self.disposition = Presentation::Unavailable;
        } else if self.renderer.submitted_serial() != previous {
            self.disposition = Presentation::Submitted;
            if let (Some(mac), Some(wait)) = (mac, self.renderer.last_drawable_wait()) {
                mac.frame_submitted(*time, wait, self.serial(), |serial| {
                    self.presented_at(serial)
                });
            }
        }
        if let Some(error) = self.renderer.take_error() {
            eprintln!("ev-ui: Metal skipped a frame: {error}");
        }
        stats
    }
}

impl Presenter for MetalPresenter {
    fn retains_output(&self) -> bool {
        true
    }

    fn reuse_frame(&mut self, frame: &mut Frame, window: &mut dyn Window) -> bool {
        if self.offscreen.is_none()
            && metal_layer(window).map(|layer| std::ptr::from_ref(&*layer).addr()) != self.layer
        {
            return false;
        }
        self.renderer.reuse_frame(frame)
    }

    fn images_need_retry(&self) -> bool {
        // image resolution precedes drawable acquisition. a missed
        // drawable can leave a visible scene parked with a deferred key.
        matches!(
            self.disposition,
            Presentation::Submitted | Presentation::Unavailable
        ) && self.renderer.images_need_retry()
    }

    fn disposition(&self, _stats: &RenderStats) -> Presentation {
        self.disposition
    }

    fn finish_frame(&mut self, frame: &mut Frame) {
        if self.disposition != Presentation::Submitted {
            self.renderer.discard_frame(frame);
        }
    }

    fn present(
        &mut self,
        frame: &Frame,
        palette: &Palette,
        window: &mut dyn Window,
        time: &FrameTime,
    ) -> RenderStats {
        self.draw(
            frame,
            palette,
            window,
            time,
            #[cfg(feature = "perf")]
            None,
        )
    }

    #[cfg(feature = "perf")]
    fn present_measured(
        &mut self,
        frame: &Frame,
        palette: &Palette,
        window: &mut dyn Window,
        time: &FrameTime,
    ) -> (RenderStats, Option<RenderTiming>) {
        let mut timing = RenderTiming::default();
        let stats = self.draw(frame, palette, window, time, Some(&mut timing));
        (stats, timing.atlas.is_some().then_some(timing))
    }

    fn serial(&self) -> u64 {
        self.renderer.submitted_serial()
    }

    fn presented_at(&self, serial: u64) -> Option<Time> {
        let at = self.renderer.presented_time(serial)?;
        Some(Time::from_nanos(
            u64::try_from(at.as_nanos()).unwrap_or(u64::MAX),
        ))
    }

    fn was_dropped(&self, serial: u64) -> bool {
        self.renderer.was_dropped(serial)
    }

    fn gpu_time(&self) -> Option<Duration> {
        self.renderer.last_gpu_time()
    }

    fn capture(&mut self, frame: &Frame, palette: &Palette) -> Option<Capture> {
        let (size, scale) = (frame.size(), frame.scale().0);
        // device pixels of a window are far below 2^24
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let (w, h) = (
            (size.w * scale).round().max(1.0) as usize,
            (size.h * scale).round().max(1.0) as usize,
        );
        let fits = |t: &OffscreenTarget| t.width() == w && t.height() == h;
        if !self.scratch.as_ref().is_some_and(fits) {
            self.scratch = Some(self.renderer.create_offscreen(w, h).ok()?);
        }
        let target = self.scratch.as_mut()?;
        let submitted_before = self.renderer.submitted_serial();
        self.renderer
            .render_to(frame, palette, Target::Offscreen(target), Present::Now);
        if self.renderer.submitted_serial() == submitted_before {
            return None;
        }
        // the target waits for its own frame
        let bgra = target.read().ok()?;
        Some(Capture {
            width: u32::try_from(w).ok()?,
            height: u32::try_from(h).ok()?,
            bgra,
        })
    }
}

/// Everything `run` needs until the host has started.
struct Setup<F, T> {
    app: F,
    theme: T,
    config: WindowConfig,
}

/// Startup settings for one Metal window. The renderer never reads these
/// settings during a frame. Keep a separate driver for each open window.
#[derive(Clone, Debug)]
pub struct WindowConfig {
    /// Title, dimensions, drawable count and frame pacing.
    pub options: WindowOptions,
    /// TrueType or OpenType files registered in order before app creation.
    /// Registration failures fall back to system fonts.
    pub fonts: Vec<&'static [u8]>,
    /// Instances per arena block. Large retained chunks span blocks.
    /// Each instance takes 32 bytes. More blocks are allocated on demand.
    /// the default block holds 4,194,304 instances. preparation workers
    /// [help reclaim](Arena::with_worker_uploads) up to 65,536 proven ranges
    /// per upload. a longer backlog can still require another block.
    pub arena_block_instances: NonZeroU32,
    /// Background workers for preparing surface rows in this window.
    pub prepare_threads: NonZeroUsize,
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            options: WindowOptions::default(),
            fonts: Vec::new(),
            arena_block_instances: NonZeroU32::new(1 << 22).unwrap(),
            prepare_threads: NonZeroUsize::new(pool_threads()).unwrap(),
        }
    }
}

/// Registers `fonts` with `shaper`, each once, before a font is requested.
/// A file the backend refuses is reported and skipped: text then draws in
/// the system font, which is a worse window and not a reason to stop.
fn register_fonts(shaper: &dyn Shaper, fonts: &[&'static [u8]]) {
    for (n, bytes) in fonts.iter().enumerate() {
        if let Err(error) = shaper.register(bytes) {
            eprintln!("ev-ui: font {n} not registered: {error}");
        }
    }
}

/// Builds the stack when the host starts, then forwards to the driver.
struct Launcher<A: App, F, T> {
    setup: Option<Setup<F, T>>,
    startup: Rc<Cell<Option<Result<(), String>>>>,
    driver: Option<Driver<A, MetalPresenter>>,
}

fn pool_threads() -> usize {
    let cores = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
    (cores / 2).saturating_sub(1).max(2)
}

impl<A, F, T> Launcher<A, F, T>
where
    A: App,
    F: FnOnce(&Context) -> A,
    T: FnOnce(&Context) -> Theme,
{
    fn build(&mut self, host: &mut dyn Host) -> Result<(), String> {
        let setup = self.setup.take().ok_or("started twice")?;
        let (_, driver) = setup.config.open(host, setup.app, setup.theme)?;
        self.driver = Some(driver);
        Ok(())
    }
}

impl WindowConfig {
    /// Run a single window on the main thread until the application quits.
    /// Use [`Context::system_theme`] for the built-in light or dark theme.
    /// The host loop returns on an ordinary close. Accepting a system quit
    /// can terminate inside `AppKit`, so save state before accepting it.
    ///
    /// # Errors
    /// Returns the startup error if the host or window could not start.
    pub fn run<A: App + 'static>(
        self,
        app: impl FnOnce(&Context) -> A + 'static,
        theme: impl FnOnce(&Context) -> Theme + 'static,
    ) -> Result<(), String> {
        let startup = Rc::new(Cell::new(None));
        let launcher = Launcher {
            startup: Rc::clone(&startup),
            setup: Some(Setup {
                app,
                theme,
                config: self,
            }),
            driver: None,
        };
        ev_host::mac::run(launcher);
        startup
            .take()
            .unwrap_or_else(|| Err("the host did not start. run on the main thread".into()))
    }

    /// Create a window inside an existing host loop on the main thread.
    /// Route events by the returned id and timers by [`Driver::frame_timer`].
    /// Intercept `CloseRequested` in a multi-window handler. A driver quits
    /// the application on an unhandled close. Call [`Driver::cancel_frame_timer`]
    /// before parking the driver or closing the window.
    /// Each factory runs once, after font registration and scale discovery.
    ///
    /// # Errors
    /// Returns a startup error before opening the window or invoking either
    /// factory if Metal or the [`Pool`] cannot start. Workers still finishing
    /// jobs for closed windows count toward the process limit.
    pub fn open<A: App>(
        self,
        host: &mut dyn Host,
        app: impl FnOnce(&Context) -> A,
        theme: impl FnOnce(&Context) -> Theme,
    ) -> Result<(WindowId, Driver<A, MetalPresenter>), String> {
        let Self {
            options,
            fonts,
            arena_block_instances,
            prepare_threads,
        } = self;
        let device = MetalRenderer::system_device().ok_or("no Metal device")?;
        let blocks = Arc::new(MetalBlocks::new(device.clone()));
        let arena = Arena::new(blocks.clone(), arena_block_instances.get());
        let atlas = Atlas::default();
        let shaper: Arc<dyn Shaper> = Arc::new(CoreTextShaper::new());
        // before the pool, the context and the theme ask for any font
        register_fonts(&*shaper, &fonts);
        let cache = Arc::new(ShapeCache::new(DEFAULT_CACHE_BYTES));
        let waker = host.waker();
        let pool = Arc::new(
            Pool::try_for_window(
                prepare_threads.get(),
                Arc::clone(&shaper),
                atlas.clone(),
                arena.clone(),
                waker.clone(),
            )
            .map_err(|e| format!("unable to start surface preparation workers ({e})"))?,
        );
        let mut renderer = MetalRenderer::new(device.clone(), arena.clone(), blocks, atlas.clone())
            .map_err(|e| e.to_string())?;
        // images: the renderer draws and makes textures for the process's
        // store, which wakes the UI thread when an image is ready
        let images = ImageStore::process();
        let image_wake = waker.clone();
        images.set_waker(Arc::new(move || image_wake.wake()));
        renderer.set_images(&images);
        // the window opens first: the application wants its scale
        let window = host.open_window(options.clone());
        let scale = host.window(window).map_or(2.0, |w| w.scale());
        let cx = Context {
            shaper: Arc::clone(&shaper),
            shapes: cache,
            atlas: atlas.clone(),
            arena: arena.clone(),
            pool,
            scale,
            waker,
            appearance: host.appearance(),
        };
        let app = app(&cx);
        let theme = theme(&cx);
        let presenter = MetalPresenter::new(device, renderer);
        let mut driver = Driver::new(app, presenter, shaper, atlas, arena, options, theme);
        driver.adopt_window(window);
        Ok((window, driver))
    }
}

impl<A, F, T> Handler for Launcher<A, F, T>
where
    A: App,
    F: FnOnce(&Context) -> A,
    T: FnOnce(&Context) -> Theme,
{
    fn start(&mut self, host: &mut dyn Host) {
        let result = self.build(host);
        if result.is_err() {
            host.quit();
        }
        self.startup.set(Some(result));
    }

    fn event(&mut self, host: &mut dyn Host, window: WindowId, event: Event) {
        if let Some(driver) = &mut self.driver {
            driver.event(host, window, event);
        }
    }

    fn wake(&mut self, host: &mut dyn Host) {
        if let Some(driver) = &mut self.driver {
            driver.wake(host);
        }
    }

    fn command(&mut self, host: &mut dyn Host, command: Command) {
        if let Some(driver) = &mut self.driver {
            driver.command(host, command);
        }
    }
}

/// Opens the window and runs the application until it quits, then exits
/// the process with status 0 on success or 1 on startup failure.
/// Use [`WindowConfig::run`] to handle startup errors in the caller.
///
/// `app` builds the application and `theme` the theme once the stack is
/// up, each with the [`Context`] (the theme needs the shaper that draws it,
/// because a font id belongs to one shaper). The stack: a Metal device and
/// buffers, an arena of 2^22 instances per block, the atlas, the CoreText
/// shaper, a shape cache, a prepare pool of `max(2, cores / 2 - 1)`
/// threads that wakes the UI thread through the host's `Waker`, the
/// renderer, and the driver.
///
/// Defaults use two drawables and no frame lead. For custom arena
/// sizing and worker counts, use [`WindowConfig::run`].
///
/// Must be called on the main thread. Without a Metal device it prints a
/// message and exits.
pub fn run<A: App + 'static>(
    app: impl FnOnce(&Context) -> A + 'static,
    options: WindowOptions,
    theme: impl FnOnce(&Context) -> Theme + 'static,
) -> ! {
    run_with_fonts(Vec::new(), app, options, theme)
}

/// [`run`] with application fonts: the shaper registers each of `fonts`
/// (the bytes of a TrueType or OpenType file) before `app` and `theme`
/// run, so both can ask for them by family name. With none, text uses the
/// system fonts, which is what [`run`] does.
pub fn run_with_fonts<A: App + 'static>(
    fonts: Vec<&'static [u8]>,
    app: impl FnOnce(&Context) -> A + 'static,
    options: WindowOptions,
    theme: impl FnOnce(&Context) -> Theme + 'static,
) -> ! {
    let config = WindowConfig {
        options,
        fonts,
        ..WindowConfig::default()
    };
    if let Err(message) = config.run(app, theme) {
        eprintln!("ev-ui: cannot start: {message}");
        std::process::exit(1);
    }
    std::process::exit(0)
}

#[cfg(test)]
mod elision;

#[cfg(test)]
mod tests {
    use ev_draw::text::FixedShaper;

    use super::{WindowConfig, register_fonts};

    #[test]
    fn off_main_thread_startup_returns_an_error() {
        struct Empty;
        impl crate::App for Empty {
            fn build(&mut self, _: &mut crate::Ui) {}
        }
        let result = std::thread::spawn(|| {
            WindowConfig::default().run(|_| Empty, crate::Context::system_theme)
        })
        .join()
        .unwrap();
        assert!(result.unwrap_err().contains("main thread"));
    }

    #[test]
    fn defaults_preserve_frame_pacing_and_block_size() {
        let config = WindowConfig::default();
        assert_eq!(config.options.drawable_count, 2);
        assert_eq!(config.options.frame_lead, None);
        assert_eq!(config.arena_block_instances.get(), 1 << 22);
        assert!(config.prepare_threads.get() >= 2);
    }

    #[test]
    fn every_font_is_registered_once_in_order() {
        static A: [u8; 1] = [1];
        static B: [u8; 2] = [2, 2];
        register_fonts(&FixedShaper, &[&A, &B]);
        assert_eq!(FixedShaper::registered(), vec![&A[..], &B[..]]);
    }

    #[test]
    fn no_fonts_register_nothing() {
        register_fonts(&FixedShaper, &[]);
        assert_eq!(FixedShaper::registered().len(), 0);
    }

    #[test]
    fn a_refusing_backend_is_survived() {
        use ev_draw::atlas::{Bitmap, GlyphKey};
        use ev_draw::text::{FontId, FontMetrics, ShapedGlyph, Shaper, StyleRun};
        // refuses the default way: the loop reports and goes on
        struct Bare;
        impl Shaper for Bare {
            fn font(&self, _: &str, _: u16, _: bool) -> FontId {
                FontId(0)
            }
            fn metrics(&self, _: FontId) -> FontMetrics {
                FontMetrics {
                    ascent: 1.0,
                    descent: 0.0,
                    line_gap: 0.0,
                }
            }
            fn shape(&self, _: &str, _: &[StyleRun], _: &mut Vec<ShapedGlyph>) {}
            fn rasterize(&self, _: GlyphKey, _: &mut Bitmap) {}
        }
        register_fonts(&Bare, &[b"a", b"b"]);
    }
}
