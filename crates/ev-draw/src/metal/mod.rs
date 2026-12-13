//! The Metal renderer: draws a [`Frame`] with instanced quads, one command
//! buffer and one render pass per frame, into a drawable or a texture.
//!
//! This module is the only place in the crate that uses unsafe code: calls
//! into Metal and raw access to shared-storage buffers.
//!
//! Contracts:
//!
//! - Arena instances live in [`MetalBlocks`] buffers and are never copied;
//!   the frame writes an index list (instance, slot), the slot table, and
//!   the transient `mid` and `over` instances.
//! - A frame paints layers bottom first. Each paints its `back` spans,
//!   images, `mid` transients, `fore` spans, then `over` transients.
//!   The index list is laid out
//!   `[L0 back][L0 fore][L1 back][L1 fore]...` and rewritten only when the
//!   spans or the layer boundaries change (`Frame::spans_signature`, then
//!   an exact comparison). A pure scroll writes the slot table.
//! - A potentially opaque plain back enables a first draw per back run
//!   in the same render pass. It writes opaque pixel-aligned fills and
//!   the solid centers of large rounded backs with their depths. The
//!   blended draws keep paint order, including the antialiased rims,
//!   and skip covered fragments. They run alone without a plain candidate
//!   or depth storage, or above 2^24 retained entries.
//! - only a completed submission to the same owned offscreen target
//!   permits partial redraw. drawables, transactions, images, atlas
//!   updates, failed or skipped submissions and changes to the palette,
//!   contrast, size, scale or clear color require a full pass. so does
//!   damage that cannot be bounded within half the target.
//!   in debug builds set `EV_DRAW_VERIFY_DAMAGE=1` to render a second full
//!   pass and synchronously compare every pixel of each partial frame.
//! - normal rendering never waits for GPU completion. a handler on each
//!   command buffer records the finished serial. the next submission hands it to
//!   `Arena::collect_frame` and picks buffers whose last frame is done.
//! - `Target::Layer` asks for the drawable last, just before the render pass
//!   begins; a layer with none skips the frame (`RenderStats::skipped`).
//!   A skipped frame is not a frame: it takes no serial (`begin_submission`
//!   runs only once the command buffer is certain to commit) and tags no
//!   buffer, so repeated skips reuse the same buffers and
//!   `submitted_serial` stays equal to the last committed frame. What it
//!   drained from the atlas is applied to the page textures before the
//!   drawable is asked for, so nothing is lost: the next frame draws it.
//! - Colors are sRGB values blended in gamma space into `BGRA8Unorm`.
//! - Positions are logical pixels times the frame's scale. Plain rectangles
//!   antialias their edges; glyph quads snap to whole device pixels, with
//!   halves rounding up, after the slot offset is applied.
//! - A slot clip with zero width or zero height means no clip.
//!
//! Limits: 16 mask and 16 color atlas pages (see `atlas_pages`). The atlas
//! must have a page limit of at most that (`MetalRenderer::new` refuses
//! one with more), and it starts a new epoch rather than open another
//! page; chunks of an earlier epoch draw no glyphs until rebuilt (see
//! `Chunk::is_stale`). Failures during `render_to` skip the frame and are
//! reported by [`MetalRenderer::take_error`].
//!
//! `MetalRenderer` does not implement `Renderer`: that trait has no target,
//! and a drawable changes every frame.

#![allow(unsafe_code)]

mod atlas_pages;
#[cfg(test)]
mod atlas_retry;
mod blocks;
mod damage;
mod depth;
mod frame_buffers;
mod images;
mod offscreen;
mod pipeline;
mod presented;

use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use block2::RcBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2_metal::{
    MTLBuffer, MTLClearColor, MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandEncoder,
    MTLCommandQueue, MTLCreateSystemDefaultDevice, MTLDevice, MTLDrawable, MTLLoadAction,
    MTLPixelFormat, MTLPrimitiveType, MTLRenderCommandEncoder,
    MTLRenderPassColorAttachmentDescriptor, MTLRenderPassDescriptor, MTLScissorRect,
    MTLStoreAction, MTLTexture,
};
use objc2_quartz_core::{CACurrentMediaTime, CAMetalDrawable, CAMetalLayer};

use self::atlas_pages::AtlasPages;
pub use self::blocks::MetalBlocks;
use self::blocks::{Buffer, Mapped};
use self::depth::DepthTarget;
use self::frame_buffers::{
    Bounds, IndexLists, Layout, PALETTE_OFFSET, Ring, Run, SLOTS_OFFSET, UNIFORMS_OFFSET,
};
use self::images::{MetalTexture, MetalTextures, Params};
pub use self::offscreen::OffscreenTarget;
use self::pipeline::{Pipeline, Pipelines};
use self::presented::{Presented, Stamp};
use crate::arena::{Arena, RendererClaim};
use crate::atlas::upload::{Budget, Demand, PIXEL_BUDGET};
use crate::atlas::{Atlas, UploadBatch};
use crate::color::{Palette, Rgba};
use crate::frame::Frame;
use crate::image::{FrameImages, ImageStore};
use crate::instance::Instance;
#[cfg(feature = "perf")]
use crate::render::RenderTiming;
use crate::render::{RenderInterval, RenderStats};

fn acquire_drawable(
    layer: &CAMetalLayer,
    acquisition: &mut Option<RenderInterval>,
    #[cfg(feature = "perf")] timing: Option<&mut RenderTiming>,
) -> Option<Retained<ProtocolObject<dyn CAMetalDrawable>>> {
    let begin = Duration::from_secs_f64(CACurrentMediaTime());
    let drawable = layer.nextDrawable();
    let end = Duration::from_secs_f64(CACurrentMediaTime());
    *acquisition = Some(RenderInterval { begin, end });
    #[cfg(feature = "perf")]
    if let Some(timing) = timing {
        timing.drawable = *acquisition;
    }
    drawable
}

#[cfg(feature = "perf")]
fn mark(timing: &Option<&mut RenderTiming>) -> Option<Duration> {
    timing
        .as_ref()
        .map(|_| Duration::from_secs_f64(CACurrentMediaTime()))
}

