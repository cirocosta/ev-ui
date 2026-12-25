//! Standalone RGBA images. The graphics owner resolves already decoded
//! pixels, budgets immutable texture storage, and streams whole rows.
//! No decode, full-image clone or GL call runs in frame admission.

use glow::HasContext;

use crate::frame::Frame;
use crate::image::{FrameImages, Image, ImageState, ImageStore, ResolvedImage};

const MAX_TEXTURES: usize = 64;
// what the current frame draws stays even over this budget, as in the store.
const MAX_TEXTURE_BYTES: usize = 32 * 1024 * 1024;
const UPLOAD_PER_FRAME: usize = 512 * 1024;
const TEXTURE_OPENS_PER_FRAME: usize = 4;

pub(super) struct Images {
    resolved: FrameImages,
    textures: Textures,
    shader: Shader,
}

#[derive(Default)]
pub(super) struct ImageWork {
    pub draws: u32,
    pub missing: u32,
    pub deferred_at: Option<u64>,
    pub bytes: usize,
    /// A partial GPU upload can make progress in the next frame.
    pub pending: bool,
    budget: usize,
    opened: usize,
}

impl Images {
    pub(super) fn new(gl: &glow::Context) -> Result<Self, String> {
        Ok(Self {
            resolved: FrameImages::new(),
            textures: Textures::default(),
            shader: Shader::new(gl)?,
        })
    }

    pub(super) fn empty_frame(&mut self, gl: &glow::Context, store: Option<&ImageStore>) {
        self.resolved.begin_frame(store);
        self.textures.refused.clear();
        // no entry is protected for this frame, and no serial is this large.
        self.textures.trim(gl, u64::MAX);
    }

    pub(super) fn resolve(&mut self, store: Option<&ImageStore>, frame: &Frame) -> ImageWork {
        self.resolved.resolve(store, frame);
        ImageWork {
            missing: self.resolved.counts().1,
            deferred_at: self.resolved.deferred_at,
            budget: UPLOAD_PER_FRAME,
            ..ImageWork::default()
        }
    }

    /// Protect later-layer resources before drawing earlier layers.
    /// A cold image must not evict a ready one that this same frame
    /// intends to use. This also prevents re-upload thrashing when the
    /// visible set exceeds the cache's budget.
    pub(super) fn protect(&mut self, gl: &glow::Context, store: &ImageStore, serial: u64) {
        for item in self.resolved.all() {
            if let Some(entry) = self
                .textures
                .entries
                .iter_mut()
                .find(|e| e.image.same(&item.image))
            {
                entry.protected = serial;
                if entry.rows == item.image.size().1 as usize {
                    continue;
                }
            }
            // a sliced upload can still need its ready thumbnail this frame;
            // checking residency must not count as use in the store
            let key = item.draw.fallback;
            if !key.is_none()
                && key != item.image.key()
                && let ImageState::Ready(fallback) = store.peek(key)
                && let Some(entry) = self
                    .textures
                    .entries
                    .iter_mut()
                    .find(|e| e.image.same(&fallback) && e.rows == fallback.size().1 as usize)
            {
                entry.protected = serial;
            }
        }
        // the frame already holds these images, so this keeps no pixels.
        let resolved = &self.resolved;
        self.textures
            .refused
            .retain(|old| resolved.all().iter().any(|item| item.image.same(old)));
        self.textures.trim(gl, serial);
    }

    pub(super) fn complete(&mut self, serial: u64) {
        self.textures.completed = serial;
    }

    #[cfg(test)]
    pub(super) fn resident_bytes(&self) -> usize {
        self.textures.bytes
    }

    #[cfg(test)]
    pub(super) fn faults(&mut self) -> &mut Faults {
        &mut self.textures.faults
    }

    #[allow(clippy::too_many_arguments)] // pass the layer, draw state, and texture budget without repacking them
    pub(super) fn draw_layer(
        &mut self,
        gl: &glow::Context,
        store: Option<&ImageStore>,
        layer: usize,
        scale: f32,
        viewport: (i32, i32),
        serial: u64,
        work: &mut ImageWork,
    ) -> Result<(), String> {
        let draws = self.resolved.layer(layer);
        if draws.is_empty() {
            return Ok(());
        }
        // SAFETY: GL context/VAO current. Unit 0 remains the glyph atlas.
        #[allow(clippy::cast_precision_loss)] // the shader takes viewport dimensions as f32
        unsafe {
            gl.use_program(Some(self.shader.program));
            gl.active_texture(glow::TEXTURE1);
            gl.uniform_2_f32(
                Some(&self.shader.viewport),
                viewport.0 as f32,
                viewport.1 as f32,
            );
        }
        for draw in draws {
            let found = self.textures.prepare(gl, &draw.image, serial, work)?;
            let texture = found.or_else(|| {
                // A previously uploaded fallback can cover a new image's
                // sliced upload; don't allocate a new fallback texture.
                let fallback = draw.draw.fallback;
                if fallback.is_none() {
                    return None;
                }
                let image = store?.resolve(fallback)?;
                self.textures.ready(&image, serial)
            });
            if let Some(texture) = texture {
                work.draws += u32::from(self.shader.draw(gl, draw, texture, scale, viewport));
            } else {
                work.missing += 1;
            }
        }
        // SAFETY: restore the atlas's active unit before subsequent quads.
        unsafe {
            gl.active_texture(glow::TEXTURE0);
        }
        Ok(())
    }
}

