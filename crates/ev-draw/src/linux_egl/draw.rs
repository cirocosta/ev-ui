//! Retained Desk frame renderer on the X11 graphics thread.

use super::glyph_pages::Pages;
use super::image::{ImageWork, Images};
use super::{
    RetainedBlocks,
    context::Gl,
    damage::{CopySubBuffer, Damage, Redraw},
    flight::{CAPACITY, Queue},
    surface::{Configure, MAX_SIDE},
};
use crate::arena::{Arena, Completed, FrameReclaims, RendererClaim};
use crate::atlas::upload::{Budget, Checkout, Demand};
use crate::atlas::{Atlas, UploadBatch};
use crate::color::{Palette, Rgba};
use crate::damage::Area;
use crate::frame::{Frame, Slot, SlotId, Span};
use crate::image::ImageStore;
use crate::instance::Instance;
#[cfg(test)]
use crate::render::RenderStats;
use glow::HasContext;
use std::ops::Range;
use std::sync::Arc;

const SSBO: u32 = glow::SHADER_STORAGE_BUFFER;
const WORDS: usize = 4;
const _: () = assert!(size_of::<Slot>() == 32);

// one triangle over the whole viewport.
const EDGE_VERTEX: &str = "#version 430 core
void main() {
    gl_Position = vec4(gl_VertexID == 1 ? 3.0 : -1.0, gl_VertexID == 2 ? 3.0 : -1.0, 0.0, 1.0);
}";
const EDGE_FRAGMENT: &str = "#version 430 core
out vec4 color;
void main() { color = vec4(0.0); }";

struct Buffer {
    name: glow::Buffer,
    size: usize,
}

impl Buffer {
    fn new(gl: &glow::Context) -> Result<Self, String> {
        // SAFETY: context is current; owns returned buffer.
        let name = unsafe { gl.create_buffer()? };
        Ok(Self { name, size: 0 })
    }

    fn reserve(&mut self, gl: &glow::Context, len: usize) -> Result<bool, String> {
        if self.size >= len {
            return Ok(false);
        }
        let size = len
            .checked_next_power_of_two()
            .and_then(|n| i32::try_from(n).ok())
            .ok_or("OpenGL buffer too large")?;
        // SAFETY: valid owned target. Subsequent uploads initialize the used prefix.
        unsafe {
            gl.bind_buffer(SSBO, Some(self.name));
            gl.buffer_data_size(SSBO, size, glow::DYNAMIC_DRAW);
        }
        #[allow(clippy::cast_sign_loss)] // the checked power of two is positive
        let size = size as usize;
        self.size = size;
        Ok(true)
    }

    fn write(&self, gl: &glow::Context, offset: usize, bytes: &[u8]) {
        assert!(offset <= self.size && bytes.len() <= self.size - offset);
        if bytes.is_empty() {
            return;
        }
        // SAFETY: validated byte range and the buffer belongs to this current context.
        unsafe {
            gl.bind_buffer(SSBO, Some(self.name));
            gl.buffer_sub_data_u8_slice(
                SSBO,
                i32::try_from(offset).expect("checked buffer"),
                bytes,
            );
        }
    }
}

/// Serialize only audited, padding-free records to GL.
unsafe fn packed_bytes<T>(records: &[T]) -> &[u8] {
    // SAFETY: caller guarantees no uninitialized padding. The byte slice
    // borrows exactly the initialized input allocation, never mutably.
    unsafe { std::slice::from_raw_parts(records.as_ptr().cast(), std::mem::size_of_val(records)) }
}

fn rgba(c: Rgba) -> [f32; 4] {
    [c.r, c.g, c.b, c.a].map(|x| f32::from(x) / 255.0)
}

pub(super) struct DrawOutcome {
    pub(super) image_upload_pending: bool,
    pub(super) deferred_at: Option<u64>,
    #[cfg(test)]
    image_upload_bytes: usize,
    #[cfg(test)]
    atlas_bytes: usize,
    #[cfg(test)]
    stats: RenderStats,
}

struct Flight {
    fence: glow::Fence,
    serial: u64,
}

struct FrameBuffers {
    scopes: Buffer,
    refs: Buffer,
    transient: Buffer,
}

impl FrameBuffers {
    fn new(gl: &glow::Context) -> Result<Self, String> {
        Ok(Self {
            scopes: Buffer::new(gl)?,
            refs: Buffer::new(gl)?,
            transient: Buffer::new(gl)?,
        })
    }
}

#[derive(Clone, Copy)]
struct Group {
    block: Option<u16>,
    start: usize,
    count: usize,
}

#[derive(Clone, Copy)]
enum DrawGroup {
    Quads(Group),
    Images(usize),
}

/// The most bytes one capture may copy to the CPU. This is a 4096 pixel
/// square, or a 7680 by 2160 window.
const MAX_CAPTURE_BYTES: usize = 64 * 1024 * 1024;

/// The bytes in a capture of this size, unless it is over the limit.
pub(super) fn capture_bytes((width, height): (i32, i32)) -> Option<usize> {
    let (width, height) = (usize::try_from(width).ok()?, usize::try_from(height).ok()?);
    let bytes = width.checked_mul(height)?.checked_mul(4)?;
    (bytes <= MAX_CAPTURE_BYTES).then_some(bytes)
}

/// Actual retained Frame to pixels. Diagnostic source only: the exposed
/// completion is GL, not a compositor or display report.
pub(super) struct RetainedGl {
    context: Gl,
    width: i32,
    height: i32,
    max_drawable: (i32, i32),
    program: glow::Program,
    vao: glow::VertexArray,
    first_ref: glow::UniformLocation,
    glyph_base: glow::UniformLocation,
    glyph_count: glow::UniformLocation,
    pixel_scale: glow::UniformLocation,
    viewport: glow::UniformLocation,
    palette_location: glow::UniformLocation,
    blocks: Arc<RetainedBlocks>,
    arena: Arena,
    _claim: Arc<RendererClaim>,
    atlas: Atlas,
    batches: Vec<UploadBatch>,
    demand: Demand,
    glyph_pages: Pages,
    glyphs: Vec<[u32; WORDS]>,
    base: u32,
    glyph_buffer: Buffer,
    flight: Queue<Flight>,
    dynamic: [FrameBuffers; CAPACITY],
    block_buffers: Vec<Option<Buffer>>,
    scratch: Vec<Instance>,
    dirty_runs: Vec<(usize, Range<usize>)>,
    synced: Vec<u16>,
    refs: Vec<[u32; 2]>,
    groups: Vec<DrawGroup>,
    image_store: Option<ImageStore>,
    images: Option<Images>,
    transient: Vec<Instance>,
    palette: Option<Palette>,
    /// counts rows of the back buffer. made for the first overtaken frame.
    edge: Option<(glow::Program, glow::Query)>,
    /// the driver may have sized the back buffer since the last swap.
    unswapped: bool,
    /// the last configuration that a frame was drawn for
    pub(super) drawable: Option<Configure>,
    damage: Option<Box<Damage>>,
    /// how to show the frame in the back buffer
    redraw: Redraw,
    #[cfg(test)]
    pub(super) swaps: usize,
    #[cfg(test)]
    pub(super) rebinds: usize,
    #[cfg(test)]
    pub(super) test_window: Option<super::sdl::Sdl>,
}

impl RetainedGl {
    #[cfg(test)]
    pub(super) fn draws_part(&self) -> bool {
        matches!(self.redraw, Redraw::Part(_))
    }

    #[cfg(test)]
    pub(super) fn draws_nothing(&self) -> bool {
        matches!(self.redraw, Redraw::Nothing)
    }