#[cfg(feature = "perf")]
fn record(
    timing: &mut Option<&mut RenderTiming>,
    field: impl FnOnce(&mut RenderTiming) -> &mut Option<RenderInterval>,
    begin: Option<Duration>,
) {
    if let (Some(timing), Some(begin)) = (timing.as_deref_mut(), begin) {
        *field(timing) = Some(RenderInterval {
            begin,
            end: Duration::from_secs_f64(CACurrentMediaTime()),
        });
    }
}

/// A command buffer, the fence of the frame it carries.
type CommandBuffer = Retained<ProtocolObject<dyn MTLCommandBuffer>>;

fn commit(
    command_buffer: &ProtocolObject<dyn MTLCommandBuffer>,
    #[cfg(feature = "perf")] timing: &mut Option<&mut RenderTiming>,
) {
    #[cfg(feature = "perf")]
    let begin = mark(timing);
    command_buffer.commit();
    #[cfg(feature = "perf")]
    record(timing, |t| &mut t.commit, begin);
}

/// A Metal device.
pub type Device = Retained<ProtocolObject<dyn MTLDevice>>;

/// The pixel format the renderer draws with.
pub const PIXEL_FORMAT: MTLPixelFormat = MTLPixelFormat::BGRA8Unorm;

/// What Metal reported when it refused something.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetalError {
    message: String,
}

impl MetalError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for MetalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for MetalError {}

/// Where a frame goes.
pub enum Target<'a> {
    /// A layer: `render_to` encodes everything it can first, asks the layer
    /// for its next drawable as late as it can (just before the render pass
    /// begins), then presents. When the layer has no drawable the frame is
    /// skipped and `RenderStats::skipped` is set.
    Layer(&'a CAMetalLayer),
    /// A drawable the caller already holds.
    Drawable(&'a ProtocolObject<dyn CAMetalDrawable>),
    /// An offscreen target made by [`MetalRenderer::create_offscreen`];
    /// nothing is presented. The renderer records the frame's command
    /// buffer in the target, which `OffscreenTarget::read` waits for. The
    /// exclusive borrow lasts for the call, so the frame cannot start
    /// while a read is running. the same queue may submit several frames
    /// in flight. a different renderer on the same device can take over
    /// once the last write finishes. earlier attempts return empty stats
    /// and report a pending writer via [`MetalRenderer::take_error`].
    Offscreen(&'a mut OffscreenTarget),
}

// offscreen damage preserves pixels outside a partial update. a window
// instead clears the whole drawable so growth only exposes its background.
#[derive(Clone, Copy)]
enum Scissor {
    Damage(MTLScissorRect),
    Window(MTLScissorRect),
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn window_pixels(frame: &Frame) -> (usize, usize) {
    let pixels = |points: f32| (points * frame.scale().0).round().max(1.) as usize;
    (pixels(frame.size().w), pixels(frame.size().h))
}

fn scissor(
    window: Option<(usize, usize)>,
    size: (usize, usize),
    damage: Option<MTLScissorRect>,
) -> Option<Scissor> {
    match window {
        Some((w, h)) if w < size.0 || h < size.1 => Some(Scissor::Window(MTLScissorRect {
            x: 0,
            y: 0,
            width: w.min(size.0),
            height: h.min(size.1),
        })),
        _ => damage.map(Scissor::Damage),
    }
}

/// How a drawable is presented.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Present {
    /// Present at the next refresh.
    Now,
    /// Commit, wait until scheduled, then present inside the current
    /// `CATransaction`: for live resize, with the layer's
    /// `presentsWithTransaction` set. This blocks the calling thread until
    /// the GPU has scheduled the work.
    InTransaction,
}

/// What command buffer completion handlers tell the next frame.
struct Completion {
    // command handlers retain this even after the renderer is gone.
    claim: Arc<RendererClaim>,
    serial: AtomicU64,
    gpu_nanos: Stamp,
    /// The last presented time, as `f64` seconds bits; zero until one.
    presented: AtomicU64,
    /// The presented times of the latest frames.
    ring: Presented,
}

impl Completion {
    fn finish(&self, serial: u64, status: MTLCommandBufferStatus, start: f64, end: f64) {
        let nanos = if status == MTLCommandBufferStatus::Completed && start > 0.0 {
            Duration::try_from_secs_f64(end - start)
                .ok()
                .and_then(|time| u64::try_from(time.as_nanos()).ok())
                .unwrap_or(0)
        } else {
            0
        };
        self.gpu_nanos.store(serial, nanos, |_| {});
        // A terminal error retires its resources even when timing failed.
        self.serial.fetch_max(serial, Ordering::Release);
    }
}

/// hard limit on page pixel bytes per attempt, also the default
/// background allowance in full shelf run bytes.
pub const DEFAULT_ATLAS_QUOTA: usize = PIXEL_BUDGET;

/// What the atlas cost the last frame on the render thread, see
/// [`MetalRenderer::last_atlas_cost`].
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct AtlasCost {
    /// Time spent waiting for the atlas lock.
    pub lock_wait: Duration,
    /// Bytes the render thread copied out of the atlas.
    pub copied_bytes: usize,
    /// Bytes of page pixels it uploaded to the GPU textures.
    pub uploaded_bytes: usize,
    /// Bytes initialized in the applied batches by the atlas producers.
    #[cfg(feature = "perf")]
    pub staged_bytes: usize,
    /// Number of regions passed to Metal.
    #[cfg(feature = "perf")]
    pub uploaded_regions: usize,
    /// outstanding pixel bytes an ordered prefix drain would have copied
    /// at a cold dependency lookup. zero when a warm frame skips lookup.
    #[cfg(feature = "perf")]
    pub prefix_bytes: usize,
    /// tight pixel bytes of distinct referenced slots beyond the ready
    /// prefix at a cold lookup. zero on a prefix or sparse cache hit.
    #[cfg(feature = "perf")]
    pub visible_bytes: usize,
    /// number of batches applied, including partial transfers and retries.
    #[cfg(feature = "perf")]
    pub batches: usize,
    /// time applying the selected batches, including their allocations.
    #[cfg(feature = "perf")]
    pub apply_time: Duration,
}

/// Buffers a [`MetalRenderer`] holds, see [`MetalRenderer::pool_stats`].
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct PoolStats {
    /// Per-frame buffers (palette, slots, transients).
    pub frame_buffers: usize,
    /// Index list buffers.
    pub index_lists: usize,
}

pub struct MetalRenderer {
    device: Device,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    pipelines: Pipelines,
    depth: DepthTarget,
    history: Option<Box<damage::History>>,
    store: Option<ImageStore>,
    images: FrameImages,
    pass: Retained<MTLRenderPassDescriptor>,
    attachment: Retained<MTLRenderPassColorAttachmentDescriptor>,
    arena: Arena,
    blocks: Arc<MetalBlocks>,
    /// Block buffers in id order, synced from `blocks` when it grows.
    block_buffers: Vec<Buffer>,
    /// Instances each of `block_buffers` holds, for bounds checks.
    block_instances: Vec<u32>,
    atlas: Atlas,
    batches: Vec<UploadBatch>,
    demand: Demand,
    #[cfg(test)]
    before_retry_take: Option<Box<dyn FnOnce()>>,
    atlas_quota: usize,
    atlas_cost: AtlasCost,
    pages: AtlasPages,
    ring: Ring,
    lists: IndexLists,
    completion: Arc<Completion>,
    serial: u64,
    track_presented: bool,
    drop_signal: Option<Weak<dyn Fn() + Send + Sync>>,
    drawable_acquisition: Option<RenderInterval>,
    text_contrast: f32,
    error: Option<MetalError>,
}

/// The text contrast the renderer starts with, see
/// [`MetalRenderer::set_text_contrast`].
///
/// Measured on 70 characters of system UI text at 26 px against
/// `CTLineDraw` (see `tests/text_contrast.rs`): ink relative to CoreGraphics is
/// 0.841 white on black and 0.966 black on white with no correction, and
/// 0.996 and 1.007 at 1.5.
pub const DEFAULT_TEXT_CONTRAST: f32 = 1.5;

/// What a vertex buffer binding holds, to skip rebinding the same thing.
#[derive(Copy, Clone, PartialEq, Eq)]
enum Source {
    List,
    Frame,
    Block(u16),
}

/// Encoder state that survives between draws.
struct Draws<'a> {
    encoder: &'a ProtocolObject<dyn MTLRenderCommandEncoder>,
    quads: &'a Pipeline,
    images: &'a Pipeline,
    /// Whether the image pipeline is the bound one.
    imaging: bool,
    instances: Option<Source>,
    index: Option<Source>,
    calls: u32,
    images_drawn: u32,
}

impl Draws<'_> {
    /// Binds the pipeline a draw needs, when it is not the bound one.
    fn select(&mut self, images: bool) {
        if self.imaging == images {
            return;
        }
        self.imaging = images;
        self.encoder
            .setRenderPipelineState(if images { self.images } else { self.quads });
    }

    fn bind(&mut self, slot: usize, source: Source, buffer: &Buffer, offset: usize) {
        let bound = if slot == 0 {
            &mut self.instances
        } else {
            &mut self.index
        };
        if *bound == Some(source) {
            return;
        }
        *bound = Some(source);
        // SAFETY: `buffer` is a live buffer and `offset` lies inside it.
        unsafe {
            self.encoder
                .setVertexBuffer_offset_atIndex(Some(buffer), offset, slot);
        }
    }

    /// Draws `count` entries of the bound index list from entry `first`.
    fn draw(&mut self, first: u32, count: u32) {
        if count == 0 {
            return;
        }
        self.select(false);
        self.calls += 1;
        // SAFETY: buffers 0..=5 and the pipeline are bound; every index
        // entry in `first..first + count` was written for this frame and
        // names an instance and a slot inside their buffers.
        unsafe {
            self.encoder
                .drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                    MTLPrimitiveType::TriangleStrip,
                    0,
                    4,
                    count as usize,
                    first as usize,
                );
        }
    }
}

