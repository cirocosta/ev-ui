//! Lazily bounded GL array storage for the existing mask/color atlas.
use glow::HasContext;

use crate::atlas::{DirtyRect, SlotEntry};

const TARGET: u32 = glow::TEXTURE_2D_ARRAY;
const MAX_LAYERS: i32 = 16;
const UNITS: [u32; 2] = [glow::TEXTURE0, glow::TEXTURE2];
const FORMATS: [u32; 2] = [glow::RED, glow::RGBA];
const STORAGE: [u32; 2] = [glow::R8, glow::RGBA8];

#[derive(Default)]
struct Array {
    texture: Option<glow::Texture>,
    layers: i32,
    capacity: i32,
    side: i32,
}

#[derive(Copy, Clone)]
struct Page {
    kind: usize,
    layer: i32,
}

#[derive(Default)]
pub(super) struct Pages {
    map: Vec<Option<Page>>,
    arrays: [Array; 2],
}

impl Pages {
    #[cfg(test)]
    #[allow(clippy::cast_sign_loss)] // allocation stores nonnegative sides and capacities
    pub(super) fn bytes(&self) -> usize {
        self.arrays
            .iter()
            .enumerate()
            .map(|(kind, array)| {
                let side = array.side as usize;
                side * side * array.capacity as usize * if kind == 0 { 1 } else { 4 }
            })
            .sum()
    }

    pub(super) fn reset(&mut self, gl: &glow::Context) {
        self.map.clear();
        for array in &mut self.arrays {
            if let Some(texture) = array.texture {
                // SAFETY: this graphics context owns the names. GL retains
                // any resource references from preceding commands.
                unsafe { gl.delete_texture(texture) };
            }
            *array = Array::default();
        }
    }

    fn open(&mut self, gl: &glow::Context, rect: DirtyRect, edge: u16) -> Result<(), String> {
        let kind = usize::from(rect.kind);
        let size = i32::from(edge);
        if kind >= self.arrays.len() || size <= 0 {
            return Err("bad glyph atlas page".into());
        }
        let array = &mut self.arrays[kind];
        if array.layers >= MAX_LAYERS || (array.layers != 0 && array.side != size) {
            return Err("glyph atlas exceeds 16 same-sized layers per kind".into());
        }
        if array.layers == array.capacity {
            let capacity = (array.capacity * 2).clamp(1, MAX_LAYERS);
            // SAFETY: valid format, current owner context, bounded immutable
            // 2D array. Copy the resident prefix on GL, never via CPU.
            unsafe {
                let next = gl.create_texture()?;
                gl.active_texture(UNITS[kind]);
                gl.bind_texture(TARGET, Some(next));
                gl.tex_storage_3d(TARGET, 1, STORAGE[kind], size, size, capacity);
                for param in [glow::TEXTURE_MIN_FILTER, glow::TEXTURE_MAG_FILTER] {
                    gl.tex_parameter_i32(TARGET, param, glow::LINEAR.cast_signed());
                }
                if let Some(old) = array.texture {
                    gl.copy_image_sub_data(
                        old,
                        TARGET,
                        0,
                        0,
                        0,
                        0,
                        next,
                        TARGET,
                        0,
                        0,
                        0,
                        0,
                        size,
                        size,
                        array.layers,
                    );
                    gl.delete_texture(old);
                }
                gl.active_texture(glow::TEXTURE0);
                array.texture = Some(next);
            }
            array.capacity = capacity;
            array.side = size;
        }
        let id = usize::from(rect.page);
        if self.map.len() <= id {
            self.map.resize(id + 1, None);
        }
        self.map[id] = Some(Page {
            kind,
            layer: array.layers,
        });
        array.layers += 1;
        Ok(())
    }

    pub(super) fn upload(
        &mut self,
        gl: &glow::Context,
        rect: DirtyRect,
        bytes: &[u8],
        side: u16,
    ) -> Result<usize, String> {
        let id = usize::from(rect.page);
        if self.map.get(id).is_none_or(Option::is_none) {
            self.open(gl, rect, side)?;
        }
        let page = self.map[id].ok_or("missing glyph atlas page")?;
        let array = &self.arrays[page.kind];
        let (x, y, w, h) = (
            i32::from(rect.x),
            i32::from(rect.y),
            i32::from(rect.w),
            i32::from(rect.h),
        );
        if usize::from(rect.kind) != page.kind
            || x + w > array.side
            || y + h > array.side
            || w <= 0
            || h <= 0
            || rect.stride < rect.w
        {
            return Err("bad glyph atlas rect".into());
        }
        let bpp = if page.kind == 0 { 1 } else { 4 };
        let len =
            ((usize::from(rect.h) - 1) * usize::from(rect.stride) + usize::from(rect.w)) * bpp;
        let data = rect
            .offset
            .checked_add(len)
            .and_then(|end| bytes.get(rect.offset..end))
            .ok_or("bad atlas upload range")?;
        // SAFETY: data covers the validated borrowed rows and the allocated
        // layer bounds. No write can address a neighboring page.
        unsafe {
            gl.active_texture(UNITS[page.kind]);
            gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, i32::from(rect.stride));
            gl.tex_sub_image_3d(
                TARGET,
                0,
                x,
                y,
                page.layer,
                w,
                h,
                1,
                FORMATS[page.kind],
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(data)),
            );
            gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
            gl.active_texture(glow::TEXTURE0);
        }
        Ok(usize::from(rect.w) * usize::from(rect.h) * bpp)
    }

    pub(super) fn slot(&self, entry: SlotEntry) -> Result<[u32; 4], String> {
        if entry.w == 0 || entry.h == 0 {
            return Ok([0; 4]);
        }
        let page = self
            .map
            .get(usize::from(entry.page))
            .and_then(Option::as_ref)
            .ok_or("missing glyph slot page")?;
        if usize::from(entry.kind) != page.kind {
            return Err("glyph slot format does not match its page".into());
        }
        let pack = |lo, hi| u32::from(lo) | (u32::from(hi) << 16);
        Ok([
            pack(entry.x, entry.y),
            pack(entry.w, entry.h),
            (u32::from(entry.kind) << 16) | page.layer.cast_unsigned(),
            0,
        ])
    }
}
