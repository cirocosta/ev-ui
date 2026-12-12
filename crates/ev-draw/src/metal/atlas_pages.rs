//! The atlas on the GPU: one texture per page, and the slot-entry table
//! that maps a glyph slot to its page and rectangle.
//!
//! Binding choice: an array of textures per kind (16 mask and 16 color
//! slots), indexed in the fragment shader, not a texture array that grows.
//! A growing array allocates a bigger texture and must copy the old slices
//! with a blit before any draw can use it, and the CPU cannot write the
//! new slices first without the blit overwriting them. A fixed array of
//! separate textures never copies: a new page is one more texture. The
//! cost is a hard limit of `MAX_PAGES` pages per kind (64 MiB of masks and
//! 256 MiB of color at 2048 pixels). The atlas never goes past its own page
//! limit (it starts a new epoch instead), and the renderer refuses an atlas
//! whose limit exceeds `MAX_PAGES`, so no glyph can land on an unbound page.
//! Unused slots hold a 1x1 texture so every binding is valid.
//!
//! A new atlas epoch (a change of slot base) drops every page texture and
//! the entry table and makes fresh ones. A frame in flight keeps the old
//! ones alive through its command buffer and draws what it was built with.
//! The table covers slot ids `base..base + count`; the vertex stage draws
//! nothing for an id outside that range, which is how a chunk from an
//! earlier epoch (ids below `base`) draws no glyphs. Metal zero-initializes
//! new buffers. sparse gaps have zero width and height until populated.
//!
//! Uploads use `replaceRegion` on shared textures, which copies at call
//! time, so pixels land before the frame's command buffer is committed.
//! That cannot race a frame in flight: the atlas never evicts or rewrites,
//! so a rectangle is written once, before any instance can name its slot
//! in a frame, and no earlier frame reads it. The pixels come from the
//! atlas in batches (`UploadBatch`) that the threads that rasterize staged:
//! the render thread copies nothing but the replaced regions.

use std::ptr::NonNull;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSRange;
use objc2_metal::{
    MTLDevice, MTLOrigin, MTLPixelFormat, MTLRegion, MTLRenderCommandEncoder, MTLResourceOptions,
    MTLSize, MTLStorageMode, MTLTexture, MTLTextureDescriptor, MTLTextureUsage,
};

use super::blocks::Mapped;
use super::{Device, MetalError};
use crate::atlas::{DirtyRect, SlotEntry, UploadBatch};

/// Pages per kind that a frame can sample.
pub(super) const MAX_PAGES: usize = 16;
const COLOR_BASE: usize = MAX_PAGES;
const ENTRY_BYTES: usize = size_of::<SlotEntry>();
const FIRST_ENTRIES: usize = 4096;

type Texture = Retained<ProtocolObject<dyn MTLTexture>>;
type TexturePtr = *const ProtocolObject<dyn MTLTexture>;

#[derive(Copy, Clone, Default)]
struct PageRef {
    kind: u16,
    /// the layer in its kind's array, or `None` until first use.
    layer: Option<u16>,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AtlasAllocation {
    Page(usize),
    Grow,
    Reset,
}

pub(super) struct AtlasPages {
    device: Device,
    /// Page id to where it lives; pages are numbered across both kinds.
    pages: Vec<PageRef>,
    textures: Vec<Texture>,
    /// What the fragment stage binds: 16 masks, then 16 colors.
    bound: [TexturePtr; 2 * MAX_PAGES],
    entries: Mapped,
    entry_count: usize,
    /// The slot id of the table's first entry.
    base: u32,
    masks: u16,
    colors: u16,
    #[cfg(test)]
    pub(super) fail: Option<AtlasAllocation>,
}

#[derive(Default)]
pub(super) struct AtlasUpload {
    pub bytes: usize,
    pub complete: bool,
    #[cfg(feature = "perf")]
    pub regions: usize,
}

fn texture(
    device: &Device,
    format: MTLPixelFormat,
    size: usize,
    what: &str,
) -> Result<Texture, MetalError> {
    // SAFETY: plain value arguments; width and height are positive.
    let descriptor = unsafe {
        MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
            format, size, size, false,
        )
    };
    descriptor.setUsage(MTLTextureUsage::ShaderRead);
    descriptor.setStorageMode(MTLStorageMode::Shared);
    descriptor.setResourceOptions(
        MTLResourceOptions::StorageModeShared | MTLResourceOptions::HazardTrackingModeUntracked,
    );
    device
        .newTextureWithDescriptor(&descriptor)
        .ok_or_else(|| MetalError::new(format!("creating {what}")))
}