fn clear_color(clear: Rgba) -> MTLClearColor {
    let alpha = f64::from(clear.a) / 255.0;
    MTLClearColor {
        red: f64::from(clear.r) / 255.0 * alpha,
        green: f64::from(clear.g) / 255.0 * alpha,
        blue: f64::from(clear.b) / 255.0 * alpha,
        alpha,
    }
}

impl MetalRenderer {
    /// builds the renderer for `device` and the atlas used to build chunks.
    /// fails if `blocks` is not the provider of `arena`, the arena already
    /// has a renderer or outstanding commands, or Metal setup fails.
    pub fn new(
        device: Device,
        arena: Arena,
        blocks: Arc<MetalBlocks>,
        atlas: Atlas,
    ) -> Result<Self, MetalError> {
        let claim = arena
            .claim_renderer(blocks.as_ref())
            .map_err(MetalError::new)?;
        if usize::from(atlas.page_limit()) > atlas_pages::MAX_PAGES {
            return Err(MetalError::new(format!(
                "the atlas allows {} pages per kind and the renderer binds {}",
                atlas.page_limit(),
                atlas_pages::MAX_PAGES
            )));
        }
        let queue = device
            .newCommandQueue()
            .ok_or_else(|| MetalError::new("creating a command queue"))?;
        let pipelines = pipeline::build(&device)?;
        let pass = MTLRenderPassDescriptor::new();
        // SAFETY: attachment 0 always exists on a pass descriptor.
        let attachment = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
        attachment.setLoadAction(MTLLoadAction::Clear);
        attachment.setStoreAction(MTLStoreAction::Store);
        Ok(Self {
            queue,
            pipelines,
            depth: DepthTarget::new(&pass),
            history: None,
            store: None,
            images: FrameImages::new(),
            pass,
            attachment,
            arena,
            blocks,
            block_buffers: Vec::new(),
            block_instances: Vec::new(),
            atlas,
            batches: Vec::new(),
            demand: Demand::default(),
            #[cfg(test)]
            before_retry_take: None,
            atlas_quota: DEFAULT_ATLAS_QUOTA,
            atlas_cost: AtlasCost::default(),
            pages: AtlasPages::new(&device)?,
            ring: Ring::default(),
            lists: IndexLists::default(),
            completion: Arc::new(Completion {
                claim,
                serial: AtomicU64::new(0),
                gpu_nanos: Stamp::default(),
                presented: AtomicU64::new(0),
                ring: Presented::default(),
            }),
            serial: 0,
            drawable_acquisition: None,
            track_presented: false,
            drop_signal: None,
            text_contrast: DEFAULT_TEXT_CONTRAST,
            error: None,
            device,
        })
    }

