//! Bounded frame handoff to the detached SDL/X11 OpenGL context.

use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;

use super::{
    RetainedBlocks,
    draw::{RetainedGl, capture_bytes},
    sdl::{Sdl, SdlCursor, SdlEvent, SdlSize, SdlStamped, SdlWake},
    surface::{Configure, Surface},
};
use crate::arena::{Arena, Completed, RendererClaim};
use crate::atlas::Atlas;
use crate::color::Palette;
use crate::frame::Frame;
use crate::image::ImageStore;

const SLOTS: usize = 2;

#[derive(Default)]
struct Packet {
    frame: Frame,
    palette: Palette,
    serial: u64,
    configure: Configure,
    report: Option<Result<SubmissionReport, String>>,
    capture: Option<u64>,
    deferred_at: Option<u64>,
}

impl Packet {
    fn new() -> Self {
        let mut packet = Self::default();
        // The two packets see different subsets of the scene. Leave
        // room for a small viewport to gain rows during a scroll, even
        // if this packet has only seen the first partial layout.
        // 48 pairs of spans, owners and slots cost 3 KiB per packet.
        packet.frame.reserve_retained(48);
        packet
    }
}

/// A requested window frame in top-to-bottom BGRA order.
pub struct Readback {
    pub tag: u64,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// A frame that was drawn but is too large to copy to the CPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureTooLarge {
    pub tag: u64,
    pub width: u32,
    pub height: u32,
}

/// GL completion and resource retirement, not display presentation.
pub struct SubmissionReport {
    pub serial: u64,
    pub discarded: Option<DiscardCause>,
    /// an atlas discard made progress. submit the newest scene again.
    pub atlas_upload_pending: bool,
    pub image_upload_pending: bool,
    pub capture: Option<Result<Readback, CaptureTooLarge>>,
    #[cfg(test)]
    pixel_size: (i32, i32),
    #[cfg(test)]
    pixels: Option<Vec<u8>>,
    /// drew and copied only what changed
    #[cfg(test)]
    part: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiscardCause {
    Atlas,
    Surface,
}

impl SubmissionReport {
    fn for_packet(packet: &Packet) -> Self {
        Self {
            serial: packet.serial,
            discarded: None,
            atlas_upload_pending: false,
            image_upload_pending: false,
            capture: None,
            #[cfg(test)]
            pixel_size: packet.configure.pixels().expect("admitted with a drawable"),
            #[cfg(test)]
            pixels: None,
            #[cfg(test)]
            part: false,
        }
    }
}

/// Single producer and single exclusive rendering context. The two
/// reusable packets are either free, queued, rendering, or returning.
/// Only shutdown waits for the thread; no UI frame waits for GL.
pub struct GraphicsWorker {
    arena: Arena,
    // the producer can still reserve serials after the GL thread exits.
    // keep the claim through the join in Drop.
    _claim: Arc<RendererClaim>,
    surface: Arc<Surface>,
    tx: Option<mpsc::SyncSender<Box<Packet>>>,
    rx: mpsc::Receiver<Box<Packet>>,
    thread: Option<JoinHandle<()>>,
    free: [Option<Box<Packet>>; SLOTS],
    window: Sdl,
    max_drawable: (i32, i32),
    images: ImageStore,
    newest: u64,
    swapped: Option<Configure>,
    deferred_at: Option<u64>,
}

pub struct GraphicsConfig {
    pub blocks: Arc<RetainedBlocks>,
    pub arena: Arena,
    pub atlas: Atlas,
    pub pixel_size: (i32, i32),
    pub images: ImageStore,
}

impl GraphicsWorker {
    /// SDL owns the window and event pump on the calling thread; only
    /// the detached GL context binds to the worker.
    /// fails before opening a window if the arena already has a renderer
    /// or was built on a different block provider.
    /// startup rejects an existing SDL event filter. installing the
    /// worker's filter clears pending SDL events.
    ///
    /// # Safety
    /// Call on the process's initial thread, before SDL video or Xlib use.
    /// No outside code may use SDL video, the SDL event queue or filter,
    /// the window or the context while this worker owns them.
    pub unsafe fn start_x11_with_title(
        config: GraphicsConfig,
        title: &std::ffi::CStr,
        notify: impl Fn() + Send + 'static,
    ) -> Result<Self, String> {
        // SAFETY: inherited the fresh-process video contract from the caller.
        unsafe { Self::start_x11_with_options(config, title, (420, 360), true, notify) }
    }

    /// Start X11 with the caller's minimum and resizability from the first setup.
    ///
    /// # Safety
    /// Same startup and ownership contract as [`Self::start_x11_with_title`].
    pub unsafe fn start_x11_with_options(
        config: GraphicsConfig,
        title: &std::ffi::CStr,
        min_size: (i32, i32),
        resizable: bool,
        notify: impl Fn() + Send + 'static,
    ) -> Result<Self, String> {
        // SAFETY: the caller owns video startup and the drawable.
        unsafe {
            Self::start(
                config,
                title,
                min_size,
                resizable,
                notify,
                #[cfg(test)]
                || {},
            )
        }
    }