impl AtlasPages {
    pub(super) fn new(device: &Device) -> Result<Self, MetalError> {
        let dummy_mask = texture(device, MTLPixelFormat::R8Unorm, 1, "a placeholder texture")?;
        let dummy_color = texture(
            device,
            MTLPixelFormat::RGBA8Unorm,
            1,
            "a placeholder texture",
        )?;
        let mut bound = [std::ptr::null(); 2 * MAX_PAGES];
        for (i, slot) in bound.iter_mut().enumerate() {
            let dummy = if i < COLOR_BASE {
                &dummy_mask
            } else {
                &dummy_color
            };
            *slot = &raw const **dummy;
        }
        Ok(Self {
            device: device.clone(),
            pages: Vec::new(),
            // the placeholders stay alive as long as the pointers to them
            textures: vec![dummy_mask, dummy_color],
            bound,
            entries: Mapped::new(device, FIRST_ENTRIES * ENTRY_BYTES, "the atlas slot table")?,
            entry_count: 0,
            base: 0,
            masks: 0,
            colors: 0,
            #[cfg(test)]
            fail: None,
        })
    }

    /// Starts over for a new atlas epoch: placeholders in every binding,
    /// no pages, an empty table.
    pub(super) fn begin_epoch(&mut self, base: u32) -> Result<(), MetalError> {
        if self.base == base {
            return Ok(());
        }
        #[cfg(test)]
        self.inject_failure(AtlasAllocation::Reset)?;
        let entries = Mapped::new(&self.device, FIRST_ENTRIES * ENTRY_BYTES, "the slot table")?;
        self.pages.clear();
        self.textures.truncate(2);
        let masks = &raw const *self.textures[0];
        let colors = &raw const *self.textures[1];
        for (i, slot) in self.bound.iter_mut().enumerate() {
            *slot = if i < COLOR_BASE { masks } else { colors };
        }
        self.masks = 0;
        self.colors = 0;
        // frames in flight keep the old table alive
        self.entries = entries;
        self.entry_count = 0;
        self.base = base;
        Ok(())
    }

    /// The first slot id the table covers.
    pub(super) fn slot_base(&self) -> u32 {
        self.base
    }

    /// How many slot ids from `slot_base` the table covers.
    pub(super) fn slot_count(&self) -> u32 {
        u32::try_from(self.entry_count).unwrap_or(u32::MAX)
    }

    /// install pages on first use. the batch that opened a page on the CPU
    /// may still be queued. all allocations precede the first pixel copy,
    /// and already installed pages survive a retry.
    pub(super) fn apply(
        &mut self,
        batch: &mut UploadBatch,
        page_size: u16,
    ) -> Result<AtlasUpload, MetalError> {
        self.begin_epoch(batch.slot_base)?;
        for rect in &batch.rects {
            let index = usize::from(rect.page);
            if self.pages.get(index).and_then(|p| p.layer).is_none() {
                self.add_page(index, rect.kind, usize::from(page_size))?;
            }
        }
        if let Some((slot, _)) = batch.entries.last()
            && let Some(index) = slot.0.checked_sub(self.base)
        {
            self.reserve_entries(index as usize + 1)?;
        }

        let mut uploaded = AtlasUpload::default();
        uploaded.complete = batch.transfer(|rect, data| {
            let bytes = self.upload(&rect, data);
            if bytes == 0 {
                return Err(MetalError::new("invalid atlas upload region"));
            }
            uploaded.bytes += bytes;
            #[cfg(feature = "perf")]
            {
                uploaded.regions += 1;
            }
            Ok(())
        })?;
        if uploaded.complete {
            for (slot, entry) in &batch.entries {
                if let Some(index) = slot.0.checked_sub(self.base) {
                    self.set_entry(index as usize, *entry);
                }
            }
        }
        Ok(uploaded)
    }