    /// Draws images from `store`, and makes its textures on this
    /// renderer's device, on the store's worker threads. Call it before
    /// the first load.
    pub fn set_images(&mut self, store: &ImageStore) {
        store.attach_textures(Arc::new(MetalTextures::new(self.device.clone())));
        self.store = Some(store.clone());
    }

    /// reuse the last successful draw with identical commands and no
    /// intervening render attempts. on success, advance the image clock
    /// and discard the frame. a reported drop, missing or prefetched
    /// draws, fallbacks and new textures leave it intact for a new render.
    pub fn reuse_frame(&mut self, frame: &mut Frame) -> bool {
        if self.was_dropped(self.serial) {
            return false;
        }
        let draws = frame.image_draws();
        if draws.is_empty() {
            if let Some(store) = &self.store {
                store.advance_frame();
            }
        } else {
            let Some(store) = &self.store else {
                return false;
            };
            let resolved = self.images.all();
            if self.images.deferred_at.is_some()
                || resolved.len() != draws.len()
                || resolved
                    .iter()
                    .any(|last| last.image.gpu::<MetalTexture>().is_none())
                || !store.reuse_images(resolved)
            {
                return false;
            }
        }
        self.discard_frame(frame);
        true
    }

    /// a visible image was refused a queue slot and one has since opened.
    /// check on a store wake. the next render replaces this demand.
    pub fn images_need_retry(&self) -> bool {
        self.images.needs_retry(self.store.as_ref())
    }

    /// The system's default device, or `None` without a Metal GPU.
    pub fn system_device() -> Option<Device> {
        MTLCreateSystemDefaultDevice()
    }

    /// Sets the device and pixel format the renderer draws with. The layer
    /// is framebuffer-only: drawables are render targets, never sampled.
    /// Everything else, such as `displaySyncEnabled`,
    /// `presentsWithTransaction` and the drawable size, belongs to the host.
    pub fn configure_layer(&self, layer: &CAMetalLayer) {
        layer.setDevice(Some(&self.device));
        layer.setPixelFormat(PIXEL_FORMAT);
        layer.setFramebufferOnly(true);
    }

    /// Sets how much lighter text is thickened, so that it weighs what
    /// CoreGraphics draws. A coverage mask is made without knowing its text
    /// color, and CoreGraphics draws light text on a dark ground about 15%
    /// heavier than dark text on a light one, so the fragment stage raises
    /// the coverage of mask glyphs to the power `1 / (1 + strength *
    /// luma)`, where `luma` is the text color's luminance in gamma space:
    /// black text is untouched, white text gets the full effect. Zero turns
    /// the correction off; negative and non-finite values count as zero.
    /// Applies from the next frame.
    pub fn set_text_contrast(&mut self, strength: f32) {
        self.text_contrast = if strength.is_finite() {
            strength.max(0.0)
        } else {
            0.0
        };
    }

    /// The strength set by [`MetalRenderer::set_text_contrast`].
    pub fn text_contrast(&self) -> f32 {
        self.text_contrast
    }

    /// GPU time of the latest completed submission. Returns `None` for
    /// a failed command or a missing or nonpositive GPU interval.
    pub fn last_gpu_time(&self) -> Option<Duration> {
        self.completion
            .gpu_nanos
            .get(self.completed_serial())
            .filter(|&nanos| nanos != 0)
            .map(Duration::from_nanos)
    }

    /// the newest completed frame on this queue, or zero until its first
    /// completion. serials count submissions across the arena's lifetime.
    pub fn completed_serial(&self) -> u64 {
        self.completion.serial.load(Ordering::Acquire)
    }

    /// Starts or stops recording when drawables reach the screen (an
    /// `addPresentedHandler` per presented frame), for
    /// [`MetalRenderer::last_presented_time`]. Off by default.
    pub fn track_presentation(&mut self, on: bool) {
        self.track_presented = on;
        if !on {
            self.wake_on_drop(None);
        }
    }

    /// signal once if the next tracked drawable is dropped. a new call
    /// replaces the watch and `None` cancels it. keep the signal alive
    /// while waiting. it runs on a Metal thread and must not block or panic.
    pub fn wake_on_drop(&mut self, signal: Option<&Arc<dyn Fn() + Send + Sync>>) {
        self.completion.ring.watch(0);
        self.drop_signal = signal.map(Arc::downgrade);
    }

    /// When the most recent presented frame reached the screen, in seconds
    /// on the clock of `CACurrentMediaTime`, once tracking is on and a
    /// frame has been presented. It lags the present by the display's
    /// latency: it is for latency measurements, not for pacing.
    pub fn last_presented_time(&self) -> Option<Duration> {
        let seconds = f64::from_bits(self.completion.presented.load(Ordering::Acquire));
        (seconds > 0.0).then(|| Duration::from_secs_f64(seconds))
    }

    /// When frame `serial` (see [`MetalRenderer::submitted_serial`])
    /// reached the screen, on the clock of `CACurrentMediaTime`. `None`
    /// until it did, when the system dropped it, when it was not drawn to
    /// a layer or tracking is off, and once 16 later frames have been
    /// presented. It lets a toolkit pair each frame with the input it
    /// showed.
    pub fn presented_time(&self, serial: u64) -> Option<Duration> {
        self.completion
            .ring
            .get(serial)
            .map(Duration::from_secs_f64)
    }

    /// true only for a tracked drawable explicitly reported dropped.
    /// a later drop in the same slot (serial modulo 16) replaces it.
    /// missing feedback, including offscreen draws, returns false.
    pub fn was_dropped(&self, serial: u64) -> bool {
        self.completion.ring.was_dropped(serial)
    }

    /// The serial of the most recent frame `render_to` began (zero before
    /// the first). Once `completed_serial` reaches it, that frame is done.
    pub fn submitted_serial(&self) -> u64 {
        self.serial
    }

    /// time spent in `nextDrawable` on the last render, including a
    /// failed acquisition. `None` if it did not acquire from a layer.
    pub fn last_drawable_wait(&self) -> Option<Duration> {
        let call = self.drawable_acquisition?;
        Some(call.end.saturating_sub(call.begin))
    }