    unsafe fn start(
        config: GraphicsConfig,
        title: &std::ffi::CStr,
        min_size: (i32, i32),
        resizable: bool,
        notify: impl Fn() + Send + 'static,
        #[cfg(test)] before_draw: impl Fn() + Send + 'static,
    ) -> Result<Self, String> {
        let GraphicsConfig {
            blocks,
            arena,
            atlas,
            pixel_size,
            images,
        } = config;
        let claim = arena.claim_renderer(blocks.as_ref())?;
        let surface = Arc::new(Surface::new(pixel_size)?);
        // SAFETY: the caller provides the native video contract; the checkout
        // detaches and the thread joins before the owner can destroy it.
        let (window, checkout) = unsafe {
            Sdl::new_x11_checkout_with_options(
                pixel_size.0,
                pixel_size.1,
                title,
                min_size,
                resizable,
            )?
        };
        let published = surface.clone();
        let graphics_arena = arena.clone();
        let graphics_claim = Arc::clone(&claim);
        let image_store = images.clone();
        let (tx, incoming) = mpsc::sync_channel::<Box<Packet>>(SLOTS);
        let (outgoing, rx) = mpsc::sync_channel(SLOTS);
        let (boot, checked) = mpsc::sync_channel(1);
        let thread = std::thread::Builder::new()
            .name("desk-linux-gl".to_owned())
            .spawn(move || {
                let mut renderer = match RetainedGl::new_x11_worker(
                    checkout,
                    blocks,
                    graphics_arena,
                    graphics_claim,
                    atlas,
                    pixel_size.0,
                    pixel_size.1,
                ) {
                    Ok(renderer) => renderer.with_images(images),
                    Err(error) => {
                        let _ = boot.send(Err(error));
                        return;
                    }
                };
                if boot.send(Ok(renderer.max_drawable())).is_err() {
                    return;
                }
                // carry the latest request across discarded frames, including
                // a retry already queued before the UI reaps the discard.
                let mut capture = None;
                while let Ok(mut packet) = incoming.recv() {
                    #[cfg(test)]
                    before_draw();
                    capture = packet.capture.take().or(capture);
                    let result = draw(&mut renderer, &published, &mut packet, &mut capture);
                    let failed = result.is_err();
                    packet.report = Some(result);
                    if !failed {
                        packet.frame.warm_retained_packet();
                    }
                    // Only two packets exist; there is room to return this one.
                    if outgoing.try_send(packet).is_err() {
                        break;
                    }
                    notify();
                    if failed {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        match checked.recv() {
            Ok(Ok(max_drawable)) => Ok(Self {
                arena,
                _claim: claim,
                surface,
                tx: Some(tx),
                rx,
                thread: Some(thread),
                window,
                max_drawable,
                images: image_store,
                newest: 0,
                swapped: None,
                deferred_at: None,
                free: std::array::from_fn(|_| Some(Box::new(Packet::new()))),
            }),
            result => {
                let _ = thread.join();
                result.unwrap_or_else(|_| Err("graphics worker did not start".into()))?;
                unreachable!("success handled above")
            }
        }
    }

    pub fn native_events(&mut self) -> Result<SdlWake, String> {
        self.window.enable_events()
    }

    /// Attach a caller-owned close notification stream. Any available
    /// bytes produce a normal close request; EOF disables the source.
    /// The caller owns signal dispositions and SDL signal policy, if used.
    pub fn native_close_source(
        &self,
        reader: std::os::unix::net::UnixStream,
    ) -> Result<(), String> {
        self.window.set_close_source(reader)
    }

    pub fn window_action(&self, action: super::WindowAction) -> Result<(), String> {
        self.window.window_action(action)
    }

    /// Current `RandR` mode period in nanoseconds, sampled off-thread.
    pub fn refresh_interval(&self) -> Option<u64> {
        self.window.refresh_interval()
    }

    pub fn refresh_rate(&self) -> Option<u32> {
        self.window.refresh_rate()
    }

    pub fn set_text_rect(&self, rect: [i32; 4]) {
        self.window.text_rect(rect);
    }

    pub fn end_composition(&self) {
        self.window.end_composition();
    }

    pub fn set_cursor(&self, cursor: SdlCursor) {
        self.window.set_cursor(cursor);
    }

    pub fn publish_copy(&self, text: &str) -> Result<(), String> {
        self.window.publish_copy(text)
    }

    pub fn window_event(&self, wait_ms: i32) -> Result<Option<SdlStamped>, String> {
        let event = self.window.event(wait_ms)?;
        if let Some(SdlEvent::Expose) = event.as_ref().map(|e| &e.event) {
            self.surface.expose();
        }
        Ok(event)
    }

    /// Updates the title of the SDL window on its owner thread.
    pub fn set_title(&self, title: &str) {
        self.window.set_title(title);
    }

    /// Requests a logical size. SDL will report the actual window size.
    pub fn set_window_size(&self, size: (i32, i32)) {
        self.window.set_window_size(size);
    }

    pub fn native_dimensions(&self) -> SdlSize {
        self.window.dimensions()
    }

    /// The largest drawable that the GL driver can draw to. A window
    /// manager can impose a larger window.
    pub fn max_drawable(&self) -> (i32, i32) {
        self.max_drawable
    }

    /// Publishes the drawable size, or `None` while nothing can be drawn.
    /// A size over [`Self::max_drawable`] also stops drawing. Smaller
    /// windows draw again.
    pub fn native_configure(&mut self, size: Option<(i32, i32)>) -> Result<bool, String> {
        let max = self.max_drawable;
        self.surface
            .publish(size.filter(|&(w, h)| w <= max.0 && h <= max.1))
    }

    /// Whether a submission packet is free. Only the owner thread
    /// submits and reaps, so this stays true until the next submission.
    /// The drawable and the frame still need to match.
    pub fn has_free_packet(&self) -> bool {
        self.free.iter().any(Option::is_some)
    }

    /// Leave the newest frame wanted if both slots are occupied; retry
    /// after reaping the completed packet on a worker wake.
    pub fn try_submit(&mut self, frame: &Frame, palette: &Palette) -> Result<Option<u64>, String> {
        self.try_submit_with_capture(frame, palette, None)
    }

    /// As with [`Self::try_submit`], a busy queue consumes nothing.
    /// An accepted tag follows the next complete frame until superseded.
    pub fn try_submit_with_capture(
        &mut self,
        frame: &Frame,
        palette: &Palette,
        capture: Option<u64>,
    ) -> Result<Option<u64>, String> {
        let configure = self.surface.current();
        let Some((w, h)) = configure.pixels() else {
            return Ok(None);
        };
        let size = frame.size();
        let scale = frame.scale().0;
        #[allow(clippy::cast_precision_loss, clippy::float_cmp)]
        // require an exact match in rounded drawable pixels
        if (size.w * scale).round() != w as f32 || (size.h * scale).round() != h as f32 {
            return Ok(None);
        }
        let Some(slot) = self.free.iter_mut().find(|s| s.is_some()) else {
            return Ok(None);
        };
        // a rejected replay consumes neither a packet nor a serial.
        let serial = self.arena.begin_submission(frame).map_err(str::to_owned)?;
        let mut packet = slot.take().expect("checked free packet");
        packet.serial = serial;
        packet.capture = capture;
        packet.configure = configure;
        packet.frame.copy_submission_from(frame);
        packet.palette.clone_from(palette);
        self.tx
            .as_ref()
            .expect("worker is open")
            .try_send(packet)
            .map_err(|_| "graphics worker unavailable".to_owned())?;
        self.newest = serial;
        self.swapped = None;
        self.deferred_at = None;
        Ok(Some(serial))
    }

    /// Release an identical unsubmitted frame after the newest swap.
    /// The driver checks commands, palette, atlas and exposure. Image
    /// resolution can change independently, so always redraw images.
    pub fn reuse_frame(&self, frame: &mut Frame) -> bool {
        if self.swapped != Some(self.surface.current()) || !frame.image_draws().is_empty() {
            return false;
        }
        frame.clear_draws();
        self.arena
            .collect_after_discard(Completed::new(self.newest), &frame.reclaims);
        true
    }

    /// after reaping, check whether the newest scene needs a redraw for
    /// a visible image refused a slot. a packet completion alone need
    /// not cause another frame while the queue remains full.
    pub fn images_need_retry(&self) -> bool {
        self.deferred_at
            .is_some_and(|epoch| self.images.capacity_epoch() != epoch)
    }

    /// Returns an available report and its packet to the free pool.
    pub fn try_reap(&mut self) -> Result<Option<SubmissionReport>, String> {
        match self.rx.try_recv() {
            Ok(packet) => self.reclaim(packet).map(Some),
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            Err(mpsc::TryRecvError::Disconnected) => Err("graphics worker disconnected".into()),
        }
    }

    fn reclaim(&mut self, mut packet: Box<Packet>) -> Result<SubmissionReport, String> {
        let report = packet.report.take().expect("completed packet");
        if let Ok(done) = &report
            && done.serial == self.newest
        {
            self.deferred_at = packet.deferred_at.take();
            if done.discarded.is_none() && !done.image_upload_pending {
                self.swapped = Some(packet.configure);
            }
        }
        *self
            .free
            .iter_mut()
            .find(|s| s.is_none())
            .expect("a submitted slot") = Some(packet);
        report
    }
}

#[cfg(test)]
thread_local! {
    // runs once a frame is complete, before the last check and the swap.
    static DRAWN: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
    // runs once an overtaken frame is compared with the back buffer.
    static MEASURED: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}

fn draw(
    renderer: &mut RetainedGl,
    surface: &Surface,
    packet: &mut Packet,
    capture: &mut Option<u64>,
) -> Result<SubmissionReport, String> {
    packet.deferred_at = None;
    let mut report = SubmissionReport::for_packet(packet);
    if surface.current() != packet.configure {
        renderer.discard_reserved(packet.serial);
        report.discarded = Some(DiscardCause::Surface);
        return Ok(report);
    }
    let checkout = renderer.checkout_reserved_atlas(&packet.frame)?;
    if checkout.stale || checkout.pending {
        renderer.discard_reserved(packet.serial);
        report.discarded = Some(DiscardCause::Atlas);
        report.atlas_upload_pending = checkout.pending;
        return Ok(report);
    }
    let size = packet
        .configure
        .pixels()
        .ok_or("admitted only with a drawable")?;
    renderer.configure(size)?;
    let shown = renderer.drawable.replace(packet.configure);
    // a capture reads the back buffer, which has to hold the frame.
    if surface.take_exposed() || shown != Some(packet.configure) || capture.is_some() {
        renderer.redraw_whole();
    }
    let outcome = renderer
        .try_draw_reserved(&packet.frame, &packet.palette, Some(packet.serial))?
        .ok_or("worker slot invariant")?;
    let done = renderer.finish_pending()?[0].ok_or("unobserved graphics serial")?;
    if done != packet.serial {
        return Err("unexpected retirement serial".into());
    }
    #[cfg(test)]
    if let Some(drawn) = DRAWN.take() {
        drawn();
    }
    if surface.current() != packet.configure {
        // a drag can change the size faster than frames finish. show this
        // one, or the window freezes until the drag stops.
        let fits = !outcome.image_upload_pending && renderer.fits_back_buffer()?;
        #[cfg(test)]
        if let Some(measured) = MEASURED.take() {
            measured();
        }
        // a frame from before the window was hidden is too old to show.
        // check last, since the window can hide while GL answers.
        if fits && surface.only_resized(packet.configure) {
            renderer.swap_window()?;
        } else {
            report.discarded = Some(DiscardCause::Surface);
        }
        return Ok(report);
    }
    report.image_upload_pending = outcome.image_upload_pending;
    packet.deferred_at = outcome.deferred_at;
    #[cfg(test)]
    if !report.image_upload_pending {
        #[allow(clippy::cast_sign_loss)] // the drawable dimensions are positive
        let mut pixels = vec![0; size.0 as usize * size.1 as usize * 4];
        renderer.read_rgba(&mut pixels)?;
        report.pixels = Some(pixels);
    }
    if !report.image_upload_pending
        && let Some(tag) = *capture
    {
        #[allow(clippy::cast_sign_loss)] // checked positive by Surface
        let (width, height) = (size.0 as u32, size.1 as u32);
        // a refused frame still shows
        let result = if capture_bytes(size).is_none() {
            Err(CaptureTooLarge { tag, width, height })
        } else {
            Ok(Readback {
                tag,
                width,
                height,
                bgra: renderer.capture_bgra()?,
            })
        };
        #[cfg(test)]
        if let Some(hook) = surface.before_capture.lock().unwrap().take() {
            hook();
        }
        // the window may have a new size by now. its next frame then has the
        // request, and may be small enough for it.
        if surface.current() != packet.configure {
            report.discarded = Some(DiscardCause::Surface);
            return Ok(report);
        }
        *capture = None;
        report.capture = Some(result);
    }
    #[cfg(test)]
    {
        report.part = renderer.draws_part();
    }
    renderer.swap_window()?;
    Ok(report)
}

impl Drop for GraphicsWorker {
    fn drop(&mut self) {
        drop(self.tx.take());
        if let Some(worker) = self.thread.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunk::ChunkBuilder;
    use crate::color::Rgba;
    use crate::frame::Slot;
    use crate::geom::{Point, Rect, Scale, Size};
    use crate::instance::Instance;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    #[test]
    fn scroll_does_not_grow_a_partly_warmed_packet() {
        let arena = Arena::new(Arc::new(crate::arena::HeapBlocks::new()), 64);
        let mut builder = ChunkBuilder::new();
        let quad = Instance::quad(
            Rect::new(0.0, 0.0, 1.0, 1.0),
            crate::color::Paint::indexed(1),
        );
        builder.back(quad);
        builder.fore(quad);
        let chunk = builder.finish(Size::new(1.0, 1.0), &arena);
        let mut scene = Frame::new();
        let mut packet = Packet::new();
        // replay a packet that missed the intervening gallery frames.
        for rows in [17, 25, 35, 80] {
            scene.begin(Size::new(420.0, 360.0), Scale(1.0), Rgba::TRANSPARENT);
            for _ in 0..rows {
                let slot = scene.slot(Slot::new(Point::default(), Rect::default(), 1.0));
                scene.draw(&chunk, slot);
            }
            let before = ev_gauge::alloc::thread_counts().0;
            packet.frame.copy_submission_from(&scene);
            let allocs = ev_gauge::alloc::thread_counts().0 - before;
            assert_eq!(packet.frame.back(), scene.back());
            assert_eq!(packet.frame.fore(), scene.fore());
            assert_eq!(packet.frame.owners.len(), rows);
            assert_eq!(packet.frame.slots().len(), rows);
            if rows <= 35 {
                assert_eq!(allocs, 0);
            }
        }
    }

    #[test]
    fn returning_a_packet_warms_observed_retained_capacity_for_the_next_frame() {
        let arena = Arena::new(Arc::new(crate::arena::HeapBlocks::new()), 64);
        let mut builder = ChunkBuilder::new();
        let quad = Instance::quad(
            Rect::new(0.0, 0.0, 1.0, 1.0),
            crate::color::Paint::indexed(1),
        );
        builder.back(quad);
        builder.fore(quad);
        let chunk = builder.finish(Size::new(1.0, 1.0), &arena);
        let mut scene = Frame::new();
        let mut packet = Packet::new();
        let prepare = |scene: &mut Frame, rows| {
            scene.begin(Size::new(420.0, 360.0), Scale(1.0), Rgba::TRANSPARENT);
            for _ in 0..rows {
                let slot = scene.slot(Slot::new(Point::default(), Rect::default(), 1.0));
                scene.draw(&chunk, slot);
            }
        };
        // Each return runs warm_retained_packet after the GL work is done.
        prepare(&mut scene, 35);
        packet.frame.copy_submission_from(&scene);
        packet.frame.warm_retained_packet();
        prepare(&mut scene, 57);
        let before = ev_gauge::alloc::thread_counts();
        packet.frame.copy_submission_from(&scene);
        assert_eq!(ev_gauge::alloc::thread_counts(), before);
        assert_eq!(packet.frame.slots(), scene.slots());
        assert_eq!(packet.frame.owners, scene.owners);
        assert_eq!(packet.frame.back(), scene.back());
        assert_eq!(packet.frame.fore(), scene.fore());
    }

    fn start_held(
        blocks: Arc<RetainedBlocks>,
        arena: Arena,
        atlas: Atlas,
        pixel_size: (i32, i32),
        notify: impl Fn() + Send + 'static,
        before_draw: impl Fn() + Send + 'static,
    ) -> Result<GraphicsWorker, String> {
        // SAFETY: run the ignored X11 tests serially in a fresh test process.
        unsafe {
            GraphicsWorker::start(
                GraphicsConfig {
                    blocks,
                    arena,
                    atlas,
                    pixel_size,
                    images: ImageStore::new(),
                },
                c"preview worker test",
                (420, 360),
                true,
                notify,
                before_draw,
            )
        }
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn startup_keeps_a_requested_size_below_the_legacy_preview_minimum() {
        let blocks = Arc::new(RetainedBlocks::default());
        let arena = Arena::new(blocks.clone(), 256);
        // SAFETY: run this native probe serially in a fresh process.
        let worker = unsafe {
            GraphicsWorker::start_x11_with_options(
                GraphicsConfig {
                    blocks,
                    arena,
                    atlas: Atlas::default(),
                    pixel_size: (420, 300),
                    images: ImageStore::new(),
                },
                c"preview startup size test",
                (200, 120),
                true,
                || {},
            )
        }
        .unwrap();
        assert_eq!(worker.native_dimensions().logical, (420, 300));
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn the_producer_keeps_the_timeline_after_the_gl_thread_exits() {
        let blocks = Arc::new(RetainedBlocks::default());
        let arena = Arena::new(blocks.clone(), 256);
        let mut worker = start_held(
            blocks.clone(),
            arena.clone(),
            Atlas::default(),
            (16, 16),
            || {},
            || {},
        )
        .unwrap();
        drop(worker.tx.take());
        worker.thread.take().unwrap().join().unwrap();
        assert!(arena.claim_renderer(blocks.as_ref()).is_err());
        drop(worker);
        assert!(arena.claim_renderer(blocks.as_ref()).is_ok());
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn held_worker_does_not_block_admission_or_lose_the_last_frame() {
        let blocks = Arc::new(RetainedBlocks::default());
        let arena = Arena::new(blocks.clone(), 256);
        let (hold, entered) = mpsc::sync_channel(1);
        let (release, gate) = mpsc::sync_channel(1);
        let wakes = Arc::new(AtomicUsize::new(0));
        let calls = AtomicUsize::new(0);
        let mut worker = start_held(
            blocks,
            arena.clone(),
            Atlas::default(),
            (32, 24),
            {
                let wakes = wakes.clone();
                move || {
                    wakes.fetch_add(1, Ordering::Relaxed);
                }
            },
            move || {
                if calls.fetch_add(1, Ordering::Relaxed) == 0 && hold.send(()).is_ok() {
                    gate.recv_timeout(Duration::from_secs(3))
                        .expect("worker test release");
                }
            },
        )
        .unwrap();
        let mut f = Frame::new();
        let size = Size { w: 32.0, h: 24.0 };
        let color = |v| Rgba::hex(v);
        let black = color(0x0000_00ff);
        let p = Palette::default();
        f.begin(size, Scale(1.0), black);
        let slot = f.slot(Slot::new(Point::default(), Rect::default(), 1.0));
        let mut chunk = ChunkBuilder::new();
        chunk.back(Instance::quad(
            Rect::new(0.0, 0.0, 32.0, 24.0),
            color(0x1100_00ff).into(),
        ));
        let chunk = chunk.finish(size, &arena);
        let queued_range = chunk.back_ranges().next().unwrap();
        f.draw(&chunk, slot);
        let mut stale = Frame::new();
        stale.copy_submission_from(&f);
        let first = worker.try_submit(&f, &p);
        entered.recv_timeout(Duration::from_secs(2)).unwrap();
        drop(chunk);
        let pressure = arena.upload(&[Instance::quad(
            Rect::new(0.0, 0.0, 32.0, 24.0),
            color(0xcdcd_cdff).into(),
        )]);
        f.begin(size, Scale(1.0), color(0x0022_00ff));
        let second = worker.try_submit(&f, &p);
        f.begin(size, Scale(1.0), color(0x0000_33ff));
        let saturated = worker.try_submit(&f, &p);
        let duplicate = worker.native_configure(Some((32, 24)));
        // Always release the held renderer before ordinary assertions.
        release.send(()).unwrap();
        assert!(!duplicate.unwrap());
        assert_ne!(queued_range, pressure.range(), "queued range was reusable");
        assert_eq!(first.unwrap(), Some(1));
        assert_eq!(second.unwrap(), Some(2));
        assert!(saturated.unwrap().is_none());
        for (serial, expected) in [(1, [0x11, 0, 0, 0xff]), (2, [0, 0x22, 0, 0xff])] {
            let packet = worker.rx.recv_timeout(Duration::from_secs(2)).unwrap();
            let report = worker.reclaim(packet).unwrap();
            assert_eq!(report.serial, serial);
            assert!(
                report
                    .pixels
                    .unwrap()
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|p| *p == expected)
            );
        }
        let reused = arena.upload(&[Instance::default()]);
        assert_eq!(reused.range(), queued_range, "old range was not retired");
        assert!(worker.try_submit(&stale, &p).is_err());
        assert!(worker.free.iter().all(Option::is_some));
        assert_eq!(worker.try_submit(&f, &p).unwrap(), Some(3));
        let packet = worker.rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let report = worker.reclaim(packet).unwrap();
        assert_eq!(report.serial, 3);
        assert!(
            report
                .pixels
                .unwrap()
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| *p == [0, 0, 0x33, 0xff])
        );
        drop(worker);
        assert_eq!(wakes.load(Ordering::Relaxed), 3);
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn reuse_requires_a_completed_swap_on_the_same_drawable() {
        let blocks = Arc::new(RetainedBlocks::default());
        let arena = Arena::new(blocks.clone(), 256);
        let mut worker =
            start_held(blocks, arena, Atlas::default(), (16, 16), || {}, || {}).unwrap();
        let mut frame = Frame::new();
        frame.begin(Size::new(16.0, 16.0), Scale(1.0), Rgba::hex(0x0000_00ff));
        assert!(!worker.reuse_frame(&mut frame));
        assert_eq!(
            worker.try_submit(&frame, &Palette::default()).unwrap(),
            Some(1)
        );
        assert!(!worker.reuse_frame(&mut frame));
        let packet = worker.rx.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.reclaim(packet).unwrap();
        assert!(worker.reuse_frame(&mut frame));
        assert!(worker.reuse_frame(&mut frame));
        worker.native_configure(None).unwrap();
        worker.native_configure(Some((16, 16))).unwrap();
        assert!(!worker.reuse_frame(&mut frame));
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn a_new_scene_preempts_an_oversized_atlas_upload() {
        let blocks = Arc::new(RetainedBlocks::default());
        let arena = Arena::new(blocks.clone(), 256);
        let atlas = Atlas::with_page_limit(512, 2);
        let red = [255, 0, 0, 255];
        let blue = [0, 0, 255, 255];
        let large = atlas.image(512, 512, &red.repeat(512 * 512));
        let small = atlas.image(16, 16, &blue.repeat(16 * 16));
        let mut worker = start_held(blocks, arena.clone(), atlas, (16, 16), || {}, || {}).unwrap();
        let size = Size::new(16.0, 16.0);
        let mut frame = Frame::new();
        let mut request = Some(42);
        for (glyph, expected) in [
            (large, None),
            (small, Some(blue)),
            (large, None),
            (large, None),
            (large, Some(red)),
            (small, Some(blue)),
        ] {
            frame.begin(size, Scale(1.0), Rgba::hex(0x0000_00ff));
            let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
            let mut builder = ChunkBuilder::new();
            let rect = Rect::new(0.0, 0.0, 16.0, 16.0);
            builder.fore(
                Instance::image_glyph(rect, glyph, Rgba::hex(0xffff_ffff).into()).color_bitmap(),
            );
            let chunk = builder.finish(size, &arena);
            frame.draw(&chunk, slot);
            let submitted = worker
                .try_submit_with_capture(&frame, &Palette::default(), request.take())
                .unwrap();
            let packet = worker.rx.recv_timeout(Duration::from_secs(2)).unwrap();
            let report = worker.reclaim(packet).unwrap();
            assert_eq!(submitted, Some(report.serial));
            if report.serial == 2 {
                let readback = report.capture.unwrap().unwrap();
                assert_eq!(
                    (readback.tag, readback.width, readback.height),
                    (42, 16, 16)
                );
                assert_eq!(readback.bgra, [255, 0, 0, 255].repeat(16 * 16));
            } else {
                assert!(report.capture.is_none());
            }
            assert_eq!(report.atlas_upload_pending, expected.is_none());
            if let Some(color) = expected {
                assert_eq!(report.discarded, None);
                assert!(
                    report
                        .pixels
                        .unwrap()
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .all(|&p| p == color)
                );
            } else {
                assert_eq!(report.discarded, Some(DiscardCause::Atlas));
                assert!(report.pixels.is_none());
            }
        }
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn reset_discards_queued_and_mixed_atlas_slots_but_fresh_frame_draws() {
        use crate::atlas::{GlyphKey, GlyphSlot};
        use crate::text::FontId;

        let blocks = Arc::new(RetainedBlocks::default());
        let arena = Arena::new(blocks.clone(), 256);
        let atlas = Atlas::with_page_limit(12, 1);
        let glyph = |id| {
            atlas.glyph(
                GlyphKey {
                    font: FontId(0),
                    glyph: id,
                    size_q: 16,
                    subpixel: 0,
                },
                &mut |b| {
                    b.width = 4;
                    b.height = 4;
                    b.data.resize(16, 255);
                },
            )
        };
        let old = glyph(1);
        let (hold, entered) = mpsc::sync_channel(1);
        let (release, gate) = mpsc::sync_channel(1);
        let calls = AtomicUsize::new(0);
        let mut worker = start_held(
            blocks,
            arena.clone(),
            atlas.clone(),
            (16, 16),
            || {},
            move || {
                if calls.fetch_add(1, Ordering::Relaxed) == 0 && hold.send(()).is_ok() {
                    gate.recv_timeout(Duration::from_secs(3))
                        .expect("test reset");
                }
            },
        )
        .unwrap();
        let mut f = Frame::new();
        let size = Size { w: 16.0, h: 16.0 };
        let black = Rgba::hex(0x0000_00ff);
        let red = Rgba::hex(0xff00_00ff);
        let paint = |g: GlyphSlot| Instance::glyph(Rect::new(4.0, 4.0, 4.0, 4.0), g, red.into());
        let p = Palette::default();
        f.begin(size, Scale(1.0), black);
        let slot = f.slot(Slot::new(Point::default(), Rect::default(), 1.0));
        let mut old_spans = ChunkBuilder::new();
        old_spans.fore(paint(old));
        let old_spans = old_spans.finish(size, &arena);
        f.draw_spans(&old_spans, slot);
        let r = worker.try_submit(&f, &p);
        entered.recv_timeout(Duration::from_secs(2)).unwrap();
        let fresh = (2..128)
            .find_map(|id| {
                let g = glyph(id);
                (atlas.epoch() != 0).then_some(g)
            })
            .unwrap();
        // Ensure the retained glyph (fresh max) does not hide the
        // stale transient (old minimum) when checking the mixed packet.
        f.begin(size, Scale(1.0), black);
        let slot = f.slot(Slot::new(Point::default(), Rect::default(), 1.0));
        f.over(paint(old), slot);
        let mut chunk = ChunkBuilder::new();
        chunk.fore(paint(fresh));
        let chunk = chunk.finish(size, &arena);
        f.draw(&chunk, slot);
        let mixed = worker.try_submit(&f, &p);
        release.send(()).unwrap();
        assert_eq!(r.unwrap(), Some(1));
        assert_eq!(mixed.unwrap(), Some(2));
        for serial in [1, 2] {
            let packet = worker.rx.recv_timeout(Duration::from_secs(2)).unwrap();
            let report = worker.reclaim(packet).unwrap();
            assert_eq!(report.serial, serial);
            assert!(report.discarded == Some(DiscardCause::Atlas) && report.pixels.is_none());
        }
        f.begin(size, Scale(1.0), black);
        let slot = f.slot(Slot::new(Point::default(), Rect::default(), 1.0));
        f.draw_spans(&chunk, slot);
        assert_eq!(worker.try_submit(&f, &p).unwrap(), Some(3));
        let packet = worker.rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let report = worker.reclaim(packet).unwrap();
        assert_eq!(report.discarded, None);
        let pixels = report.pixels.unwrap();
        let at = ((15 - 5) * 16 + 5) * 4;
        assert_eq!(&pixels[at..at + 4], &[255, 0, 0, 255]);
    }

    // cover the window for a moment. without a compositor, the X server
    // then clears that part and asks for a repaint.
    fn cover(worker: &GraphicsWorker, client: &impl x11rb::connection::Connection) {
        use x11rb::protocol::xproto::{ConnectionExt, CreateWindowAux, WindowClass};
        use x11rb::wrapper::ConnectionExt as _;

        let screen = &client.setup().roots[0];
        let at = client
            .translate_coordinates(worker.window.xid().unwrap(), screen.root, 100, 120)
            .unwrap()
            .reply()
            .unwrap();
        let above = client.generate_id().unwrap();
        client
            .create_window(
                screen.root_depth,
                above,
                screen.root,
                at.dst_x,
                at.dst_y,
                90,
                70,
                0,
                WindowClass::INPUT_OUTPUT,
                screen.root_visual,
                &CreateWindowAux::new()
                    .override_redirect(1)
                    .background_pixel(0),
            )
            .unwrap();
        client.map_window(above).unwrap();
        client.sync().unwrap();
        client.destroy_window(above).unwrap();
        client.sync().unwrap();
        wait_for_exposure(worker);
    }

    fn wait_for_exposure(worker: &GraphicsWorker) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            assert!(std::time::Instant::now() < deadline, "no expose event");
            if let Some(event) = worker.window_event(20).unwrap()
                && let SdlEvent::Expose = event.event
            {
                return;
            }
        }
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    #[allow(clippy::too_many_lines, reason = "one script of exposures")]
    fn an_exposed_window_is_repainted_whole_by_the_next_small_change() {
        use x11rb::protocol::xproto::ConnectionExt;
        use x11rb::wrapper::ConnectionExt as _;

        const SIZE: (i32, i32) = (420, 360);
        assert_eq!(std::env::var("EV_UI_TEST_XVFB").as_deref(), Ok("1"));
        let blocks = Arc::new(RetainedBlocks::default());
        let arena = Arena::new(blocks.clone(), 256);
        // hold a frame before it is drawn, or between that and its copy.
        let hold = Arc::new(std::sync::Mutex::new(None::<bool>));
        let (reached, entered) = mpsc::sync_channel(1);
        let (release, gate) = mpsc::sync_channel(1);
        let gate = Arc::new(std::sync::Mutex::new(gate));
        let stage = hold.clone();
        let before_draw = move || {
            let Some(drawn) = stage.lock().unwrap().take() else {
                return;
            };
            let (reached, gate) = (reached.clone(), gate.clone());
            let wait = move || {
                reached.send(()).unwrap();
                let gate = gate.lock().unwrap();
                gate.recv_timeout(Duration::from_secs(5)).unwrap();
            };
            if drawn {
                DRAWN.set(Some(Box::new(wait)));
            } else {
                wait();
            }
        };
        let mut worker =
            start_held(blocks, arena, Atlas::default(), SIZE, || {}, before_draw).unwrap();
        worker.native_events().unwrap();
        let (client, _) = x11rb::connect(None).unwrap();

        // a caret that moves over a plain ground.
        let submit = |worker: &mut GraphicsWorker, x: u16| {
            let mut frame = Frame::new();
            frame.begin(Size::new(420.0, 360.0), Scale(1.0), Rgba::hex(0x573d_25ff));
            let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
            let caret = Rect::new(f32::from(x), 20.0, 2.0, 18.0);
            frame.mid(Instance::quad(caret, Rgba::hex(0xffff_ffff).into()), slot);
            let sent = worker.try_submit(&frame, &Palette::default()).unwrap();
            assert!(sent.is_some());
        };
        // whether the frame drew only a part. Mesa 25.2 copies the whole
        // back buffer for any part, which hides a part that isn't enough.
        let finish = |worker: &mut GraphicsWorker| {
            let packet = worker.rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let report = worker.reclaim(packet).unwrap();
            assert_eq!(report.discarded, None);
            report.part
        };
        let wrong = |worker: &GraphicsWorker, caret: u16| {
            let caret = usize::from(caret);
            let shown = worker.window.shown();
            assert_eq!(shown.len(), 420 * 360);
            let right = |(at, &[b, g, r, _]): (usize, &[u8; 4])| {
                let on = (caret..caret + 2).contains(&(at % 420)) && (20..38).contains(&(at / 420));
                [b, g, r] == if on { [255; 3] } else { [0x25, 0x3d, 0x57] }
            };
            shown.iter().enumerate().filter(|&at| !right(at)).count()
        };
        for x in [10, 20, 30] {
            submit(&mut worker, x);
            finish(&mut worker);
            assert_eq!(wrong(&worker, x), 0);
        }
        // startup can still have an exposure of its own to report.
        while worker.window_event(50).unwrap().is_some() {}
        submit(&mut worker, 40);
        finish(&mut worker);
        submit(&mut worker, 45);
        assert!(finish(&mut worker));

        // nothing in flight
        cover(&worker, &client);
        assert_eq!(wrong(&worker, 45), 90 * 70, "nothing was cleared");
        submit(&mut worker, 50);
        assert!(!finish(&mut worker));
        assert_eq!(wrong(&worker, 50), 0);

        // a frame that is queued, then one that is drawn but not shown
        for drawn in [false, true] {
            submit(&mut worker, 60);
            assert!(finish(&mut worker));
            *hold.lock().unwrap() = Some(drawn);
            submit(&mut worker, 70);
            entered.recv_timeout(Duration::from_secs(5)).unwrap();
            cover(&worker, &client);
            release.send(()).unwrap();
            // the first frame that is drawn after the exposure is whole.
            assert_eq!(finish(&mut worker), drawn);
            submit(&mut worker, 80);
            assert_eq!(finish(&mut worker), !drawn);
            assert_eq!(wrong(&worker, 80), 0);
        }

        // hidden and shown again at the same size
        let window = worker.window.xid().unwrap();
        client.unmap_window(window).unwrap();
        client.sync().unwrap();
        assert_eq!(worker.native_configure(None), Ok(true));
        client.map_window(window).unwrap();
        client.sync().unwrap();
        wait_for_exposure(&worker);
        assert_eq!(worker.native_configure(Some(SIZE)), Ok(true));
        assert_ne!(wrong(&worker, 80), 0, "nothing was cleared");
        submit(&mut worker, 90);
        assert!(!finish(&mut worker));
        assert_eq!(wrong(&worker, 90), 0);
        submit(&mut worker, 100);
        assert!(finish(&mut worker));
        // the same without an event from the X server
        assert_eq!(worker.native_configure(None), Ok(true));
        assert_eq!(worker.native_configure(Some(SIZE)), Ok(true));
        submit(&mut worker, 110);
        assert!(!finish(&mut worker));
    }

    // act as a window manager that ignores the size hints.
    fn force_size(worker: &GraphicsWorker, width: u32, height: u32) -> (i32, i32) {
        use x11rb::connection::Connection;
        use x11rb::protocol::xproto::{ConfigureWindowAux, ConnectionExt};

        let (client, _) = x11rb::connect(None).unwrap();
        let size = ConfigureWindowAux::new().width(width).height(height);
        client
            .configure_window(worker.window.xid().unwrap(), &size)
            .unwrap();
        client.flush().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            assert!(std::time::Instant::now() < deadline, "no resize event");
            if let Some(event) = worker.window_event(20).unwrap()
                && let SdlEvent::Resize(size) = event.event
            {
                return size.pixels;
            }
        }
    }

    // draw and capture a ground with one distinct square per corner. a
    // clamped or stale viewport would move or lose the far ones.
    fn draw_corners(
        worker: &mut GraphicsWorker,
        w: u16,
        h: u16,
        tag: Option<u64>,
    ) -> SubmissionReport {
        const SIDE: f32 = 8.0;
        let (width, height) = (f32::from(w), f32::from(h));
        let mut frame = Frame::new();
        frame.begin(Size::new(width, height), Scale(1.0), Rgba::hex(0x573d_25ff));
        let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
        let (right, bottom) = (width - SIDE, height - SIDE);
        for (x, y, color) in [
            (0.0, 0.0, 0xff00_00ff),
            (right, 0.0, 0x00ff_00ff),
            (0.0, bottom, 0x0000_ffff),
            (right, bottom, 0xffff_ffff),
        ] {
            let rect = Rect::new(x, y, SIDE, SIDE);
            frame.mid(Instance::quad(rect, Rgba::hex(color).into()), slot);
        }
        let submitted = worker
            .try_submit_with_capture(&frame, &Palette::default(), tag)
            .unwrap();
        assert!(submitted.is_some());
        let packet = worker.rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let report = worker.reclaim(packet).unwrap();
        assert_eq!(report.discarded, None);
        assert_eq!(report.pixel_size, (i32::from(w), i32::from(h)));
        report
    }

    fn check_corners(readback: &Readback, w: u16, h: u16) {
        assert_eq!((readback.width, readback.height), (w.into(), h.into()));
        let (w, h) = (usize::from(w), usize::from(h));
        assert_eq!(readback.bgra.len(), w * h * 4);
        for (at, pixel) in readback.bgra.as_chunks::<4>().0.iter().enumerate() {
            let (x, y) = (at % w, at / w);
            let want = match (x < 8, x >= w - 8, y < 8, y >= h - 8) {
                (true, _, true, _) => [0, 0, 255, 255],
                (_, true, true, _) => [0, 255, 0, 255],
                (true, _, _, true) => [255, 0, 0, 255],
                (_, true, _, true) => [255; 4],
                _ => [0x25, 0x3d, 0x57, 0xff],
            };
            assert_eq!(*pixel, want, "{x},{y}");
        }
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn a_window_forced_past_its_maximum_still_draws() {
        assert_eq!(std::env::var("EV_UI_TEST_XVFB").as_deref(), Ok("1"));
        let blocks = Arc::new(RetainedBlocks::default());
        let arena = Arena::new(blocks.clone(), 256);
        let mut worker =
            start_held(blocks, arena, Atlas::default(), (420, 360), || {}, || {}).unwrap();
        worker.native_events().unwrap();
        let report = draw_corners(&mut worker, 420, 360, Some(1));
        check_corners(&report.capture.unwrap().unwrap(), 420, 360);

        let resized = force_size(&worker, 5120, 400);
        assert_eq!(resized, (5120, 400));
        assert_eq!(worker.native_configure(Some(resized)), Ok(true));
        let report = draw_corners(&mut worker, 5120, 400, Some(2));
        check_corners(&report.capture.unwrap().unwrap(), 5120, 400);
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn a_window_over_the_driver_limit_pauses_until_it_fits() {
        assert_eq!(std::env::var("EV_UI_TEST_XVFB").as_deref(), Ok("1"));
        let blocks = Arc::new(RetainedBlocks::default());
        let arena = Arena::new(blocks.clone(), 256);
        let mut worker =
            start_held(blocks, arena, Atlas::default(), (420, 360), || {}, || {}).unwrap();
        worker.native_events().unwrap();
        draw_corners(&mut worker, 420, 360, None);
        // stand in for a driver with a small viewport.
        worker.max_drawable = (600, 500);
        let big = force_size(&worker, 640, 400);
        assert_eq!(worker.native_configure(Some(big)), Ok(true));
        assert_eq!(worker.native_configure(Some((20_000, 400))), Ok(false));
        let mut frame = Frame::new();
        frame.begin(Size::new(640.0, 400.0), Scale(1.0), Rgba::hex(0x573d_25ff));
        assert_eq!(worker.try_submit(&frame, &Palette::default()), Ok(None));
        let fits = force_size(&worker, 600, 400);
        assert_eq!(worker.native_configure(Some(fits)), Ok(true));
        let report = draw_corners(&mut worker, 600, 400, Some(1));
        check_corners(&report.capture.unwrap().unwrap(), 600, 400);
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn a_capture_over_its_limit_is_refused_but_the_frame_shows() {
        assert_eq!(std::env::var("EV_UI_TEST_XVFB").as_deref(), Ok("1"));
        let blocks = Arc::new(RetainedBlocks::default());
        let arena = Arena::new(blocks.clone(), 256);
        let mut worker =
            start_held(blocks, arena, Atlas::default(), (420, 360), || {}, || {}).unwrap();
        worker.native_events().unwrap();
        // just over 64 MiB, on a window that the driver can draw.
        let wide = force_size(&worker, 8200, 2050);
        assert_eq!(wide, (8200, 2050));
        assert_eq!(worker.native_configure(Some(wide)), Ok(true));
        let report = draw_corners(&mut worker, 8200, 2050, Some(7));
        let refused = CaptureTooLarge {
            tag: 7,
            width: 8200,
            height: 2050,
        };
        assert_eq!(report.capture.unwrap().err(), Some(refused));
        // the frame was swapped, and the refused request does not linger.
        assert_eq!(worker.swapped, Some(worker.surface.current()));
        let small = force_size(&worker, 420, 360);
        assert_eq!(worker.native_configure(Some(small)), Ok(true));
        assert!(draw_corners(&mut worker, 420, 360, None).capture.is_none());
        let report = draw_corners(&mut worker, 420, 360, Some(8));
        check_corners(&report.capture.unwrap().unwrap(), 420, 360);
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn a_capture_passes_to_the_frame_of_a_resize_that_overtakes_it() {
        assert_eq!(std::env::var("EV_UI_TEST_XVFB").as_deref(), Ok("1"));
        // one that is refused at the old size, and one that is read
        for (w, h) in [(8200, 2050), (640, 400)] {
            let blocks = Arc::new(RetainedBlocks::default());
            let arena = Arena::new(blocks.clone(), 256);
            let mut worker =
                start_held(blocks, arena, Atlas::default(), (420, 360), || {}, || {}).unwrap();
            worker.native_events().unwrap();
            let old = force_size(&worker, w, h);
            assert_eq!(worker.native_configure(Some(old)), Ok(true));
            let (hold, entered) = mpsc::sync_channel(1);
            let (release, gate) = mpsc::sync_channel::<()>(1);
            *worker.surface.before_capture.lock().unwrap() = Some(Box::new(move || {
                hold.send(()).unwrap();
                gate.recv_timeout(Duration::from_secs(5)).unwrap();
            }));
            let mut frame = Frame::new();
            #[allow(clippy::cast_precision_loss)] // small integers
            let size = Size::new(old.0 as f32, old.1 as f32);
            frame.begin(size, Scale(1.0), Rgba::hex(0x573d_25ff));
            let sent = worker.try_submit_with_capture(&frame, &Palette::default(), Some(7));
            assert_eq!(sent, Ok(Some(1)));
            entered.recv_timeout(Duration::from_secs(5)).unwrap();
            let small = force_size(&worker, 420, 360);
            assert_eq!(worker.native_configure(Some(small)), Ok(true));
            release.send(()).unwrap();
            let packet = worker.rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let report = worker.reclaim(packet).unwrap();
            assert_eq!(report.discarded, Some(DiscardCause::Surface), "{old:?}");
            assert!(report.capture.is_none(), "{old:?}");
            // no new request: the tag comes from the frame before
            let report = draw_corners(&mut worker, 420, 360, None);
            let pixels = report.capture.unwrap().unwrap();
            assert_eq!(pixels.tag, 7);
            check_corners(&pixels, 420, 360);
        }
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    #[allow(clippy::too_many_lines, reason = "one script of resizes")]
    fn an_overtaken_frame_shows_only_in_a_back_buffer_that_fits_it() {
        use std::cell::RefCell;
        use std::rc::Rc;

        #[derive(Clone, Copy)]
        enum Resized {
            BeforeDraw,
            AfterDraw,
            AndBack,
            WhileHidden,
            ThenHidden,
        }
        const SMALL: (i32, i32) = (420, 360);
        const LARGE: (i32, i32) = (480, 400);
        let blocks = Arc::new(RetainedBlocks::default());
        let arena = Arena::new(blocks.clone(), 256);
        let mut renderer =
            RetainedGl::new(blocks, arena.clone(), Atlas::default(), SMALL.0, SMALL.1).unwrap();
        let window = Rc::new(renderer.test_window.take().unwrap());
        let surface = Rc::new(Surface::new(SMALL).unwrap());
        let resize = |size| {
            window.set_window_size(size);
            assert_eq!(window.dimensions().pixels, size);
            assert!(surface.publish(Some(size)).unwrap());
        };
        // draw one color. report the discard, the colors in the window when
        // the frame was complete but not yet swapped, and those afterwards.
        // a resize overtakes the frame after it is drawn, or before the
        // driver sizes the back buffer for it.
        let mut show = |color: u32, overtake: Option<(Resized, (i32, i32))>| {
            let configure = surface.current();
            let (w, h) = configure.pixels().unwrap();
            let mut packet = Packet::new();
            #[allow(clippy::cast_precision_loss)] // small test sizes
            let size = Size::new(w as f32, h as f32);
            packet.frame.begin(size, Scale(1.0), Rgba::hex(color));
            packet.serial = arena.begin_submission(&packet.frame).unwrap();
            packet.configure = configure;
            let colors = |window: &Sdl| {
                let mut seen = window.shown();
                seen.sort_unstable();
                seen.dedup();
                seen.into_iter().map(|[b, g, r, _]| [r, g, b]).collect()
            };
            if let Some((Resized::BeforeDraw, size)) = overtake {
                window.set_window_size(size);
            }
            let before = Rc::new(RefCell::new(Vec::<[u8; 3]>::new()));
            DRAWN.set(Some(Box::new({
                let (window, surface) = (window.clone(), surface.clone());
                let before = before.clone();
                move || {
                    *before.borrow_mut() = colors(&window);
                    match overtake {
                        Some((Resized::AndBack, size)) => {
                            surface.publish(Some(size)).unwrap();
                            surface.publish(configure.pixels()).unwrap();
                        }
                        Some((Resized::WhileHidden, size)) => {
                            surface.publish(None).unwrap();
                            surface.publish(Some(size)).unwrap();
                        }
                        Some((Resized::ThenHidden, size)) => {
                            surface.publish(Some(size)).unwrap();
                            let surface = surface.clone();
                            MEASURED.set(Some(Box::new(move || {
                                surface.publish(None).unwrap();
                                surface.publish(configure.pixels()).unwrap();
                            })));
                        }
                        Some((_, size)) => {
                            window.set_window_size(size);
                            surface.publish(Some(size)).unwrap();
                        }
                        None => {}
                    }
                }
            })));
            // a capture waits for a frame at the current size.
            let mut capture = overtake.map(|_| 7);
            let report = draw(&mut renderer, &surface, &mut packet, &mut capture).unwrap();
            assert_eq!(capture, overtake.map(|_| 7));
            assert!(report.capture.is_none());
            let after: Vec<[u8; 3]> = colors(&window);
            let counts = (renderer.swaps, renderer.rebinds);
            (report.discarded, before.take(), after, counts)
        };
        let (red, green, blue) = ([255, 0, 0], [0, 255, 0], [0, 0, 255]);
        let white = [255; 3];

        // the first frame binds again, but shows nothing before its swap.
        let (discarded, before, after, counts) = show(0xff00_00ff, None);
        assert!(!before.contains(&red), "{before:?}");
        assert_eq!((discarded, after, counts), (None, vec![red], (1, 1)));
        // a frame after a swap does neither.
        for swaps in 2..5 {
            let shown = show(0x00ff_00ff, None);
            assert_eq!((shown.0, shown.2, shown.3), (None, vec![green], (swaps, 1)));
        }
        // a resize overtakes blue, which still fits its back buffer.
        let (discarded, _, after, counts) = show(0x0000_ffff, Some((Resized::AfterDraw, LARGE)));
        assert_eq!((discarded, counts), (None, (5, 1)));
        assert!(after.contains(&blue), "{after:?}");
        let (discarded, _, after, counts) = show(0xffff_ffff, None);
        assert_eq!((discarded, after, counts), (None, vec![white], (6, 1)));
        // the driver already sized the back buffer for the next window, so
        // blue would show too high or too low. red must follow white.
        for (swaps, size) in [(6, SMALL), (7, LARGE)] {
            let (discarded, _, after, counts) =
                show(0x0000_ffff, Some((Resized::BeforeDraw, size)));
            let rebinds = swaps - 5;
            assert_eq!(
                (discarded, counts),
                (Some(DiscardCause::Surface), (swaps, rebinds))
            );
            assert!(!after.contains(&blue), "{after:?}");
            let (discarded, before, after, counts) = show(0xff00_00ff, None);
            assert!(!before.contains(&blue), "{before:?}");
            let shown = (swaps + 1, rebinds + 1);
            assert_eq!((discarded, after, counts), (None, vec![red], shown));
        }
        // a resize without a discarded frame needs nothing extra.
        resize(SMALL);
        let (discarded, _, after, counts) = show(0x00ff_00ff, None);
        assert_eq!((discarded, after, counts), (None, vec![green], (9, 3)));
        // a drag that returns to the same size is still only a resize.
        let (discarded, _, after, _) = show(0x0000_ffff, Some((Resized::AndBack, LARGE)));
        assert_eq!((discarded, after), (None, vec![blue]));
        // blue fits, but it is from before the window was hidden.
        show(0x00ff_00ff, None);
        let (discarded, _, after, _) = show(0x0000_ffff, Some((Resized::WhileHidden, SMALL)));
        assert_eq!(
            (discarded, after),
            (Some(DiscardCause::Surface), vec![green])
        );
        // the same, but it was hidden while GL measured the back buffer.
        let (discarded, _, after, _) = show(0x0000_ffff, Some((Resized::ThenHidden, LARGE)));
        assert_eq!(
            (discarded, after),
            (Some(DiscardCause::Surface), vec![green])
        );
        drop(renderer);
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn queued_surface_serials_do_not_revive_after_resize_a_b_a() {
        let blocks = Arc::new(RetainedBlocks::default());
        let arena = Arena::new(blocks.clone(), 256);
        let (hold, entered) = mpsc::sync_channel(1);
        let (release, gate) = mpsc::sync_channel(1);
        let calls = AtomicUsize::new(0);
        let mut worker = start_held(
            blocks,
            arena,
            Atlas::default(),
            (16, 16),
            || {},
            move || {
                if calls.fetch_add(1, Ordering::Relaxed) == 0 && hold.send(()).is_ok() {
                    gate.recv_timeout(Duration::from_secs(3))
                        .expect("test configure");
                }
            },
        )
        .unwrap();
        let palette = Palette::default();
        let mut frame = Frame::new();
        frame.begin(
            Size { w: 16.0, h: 16.0 },
            Scale(1.0),
            Rgba::hex(0x7711_00ff),
        );
        let r = worker.try_submit(&frame, &palette);
        entered.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.surface.publish(Some((12, 10))).unwrap();
        let wrong_dimensions = worker.try_submit(&frame, &palette);
        worker.surface.publish(Some((16, 16))).unwrap();
        let replacement = worker.try_submit(&frame, &palette);
        release.send(()).unwrap();
        assert_eq!(r.unwrap(), Some(1));
        assert_eq!(
            wrong_dimensions.unwrap(),
            None,
            "old dimensions did not consume a serial"
        );
        assert_eq!(replacement.unwrap(), Some(2));
        let packet = worker.rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let report = worker.reclaim(packet).unwrap();
        assert_eq!(report.discarded, Some(DiscardCause::Surface));
        assert!(report.pixels.is_none());
        let packet = worker.rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let report = worker.reclaim(packet).unwrap();
        assert_eq!(
            (report.serial, report.pixel_size, report.discarded),
            (2, (16, 16), None)
        );
        assert!(
            report
                .pixels
                .unwrap()
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| *p == [0x77, 0x11, 0, 0xff])
        );
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn capture_after_nothing_reads_complete_pixels() {
        const SIZE: (i32, i32) = (420, 360);
        let blocks = Arc::new(RetainedBlocks::default());
        let arena = Arena::new(blocks.clone(), 256);
        let mut renderer =
            RetainedGl::new(blocks, arena.clone(), Atlas::default(), SIZE.0, SIZE.1).unwrap();
        let surface = Surface::new(SIZE).unwrap();
        for (index, tag) in [None, None, Some(7)].into_iter().enumerate() {
            let mut packet = Packet::new();
            packet
                .frame
                .begin(Size::new(420., 360.), Scale(1.), Rgba::hex(0xff00_00ff));
            packet.serial = arena.begin_submission(&packet.frame).unwrap();
            packet.configure = surface.current();
            let mut capture = tag;
            let report = draw(&mut renderer, &surface, &mut packet, &mut capture).unwrap();
            assert_eq!(report.discarded, None);
            assert_eq!(renderer.draws_nothing(), index == 1);
            assert_eq!(capture, None);
            if let Some(tag) = tag {
                let readback = report.capture.unwrap().unwrap();
                assert_eq!(readback.tag, tag);
                assert_eq!(readback.bgra.len(), 420 * 360 * 4);
                assert!(
                    readback
                        .bgra
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .all(|p| *p == [0, 0, 255, 255])
                );
                println!(
                    "capture after Nothing: {} exact red BGRA pixels",
                    readback.bgra.len() / 4
                );
            } else {
                assert!(report.capture.is_none());
            }
        }
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn nothing_overtaken_twice_preserves_next_resize() {
        use std::rc::Rc;

        const SMALL: (i32, i32) = (420, 360);
        const MID: (i32, i32) = (480, 360);
        const LARGE: (i32, i32) = (560, 440);
        let blocks = Arc::new(RetainedBlocks::default());
        let arena = Arena::new(blocks.clone(), 256);
        let mut renderer =
            RetainedGl::new(blocks, arena.clone(), Atlas::default(), SMALL.0, SMALL.1).unwrap();
        let window = Rc::new(renderer.test_window.take().unwrap());
        let surface = Rc::new(Surface::new(SMALL).unwrap());
        let mut submit = |color: u32, over: bool| {
            let configure = surface.current();
            let (w, h) = configure.pixels().unwrap();
            let mut packet = Packet::new();
            packet.frame.begin(
                Size::new(
                    f32::from(u16::try_from(w).unwrap()),
                    f32::from(u16::try_from(h).unwrap()),
                ),
                Scale(1.),
                Rgba::hex(color),
            );
            packet.serial = arena.begin_submission(&packet.frame).unwrap();
            packet.configure = configure;
            if over {
                DRAWN.set(Some(Box::new({
                    let (window, surface) = (window.clone(), surface.clone());
                    move || {
                        window.set_window_size(MID);
                        assert_eq!(window.dimensions().pixels, MID);
                        assert!(surface.publish(Some(MID)).unwrap());
                    }
                })));
                MEASURED.set(Some(Box::new({
                    let (window, surface) = (window.clone(), surface.clone());
                    move || {
                        window.set_window_size(LARGE);
                        assert_eq!(window.dimensions().pixels, LARGE);
                        assert!(surface.publish(Some(LARGE)).unwrap());
                    }
                })));
            }
            let report = draw(&mut renderer, &surface, &mut packet, &mut None).unwrap();
            (report.discarded, renderer.draws_nothing(), window.shown())
        };
        let (drop, noop, initial) = submit(0xff00_00ff, false);
        assert_eq!(drop, None);
        assert!(!noop);
        assert!(initial.iter().all(|p| p[..3] == [0, 0, 255]));
        let (drop, noop, _) = submit(0xff00_00ff, true);
        println!("middle discard={drop:?} nothing={noop}");
        assert!(noop);
        let middle_discard = drop;
        let (drop, noop, final_pixels) = submit(0x00ff_00ff, false);
        assert_eq!(drop, None);
        assert!(!noop);
        let wrong = final_pixels
            .iter()
            .filter(|p| p[..3] != [0, 255, 0])
            .count();
        println!("final pixels={} wrong={wrong}", final_pixels.len());
        assert_eq!(
            final_pixels.len(),
            usize::try_from(LARGE.0 * LARGE.1).unwrap()
        );
        assert_eq!(wrong, 0);
        assert_eq!(middle_discard, Some(DiscardCause::Surface));
    }
}