struct Entry {
    // Keep the identity and CPU backing alive. That backing costs as
    // much again as the textures, including entries mid-upload.
    image: Image,
    name: glow::Texture,
    rows: usize,
    last: u64,
    protected: u64,
}

#[derive(Default)]
struct Textures {
    entries: Vec<Entry>,
    bytes: usize,
    completed: u64,
    /// Visible images that the driver had no memory for. Try one again
    /// only after it leaves view or another texture gives memory back.
    refused: Vec<Image>,
    #[cfg(test)]
    faults: Faults,
}

/// Lets a test refuse storage without exhausting the driver's memory.
#[cfg(test)]
#[derive(Default)]
pub(super) struct Faults {
    pub(super) error: Option<u32>,
    pub(super) opened: Vec<glow::Texture>,
}

impl Textures {
    /// Allocates immutable storage. If the driver has no memory for it,
    /// records the refusal and returns `None`, so the frame can go on
    /// without the image. The name never outlives a failure.
    fn open(&mut self, gl: &glow::Context, image: &Image) -> Result<Option<glow::Texture>, String> {
        let (w, h) = image.size();
        // SAFETY: current context, and this function owns the new name.
        unsafe {
            // GL keeps an error until someone reads it. do not blame this
            // texture for an earlier command.
            let earlier = gl.get_error();
            if earlier != glow::NO_ERROR {
                return Err(format!("GL error {earlier:#x} before an image texture"));
            }
            let id = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(id));
            gl.tex_storage_2d(
                glow::TEXTURE_2D,
                1,
                glow::RGBA8,
                w.cast_signed(),
                h.cast_signed(),
            );
            let error = gl.get_error();
            #[cfg(test)]
            let error = {
                self.faults.opened.push(id);
                self.faults.error.unwrap_or(error)
            };
            if error != glow::NO_ERROR {
                gl.delete_texture(id);
                if error != glow::OUT_OF_MEMORY {
                    return Err(format!("image texture storage: GL error {error:#x}"));
                }
                self.refused.push(image.clone());
                return Ok(None);
            }
            for p in [glow::TEXTURE_MIN_FILTER, glow::TEXTURE_MAG_FILTER] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, p, glow::LINEAR.cast_signed());
            }
            for p in [glow::TEXTURE_WRAP_S, glow::TEXTURE_WRAP_T] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, p, glow::CLAMP_TO_EDGE.cast_signed());
            }
            Ok(Some(id))
        }
    }

    /// Drops the texture drawn longest ago that no frame still needs.
    fn evict(&mut self, gl: &glow::Context, serial: u64) -> bool {
        let Some((oldest, _)) = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.last <= self.completed && e.protected != serial)
            .min_by_key(|(_, e)| e.last)
        else {
            return false;
        };
        let entry = self.entries.swap_remove(oldest);
        self.bytes -= entry.image.bytes();
        // SAFETY: last use has a completed fence.
        unsafe {
            gl.delete_texture(entry.name);
        }
        self.refused.clear();
        true
    }

    /// Returns to the budget after a frame that needed more.
    fn trim(&mut self, gl: &glow::Context, serial: u64) {
        while self.bytes > MAX_TEXTURE_BYTES && self.evict(gl, serial) {}
    }

    fn ready(&mut self, image: &Image, serial: u64) -> Option<glow::Texture> {
        let entry = self
            .entries
            .iter_mut()
            .find(|e| e.image.same(image) && e.rows == image.size().1 as usize)?;
        entry.last = serial;
        Some(entry.name)
    }

    fn prepare(
        &mut self,
        gl: &glow::Context,
        image: &Image,
        serial: u64,
        work: &mut ImageWork,
    ) -> Result<Option<glow::Texture>, String> {
        let Some(pixels) = image.pixels() else {
            return Ok(None);
        };
        let (w, h) = (pixels.width() as usize, pixels.height() as usize);
        let step = w * 4;
        let bytes = image.bytes();
        if step == 0 || h == 0 || step > UPLOAD_PER_FRAME {
            return Ok(None);
        }
        if let Some(name) = self.ready(image, serial) {
            return Ok(Some(name));
        }
        let at = if let Some(at) = self.entries.iter().position(|e| e.image.same(image)) {
            at
        } else {
            if self.refused.iter().any(|old| old.same(image)) {
                return Ok(None);
            }
            if work.budget < step || work.opened == TEXTURE_OPENS_PER_FRAME {
                work.pending = true;
                return Ok(None);
            }
            while self.bytes + bytes > MAX_TEXTURE_BYTES || self.entries.len() == MAX_TEXTURES {
                if self.evict(gl, serial) {
                    continue;
                }
                let in_flight = self
                    .entries
                    .iter()
                    .any(|e| e.last < serial && e.last > self.completed && e.protected != serial);
                if in_flight || self.entries.len() == MAX_TEXTURES {
                    work.pending |= in_flight;
                    return Ok(None);
                }
                // this frame draws everything that is left.
                break;
            }
            // a refused allocation costs driver time too.
            work.opened += 1;
            let Some(name) = self.open(gl, image)? else {
                return Ok(None);
            };
            self.bytes += bytes;
            self.entries.push(Entry {
                image: image.clone(),
                name,
                rows: 0,
                last: serial,
                protected: serial,
            });
            self.entries.len() - 1
        };
        let entry = &mut self.entries[at];
        let rows = (work.budget / step).min(h - entry.rows);
        if rows != 0 {
            let first = entry.rows * step;
            let last = first + rows * step;
            // SAFETY: tightly packed rows of the exact immutable image,
            // checked source and offset, and correct active texture unit.
            #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
            // MAX_SIDE bounds the row range
            unsafe {
                gl.bind_texture(glow::TEXTURE_2D, Some(entry.name));
                gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    0,
                    entry.rows as i32,
                    w as i32,
                    rows as i32,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(&pixels.data()[first..last])),
                );
            }
            entry.rows += rows;
            entry.last = serial;
            work.budget -= last - first;
            work.bytes += last - first;
        }
        if entry.rows == h {
            entry.last = serial;
            Ok(Some(entry.name))
        } else {
            work.pending = true;
            Ok(None)
        }
    }
}