    /// The last render's `nextDrawable` call in the display clock's
    /// timebase, or `None` when rendering skipped the layer.
    pub fn last_drawable_acquisition(&self) -> Option<RenderInterval> {
        self.drawable_acquisition
    }

    /// The failure that made the last `render_to` skip its frame, if any.
    pub fn take_error(&mut self) -> Option<MetalError> {
        self.error.take()
    }

    /// What the atlas cost the render thread in the last frame.
    pub fn last_atlas_cost(&self) -> AtlasCost {
        self.atlas_cost
    }

    /// How many buffers the renderer holds: a steady renderer stops
    /// growing them (and skipped frames never do).
    pub fn pool_stats(&self) -> PoolStats {
        PoolStats {
            frame_buffers: self.ring.len(),
            index_lists: self.lists.len(),
        }
    }

    /// Clears a frame after its last CPU reader, including offscreen capture.
    pub fn discard_frame(&mut self, frame: &mut Frame) {
        frame.clear_draws();
        let completed = self.completed_serial();
        self.images.collect(completed);
        self.arena
            .collect_after_discard(self.completion.claim.completed(completed), &frame.reclaims);
    }

    /// draws `frame` into `target`. [`Present::InTransaction`] waits for
    /// scheduling on a drawable. only the opt-in debug damage check waits
    /// for GPU completion. a failure skips the frame, returns empty stats
    /// and is kept for [`MetalRenderer::take_error`].
    ///
    /// a drawable can exceed the frame during a window resize. the frame
    /// occupies the top left at its own scale and spare pixels keep the
    /// clear color. offscreen renders use the full target.
    pub fn render_to(
        &mut self,
        frame: &Frame,
        palette: &Palette,
        target: Target<'_>,
        present: Present,
    ) -> RenderStats {
        self.render_to_inner(
            frame,
            palette,
            target,
            present,
            #[cfg(feature = "perf")]
            None,
        )
    }

    /// Draws through the normal renderer and returns timing for this attempt.
    #[cfg(feature = "perf")]
    pub fn render_measured(
        &mut self,
        frame: &Frame,
        palette: &Palette,
        target: Target<'_>,
        present: Present,
    ) -> (RenderStats, RenderTiming) {
        let mut timing = RenderTiming::default();
        let stats = self.render_to_inner(frame, palette, target, present, Some(&mut timing));
        (stats, timing)
    }

    fn render_to_inner(
        &mut self,
        frame: &Frame,
        palette: &Palette,
        mut target: Target<'_>,
        present: Present,
        #[cfg(feature = "perf")] timing: Option<&mut RenderTiming>,
    ) -> RenderStats {
        self.drawable_acquisition = None;
        autoreleasepool(|_| {
            let window = (!matches!(target, Target::Offscreen(_))).then(|| window_pixels(frame));
            match self.encode(
                frame,
                palette,
                &mut target,
                present,
                window,
                #[cfg(feature = "perf")]
                timing,
            ) {
                Ok((stats, fence)) => {
                    if let (Some(fence), Target::Offscreen(offscreen)) = (fence, &mut target) {
                        // the target tracks its own latest submission
                        offscreen.latest = Some(fence);
                    }
                    stats
                }
                Err(error) => {
                    self.history = None;
                    self.error = Some(error);
                    RenderStats::default()
                }
            }
        })
    }

    fn sync_blocks(&mut self) {
        let count = self.blocks.count() as usize;
        while self.block_buffers.len() < count {
            let id = u32::try_from(self.block_buffers.len()).unwrap_or(u32::MAX);
            match self.blocks.buffer(id) {
                Some(buffer) => {
                    let instances = buffer.length() / size_of::<Instance>();
                    self.block_instances
                        .push(u32::try_from(instances).unwrap_or(u32::MAX));
                    self.block_buffers.push(buffer);
                }
                None => break,
            }
        }
    }

    /// retry and new work share one budget. a partial upload yields to the
    /// newest frame on the next opportunity.
    fn upload_atlas(&mut self, frame: &Frame) -> Result<bool, MetalError> {
        self.atlas_cost = AtlasCost::default();
        let mut budget = Budget::new(self.atlas_quota);
        if let Some(batch) = self.batches.first() {
            budget.retry_epoch = Some(batch.epoch);
            if batch.epoch == self.atlas.epoch() {
                for batch in &self.batches {
                    budget.charge(batch, batch.pixels());
                }
                self.apply_atlas_batches()?;
                #[cfg(test)]
                if let Some(before_take) = self.before_retry_take.take() {
                    before_take();
                }
            } else {
                self.atlas.recycle(&mut self.batches);
            }
        }
        let checkout = self.demand.take(
            &self.atlas,
            frame,
            |range, out| self.blocks.glyphs(range, out),
            budget,
            &mut self.batches,
        );
        self.atlas_cost.lock_wait = checkout.lock_wait;
        #[cfg(feature = "perf")]
        {
            self.atlas_cost.prefix_bytes = checkout.prefix_bytes;
            self.atlas_cost.visible_bytes = checkout.visible_bytes;
        }
        // the last retry may have spent every byte before a producer
        // reset. even an empty checkout must invalidate stale slots.
        if self.batches.is_empty() {
            self.pages.begin_epoch(checkout.base)?;
        }
        self.apply_atlas_batches()?;
        Ok(checkout.pending)
    }

    fn apply_atlas_batches(&mut self) -> Result<(), MetalError> {
        if self.batches.is_empty() {
            return Ok(());
        }
        #[cfg(feature = "perf")]
        let started = std::time::Instant::now();
        let mut applied = 0;
        let result = self.batches.iter_mut().try_for_each(|batch| {
            let uploaded = self.pages.apply(batch, self.atlas.page_size())?;
            self.atlas_cost.uploaded_bytes += uploaded.bytes;
            #[cfg(feature = "perf")]
            {
                self.atlas_cost.batches += 1;
                if uploaded.complete {
                    self.atlas_cost.staged_bytes += batch.bytes.len();
                }
                self.atlas_cost.uploaded_regions += uploaded.regions;
            }
            applied += usize::from(uploaded.complete);
            Ok(())
        });
        #[cfg(feature = "perf")]
        {
            self.atlas_cost.apply_time += started.elapsed();
        }
        if applied != 0 {
            self.atlas.recycle_applied(&mut self.batches, applied);
        }
        result?;
        if let Some(partial) = self.batches.pop() {
            self.demand.defer(partial);
        }
        Ok(())
    }