    /// Copies one region of `bytes` into its page texture; returns the
    /// bytes of pixels it covered, or 0 for a region that does not fit its
    /// page or its bytes (a bug in the atlas, which draws nothing for it).
    fn upload(&self, rect: &DirtyRect, bytes: &[u8]) -> usize {
        let Some(PageRef {
            kind,
            layer: Some(layer),
        }) = self.pages.get(usize::from(rect.page)).copied()
        else {
            return 0;
        };
        let bpp = if kind == 1 { 4 } else { 1 };
        let index = if kind == 1 { COLOR_BASE } else { 0 } + usize::from(layer);
        let (w, h, stride) = (
            usize::from(rect.w),
            usize::from(rect.h),
            usize::from(rect.stride),
        );
        // SAFETY: `bound[index]` points at a live page texture held in
        // `self.textures`.
        let texture = unsafe { &*self.bound[index] };
        // the rows of the last line need only `w` pixels, not a stride
        let needed = h
            .checked_sub(1)
            .map_or(0, |rows| rows * stride * bpp + w * bpp);
        let fits = w > 0
            && h > 0
            && w <= stride
            && usize::from(rect.x) + w <= texture.width()
            && usize::from(rect.y) + h <= texture.height()
            && rect
                .offset
                .checked_add(needed)
                .is_some_and(|end| end <= bytes.len());
        if !fits {
            return 0;
        }
        let region = MTLRegion {
            origin: MTLOrigin {
                x: usize::from(rect.x),
                y: usize::from(rect.y),
                z: 0,
            },
            size: MTLSize {
                width: w,
                height: h,
                depth: 1,
            },
        };
        // SAFETY: the texture is live (above). The region lies inside it
        // (checked above). The source starts at `rect.offset`, and `h` rows
        // of `stride * bpp` bytes apart, the last needing only `w * bpp`,
        // end inside `bytes` (checked above); the rows hold the pixels the
        // atlas staged, and the pointer is only read during the call.
        unsafe {
            texture.replaceRegion_mipmapLevel_withBytes_bytesPerRow(
                region,
                0,
                NonNull::from(&bytes[rect.offset]).cast(),
                stride * bpp,
            );
        }
        w * h * bpp
    }

    fn add_page(&mut self, id: usize, kind: u16, size: usize) -> Result<(), MetalError> {
        #[cfg(test)]
        self.inject_failure(AtlasAllocation::Page(id))?;
        let (count, format, base) = if kind == 1 {
            (&mut self.colors, MTLPixelFormat::RGBA8Unorm, COLOR_BASE)
        } else {
            (&mut self.masks, MTLPixelFormat::R8Unorm, 0)
        };
        if usize::from(*count) >= MAX_PAGES {
            // the atlas is held to the same limit, so this is a bug
            return Err(MetalError::new(format!(
                "the atlas opened a page past the {MAX_PAGES} the renderer binds per kind"
            )));
        }
        let layer = *count;
        let page = texture(&self.device, format, size, "an atlas page")?;
        self.bound[base + usize::from(layer)] = &raw const *page;
        self.textures.push(page);
        *count += 1;
        if self.pages.len() <= id {
            self.pages.resize(id + 1, PageRef::default());
        }
        self.pages[id] = PageRef {
            kind,
            layer: Some(layer),
        };
        Ok(())
    }

    fn reserve_entries(&mut self, count: usize) -> Result<(), MetalError> {
        if count > self.entries.len() / ENTRY_BYTES {
            // frames in flight keep the old table alive
            #[cfg(test)]
            self.inject_failure(AtlasAllocation::Grow)?;
            let bytes = count.next_power_of_two() * ENTRY_BYTES;
            let bigger = Mapped::new(&self.device, bytes, "the atlas slot table")?;
            bigger.copy_from(&self.entries, self.entry_count * ENTRY_BYTES);
            self.entries = bigger;
        }
        Ok(())
    }

    fn set_entry(&mut self, slot: usize, mut entry: SlotEntry) {
        if let Some(PageRef {
            layer: Some(layer), ..
        }) = self.pages.get(usize::from(entry.page))
        {
            entry.page = *layer;
        } else {
            // an empty entry has no page; one past the limit draws nothing
            (entry.w, entry.h) = (0, 0);
        }
        self.entries.write(slot * ENTRY_BYTES, &[entry]);
        self.entry_count = self.entry_count.max(slot + 1);
    }

    #[cfg(test)]
    fn inject_failure(&mut self, allocation: AtlasAllocation) -> Result<(), MetalError> {
        if self.fail == Some(allocation) {
            self.fail = None;
            return Err(MetalError::new(format!(
                "injected atlas {allocation:?} failure"
            )));
        }
        Ok(())
    }

    /// The table the vertex stage reads.
    pub(super) fn entries(&self) -> &Mapped {
        &self.entries
    }

    /// Binds the page arrays to the fragment stage.
    pub(super) fn bind(&self, encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>) {
        // SAFETY: `bound` holds `2 * MAX_PAGES` valid texture pointers
        // (pages or placeholders) that `self.textures` keeps alive past the
        // call, and the range names exactly that many slots.
        unsafe {
            encoder.setFragmentTextures_withRange(
                NonNull::from(&self.bound).cast(),
                NSRange::new(0, 2 * MAX_PAGES),
            );
        }
    }
}