    /// Shows the frame in the back buffer, unless the window already does.
    pub(super) fn swap_window(&mut self) -> Result<(), String> {
        let part = match self.redraw {
            Redraw::Swap => None,
            Redraw::Keep => Some([0, 0, self.width, self.height]),
            Redraw::Part(area) => Some(gl_rect(area, self.height)),
            Redraw::Nothing => Some([0; 4]),
        };
        match (part, &self.damage) {
            (Some([_, _, 0, 0]), _) => {}
            (Some(part), Some(damage)) => {
                self.context.make_current()?;
                // SAFETY: the context that loaded the call is current.
                unsafe { damage.show(part) };
            }
            _ => self.context.swap_window()?,
        }
        self.unswapped = false;
        #[cfg(test)]
        {
            self.swaps += 1;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn new(
        blocks: Arc<RetainedBlocks>,
        arena: Arena,
        atlas: Atlas,
        width: i32,
        height: i32,
    ) -> Result<Self, String> {
        let claim = arena.claim_renderer(blocks.as_ref())?;
        // SAFETY: the ignored tests own SDL in a fresh serial test process.
        let (window, checkout) =
            unsafe { super::sdl::Sdl::new_x11_checkout(width, height, c"preview renderer test")? };
        let mut renderer =
            Self::new_x11_worker(checkout, blocks, arena, claim, atlas, width, height)?;
        renderer.test_window = Some(window);
        Ok(renderer)
    }

    pub(super) fn new_x11_worker(
        checkout: super::sdl::DetachedGl,
        blocks: Arc<RetainedBlocks>,
        arena: Arena,
        claim: Arc<RendererClaim>,
        atlas: Atlas,
        width: i32,
        height: i32,
    ) -> Result<Self, String> {
        let context = Gl::x11_worker(checkout)?;
        let gl = &context.gl;
        let mut max = [0; 2];
        // SAFETY: the context is current and the query writes two integers.
        unsafe { gl.get_parameter_i32_slice(glow::MAX_VIEWPORT_DIMS, &mut max) };
        let max_drawable = (max[0].min(MAX_SIDE), max[1].min(MAX_SIDE));
        if width > max_drawable.0 || height > max_drawable.1 {
            return Err(over_viewport((width, height), max_drawable));
        }
        let program = program(gl, include_str!("quad.vert"), include_str!("quad.frag"))?;
        // SAFETY: setup owns all resources and GL context is current.
        #[allow(clippy::cast_precision_loss)] // the viewport shader uniform takes f32 dimensions
        let (vao, first_ref, glyph_base, glyph_count, pixel_scale, palette_location, viewport) = unsafe {
            gl.use_program(Some(program));
            let vao = gl.create_vertex_array()?;
            gl.bind_vertex_array(Some(vao));
            gl.viewport(0, 0, width, height);
            gl.enable(glow::BLEND);
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            gl.disable(glow::DITHER);
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            let uniform = |n| {
                gl.get_uniform_location(program, n)
                    .ok_or_else(|| format!("missing shader uniform {n}"))
            };
            gl.uniform_1_i32(Some(&uniform("mask")?), 0);
            gl.uniform_1_i32(Some(&uniform("color_glyph")?), 2);
            let viewport = uniform("viewport")?;
            gl.uniform_2_f32(Some(&viewport), width as f32, height as f32);
            (
                vao,
                uniform("first_ref")?,
                uniform("glyph_base")?,
                uniform("glyph_count")?,
                uniform("pixel_scale")?,
                uniform("palette[0]")?,
                viewport,
            )
        };
        // SAFETY: this thread keeps the context that it just used.
        let damage = unsafe { CopySubBuffer::load() }.map(|copy| Box::new(Damage::new(copy)));
        let glyph_buffer = Buffer::new(gl)?;
        let dynamic = [FrameBuffers::new(gl)?, FrameBuffers::new(gl)?];
        Ok(Self {
            context,
            width,
            height,
            max_drawable,
            program,
            vao,
            first_ref,
            glyph_base,
            glyph_count,
            pixel_scale,
            viewport,
            palette_location,
            blocks,
            arena,
            _claim: claim,
            atlas,
            batches: Vec::new(),
            demand: Demand::default(),
            glyph_pages: Pages::default(),
            glyphs: Vec::new(),
            base: 0,
            glyph_buffer,
            flight: Queue::default(),
            dynamic,
            block_buffers: Vec::new(),
            scratch: Vec::new(),
            dirty_runs: Vec::new(),
            synced: Vec::new(),
            refs: Vec::new(),
            groups: Vec::new(),
            image_store: None,
            images: None,
            transient: Vec::new(),
            palette: None,
            edge: None,
            unswapped: true,
            drawable: None,
            damage,
            redraw: Redraw::Swap,
            #[cfg(test)]
            swaps: 0,
            #[cfg(test)]
            rebinds: 0,
            #[cfg(test)]
            test_window: None,
        })
    }

    /// Whether the back buffer has the height of the frame in it. The driver
    /// can size it for a window that the UI has not heard of yet. GL draws
    /// from the bottom, so that frame would show too high or too low.
    pub(super) fn fits_back_buffer(&mut self) -> Result<bool, String> {
        // A Nothing frame has no new pixels to show. Even a masked
        // draw here can size the back buffer before the next resize.
        if matches!(self.redraw, Redraw::Nothing) {
            return Ok(false);
        }
        self.context.make_current()?;
        let gl = &self.context.gl;
        if self.edge.is_none() {
            // SAFETY: the context is current on this thread, which owns both.
            let query = unsafe { gl.create_query()? };
            self.edge = Some((program(gl, EDGE_VERTEX, EDGE_FRAGMENT)?, query));
        }
        let (program, query) = self.edge.expect("just made");
        // cover the frame's top row and the one above it. only rows inside
        // the buffer count.
        // SAFETY: the context is current and owns these names. nothing is
        // written, and the next frame sets its own program.
        let rows = unsafe {
            gl.use_program(Some(program));
            gl.color_mask(false, false, false, false);
            gl.viewport(0, self.height - 1, 1, 2);
            gl.begin_query(glow::SAMPLES_PASSED, query);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            gl.end_query(glow::SAMPLES_PASSED);
            gl.viewport(0, 0, self.width, self.height);
            gl.color_mask(true, true, true, true);
            gl.get_query_parameter_u32(query, glow::QUERY_RESULT)
        };
        Ok(rows == 1)
    }

    /// The largest width and height that this driver and `Surface` support.
    pub(super) fn max_drawable(&self) -> (i32, i32) {
        self.max_drawable
    }

    /// Match a newly configured native default framebuffer without
    /// rebuilding buffers or atlas textures. Called on the GL owner only.
    pub(super) fn configure(&mut self, size: (i32, i32)) -> Result<(), String> {
        if (self.width, self.height) == size {
            return Ok(());
        }
        if self.in_flight() != 0 || size.0 < 1 || size.1 < 1 {
            return Err("cannot configure drawable with in-flight GL work or invalid size".into());
        }
        // GL would clamp the viewport and scale the frame to fit it.
        if size.0 > self.max_drawable.0 || size.1 > self.max_drawable.1 {
            return Err(over_viewport(size, self.max_drawable));
        }
        self.context.make_current()?;
        let gl = &self.context.gl;
        // SAFETY: the checked-out context remains on this worker.
        #[allow(clippy::cast_precision_loss)] // f32 holds every side up to MAX_SIDE exactly
        unsafe {
            gl.use_program(Some(self.program));
            gl.viewport(0, 0, size.0, size.1);
            gl.uniform_2_f32(Some(&self.viewport), size.0 as f32, size.1 as f32);
        }
        (self.width, self.height) = size;
        // a copy to the window does not make the driver read its size.
        self.redraw_whole();
        Ok(())
    }

    /// Do not build on what the window and the back buffer hold now. After
    /// a swap, the next frame is whole in any case.
    pub(super) fn redraw_whole(&mut self) {
        if let Some(damage) = &mut self.damage {
            self.unswapped |= damage.redraw_whole();
        }
    }

    /// The same decoded-image source used by Desk. Do not attach a GPU
    /// texture factory; the current GL owner stages immutable CPU pixels.
    #[must_use]
    pub(super) fn with_images(mut self, store: ImageStore) -> Self {
        self.image_store = Some(store);
        self
    }

    #[cfg(test)]
    fn allocated_image_bytes(&self) -> usize {
        self.images.as_ref().map_or(0, Images::resident_bytes)
    }

    fn references(&mut self, frame: &Frame) -> Result<(), String> {
        self.refs.clear();
        self.groups.clear();
        self.transient.clear();
        let scope_count = frame.slots().len();
        for (index, layer) in frame.layers().enumerate() {
            self.spans(layer.back, scope_count)?;
            if !layer.images.is_empty() {
                self.groups.push(DrawGroup::Images(index));
            }
            self.transients(layer.mid, scope_count)?;
            self.spans(layer.fore, scope_count)?;
            self.transients(layer.over, scope_count)?;
        }
        Ok(())
    }

    fn spans(&mut self, spans: &[Span], scope_count: usize) -> Result<(), String> {
        for span in spans {
            let end = span
                .range
                .start
                .checked_add(span.range.len)
                .ok_or("span overflow")?;
            if span.slot.0 as usize >= scope_count || end > self.arena.block_capacity() {
                return Err("span or slot outside the frame arena".into());
            }
            let at = self.refs.len();
            self.refs
                .extend((span.range.start..end).map(|i| [i, span.slot.0]));
            self.group(Some(span.range.block), at);
        }
        Ok(())
    }

    fn transients(
        &mut self,
        draws: &[(Instance, SlotId)],
        scope_count: usize,
    ) -> Result<(), String> {
        let start = self.refs.len();
        for &(item, slot) in draws {
            if slot.0 as usize >= scope_count {
                return Err("invalid transient slot".into());
            }
            let at = u32::try_from(self.transient.len()).map_err(|_| "too many transients")?;
            self.transient.push(item);
            self.refs.push([at, slot.0]);
        }
        self.group(None, start);
        Ok(())
    }

    fn group(&mut self, block: Option<u16>, start: usize) {
        let count = self.refs.len() - start;
        if count == 0 {
            return;
        }
        if let Some(DrawGroup::Quads(last)) = self.groups.last_mut()
            && last.block == block
        {
            last.count += count;
        } else {
            self.groups.push(DrawGroup::Quads(Group {
                block,
                start,
                count,
            }));
        }
    }

    fn sync_blocks(&mut self) -> Result<usize, String> {
        let gl = &self.context.gl;
        let mut total = 0;
        self.synced.clear();
        // Dirty data is consumed on the first group in a block, later
        // groups can reference it without uploading again.
        for group in &self.groups {
            let DrawGroup::Quads(Group {
                block: Some(id), ..
            }) = *group
            else {
                continue;
            };
            if self.synced.contains(&id) {
                continue;
            }
            self.synced.push(id);
            let at = usize::from(id);
            let mem = self
                .blocks
                .block(id)
                .ok_or("frame names a missing retained block")?;
            if self.block_buffers.len() <= at {
                self.block_buffers.resize_with(at + 1, || None);
            }
            let buf = if let Some(buf) = &mut self.block_buffers[at] {
                buf
            } else {
                let mut buf = Buffer::new(gl)?;
                buf.reserve(gl, mem.capacity() as usize * size_of::<Instance>())?;
                self.block_buffers[at].insert(buf)
            };
            mem.drain(&mut self.scratch, &mut self.dirty_runs);
            for (offset, data) in &self.dirty_runs {
                // SAFETY: Instance is repr(C) with exactly 32 initialized bytes.
                let bytes = unsafe { packed_bytes(&self.scratch[data.clone()]) };
                buf.write(gl, offset * size_of::<Instance>(), bytes);
                total += bytes.len();
            }
        }
        Ok(total)
    }

    fn upload_atlas(&mut self) -> Result<usize, String> {
        let gl = &self.context.gl;
        let mut total = 0;
        let item = size_of::<[u32; WORDS]>();
        let mut first = self.glyphs.len();
        for batch in &mut self.batches {
            if self.base != batch.slot_base {
                self.glyphs.clear();
                self.base = batch.slot_base;
                first = 0;
                self.glyph_pages.reset(gl);
            }
            let complete = batch.transfer(|rect, bytes| {
                total += self
                    .glyph_pages
                    .upload(gl, rect, bytes, self.atlas.page_size())?;
                Ok::<_, String>(())
            })?;
            if !complete {
                // an oversized batch always has the opportunity to itself.
                self.demand
                    .defer(self.batches.pop().expect("partial batch"));
                return Ok(total);
            }
            let Some((slot, _)) = batch.entries.first() else {
                continue;
            };
            let start = slot.0.checked_sub(self.base).ok_or("stale atlas slot")? as usize;
            let end = start + batch.entries.len();
            if end > self.glyphs.len() {
                self.glyphs.resize(end, [0; WORDS]);
            }
            for (cell, (_, entry)) in self.glyphs[start..end].iter_mut().zip(&batch.entries) {
                *cell = self.glyph_pages.slot(*entry)?;
            }
            if start < first {
                // fill only this hole in the existing buffer. new slots,
                // including empty gaps, are sent in one suffix below.
                // SAFETY: arrays of u32 contain no padding.
                let bytes = unsafe { packed_bytes(&self.glyphs[start..end]) };
                self.glyph_buffer.write(gl, start * item, bytes);
            }
        }
        if self
            .glyph_buffer
            .reserve(gl, (self.glyphs.len() * item).max(item))?
        {
            first = 0;
        }
        // SAFETY: arrays of u32 contain no padding.
        let bytes = unsafe { packed_bytes(&self.glyphs[first..]) };
        self.glyph_buffer.write(gl, first * item, bytes);
        self.atlas.recycle(&mut self.batches);
        Ok(total)
    }

    #[cfg(test)]
    fn draw(
        &mut self,
        frame: &Frame,
        palette: &Palette,
    ) -> Result<(RenderStats, DrawOutcome), String> {
        let outcome = self
            .try_draw(frame, palette)?
            .ok_or("test draw was saturated")?;
        self.finish_pending()?;
        Ok((outcome.stats, outcome))
    }

    fn in_flight(&self) -> usize {
        self.flight.len()
    }

    /// Observe completion, without requesting a wait. Reports are in order.
    fn poll_fences(&mut self) -> Result<[Option<u64>; CAPACITY], String> {
        self.context.make_current()?;
        let mut reports = [None; CAPACITY];
        let reclaims = FrameReclaims::default();
        for report in &mut reports {
            let Some(front) = self.flight.front() else {
                break;
            };
            // SAFETY: this fence belongs to the current context. Zero timeout is a poll.
            match unsafe { self.context.gl.client_wait_sync(front.fence, 0, 0) } {
                glow::ALREADY_SIGNALED | glow::CONDITION_SATISFIED => {
                    *report = Some(self.retire_front(&reclaims));
                }
                glow::TIMEOUT_EXPIRED => break,
                _ => return Err("could not poll GL fence".into()),
            }
        }
        Ok(reports)
    }

    fn retire_front(&mut self, reclaims: &FrameReclaims) -> u64 {
        let done = self.flight.pop().expect("checked front");
        let gl = &self.context.gl;
        // SAFETY: retire once, on the owning context after observing the signal.
        unsafe {
            gl.delete_sync(done.fence);
        }
        self.arena
            .collect_frame(Completed::new(done.serial), reclaims);
        if let Some(images) = &mut self.images {
            images.complete(done.serial);
        }
        done.serial
    }

    /// Finish only on the graphics thread, before publishing the swap.
    pub(super) fn finish_pending(&mut self) -> Result<[Option<u64>; CAPACITY], String> {
        self.context.make_current()?;
        // SAFETY: all pending commands belong to this current context.
        unsafe {
            self.context.gl.finish();
        }
        self.poll_fences()
    }

    #[cfg(test)]
    fn try_draw(
        &mut self,
        frame: &Frame,
        palette: &Palette,
    ) -> Result<Option<DrawOutcome>, String> {
        self.try_draw_reserved(frame, palette, None)
    }

    /// Only the worker calls this, once immediately before consuming the
    /// packet. Owns the old batches even if the atlas resets afterwards.
    pub(super) fn checkout_reserved_atlas(&mut self, frame: &Frame) -> Result<Checkout, String> {
        // no background uploads on this path. an empty frame can skip
        // the atlas lock and leave a partial transfer for the next user.
        if frame.atlas_slot_limit() == 0 {
            return Ok(Checkout::default());
        }
        let checkout = self.demand.take(
            &self.atlas,
            frame,
            |range, slots| {
                if let Some(block) = self.blocks.block(range.block) {
                    block.glyphs(range, slots);
                }
            },
            Budget::new(0),
            &mut self.batches,
        );
        if checkout.pending {
            self.context.make_current()?;
            self.upload_atlas()?;
        }
        Ok(checkout)
    }

    /// discard before any GL draw references the arena. older frames
    /// already retired, and any atlas upload only used staging pixels.
    pub(super) fn discard_reserved(&mut self, serial: u64) {
        assert_eq!(self.flight.len(), 0);
        self.arena.collect(Completed::new(serial));
        if let Some(images) = &mut self.images {
            images.complete(serial);
        }
    }

    #[allow(clippy::too_many_lines)] // keep uploads, draws, and fence submission in command order
    pub(super) fn try_draw_reserved(
        &mut self,
        frame: &Frame,
        palette: &Palette,
        serial: Option<u64>,
    ) -> Result<Option<DrawOutcome>, String> {
        let Some(index) = self.flight.next_slot() else {
            return Ok(None);
        };
        if serial.is_none() {
            let checkout = self.checkout_reserved_atlas(frame)?;
            if checkout.stale || checkout.pending {
                return Ok(None);
            }
        }
        let scale = frame.scale().0;
        let rect = frame.size();
        #[allow(clippy::cast_precision_loss, clippy::float_cmp)]
        // require an exact match in rounded drawable pixels
        if (rect.w * scale).round() != self.width as f32
            || (rect.h * scale).round() != self.height as f32
        {
            return Err("frame geometry does not match the drawable".into());
        }
        self.context.make_current()?;
        let kept = !self.unswapped;
        if self.unswapped {
            // Mesa's software GLX sizes the back buffer once per bind or
            // swap. after a discarded frame, or before the first one, a
            // resize would leave this frame clipped to the old window. a
            // swap here would show the discarded or unpainted buffer.
            self.context.rebind()?;
            #[cfg(test)]
            {
                self.rebinds += 1;
            }
        }
        self.unswapped = true;
        self.references(frame)?;
        let mut images = if frame.image_draws().is_empty() {
            // Keep the GL image pipeline lazy, but do not keep CPU pixels
            // from the last image frame alive when its owner is gone.
            if let Some(pass) = &mut self.images {
                pass.empty_frame(&self.context.gl, self.image_store.as_ref());
            }
            ImageWork::default()
        } else {
            if self.images.is_none() {
                self.images = Some(Images::new(&self.context.gl)?);
            }
            self.images
                .as_mut()
                .expect("image pipeline")
                .resolve(self.image_store.as_ref(), frame)
        };
        self.sync_blocks()?;
        let atlas_bytes = self.upload_atlas()?;
        #[cfg(not(test))]
        let _ = atlas_bytes;
        let gl = &self.context.gl;
        // SAFETY: arrays, Instance and Slot are repr(C) initialized records;
        // Slot.offset + clip + opacity + explicit pad total 32 bytes.
        let scopes = unsafe { packed_bytes(frame.slots()) };
        let refs = unsafe { packed_bytes(&self.refs) };
        let transient = unsafe { packed_bytes(&self.transient) };
        let dynamic = &mut self.dynamic[index];
        for (buf, bytes) in [
            (&mut dynamic.scopes, scopes),
            (&mut dynamic.refs, refs),
            (&mut dynamic.transient, transient),
        ] {
            buf.reserve(gl, bytes.len().max(16))?;
            buf.write(gl, 0, bytes);
        }
        let serial = match serial {
            Some(serial) => serial,
            None => self.arena.begin_submission(frame).map_err(str::to_owned)?,
        };
        if !frame.image_draws().is_empty()
            && let (Some(pass), Some(store)) = (&mut self.images, &self.image_store)
        {
            pass.protect(gl, store, serial);
        }
        #[allow(clippy::cast_sign_loss)] // a configured drawable is positive
        let size = (self.width as usize, self.height as usize);
        self.redraw = self.damage.as_mut().map_or(Redraw::Swap, |damage| {
            damage.plan(frame, palette, self.base, size, kept)
        });
        let part = match self.redraw {
            Redraw::Part(area) => Some(gl_rect(area, self.height)),
            _ => None,
        };
        let nothing = matches!(self.redraw, Redraw::Nothing);
        if nothing {
            self.groups.clear();
        }
        let color = rgba(frame.clear());
        #[cfg(test)]
        let mut calls = 0u32;
        // SAFETY: validated counts/scopes and initialized buffers with current GL context.
        unsafe {
            gl.use_program(Some(self.program));
            gl.bind_vertex_array(Some(self.vao));
            if let Some([x, y, width, height]) = part {
                gl.enable(glow::SCISSOR_TEST);
                gl.scissor(x, y, width, height);
            }
            gl.clear_color(color[0], color[1], color[2], color[3]);
            // the first clear or draw after a swap sizes the back buffer, so a
            // resize after this frame would clip the next one.
            if !nothing {
                gl.clear(glow::COLOR_BUFFER_BIT);
            }
            gl.bind_buffer_base(SSBO, 1, Some(dynamic.scopes.name));
            gl.bind_buffer_base(SSBO, 2, Some(dynamic.refs.name));
            gl.bind_buffer_base(SSBO, 3, Some(self.glyph_buffer.name));
            gl.uniform_1_u32(Some(&self.glyph_base), self.base);
            gl.uniform_1_u32(
                Some(&self.glyph_count),
                self.glyphs.len().try_into().unwrap(),
            );
            gl.uniform_1_f32(Some(&self.pixel_scale), scale);
            if self.palette.as_ref() != Some(palette) {
                let colors: [[f32; 4]; 256] = palette.colors.map(rgba);
                gl.uniform_4_f32_slice(Some(&self.palette_location), colors.as_flattened());
                self.palette = Some(palette.clone());
            }
            for group in &self.groups {
                let group = match *group {
                    DrawGroup::Images(layer) => {
                        #[cfg(test)]
                        let old_draws = images.draws;
                        self.images.as_mut().expect("image pipeline").draw_layer(
                            gl,
                            self.image_store.as_ref(),
                            layer,
                            scale,
                            (self.width, self.height),
                            serial,
                            &mut images,
                        )?;
                        #[cfg(test)]
                        {
                            calls += images.draws - old_draws;
                        }
                        gl.use_program(Some(self.program));
                        continue;
                    }
                    DrawGroup::Quads(group) => group,
                };
                #[cfg(test)]
                {
                    calls += 1;
                }
                let buf = group.block.map_or(&dynamic.transient, |id| {
                    self.block_buffers[usize::from(id)]
                        .as_ref()
                        .expect("synced block")
                });
                gl.bind_buffer_base(SSBO, 0, Some(buf.name));
                gl.uniform_1_u32(Some(&self.first_ref), group.start.try_into().unwrap());
                gl.draw_arrays_instanced(
                    glow::TRIANGLE_STRIP,
                    0,
                    4,
                    group.count.try_into().unwrap(),
                );
            }
            if part.is_some() {
                gl.disable(glow::SCISSOR_TEST);
            }
        }
        // SAFETY: submit a fence after this frame's buffer references. Earlier
        // contexts use separately owned buffers; the driver may still serialize
        // shared atlas/arena updates. No GL completion wait in this path.
        let fence = unsafe { gl.fence_sync(glow::SYNC_GPU_COMMANDS_COMPLETE, 0)? };
        self.flight.push(Flight { fence, serial });
        unsafe {
            gl.flush();
        }
        // SAFETY: read the status of this thread's current GL context.
        if unsafe { gl.get_error() } != glow::NO_ERROR {
            return Err("OpenGL reported a render error".into());
        }
        #[cfg(test)]
        let as32 = |n: usize| n.try_into().unwrap_or(u32::MAX);
        Ok(Some(DrawOutcome {
            image_upload_pending: images.pending,
            deferred_at: images.deferred_at,
            #[cfg(test)]
            image_upload_bytes: images.bytes,
            #[cfg(test)]
            atlas_bytes,
            #[cfg(test)]
            stats: RenderStats {
                draw_calls: calls,
                images: images.draws,
                images_missing: images.missing,
                instances: as32(self.refs.len()),
                index_bytes: as32(refs.len()),
                slot_bytes: as32(scopes.len()),
                atlas_bytes: as32(atlas_bytes),
                ..RenderStats::default()
            },
        }))
    }

    /// Read before swap on the GL thread. GL starts at the bottom left.
    pub(super) fn capture_bgra(&self) -> Result<Vec<u8>, String> {
        let bytes = capture_bytes((self.width, self.height)).ok_or("capture over its limit")?;
        #[allow(clippy::cast_sign_loss)] // configured drawable dimensions are 1..=MAX_SIDE
        let (stride, rows) = (self.width as usize * 4, self.height as usize);
        let mut pixels = vec![0; bytes];
        self.read_pixels(glow::BGRA, &mut pixels)?;
        let (top, bottom) = pixels.split_at_mut(stride * (rows / 2));
        for (a, b) in top
            .chunks_exact_mut(stride)
            .zip(bottom.rchunks_exact_mut(stride))
        {
            a.swap_with_slice(b);
        }
        Ok(pixels)
    }

    #[cfg(test)]
    pub(super) fn read_rgba(&self, out: &mut [u8]) -> Result<(), String> {
        self.read_pixels(glow::RGBA, out)
    }

    fn read_pixels(&self, format: u32, out: &mut [u8]) -> Result<(), String> {
        #[allow(clippy::cast_sign_loss)] // dimensions belong to an initialized drawable
        if out.len() != self.width as usize * self.height as usize * 4 {
            return Err("wrong readback length".into());
        }
        self.context.make_current()?;
        // SAFETY: exact output size; context and bounded pbuffer are current.
        unsafe {
            self.context.gl.read_pixels(
                0,
                0,
                self.width,
                self.height,
                format,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(out)),
            );
            if self.context.gl.get_error() != glow::NO_ERROR {
                return Err("OpenGL readback failed".into());
            }
        }
        Ok(())
    }
}

// x, y, width and height from the bottom left, where GL starts.
fn gl_rect(area: Area, drawable_height: i32) -> [i32; 4] {
    let (width, height) = area.size();
    let [x, top, width, height] = [area.left, area.top, width, height]
        .map(|side| i32::try_from(side).expect("inside the drawable"));
    [x, drawable_height - top - height, width, height]
}

fn over_viewport((w, h): (i32, i32), (max_w, max_h): (i32, i32)) -> String {
    format!("a {w}x{h} pixel window is over this driver's {max_w}x{max_h} viewport limit")
}

pub(super) fn program(
    gl: &glow::Context,
    vertex: &str,
    fragment: &str,
) -> Result<glow::Program, String> {
    // SAFETY: tied to the current dedicated diagnostic context. That owner
    // tears down all GL names when it is dropped after a failed init.
    unsafe {
        let program = gl.create_program()?;
        for (kind, source) in [
            (glow::VERTEX_SHADER, vertex),
            (glow::FRAGMENT_SHADER, fragment),
        ] {
            let shader = gl.create_shader(kind)?;
            gl.shader_source(shader, source);
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                return Err(gl.get_shader_info_log(shader));
            }
            gl.attach_shader(program, shader);
            gl.delete_shader(shader);
        }
        gl.link_program(program);
        if !gl.get_program_link_status(program) {
            return Err(gl.get_program_info_log(program));
        }
        Ok(program)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use crate::geom::{Point, Rect, Scale, Size};
    use crate::image::{ImageDraw, ImageKey};

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn clipped_round_segments_match_point_distance_oracle() {
        let blocks = Arc::new(RetainedBlocks::default());
        let atlas = Atlas::default();
        let arena = Arena::new(blocks.clone(), 256);
        let mut renderer = RetainedGl::new(blocks, arena, atlas, 64, 48).unwrap();
        let mut frame = Frame::new();
        let palette = Palette::default();
        for (from, to, clip) in [
            ((22.0, 17.0), (3.0, 3.0), Rect::new(6.25, 4.75, 17.0, 12.0)),
            ((8.75, 10.5), (8.75, 10.5), Rect::default()),
            ((2.25, 9.75), (24.0, 9.75), Rect::default()),
            ((11.5, 19.0), (11.5, 2.0), Rect::default()),
        ] {
            frame.begin(
                Size { w: 32.0, h: 24.0 },
                Scale(2.0),
                Rgba::hex(0x0000_00ff),
            );
            let slot = frame.slot(Slot::new(Point::new(1.75, 0.75), clip, 0.75));
            frame.over(
                Instance::segment(
                    Point::new(from.0, from.1),
                    Point::new(to.0, to.1),
                    3.25,
                    Rgba::hex(0xff00_00ff).into(),
                ),
                slot,
            );
            renderer.draw(&frame, &palette).unwrap();
            let mut pixels = [0; 64 * 48 * 4];
            renderer.read_rgba(&mut pixels).unwrap();

            // Independent oracle: project the sample onto the (short)
            // line segment then check the distance to that closest point.
            let (ax, ay) = (from.0 * 2.0 + 4.0, from.1 * 2.0 + 2.0);
            let (dx, dy) = ((to.0 - from.0) * 2.0, (to.1 - from.1) * 2.0);
            let length_squared = dx * dx + dy * dy;
            let mut covered = 0;
            for row in 0_u16..48 {
                for col in 0_u16..64 {
                    let (x, y) = (f32::from(col) + 0.5, f32::from(row) + 0.5);
                    let t = if length_squared == 0.0 {
                        0.0
                    } else {
                        (((x - ax) * dx + (y - ay) * dy) / length_squared).clamp(0.0, 1.0)
                    };
                    let distance = (x - (ax + t * dx)).hypot(y - (ay + t * dy));
                    let mut coverage = (3.75 - distance).clamp(0.0, 1.0);
                    if clip.w > 0.0
                        && (x < clip.x * 2.0
                            || x >= (clip.x + clip.w) * 2.0
                            || y < clip.y * 2.0
                            || y >= (clip.y + clip.h) * 2.0)
                    {
                        coverage = 0.0;
                    }
                    let at = usize::from((47 - row) * 64 + col) * 4;
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    // rounded, clamped coverage fits in one byte
                    let expected = (coverage * 0.75 * 255.0).round() as u8;
                    assert!(
                        pixels[at].abs_diff(expected) <= 1,
                        "{row},{col} {from:?}->{to:?}"
                    );
                    assert_eq!(&pixels[at + 1..at + 4], &[0, 0, 255]);
                    covered += usize::from(expected > 0);
                }
            }
            assert!(covered > 25);
        }
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn saturated_draw_submits_only_after_a_slot_retires() {
        let blocks = Arc::new(RetainedBlocks::default());
        let atlas = Atlas::default();
        let arena = Arena::new(blocks.clone(), 256);
        let mut renderer = RetainedGl::new(blocks, arena.clone(), atlas, 16, 16).unwrap();
        let domains = [
            Rgba::hex(0x1100_00ff),
            Rgba::hex(0x0022_00ff),
            Rgba::hex(0x0000_33ff),
        ];
        let mut frame = Frame::new();
        let palette = Palette::default();
        for (i, color) in domains.into_iter().enumerate() {
            if i < 2 {
                for _ in 0..crate::arena::COLLECT_BATCH {
                    drop(arena.upload(&[Instance::default()]));
                }
            }
            frame.begin(Size { w: 16.0, h: 16.0 }, Scale(1.0), color);
            let submitted = renderer.try_draw(&frame, &palette).unwrap();
            assert_eq!(submitted.is_some(), i < 2, "step {i}");
        }
        assert_eq!(renderer.in_flight(), 2);
        let reports = renderer.finish_pending().unwrap();
        assert_eq!(reports, [Some(1), Some(2)]);
        // both fences retired in one poll. the second batch belongs to the worker.
        arena.wait_for_reclaims();
        let counts = arena.reclaim_stats();
        assert_eq!((counts.frame_reclaims, counts.worker_reclaims), (256, 256));
        assert_eq!(renderer.in_flight(), 0);
        assert!(renderer.try_draw(&frame, &palette).unwrap().is_some());
        let reports = renderer.finish_pending().unwrap();
        assert_eq!(reports, [Some(3), None]);
        let mut pixels = [0u8; 16 * 16 * 4];
        renderer.read_rgba(&mut pixels).unwrap();
        assert!(
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| *pixel == [0, 0, 0x33, 0xff])
        );
    }

    #[test]
    fn captures_are_bounded_by_bytes_not_by_sides() {
        assert_eq!(capture_bytes((5120, 1440)), Some(5120 * 1440 * 4));
        assert_eq!(capture_bytes((7680, 2160)), Some(7680 * 2160 * 4));
        assert_eq!(capture_bytes((4096, 4096)), Some(MAX_CAPTURE_BYTES));
        assert_eq!(capture_bytes((MAX_SIDE, 1)), Some(65_532));
        for size in [(4097, 4096), (MAX_SIDE, MAX_SIDE), (i32::MAX, i32::MAX)] {
            assert_eq!(capture_bytes(size), None, "{size:?}");
        }
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn a_drawable_over_the_viewport_limit_is_an_error() {
        let blocks = Arc::new(RetainedBlocks::default());
        let arena = Arena::new(blocks.clone(), 256);
        let mut renderer = RetainedGl::new(blocks, arena, Atlas::default(), 64, 48).unwrap();
        let mut reported = [0; 2];
        let gl = &renderer.context.gl;
        // SAFETY: the new renderer left its context current on this thread.
        unsafe { gl.get_parameter_i32_slice(glow::MAX_VIEWPORT_DIMS, &mut reported) };
        let [w, h] = reported.map(|side| side.min(MAX_SIDE));
        assert_eq!(renderer.max_drawable(), (w, h));
        renderer.max_drawable = (600, 500);
        assert_eq!(renderer.configure((600, 500)), Ok(()));
        for size in [(601, 48), (64, 501)] {
            let error = renderer.configure(size).unwrap_err();
            assert!(error.contains("600x500 viewport limit"), "{error}");
        }
        assert_eq!((renderer.width, renderer.height), (600, 500));
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn a_resize_without_a_swap_fills_the_new_drawable() {
        // the worker discards a finished frame when a resize overtakes it.
        // a window manager can also resize before the first frame.
        for discarded in [true, false] {
            let blocks = Arc::new(RetainedBlocks::default());
            let arena = Arena::new(blocks.clone(), 256);
            let mut renderer = RetainedGl::new(blocks, arena, Atlas::default(), 64, 48).unwrap();
            let mut frame = Frame::new();
            let palette = Palette::default();
            if discarded {
                frame.begin(Size::new(64.0, 48.0), Scale(1.0), Rgba::hex(0x1100_00ff));
                renderer.draw(&frame, &palette).unwrap();
            }

            let window = renderer.test_window.as_ref().unwrap();
            window.set_window_size((480, 400));
            assert_eq!(window.dimensions().pixels, (480, 400));
            renderer.configure((480, 400)).unwrap();
            frame.begin(Size::new(480.0, 400.0), Scale(1.0), Rgba::hex(0x573d_25ff));
            renderer.draw(&frame, &palette).unwrap();
            let mut pixels = vec![0; 480 * 400 * 4];
            renderer.read_rgba(&mut pixels).unwrap();
            let stale = pixels
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|&&pixel| pixel != [0x57, 0x3d, 0x25, 0xff])
                .count();
            assert_eq!(stale, 0, "pixels outside the drawn buffer, {discarded}");
        }
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn clipped_content_survives_a_height_the_renderer_never_saw() {
        // the window grows and shrinks again while the worker still draws
        // the first size. binding again without a read lost both kinds.
        const RED: [u8; 4] = [255, 0, 0, 255];
        for image in [true, false] {
            let blocks = Arc::new(RetainedBlocks::default());
            let arena = Arena::new(blocks.clone(), 256);
            let store = ImageStore::new();
            store.insert_rgba(ImageKey(1), 1, 1, RED.to_vec()).unwrap();
            let mut renderer = RetainedGl::new(blocks, arena, Atlas::default(), 480, 400)
                .unwrap()
                .with_images(store);
            let band = Rect::new(10.0, 340.0, 460.0, 40.0);
            let mut frame = Frame::new();
            frame.begin(Size::new(480.0, 400.0), Scale(1.0), Rgba::hex(0x0000_00ff));
            let slot = frame.slot(Slot::new(Point::default(), band, 1.0));
            if image {
                frame.image(ImageDraw::new(band, ImageKey(1)), slot);
            } else {
                let (from, to) = (Point::new(0.0, 360.0), Point::new(480.0, 360.0));
                let red = Rgba::hex(0xff00_00ff).into();
                frame.over(Instance::segment(from, to, 60.0, red), slot);
            }
            for height in [470, 400] {
                let window = renderer.test_window.as_ref().unwrap();
                window.set_window_size((480, height));
                assert_eq!(window.dimensions().pixels, (480, height));
                renderer.draw(&frame, &Palette::default()).unwrap();
            }
            let mut pixels = vec![0; 480 * 400 * 4];
            renderer.read_rgba(&mut pixels).unwrap();
            for (at, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
                let inside = (10..470).contains(&(at % 480)) && (20..60).contains(&(at / 480));
                let want = if inside { RED } else { [0, 0, 0, 255] };
                assert_eq!(*pixel, want, "image {image}, pixel {at}");
            }
        }
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn first_text_only_frame_releases_previous_oversize_attachment() {
        let blocks = Arc::new(RetainedBlocks::default());
        let arena = Arena::new(blocks.clone(), 256);
        let store = ImageStore::new();
        let mut renderer = RetainedGl::new(blocks, arena, Atlas::default(), 16, 16)
            .unwrap()
            .with_images(store.clone());
        let size = Size::new(16.0, 16.0);
        let mut frame = Frame::new();
        let clear = Rgba::hex(0x0000_00ff);
        frame.begin(size, Scale(1.0), clear);
        renderer.draw(&frame, &Palette::default()).unwrap();
        assert!(
            renderer.images.is_none(),
            "empty frame must not initialize the image pipeline"
        );
        let key = ImageKey(0x1443);
        let bytes = 4096 * 2049 * 4;
        store
            .insert_rgba(key, 4096, 2049, vec![255; bytes])
            .unwrap();
        let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
        frame.image(ImageDraw::new(Rect::new(0.0, 0.0, 8.0, 8.0), key), slot);
        renderer.draw(&frame, &Palette::default()).unwrap();
        assert_eq!(
            renderer.allocated_image_bytes(),
            bytes,
            "a visible image may exceed the GPU cache budget"
        );
        store.remove(key);
        assert_eq!(
            store.stats().live_bytes,
            bytes as u64,
            "the resolved frame still owns pixels"
        );
        frame.begin(size, Scale(1.0), clear);
        renderer.draw(&frame, &Palette::default()).unwrap();
        assert_eq!(
            store.stats().live_bytes,
            0,
            "a text frame must release resolved pixels"
        );
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    #[allow(clippy::too_many_lines)] // upload, layering, and reuse checks share one renderer and its cache
    fn image_upload_is_bounded_preserves_layer_order_and_reuses_texture() {
        use crate::atlas::GlyphKey;
        use crate::chunk::ChunkBuilder;
        use crate::text::FontId;

        let blocks = Arc::new(RetainedBlocks::default());
        let arena = Arena::new(blocks.clone(), 256);
        let atlas = Atlas::default();
        let store = ImageStore::new();
        let key = ImageKey(0x1442);
        let mut rgba = Vec::with_capacity(512 * 384 * 4);
        for y in 0..384 {
            let pixel = if y < 192 {
                [255, 0, 0, 128]
            } else {
                [255, 255, 0, 128]
            };
            for _ in 0..512 {
                rgba.extend_from_slice(&pixel);
            }
        }
        store.insert_rgba(key, 512, 384, rgba).unwrap();
        let glyph = atlas.glyph(
            GlyphKey {
                font: FontId(0),
                glyph: 77,
                size_q: 16,
                subpixel: 0,
            },
            &mut |b| {
                b.width = 2;
                b.height = 2;
                b.data.resize(4, 255);
            },
        );
        let mut renderer = RetainedGl::new(blocks, arena.clone(), atlas, 64, 48)
            .unwrap()
            .with_images(store.clone());
        let size = Size::new(64.0, 48.0);
        let mut frame = Frame::new();
        let c = |n| Rgba::hex(n);
        frame.begin(size, Scale(1.0), c(0x0000_00ff));
        let normal = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
        let clipped = frame.slot(Slot::new(
            Point::new(3.0, 4.0),
            Rect::new(10.0, 8.0, 40.0, 32.0),
            1.0,
        ));
        let mut builder = ChunkBuilder::new();
        builder.back(Instance::quad(
            Rect::new(0.0, 0.0, 64.0, 48.0),
            c(0x0000_ffff).into(),
        ));
        builder.fore(Instance::glyph(
            Rect::new(22.0, 13.0, 2.0, 2.0),
            glyph,
            c(0xffff_ffff).into(),
        ));
        let chunk = builder.finish(size, &arena);
        frame.draw(&chunk, normal);
        frame.image(
            ImageDraw::new(Rect::new(0.0, 0.0, 40.0, 32.0), key).radius(5.0),
            clipped,
        );
        frame.mid(
            Instance::quad(Rect::new(16.0, 10.0, 8.0, 8.0), c(0x00ff_00ff).into()),
            normal,
        );
        frame.layer();
        frame.image(
            ImageDraw::new(Rect::new(18.0, 20.0, 14.0, 8.0), key)
                .source(Rect::new(0.0, 0.0, 1.0, 0.25)),
            normal,
        );

        let palette = Palette::default();
        let (pending, t) = renderer.draw(&frame, &palette).unwrap();
        assert_eq!(pending.images, 0);
        assert_eq!(pending.images_missing, 2);
        assert!(t.image_upload_pending);
        assert_eq!(t.image_upload_bytes, 512 * 1024);
        let (drawn, t) = renderer.draw(&frame, &palette).unwrap();
        assert_eq!(drawn.images, 2);
        assert_eq!(drawn.images_missing, 0);
        assert_eq!(t.image_upload_bytes, 512 * 128 * 4);
        assert!(!t.image_upload_pending);
        let (_, t) = renderer.draw(&frame, &palette).unwrap();
        assert_eq!(t.image_upload_bytes, 0);
        assert_eq!(renderer.allocated_image_bytes(), 512 * 384 * 4);
        let mut pixels = [0u8; 64 * 48 * 4];
        renderer.read_rgba(&mut pixels).unwrap();
        for (x, y, want) in [
            (8, 12, [0, 0, 255, 255]),
            (12, 13, [128, 0, 127, 255]),
            (35, 30, [128, 128, 127, 255]),
            (17, 12, [0, 255, 0, 255]),
            (22, 13, [255, 255, 255, 255]),
            (38, 22, [128, 128, 127, 255]),
            (24, 24, [192, 64, 63, 255]),
        ] {
            let at = ((47 - y) * 64 + x) * 4;
            let got = &pixels[at..at + 4];
            assert!(
                got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 1),
                "{x},{y}: {got:?} != {want:?}"
            );
        }
    }

    const THUMBNAIL: ImageKey = ImageKey(1);
    const FULL_IMAGE: ImageKey = ImageKey(65);
    const RED: [u8; 4] = [255, 0, 0, 255];
    const GREEN: [u8; 4] = [0, 255, 0, 255];
    const WHITE: [u8; 4] = [255; 4];
    const CLEAR: [u8; 4] = [0, 0, 0, 255];
    const PREVIEW: Rect = Rect::new(8.0, 8.0, 48.0, 32.0);
    const EXTRA: Rect = Rect::new(1.0, 1.0, 4.0, 4.0);

    fn draw_images(frame: &mut Frame, images: impl IntoIterator<Item = ImageDraw>) {
        let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
        for image in images {
            frame.image(image, slot);
        }
    }

    fn preview_frame() -> Frame {
        let mut frame = Frame::new();
        frame.begin(Size::new(64.0, 48.0), Scale(1.0), Rgba::hex(0x0000_00ff));
        frame
    }

    fn warm_thumbnail_cache() -> (RetainedGl, ImageStore) {
        let blocks = Arc::new(RetainedBlocks::default());
        let arena = Arena::new(blocks.clone(), 256);
        let store = ImageStore::new();
        let mut renderer = RetainedGl::new(blocks, arena, Atlas::default(), 64, 48)
            .unwrap()
            .with_images(store.clone());
        // Warm the oldest texture first, then fill the 64-entry cache.
        for key in (1..=64).map(ImageKey) {
            let color = if key == THUMBNAIL { RED } else { WHITE };
            store.insert_rgba(key, 1, 1, color.to_vec()).unwrap();
            let mut frame = preview_frame();
            draw_images(&mut frame, [ImageDraw::new(PREVIEW, key)]);
            let (_, t) = renderer.draw(&frame, &Palette::default()).unwrap();
            assert_eq!(t.image_upload_bytes, 4);
        }
        assert_eq!(renderer.allocated_image_bytes(), 64 * 4);
        store
            .insert_rgba(FULL_IMAGE, 512, 384, GREEN.repeat(512 * 384))
            .unwrap();
        (renderer, store)
    }

    fn preview_pixel(renderer: &RetainedGl) -> [u8; 4] {
        let mut pixels = [0; 64 * 48 * 4];
        renderer.read_rgba(&mut pixels).unwrap();
        pixels.as_chunks::<4>().0[24 * 64 + 32]
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn sliced_upload_preserves_thumbnail_across_layers() {
        for earlier_cold_draw in [true, false] {
            let (mut renderer, store) = warm_thumbnail_cache();
            let mut frame = preview_frame();
            if earlier_cold_draw {
                let key = ImageKey(66);
                store.insert_rgba(key, 1, 1, RED.to_vec()).unwrap();
                draw_images(&mut frame, [ImageDraw::new(EXTRA, key)]);
                frame.layer();
            }
            draw_images(
                &mut frame,
                [ImageDraw::new(PREVIEW, FULL_IMAGE).fallback(THUMBNAIL)],
            );
            let palette = Palette::default();
            let (_, first) = renderer.draw(&frame, &palette).unwrap();
            let first_pixel = preview_pixel(&renderer);
            let (_, next) = renderer.draw(&frame, &palette).unwrap();
            let next_pixel = preview_pixel(&renderer);

            // The earlier draw uses four bytes, leaving room for one fewer row.
            let extra_row = usize::from(earlier_cold_draw) * 512 * 4;
            let extra_bytes = usize::from(earlier_cold_draw) * 4;
            assert_eq!(
                first.image_upload_bytes,
                512 * 1024 - extra_row + extra_bytes
            );
            assert_eq!(next.image_upload_bytes, 256 * 1024 + extra_row);
            assert!(first.image_upload_pending);
            assert!(!next.image_upload_pending);
            assert_eq!(
                [first_pixel, next_pixel],
                [RED, GREEN],
                "earlier cold draw: {earlier_cold_draw}"
            );
        }
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn sliced_upload_waits_for_an_evictable_slot_without_retrying() {
        let (mut renderer, _) = warm_thumbnail_cache();
        let frame = |first_visible| {
            let mut frame = preview_frame();
            draw_images(
                &mut frame,
                (first_visible..=64).map(|n| ImageDraw::new(EXTRA, ImageKey(n))),
            );
            draw_images(
                &mut frame,
                [ImageDraw::new(PREVIEW, FULL_IMAGE).fallback(THUMBNAIL)],
            );
            frame
        };
        let palette = Palette::default();
        let (_, blocked) = renderer.draw(&frame(2), &palette).unwrap();
        assert_eq!(blocked.image_upload_bytes, 0);
        assert!(!blocked.image_upload_pending);
        assert_eq!(preview_pixel(&renderer), RED);

        let frame = frame(3);
        for (bytes, pending, pixel) in [(512 * 1024, true, RED), (256 * 1024, false, GREEN)] {
            let (_, t) = renderer.draw(&frame, &palette).unwrap();
            assert_eq!(t.image_upload_bytes, bytes);
            assert_eq!(t.image_upload_pending, pending);
            assert_eq!(preview_pixel(&renderer), pixel);
        }
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn visible_images_can_exceed_the_texture_budget() {
        const BUDGET: usize = 32 * 1024 * 1024;
        const LARGE: (usize, usize) = (3000, 2900);
        const HALF: (usize, usize) = (2048, 2100);
        let blocks = Arc::new(RetainedBlocks::default());
        let arena = Arena::new(blocks.clone(), 256);
        let store = ImageStore::new();
        let mut renderer = RetainedGl::new(blocks, arena, Atlas::default(), 64, 48)
            .unwrap()
            .with_images(store.clone());
        // one image over the budget, then two that only exceed it together.
        for (key, (w, h), color) in [(1, LARGE, GREEN), (2, HALF, RED), (3, HALF, WHITE)] {
            let (width, height) = (u32::try_from(w).unwrap(), u32::try_from(h).unwrap());
            store
                .insert_rgba(ImageKey(key), width, height, color.repeat(w * h))
                .unwrap();
        }
        let mut show = |images: &[ImageDraw]| {
            let mut frame = preview_frame();
            draw_images(&mut frame, images.iter().copied());
            for _ in 0..200 {
                let (stats, t) = renderer.draw(&frame, &Palette::default()).unwrap();
                assert!(t.image_upload_bytes <= 512 * 1024);
                if !t.image_upload_pending {
                    let mut pixels = [0; 64 * 48 * 4];
                    renderer.read_rgba(&mut pixels).unwrap();
                    let pixels = pixels.as_chunks::<4>().0;
                    return (
                        stats.images_missing,
                        [pixels[24 * 64 + 32], pixels[45 * 64 + 2]],
                        renderer.allocated_image_bytes(),
                    );
                }
            }
            panic!("the upload did not finish");
        };
        let large = show(&[ImageDraw::new(PREVIEW, ImageKey(1))]);
        assert_eq!(large, (0, [GREEN, CLEAR], LARGE.0 * LARGE.1 * 4));
        let both = show(&[
            ImageDraw::new(PREVIEW, ImageKey(2)),
            ImageDraw::new(EXTRA, ImageKey(3)),
        ]);
        assert_eq!(both, (0, [RED, WHITE], 2 * HALF.0 * HALF.1 * 4));
        // images out of view give their bytes back without a new upload.
        for (rest, corner) in [
            (&[ImageDraw::new(EXTRA, ImageKey(3))][..], WHITE),
            (&[], CLEAR),
        ] {
            show(&[ImageDraw::new(PREVIEW, ImageKey(1))]);
            show(rest);
            let (missing, pixels, bytes) = show(rest);
            assert_eq!((missing, pixels), (0, [CLEAR, corner]));
            assert!(bytes <= BUDGET, "{bytes}");
        }
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn refused_image_storage_is_released_and_not_retried_every_frame() {
        const LARGE: (usize, usize) = (3000, 2900);
        let blocks = Arc::new(RetainedBlocks::default());
        let arena = Arena::new(blocks.clone(), 256);
        let store = ImageStore::new();
        let mut renderer = RetainedGl::new(blocks, arena, Atlas::default(), 64, 48)
            .unwrap()
            .with_images(store.clone());
        for (key, (w, h), color) in [(1, LARGE, GREEN), (2, (4, 4), RED), (3, (4, 4), WHITE)] {
            let (width, height) = (u32::try_from(w).unwrap(), u32::try_from(h).unwrap());
            store
                .insert_rgba(ImageKey(key), width, height, color.repeat(w * h))
                .unwrap();
        }
        let preview = |key| ImageDraw::new(PREVIEW, ImageKey(key));
        let extra = |key| ImageDraw::new(EXTRA, ImageKey(key));
        // images missing, pixels under both rectangles, textures opened.
        let show = |renderer: &mut RetainedGl, images: &[ImageDraw]| {
            let mut frame = preview_frame();
            draw_images(&mut frame, images.iter().copied());
            for _ in 0..200 {
                let (stats, t) = renderer.draw(&frame, &Palette::default())?;
                if !t.image_upload_pending {
                    let mut pixels = [0; 64 * 48 * 4];
                    renderer.read_rgba(&mut pixels)?;
                    let pixels = pixels.as_chunks::<4>().0;
                    let opened = &renderer.images.as_mut().unwrap().faults().opened;
                    return Ok::<_, String>((
                        stats.images_missing,
                        [pixels[24 * 64 + 32], pixels[45 * 64 + 2]],
                        opened.len(),
                    ));
                }
            }
            panic!("the upload did not finish");
        };
        let refuse = |renderer: &mut RetainedGl, error| {
            renderer.images.as_mut().unwrap().faults().error = error;
        };
        let last_is_live = |renderer: &mut RetainedGl| {
            let name = *renderer
                .images
                .as_mut()
                .unwrap()
                .faults()
                .opened
                .last()
                .unwrap();
            // SAFETY: the draw left this thread's context current.
            unsafe { renderer.context.gl.is_texture(name) }
        };

        let large = show(&mut renderer, &[preview(1)]);
        assert_eq!(large, Ok((0, [GREEN, CLEAR], 1)));
        // an image within the budget can be refused too.
        refuse(&mut renderer, Some(glow::OUT_OF_MEMORY));
        for _ in 0..3 {
            let refused = show(&mut renderer, &[preview(1), extra(2)]);
            assert_eq!(refused, Ok((1, [GREEN, CLEAR], 2)));
            assert!(!last_is_live(&mut renderer));
            assert_eq!(renderer.allocated_image_bytes(), LARGE.0 * LARGE.1 * 4);
        }
        // other images still load, and do not ask for the refused one.
        refuse(&mut renderer, None);
        let other = [preview(1), extra(2), ImageDraw::new(PREVIEW, ImageKey(3))];
        assert_eq!(show(&mut renderer, &other), Ok((1, [WHITE, CLEAR], 3)));
        assert!(last_is_live(&mut renderer));
        // the large texture leaves view and gives its memory back.
        assert_eq!(show(&mut renderer, &[extra(2)]), Ok((0, [CLEAR, RED], 4)));

        // leaving view also ends a refusal, even with nothing evicted.
        store
            .insert_rgba(ImageKey(4), 4, 4, GREEN.repeat(16))
            .unwrap();
        refuse(&mut renderer, Some(glow::OUT_OF_MEMORY));
        assert_eq!(show(&mut renderer, &[extra(4)]), Ok((1, [CLEAR; 2], 5)));
        show(&mut renderer, &[extra(2)]).unwrap();
        refuse(&mut renderer, None);
        assert_eq!(show(&mut renderer, &[extra(4)]), Ok((0, [CLEAR, GREEN], 6)));

        // no other storage error may leak the name.
        store
            .insert_rgba(ImageKey(5), 4, 4, WHITE.repeat(16))
            .unwrap();
        refuse(&mut renderer, Some(glow::INVALID_VALUE));
        let error = show(&mut renderer, &[extra(5)]).unwrap_err();
        assert_eq!(error, "image texture storage: GL error 0x501");
        assert!(!last_is_live(&mut renderer));
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn an_earlier_gl_error_is_not_blamed_on_an_image() {
        let blocks = Arc::new(RetainedBlocks::default());
        let arena = Arena::new(blocks.clone(), 256);
        let store = ImageStore::new();
        let mut renderer = RetainedGl::new(blocks, arena, Atlas::default(), 64, 48)
            .unwrap()
            .with_images(store.clone());
        store.insert_rgba(ImageKey(1), 1, 1, RED.to_vec()).unwrap();
        renderer
            .draw(&preview_frame(), &Palette::default())
            .unwrap();
        // SAFETY: the draw left this thread's context current. an unknown
        // capability only records GL_INVALID_ENUM.
        unsafe { renderer.context.gl.enable(0xffff) };
        let mut frame = preview_frame();
        draw_images(&mut frame, [ImageDraw::new(PREVIEW, ImageKey(1))]);
        let result = renderer.draw(&frame, &Palette::default());
        assert_eq!(
            result.err().as_deref(),
            Some("GL error 0x500 before an image texture")
        );
        assert_eq!(renderer.images.as_mut().unwrap().faults().opened.len(), 0);
        assert_eq!(renderer.allocated_image_bytes(), 0);
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn only_current_needed_thumbnail_is_protected() {
        for primary_ready in [false, true] {
            let (mut renderer, store) = warm_thumbnail_cache();
            let mut frame = preview_frame();
            let fillers = (2..=64).map(|n| ImageDraw::new(EXTRA, ImageKey(n)));
            if primary_ready {
                draw_images(&mut frame, fillers.skip(1));
                draw_images(
                    &mut frame,
                    [ImageDraw::new(PREVIEW, ImageKey(2)).fallback(THUMBNAIL)],
                );
                draw_images(&mut frame, [ImageDraw::new(EXTRA, FULL_IMAGE)]);
            } else {
                // the old texture remains resident but no longer resolves under this key
                store
                    .insert_rgba(THUMBNAIL, 1, 1, vec![0, 0, 255, 255])
                    .unwrap();
                draw_images(&mut frame, fillers);
                draw_images(
                    &mut frame,
                    [ImageDraw::new(PREVIEW, FULL_IMAGE).fallback(THUMBNAIL)],
                );
            }
            let (_, t) = renderer.draw(&frame, &Palette::default()).unwrap();
            assert_eq!(
                t.image_upload_bytes,
                512 * 1024,
                "the obsolete thumbnail is the only evictable texture"
            );
            assert_eq!(
                preview_pixel(&renderer),
                if primary_ready { WHITE } else { CLEAR }
            );
        }
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn unused_thumbnail_remains_evictable_in_the_store() {
        use crate::image::{Budgets, ImageState, Pixels};

        let blocks = Arc::new(RetainedBlocks::default());
        let arena = Arena::new(blocks.clone(), 256);
        let store = ImageStore::new();
        let mut renderer = RetainedGl::new(blocks, arena, Atlas::default(), 64, 48)
            .unwrap()
            .with_images(store.clone());
        store.request(THUMBNAIL, |_| Pixels::from_straight(1, 1, RED.to_vec()));
        assert!(store.wait_idle(Duration::from_secs(10)));
        store.insert_rgba(FULL_IMAGE, 1, 1, GREEN.to_vec()).unwrap();

        let palette = Palette::default();
        let mut frame = preview_frame();
        draw_images(&mut frame, [ImageDraw::new(PREVIEW, THUMBNAIL)]);
        renderer.draw(&frame, &palette).unwrap();
        assert_eq!(preview_pixel(&renderer), RED);
        renderer.draw(&preview_frame(), &palette).unwrap();

        let mut frame = preview_frame();
        draw_images(
            &mut frame,
            [ImageDraw::new(PREVIEW, FULL_IMAGE).fallback(THUMBNAIL)],
        );
        renderer.draw(&frame, &palette).unwrap();
        assert_eq!(preview_pixel(&renderer), GREEN);
        store.set_budgets(Budgets {
            textures: 4,
            ..Budgets::default()
        });
        assert!(
            !matches!(store.peek(THUMBNAIL), ImageState::Ready(_)),
            "an unused fallback must not gain store recency from the prepass"
        );
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn color_bitmaps_ignore_the_paint_but_not_the_slot_opacity() {
        let atlas = Atlas::default();
        let blocks = Arc::new(RetainedBlocks::default());
        let arena = Arena::new(blocks.clone(), 256);
        let mut renderer = RetainedGl::new(blocks, arena, atlas.clone(), 64, 16).unwrap();
        let red = atlas.image(8, 8, &RED.repeat(64));
        let mut frame = Frame::new();
        frame.begin(Size::new(64.0, 16.0), Scale(1.0), Rgba::hex(0x0000_00ff));
        let full = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
        let half = frame.slot(Slot::new(Point::default(), Rect::default(), 0.5));
        for (x, paint, slot) in [
            (0.0, 0x00ff_00ff, full),
            (8.0, 0x00ff_0080, full),
            (16.0, 0x00ff_0000, full),
            (24.0, 0x00ff_0080, half),
        ] {
            let paint = Rgba::hex(paint).into();
            let rect = Rect::new(x, 0.0, 8.0, 8.0);
            frame.mid(Instance::glyph(rect, red, paint).color_bitmap(), slot);
            let rect = Rect::new(x + 32.0, 0.0, 8.0, 8.0);
            frame.mid(Instance::image_glyph(rect, red, paint).color_bitmap(), slot);
        }
        renderer.draw(&frame, &Palette::default()).unwrap();
        let mut pixels = [0; 64 * 16 * 4];
        renderer.read_rgba(&mut pixels).unwrap();
        let row = &pixels.as_chunks::<4>().0[12 * 64..];
        let reds: Vec<u8> = (0..8).map(|i| row[i * 8 + 4][0]).collect();
        let want = [255, 255, 255, 128, 255, 255, 255, 128];
        assert!(
            reds.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 1),
            "{reds:?} != {want:?}"
        );
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn masks_take_the_paint_beside_bitmaps_that_ignore_it() {
        use crate::atlas::GlyphKey;
        use crate::color::{Paint, PaletteIndex};
        use crate::text::FontId;

        const GROUND: [u8; 4] = [0x40, 0x20, 0x60, 0xff];
        // premultiplied, translucent and unlike either paint.
        const TEXEL: [u8; 4] = [90, 30, 60, 120];
        const LITERAL: [u8; 4] = [0x30, 0x80, 0xc0, 0xa0];
        const INDEXED: [u8; 4] = [200, 100, 50, 192];
        let unit = |color: [u8; 4]| color.map(|c| f32::from(c) / 255.0);
        let color = |[r, g, b, a]: [u8; 4]| Rgba::new(r, g, b, a);

        let atlas = Atlas::default();
        let mask = |id, coverage| {
            let key = GlyphKey {
                font: FontId(0),
                glyph: id,
                size_q: 32,
                subpixel: 0,
            };
            atlas.glyph(key, &mut |b| {
                (b.width, b.height) = (8, 8);
                b.data.resize(64, coverage);
            })
        };
        // the source of a mask is its coverage. a bitmap has its own.
        let sources = [
            (mask(1, 255), Some(255_u8)),
            (mask(2, 128), Some(128)),
            (atlas.image(8, 8, &TEXEL.repeat(64)), None),
        ];
        let mut palette = Palette::default();
        palette.set(PaletteIndex(7), color(INDEXED));
        let paints: [(Paint, [f32; 4]); 2] = [(color(LITERAL).into(), unit(LITERAL)), {
            let [r, g, b, a] = unit(INDEXED);
            let paint = Paint::Indexed {
                index: PaletteIndex(7),
                alpha: 128,
            };
            (paint, [r, g, b, a * 128.0 / 255.0])
        }];

        let blocks = Arc::new(RetainedBlocks::default());
        let arena = Arena::new(blocks.clone(), 256);
        let mut renderer = RetainedGl::new(blocks, arena, atlas.clone(), 64, 24).unwrap();
        let mut frame = Frame::new();
        frame.begin(Size::new(64.0, 24.0), Scale(1.0), color(GROUND));
        let slots = [1.0, 0.5].map(|opacity| {
            let slot = Slot::new(Point::default(), Rect::default(), opacity);
            (frame.slot(slot), opacity)
        });
        let mut want = Vec::new();
        for (y, (source, coverage)) in [0.0, 8.0, 16.0].into_iter().zip(sources) {
            let mut x = 0.0;
            for filtered in [false, true] {
                for (paint, [r, g, b, a]) in paints {
                    for (slot, opacity) in slots {
                        let rect = Rect::new(x, y, 8.0, 8.0);
                        x += 8.0;
                        let item = if filtered {
                            Instance::image_glyph(rect, source, paint)
                        } else {
                            Instance::glyph(rect, source, paint)
                        };
                        let (item, texel) = match coverage {
                            Some(coverage) => {
                                let k = f32::from(coverage) / 255.0;
                                (item, [r * a, g * a, b * a, a].map(|c| c * k))
                            }
                            None => (item.color_bitmap(), unit(TEXEL)),
                        };
                        frame.mid(item, slot);
                        let ground = unit(GROUND);
                        let over: [f32; 4] = std::array::from_fn(|i| {
                            let below = ground[i] * (1.0 - texel[3] * opacity);
                            (texel[i] * opacity + below) * 255.0
                        });
                        want.push(over);
                    }
                }
            }
        }
        renderer.draw(&frame, &palette).unwrap();
        let mut pixels = [0; 64 * 24 * 4];
        renderer.read_rgba(&mut pixels).unwrap();
        // GL rows start at the bottom.
        let mut wrong = Vec::new();
        for (at, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
            let cell = (23 - at / 64) / 8 * 8 + at % 64 / 8;
            let near = |(&got, want): (&u8, f32)| (f32::from(got) - want).abs() <= 1.0;
            if !pixel.iter().zip(want[cell]).all(near) {
                wrong.push((cell, *pixel, want[cell]));
            }
        }
        wrong.dedup_by_key(|(cell, ..)| *cell);
        assert!(wrong.is_empty(), "cell, got, want: {wrong:?}");
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn mixed_atlas_pages_grow_without_reuploading_or_losing_old_pixels() {
        use crate::atlas::GlyphKey;
        let atlas = Atlas::with_page_limit(8, 3);
        let blocks = Arc::new(RetainedBlocks::default());
        let arena = Arena::new(blocks.clone(), crate::arena::DEFAULT_BLOCK_CAPACITY);
        let mut renderer = RetainedGl::new(blocks, arena, atlas.clone(), 48, 16).unwrap();
        let mask = |id, coverage| {
            atlas.glyph(
                GlyphKey {
                    font: crate::text::FontId(0),
                    glyph: id,
                    size_q: 32,
                    subpixel: 0,
                },
                &mut |b| {
                    b.width = 8;
                    b.height = 8;
                    b.data.resize(64, coverage);
                },
            )
        };
        let raw_color = |red, green, blue, alpha| [red, green, blue, alpha].repeat(64);
        let a = mask(1, 255);
        let red = atlas.image(8, 8, &raw_color(128, 0, 0, 128));
        let mut frame = Frame::new();
        let fg: crate::color::Paint = Rgba::hex(0xffff_ffff).into();
        let black = Rgba::hex(0x0000_00ff);
        let size = Size::new(48.0, 16.0);
        frame.begin(size, Scale(1.0), black);
        let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
        frame.mid(Instance::glyph(Rect::new(0.0, 0.0, 8.0, 8.0), a, fg), slot);
        frame.mid(
            Instance::image_glyph(Rect::new(8.0, 0.0, 8.0, 8.0), red, fg).color_bitmap(),
            slot,
        );
        let palette = Palette::default();
        let (_, t) = renderer.draw(&frame, &palette).unwrap();
        assert_eq!(t.atlas_bytes, 320);
        assert_eq!(renderer.glyph_pages.bytes(), 320);

        // Interleaved global page IDs, with independent array growth.
        let b = mask(2, 128);
        let blue = atlas.image(8, 8, &raw_color(0, 0, 255, 255));
        let green = atlas.image(8, 8, &raw_color(0, 255, 0, 255));
        frame.mid(Instance::glyph(Rect::new(16.0, 0.0, 8.0, 8.0), b, fg), slot);
        frame.mid(
            Instance::image_glyph(Rect::new(24.0, 0.0, 8.0, 8.0), blue, fg).color_bitmap(),
            slot,
        );
        frame.mid(
            Instance::image_glyph(Rect::new(32.0, 0.0, 16.0, 12.0), green, fg).color_bitmap(),
            slot,
        );
        let (_, t) = renderer.draw(&frame, &palette).unwrap();
        assert_eq!(t.atlas_bytes, 576);
        assert_eq!(renderer.glyph_pages.bytes(), 64 * (2 + 4 * 4));
        let (_, t) = renderer.draw(&frame, &palette).unwrap();
        assert_eq!(t.atlas_bytes, 0);

        let mut pixels = [0; 48 * 16 * 4];
        renderer.read_rgba(&mut pixels).unwrap();
        for (x, wanted) in [
            (3, [255, 255, 255, 255]),
            (11, [128, 0, 0, 255]),
            (19, [128, 128, 128, 255]),
            (27, [0, 0, 255, 255]),
            (45, [0, 255, 0, 255]),
        ] {
            let at = (12 * 48 + x) * 4;
            assert_eq!(&pixels[at..at + 4], &wanted, "x={x}");
        }
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn retired_draw_has_complete_pixels() {
        let atlas = Atlas::default();
        let blocks = Arc::new(RetainedBlocks::default());
        let arena = Arena::new(blocks.clone(), crate::arena::DEFAULT_BLOCK_CAPACITY);
        let mut renderer = RetainedGl::new(blocks, arena, atlas, 64, 48).unwrap();
        let mut frame = Frame::new();
        frame.begin(Size::new(64., 48.), Scale(1.), Rgba::hex(0x573d_25ff));
        renderer
            .try_draw(&frame, &Palette::default())
            .unwrap()
            .unwrap();
        assert_eq!(renderer.finish_pending().unwrap(), [Some(1), None]);
        assert_eq!(renderer.in_flight(), 0);
        let mut pixels = [0u8; 64 * 48 * 4];
        renderer.read_rgba(&mut pixels).unwrap();
        assert!(
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|px| *px == [0x57, 0x3d, 0x25, 0xff])
        );
    }

    /// Draws one scripted scene that changes a little or a lot at each step
    /// and returns what the window showed after each frame, with the count
    /// of frames that drew only a part and of those that drew nothing.
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::too_many_lines,
        reason = "small test values, and one script of changes"
    )]
    fn shown_after_each_change(seed: u32, partial: bool) -> (Vec<Vec<[u8; 3]>>, [usize; 2]) {
        use crate::atlas::GlyphKey;
        use crate::chunk::ChunkBuilder;
        use crate::text::FontId;

        const ROWS: usize = 8;
        let mut state = seed;
        let mut random = |below: u32| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 16) % below
        };
        let blocks = Arc::new(RetainedBlocks::default());
        let arena = Arena::new(blocks.clone(), 1024);
        let atlas = Atlas::default();
        let mut size = (440, 380);
        let mut renderer =
            RetainedGl::new(blocks, arena.clone(), atlas.clone(), size.0, size.1).unwrap();
        assert!(
            renderer.damage.is_some(),
            "Mesa has GLX_MESA_copy_sub_buffer"
        );
        if !partial {
            renderer.damage = None;
        }
        let build = |fill: u32| {
            let mut row = ChunkBuilder::new();
            row.back(Instance::quad(
                Rect::new(-3.5, 1.25, 390.0, 31.0),
                Rgba::hex(fill << 8 | 0xff).into(),
            ));
            for x in 0..12_u16 {
                // a new color often needs a glyph that is not uploaded yet.
                let key = GlyphKey {
                    font: FontId(0),
                    glyph: fill % 97 + u32::from(x),
                    size_q: 32,
                    subpixel: 0,
                };
                let slot = atlas.glyph(key, &mut |b| {
                    (b.width, b.height) = (9, 14);
                    b.data.resize(9 * 14, 90 + (fill % 160) as u8);
                });
                let rect = Rect::new(f32::from(x) * 11.5, 8.0, 9.0, 14.0);
                row.fore(Instance::glyph(rect, slot, Rgba::hex(0xffff_ffc0).into()));
            }
            row.finish(Size::new(380.0, 34.0), &arena)
        };
        let mut rows: Vec<_> = (0..ROWS as u32).map(|i| build(0x0010_2030 * i)).collect();
        let mut scroll = [0.0_f32; ROWS];
        let (mut caret, mut line, mut above) = (0.0, false, false);
        let mut palette = Palette::default();
        let (mut frames, mut parts, mut nothing) = (Vec::new(), 0, 0);
        for _ in 0..120 {
            for _ in 0..random(3) {
                let row = random(ROWS as u32) as usize;
                match random(11) {
                    0..=3 => caret = random(300) as f32 + 0.5,
                    4 | 5 => rows[row] = build(random(0x00ff_ffff)),
                    6 => scroll[row] = random(40) as f32 - 20.0,
                    7 => line = !line,
                    8 => above = !above,
                    9 => scroll = scroll.map(|y| y + 7.25),
                    _ => {
                        let gray = random(255) as u8;
                        let color = Rgba::new(gray, gray, 80, 255);
                        palette.set(crate::color::PaletteIndex(3), color);
                    }
                }
            }
            if random(16) == 0 {
                let grown = [430, 370].map(|side| side + random(60).cast_signed());
                size = (grown[0], grown[1]);
                let window = renderer.test_window.as_ref().unwrap();
                window.set_window_size(size);
                assert_eq!(window.dimensions().pixels, size);
                renderer.configure(size).unwrap();
            }
            let mut frame = Frame::new();
            let points = Size::new(size.0 as f32, size.1 as f32);
            frame.begin(points, Scale(1.0), Rgba::hex(0x2010_40ff));
            for (i, row) in rows.iter().enumerate() {
                let top = i as f32 * 40.0 + 6.0;
                let clip = Rect::new(8.25, top, 370.5, 36.0);
                let at = Point::new(14.0, top + scroll[i]);
                let slot = frame.slot(Slot::new(at, clip, 0.75));
                frame.draw(row, slot);
            }
            if above {
                frame.layer();
            }
            let free = frame.slot(Slot::new(Point::new(20.5, 10.0), Rect::default(), 1.0));
            let indexed = crate::color::Paint::Indexed {
                index: crate::color::PaletteIndex(3),
                alpha: 200,
            };
            frame.mid(
                Instance::quad(Rect::new(caret, 44.0, 2.0, 18.0), indexed),
                free,
            );
            if line {
                let clip = Rect::new(30.0, 200.0, 120.0, 60.0);
                let slot = frame.slot(Slot::new(Point::default(), clip, 1.0));
                let (from, to) = (Point::new(20.0, 190.0), Point::new(170.0, 270.0));
                let red = Rgba::hex(0xff30_20ff).into();
                frame.over(Instance::segment(from, to, 5.0, red), slot);
            }
            renderer.draw(&frame, &palette).unwrap();
            parts += usize::from(matches!(renderer.redraw, Redraw::Part(_)));
            nothing += usize::from(matches!(renderer.redraw, Redraw::Nothing));
            // the worker does not show a frame that a resize overtook.
            if random(8) != 0 {
                renderer.swap_window().unwrap();
                // the fourth byte is padding in a 24-bit window.
                let window = renderer.test_window.as_ref().unwrap();
                frames.push(
                    window
                        .shown()
                        .iter()
                        .map(|&[b, g, r, _]| [b, g, r])
                        .collect(),
                );
            }
        }
        (frames, [parts, nothing])
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn drawing_only_the_changes_shows_the_same_pixels() {
        for seed in 1..=4 {
            let (want, none) = shown_after_each_change(seed, false);
            let (got, [parts, nothing]) = shown_after_each_change(seed, true);
            assert_eq!(none, [0, 0]);
            assert!(parts > 15, "only {parts} frames drew a part, seed {seed}");
            assert!(nothing > 5, "only {nothing} drew nothing, seed {seed}");
            assert_eq!(got.len(), want.len());
            for (step, (got, want)) in got.iter().zip(&want).enumerate() {
                let wrong = got.iter().zip(want).filter(|(a, b)| a != b).count();
                assert_eq!(wrong, 0, "pixels after frame {step}, seed {seed}");
            }
        }
    }
}