    /// sets the allowance for background shelf runs. zero still permits
    /// required work and epoch resets. the total pixel limit per attempt
    /// remains [`DEFAULT_ATLAS_QUOTA`] for any setting.
    pub fn set_atlas_quota(&mut self, bytes: usize) {
        self.atlas_quota = bytes;
    }

    /// current background allowance, in full shelf run bytes.
    pub fn atlas_quota(&self) -> usize {
        self.atlas_quota
    }

    /// Brings the index list up to date, checking every span against the
    /// blocks and slots that exist.
    fn update_lists(&mut self, frame: &Frame, completed: u64) -> Result<(bool, usize), MetalError> {
        let bounds = Bounds {
            blocks: &self.block_instances,
            slots: frame.slots().len(),
        };
        self.lists.update(&self.device, frame, completed, bounds)
    }

    fn prepare_atlas(
        &mut self,
        frame: &Frame,
        #[cfg(feature = "perf")] timing: &mut Option<&mut RenderTiming>,
    ) -> Result<Option<RenderStats>, MetalError> {
        #[cfg(feature = "perf")]
        let atlas = mark(timing);
        let uploaded = self.upload_atlas(frame);
        #[cfg(feature = "perf")]
        {
            record(timing, |t| &mut t.atlas, atlas);
            if let Some(timing) = timing.as_deref_mut() {
                timing.atlas_lock_wait = self.atlas_cost.lock_wait;
                timing.atlas_uploaded_bytes = self.atlas_cost.uploaded_bytes;
            }
        }
        Ok(uploaded?.then(|| RenderStats {
            skipped: true,
            atlas_pending: true,
            atlas_bytes: u32::try_from(self.atlas_cost.uploaded_bytes).unwrap_or(u32::MAX),
            ..RenderStats::default()
        }))
    }

    fn encode(
        &mut self,
        frame: &Frame,
        palette: &Palette,
        target: &mut Target<'_>,
        present: Present,
        window: Option<(usize, usize)>,
        #[cfg(feature = "perf")] mut timing: Option<&mut RenderTiming>,
    ) -> Result<(RenderStats, Option<CommandBuffer>), MetalError> {
        self.check_writer(target)?;
        let completed = self.completion.serial.load(Ordering::Acquire);
        self.sync_blocks();

        self.images.collect(completed);
        if let Some(pending) = self.prepare_atlas(
            frame,
            #[cfg(feature = "perf")]
            &mut timing,
        )? {
            return Ok((pending, None));
        }
        let (reused, index_written) = self.update_lists(frame, completed)?;

        // the per-frame buffer: palette, uniforms, slots, transient entries
        let transients = frame.mid_instances().len() + frame.over_instances().len();
        let layout = Layout::new(frame.slots().len(), transients);
        let buffer = self.ring.take(&self.device, layout.total, completed)?;
        buffer.write(PALETTE_OFFSET, &palette.colors);
        buffer.write(SLOTS_OFFSET, frame.slots());
        fill_transients(buffer, &layout, frame, &self.lists);

        self.images.resolve(self.store.as_ref(), frame);

        // as late as possible: the drawable is held only from here on
        let acquired = if let Target::Layer(layer) = &*target {
            let Some(drawable) = acquire_drawable(
                layer,
                &mut self.drawable_acquisition,
                #[cfg(feature = "perf")]
                timing.as_deref_mut(),
            ) else {
                self.history = None;
                let skipped = RenderStats {
                    skipped: true,
                    ..RenderStats::default()
                };
                return Ok((skipped, None));
            };
            Some(drawable)
        } else {
            None
        };
        let drawable = match &*target {
            Target::Drawable(drawable) => Some(*drawable),
            Target::Layer(_) => acquired.as_deref(),
            Target::Offscreen(_) => None,
        };
        let texture = match (drawable, &*target) {
            (Some(drawable), _) => drawable.texture(),
            (None, Target::Offscreen(offscreen)) => offscreen.texture.clone(),
            (None, _) => return Err(MetalError::new("a target without a texture")),
        };
        let slots = (self.pages.slot_base(), self.pages.slot_count());
        let size = (texture.width(), texture.height());
        write_uniforms(buffer, size, frame, (self.text_contrast, slots));
        let frame_buffer = buffer.buffer.clone();

        self.attachment.setTexture(Some(&texture));
        self.attachment.setClearColor(clear_color(frame.clear()));
        #[cfg(feature = "perf")]
        let buffer_start = mark(&timing);
        let command_buffer = self.queue.commandBuffer();
        #[cfg(feature = "perf")]
        record(&mut timing, |t| &mut t.command_buffer, buffer_start);
        let command_buffer =
            command_buffer.ok_or_else(|| MetalError::new("creating a command buffer"))?;
        let damage = self.damage(target, present, frame, palette, &command_buffer, reused);
        let input = (&frame_buffer, &layout);
        let (draw_calls, instances, images_drawn) = self.encode_pass(
            &command_buffer,
            frame,
            input,
            size,
            scissor(window, size, damage),
            #[cfg(feature = "perf")]
            &mut timing,
        )?;
        #[cfg(debug_assertions)]
        let reference = self.reference(damage, &command_buffer, frame, input, size)?;

        self.reserve_submission(frame, completed)?;
        self.finish(
            &command_buffer,
            drawable,
            present,
            #[cfg(feature = "perf")]
            timing,
        );
        #[cfg(debug_assertions)]
        if let (Some(reference), Target::Offscreen(target)) = (reference, target) {
            damage::compare(target, reference, &command_buffer);
        }
        let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        let (_, missing) = self.images.counts();
        let stats = RenderStats {
            draw_calls,
            instances: instances.saturating_add(count(transients)),
            index_bytes: count(index_written + transients * 8),
            slot_bytes: count(size_of_val(frame.slots())),
            atlas_bytes: count(self.atlas_cost.uploaded_bytes),
            index_list_reused: reused,
            images: images_drawn,
            images_missing: missing,
            image_nanos: self.images.nanos(),
            ..RenderStats::default()
        };
        Ok((stats, Some(command_buffer)))
    }