struct Shader {
    program: glow::Program,
    viewport: glow::UniformLocation,
    corners: glow::UniformLocation,
    crop: glow::UniformLocation,
    clip: glow::UniformLocation,
    shape: glow::UniformLocation,
}

impl Shader {
    fn new(gl: &glow::Context) -> Result<Self, String> {
        let program =
            super::draw::program(gl, include_str!("image.vert"), include_str!("image.frag"))?;
        // SAFETY: just linked program, current context; bind texture unit 1.
        unsafe {
            gl.use_program(Some(program));
            let uniform = |name| {
                gl.get_uniform_location(program, name)
                    .ok_or_else(|| format!("missing image uniform {name}"))
            };
            gl.uniform_1_i32(Some(&uniform("rgba_src")?), 1);
            Ok(Self {
                program,
                viewport: uniform("target")?,
                corners: uniform("corners")?,
                crop: uniform("crop")?,
                clip: uniform("clip")?,
                shape: uniform("shape")?,
            })
        }
    }

    fn draw(
        &self,
        gl: &glow::Context,
        item: &ResolvedImage,
        texture: glow::Texture,
        scale: f32,
        viewport: (i32, i32),
    ) -> bool {
        let snap = |value: f32| (value * scale + 0.5).floor();
        let shift = item.slot.offset.map(snap);
        let rect = item.draw.rect;
        let corners = [
            snap(rect.x) + shift[0],
            snap(rect.y) + shift[1],
            snap(rect.x + rect.w) + shift[0],
            snap(rect.y + rect.h) + shift[1],
        ];
        if corners[2] <= corners[0] || corners[3] <= corners[1] {
            return false;
        }
        let [x, y, w, h] = item.slot.clip;
        #[allow(clippy::cast_precision_loss)] // use the same f32 viewport as the shader uniform
        let clip = if w > 0.0 && h > 0.0 {
            [x * scale, y * scale, (x + w) * scale, (y + h) * scale]
        } else {
            [0.0, 0.0, viewport.0 as f32, viewport.1 as f32]
        };
        let uv = item.draw.src;
        // SAFETY: current command stream owns the cache texture through
        // this serial. All parameters are checked by FrameImages.
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            gl.uniform_4_f32_slice(Some(&self.corners), &corners);
            gl.uniform_4_f32_slice(Some(&self.crop), &[uv.x, uv.y, uv.x + uv.w, uv.y + uv.h]);
            gl.uniform_4_f32_slice(Some(&self.clip), &clip);
            gl.uniform_2_f32(
                Some(&self.shape),
                (item.draw.radius * scale).max(0.0),
                (item.draw.opacity * item.slot.opacity).clamp(0.0, 1.0),
            );
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
        }
        true
    }
}