    // only a command buffer certain to commit gets a serial. reserve
    // before collecting since a second encode of the same frame may
    // still need ranges whose original reader just completed.
    fn reserve_submission(&mut self, frame: &Frame, completed: u64) -> Result<(), MetalError> {
        self.serial = self
            .arena
            .begin_submission(frame)
            .map_err(MetalError::new)?;
        self.arena
            .collect_frame(self.completion.claim.completed(completed), &frame.reclaims);
        self.images.retain(self.serial);
        self.ring.mark_taken(self.serial);
        self.lists.mark_current(self.serial);
        Ok(())
    }

    fn encode_pass(
        &mut self,
        command_buffer: &CommandBuffer,
        frame: &Frame,
        (buffer, layout): (&Buffer, &Layout),
        size: (usize, usize),
        scissor: Option<Scissor>,
        #[cfg(feature = "perf")] timing: &mut Option<&mut RenderTiming>,
    ) -> Result<(u32, u32, u32), MetalError> {
        let instances = self.lists.entries_before(self.lists.runs.len());
        let entries = if self.pipelines.depth.is_some() && frame.opaque_candidate {
            instances
        } else {
            0
        };
        let attached = self.depth.attach(&self.device, size, entries);
        let depth = self.pipelines.depth.as_ref().filter(|_| attached);
        let blended = depth.map_or(&self.pipelines.color, |depth| &depth.blended);
        let clear = match scissor {
            Some(Scissor::Damage(rect)) => blended.clear.as_ref().map(|pipeline| (rect, pipeline)),
            _ => None,
        };
        if clear.is_some() {
            self.attachment.setLoadAction(MTLLoadAction::Load);
        }
        let encoder = command_buffer.renderCommandEncoderWithDescriptor(&self.pass);
        if clear.is_some() {
            self.attachment.setLoadAction(MTLLoadAction::Clear);
        }
        let encoder = encoder.ok_or_else(|| MetalError::new("creating a render encoder"))?;
        #[cfg(feature = "perf")]
        let encode = mark(timing);
        // SAFETY: the frame buffer holds the slot table, palette, and
        // uniforms at these offsets (see `Layout`), and the entry table is
        // a live buffer; all stay alive through the command buffer, which
        // retains what it binds.
        unsafe {
            encoder.setVertexBuffer_offset_atIndex(Some(buffer), SLOTS_OFFSET, 2);
            encoder.setVertexBuffer_offset_atIndex(Some(buffer), PALETTE_OFFSET, 3);
            encoder.setVertexBuffer_offset_atIndex(Some(buffer), UNIFORMS_OFFSET, 4);
            encoder.setVertexBuffer_offset_atIndex(Some(&self.pages.entries().buffer), 0, 5);
        }
        self.pages.bind(&encoder);

        if let Some((rect, pipeline)) = clear {
            let rgba = frame.clear().pack();
            encoder.setScissorRect(rect);
            encoder.setRenderPipelineState(pipeline);
            // SAFETY: clear_vertex reads one copied uint at binding zero
            // and generates a fullscreen triangle using three vertex ids.
            unsafe {
                encoder.setVertexBytes_length_atIndex(
                    NonNull::from(&rgba).cast(),
                    size_of::<u32>(),
                    0,
                );
                encoder.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, 3);
            }
        } else if let Some(Scissor::Window(rect)) = scissor {
            encoder.setScissorRect(rect);
        }
        let mut draws = Draws {
            encoder: &encoder,
            quads: &blended.quad,
            images: &blended.image,
            imaging: false,
            instances: None,
            index: None,
            calls: u32::from(clear.is_some()),
            images_drawn: 0,
        };
        let list = self.lists.current();
        let list_buffer = list.map(|l| &l.buffer);
        if let Some(depth) = depth {
            encoder.setRenderPipelineState(&depth.opaque);
            encoder.setDepthStencilState(Some(&depth.write));
            self.draw_spans(&mut draws, list_buffer, self.lists.opaque_runs());
            encoder.setDepthStencilState(Some(&depth.read));
        }
        encoder.setRenderPipelineState(&blended.quad);
        #[allow(clippy::cast_precision_loss)] // target sizes are far below 2^24
        let viewport = (size.0 as f32, size.1 as f32);
        self.draw_layers(&mut draws, frame, list_buffer, (buffer, layout), viewport);
        encoder.endEncoding();
        #[cfg(feature = "perf")]
        record(timing, |t| &mut t.encode, encode);
        Ok((draws.calls, instances, draws.images_drawn))
    }

    /// Draws each layer's back spans, images, mid transients, fore spans
    /// and over transients, starting with the bottom layer.
    fn draw_layers(
        &self,
        draws: &mut Draws<'_>,
        frame: &Frame,
        list: Option<&Buffer>,
        (buffer, layout): (&Buffer, &Layout),
        viewport: (f32, f32),
    ) {
        let mut next = 0;
        for (n, (layer, runs)) in frame.layers().zip(&self.lists.layers).enumerate() {
            let back = &self.lists.runs[runs.back.clone()];
            self.draw_spans(draws, list, back.iter().copied());
            self.draw_images(draws, n, frame.scale().0, viewport);
            let mid = Transients::new(&mut next, layer.mid.len());
            draw_transients(draws, buffer, layout, &mid);
            let fore = &self.lists.runs[runs.fore.clone()];
            self.draw_spans(draws, list, fore.iter().copied());
            let over = Transients::new(&mut next, layer.over.len());
            draw_transients(draws, buffer, layout, &over);
        }
    }

    /// Draws the resolved images of layer `n`, in order, one draw each.
    fn draw_images(&self, draws: &mut Draws<'_>, n: usize, scale: f32, viewport: (f32, f32)) {
        for resolved in self.images.layer(n) {
            let Some(texture) = resolved.image.gpu::<MetalTexture>() else {
                continue;
            };
            draws.select(true);
            let params = Params::new(&resolved.draw, &resolved.slot, scale, viewport);
            let preceding = self.lists.entries_before(self.lists.layers[n].back.end);
            images::encode(draws.encoder, texture, &params, preceding);
            draws.calls += 1;
            draws.images_drawn += 1;
        }
    }

    fn draw_spans(
        &self,
        draws: &mut Draws<'_>,
        list: Option<&Buffer>,
        runs: impl Iterator<Item = Run>,
    ) {
        let Some(list) = list else {
            return;
        };
        for run in runs {
            let Some(block) = self.block_buffers.get(usize::from(run.block)) else {
                continue;
            };
            draws.bind(1, Source::List, list, 0);
            draws.bind(0, Source::Block(run.block), block, 0);
            draws.draw(run.first, run.count);
        }
    }

    /// Registers the completion handler, presents, and commits.
    fn finish(
        &mut self,
        command_buffer: &ProtocolObject<dyn MTLCommandBuffer>,
        drawable: Option<&ProtocolObject<dyn CAMetalDrawable>>,
        present: Present,
        #[cfg(feature = "perf")] mut timing: Option<&mut RenderTiming>,
    ) {
        let completion = Arc::clone(&self.completion);
        let serial = self.serial;
        let handler = RcBlock::new(move |done: NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
            // SAFETY: Metal passes the finished command buffer, alive for
            // the duration of the handler.
            let done = unsafe { done.as_ref() };
            completion.finish(
                serial,
                done.status(),
                done.GPUStartTime(),
                done.GPUEndTime(),
            );
        });
        // SAFETY: the block lives until Metal copies it; the handler only
        // touches the `Arc` it owns.
        unsafe { command_buffer.addCompletedHandler(RcBlock::as_ptr(&handler)) };
        if let (true, Some(drawable)) = (self.track_presented, drawable) {
            let signal = self.drop_signal.take();
            self.completion
                .ring
                .watch(if signal.is_some() { serial } else { 0 });
            // feedback can lag GPU completion. a retained drawable must
            // not keep the arena claimed for the old queue.
            let completion = Arc::downgrade(&self.completion);
            let presented =
                RcBlock::new(move |drawable: NonNull<ProtocolObject<dyn MTLDrawable>>| {
                    let Some(completion) = completion.upgrade() else {
                        return;
                    };
                    // SAFETY: Metal passes the presented drawable, alive for
                    // the duration of the handler.
                    let seconds = unsafe { drawable.as_ref() }.presentedTime();
                    completion
                        .presented
                        .store(seconds.to_bits(), Ordering::Release);
                    // a frame the system dropped reports no time
                    completion.ring.report(serial, seconds, signal.as_ref());
                });
            // SAFETY: Metal copies the block. it accesses the ring only
            // while it holds a strong reference to its owner.
            unsafe { drawable.addPresentedHandler(RcBlock::as_ptr(&presented)) };
        }
        match (drawable, present) {
            (Some(drawable), Present::Now) => {
                command_buffer.presentDrawable(ProtocolObject::from_ref(drawable));
                commit(
                    command_buffer,
                    #[cfg(feature = "perf")]
                    &mut timing,
                );
            }
            (Some(drawable), Present::InTransaction) => {
                commit(
                    command_buffer,
                    #[cfg(feature = "perf")]
                    &mut timing,
                );
                #[cfg(feature = "perf")]
                let wait = mark(&timing);
                command_buffer.waitUntilScheduled();
                #[cfg(feature = "perf")]
                record(&mut timing, |t| &mut t.resize_wait, wait);
                drawable.present();
            }
            (None, _) => commit(
                command_buffer,
                #[cfg(feature = "perf")]
                &mut timing,
            ),
        }
    }
}

/// Writes the uniforms the shaders read: target size, scale, text contrast
/// and the slot table's range.
fn write_uniforms(
    buffer: &Mapped,
    size: (usize, usize),
    frame: &Frame,
    (contrast, (slot_base, slot_count)): (f32, (u32, u32)),
) {
    #[allow(clippy::cast_precision_loss)] // target sizes are far below 2^24
    let uniforms = [
        (size.0 as f32).to_bits(),
        (size.1 as f32).to_bits(),
        frame.scale().0.to_bits(),
        contrast.to_bits(),
        slot_base,
        slot_count,
    ];
    buffer.write(UNIFORMS_OFFSET, &uniforms);
}

/// Writes the transient entries and instances after the slot table.
fn fill_transients(buffer: &mut Mapped, layout: &Layout, frame: &Frame, lists: &IndexLists) {
    const TRANSIENT: u32 = 1 << 31;
    const _: () = assert!(crate::arena::MAX_INSTANCES <= TRANSIENT as u64);
    let slots = frame.slots().len();
    let count = frame.mid_instances().len() + frame.over_instances().len();
    if count == 0 {
        return;
    }
    // write each layer's mid then over in draw order. each pair shares
    // its instance's index, leaving its first word for the tagged depth.
    let (pairs, instances) = buffer.transient_slices(layout.index, layout.instances, count);
    let mut at = 0;
    for (layer, runs) in frame.layers().zip(&lists.layers) {
        for (entries, end) in [(layer.mid, runs.back.end), (layer.over, runs.fore.end)] {
            let order = TRANSIENT | lists.entries_before(end);
            let next = at + entries.len();
            let outputs = instances[at..next].iter_mut().zip(&mut pairs[at..next]);
            for ((instance, slot), (output, pair)) in entries.iter().zip(outputs) {
                // a slot id the frame never made reads slot 0, in bounds
                let slot = if (slot.0 as usize) < slots { slot.0 } else { 0 };
                output.write(*instance);
                pair.write([order, slot]);
            }
            at = next;
        }
    }
    debug_assert_eq!(at, count);
}

/// A run of the frame buffer's transient entries.
struct Transients {
    first: usize,
    count: usize,
}

impl Transients {
    /// The next `count` entries after `*next`, which moves past them.
    fn new(next: &mut usize, count: usize) -> Self {
        let first = *next;
        *next += count;
        Self { first, count }
    }
}

/// Draws `entries`; nothing for none.
fn draw_transients(draws: &mut Draws<'_>, buffer: &Buffer, layout: &Layout, entries: &Transients) {
    if entries.count == 0 {
        return;
    }
    draws.bind(0, Source::Frame, buffer, layout.instances);
    draws.bind(1, Source::Frame, buffer, layout.index);
    draws.draw(
        u32::try_from(entries.first).unwrap_or(u32::MAX),
        u32::try_from(entries.count).unwrap_or(u32::MAX),
    );
}
