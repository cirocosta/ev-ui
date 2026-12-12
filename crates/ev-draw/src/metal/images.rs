//! Images on the GPU: textures made on the store's worker threads, and the
//! encoding of an image draw.
//!
//! A texture is `RGBA8Unorm` in shared storage, filled with `replaceRegion`
//! (a copy at call time) before any frame can name it, and never written
//! again, so a worker's upload cannot race a frame in flight. Metal allows
//! a device to create and fill resources from any thread, which is what
//! keeps the upload off the UI thread. The pixels are premultiplied sRGB
//! values and the shader blends them in gamma space like every other
//! color, so a PNG or JPEG shows the colors it was encoded with.
//!
//! An image draw is one `drawPrimitives` of a 4-vertex strip with its
//! parameters in `setVertexBytes` and its texture bound at fragment index
//! `TEXTURE`, past the 32 atlas bindings. The pipeline switches once for a
//! layer's images, and back at the next quad draw. The rectangle snaps to
//! whole device pixels the way glyph quads do, edges computed from the
//! rounded far edge, so two neighbors (the tiles of a diagram) share an
//! edge exactly.

use std::any::Any;
use std::ptr::NonNull;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_metal::{
    MTLDevice, MTLOrigin, MTLPixelFormat, MTLRegion, MTLRenderCommandEncoder, MTLResourceOptions,
    MTLSize, MTLStorageMode, MTLTexture, MTLTextureDescriptor, MTLTextureUsage,
};

use super::Device;
use crate::frame::Slot;
use crate::image::{ImageDraw, MAX_SIDE, Pixels, TextureFactory};

/// The fragment binding of an image's texture, after the atlas's 32.
const TEXTURE: usize = 32;
/// The vertex binding of an image's parameters.
const PARAMS: usize = 6;

/// The texture of one image.
pub(super) struct MetalTexture(pub(super) Retained<ProtocolObject<dyn MTLTexture>>);

// SAFETY: Metal textures may be used from any thread, and this one is
// written once, before the handle exists, and only read afterwards.
unsafe impl Send for MetalTexture {}
// SAFETY: as for `Send`.
unsafe impl Sync for MetalTexture {}

/// Makes textures on the device the renderer draws with.
pub(super) struct MetalTextures(Device);

impl MetalTextures {
    pub(super) fn new(device: Device) -> Self {
        Self(device)
    }
}

// SAFETY: Apple documents a device as safe to use from any thread; it is
// only asked to create textures here.
unsafe impl Send for MetalTextures {}
// SAFETY: as for `Send`.
unsafe impl Sync for MetalTextures {}

impl TextureFactory for MetalTextures {
    fn create(&self, pixels: &Pixels) -> Result<Box<dyn Any + Send + Sync>, String> {
        let (w, h) = (pixels.width() as usize, pixels.height() as usize);
        if pixels.width() > MAX_SIDE || pixels.height() > MAX_SIDE || w == 0 || h == 0 {
            return Err(format!("a {w}x{h} image does not fit a texture"));
        }
        if pixels.data().len() != w * h * 4 {
            return Err("the image's pixels do not match its size".to_string());
        }
        // SAFETY: plain values; both sides are positive.
        let descriptor = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                MTLPixelFormat::RGBA8Unorm,
                w,
                h,
                false,
            )
        };
        descriptor.setUsage(MTLTextureUsage::ShaderRead);
        descriptor.setStorageMode(MTLStorageMode::Shared);
        descriptor.setResourceOptions(
            MTLResourceOptions::StorageModeShared | MTLResourceOptions::HazardTrackingModeUntracked,
        );
        let texture = self
            .0
            .newTextureWithDescriptor(&descriptor)
            .ok_or_else(|| format!("creating a {w}x{h} texture"))?;
        let region = MTLRegion {
            origin: MTLOrigin { x: 0, y: 0, z: 0 },
            size: MTLSize {
                width: w,
                height: h,
                depth: 1,
            },
        };
        // SAFETY: the texture is `w` by `h` RGBA8, and the region is all of
        // it; the source holds `h` rows of `w * 4` bytes (checked above)
        // and is only read during the call.
        unsafe {
            texture.replaceRegion_mipmapLevel_withBytes_bytesPerRow(
                region,
                0,
                NonNull::from(pixels.data()).cast(),
                w * 4,
            );
        }
        Ok(Box::new(MetalTexture(texture)))
    }
}

/// The parameters of one image draw, as `ImageParams` in the shader.
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq)]
pub(super) struct Params {
    /// Device pixels: low x, low y, high x, high y, after snapping and the
    /// slot's offset.
    rect: [f32; 4],
    /// The clip, as a rectangle in device pixels.
    clip: [f32; 4],
    /// u0, v0, u1, v1.
    uv: [f32; 4],
    /// Radius in device pixels, opacity, viewport width and height.
    shape: [f32; 4],
}

const _: () = assert!(size_of::<Params>() == 64);

/// Rounds half up, as the shader's snapping does.
fn snap(v: f32) -> f32 {
    (v + 0.5).floor()
}

impl Params {
    /// Where `draw` lands in a target of `viewport` device pixels at
    /// `scale`, moved by `slot`.
    pub(super) fn new(draw: &ImageDraw, slot: &Slot, scale: f32, viewport: (f32, f32)) -> Self {
        let shift = [snap(slot.offset[0] * scale), snap(slot.offset[1] * scale)];
        // far edges are rounded themselves, not low plus a rounded size
        let low = [snap(draw.rect.x * scale), snap(draw.rect.y * scale)];
        let high = [
            snap((draw.rect.x + draw.rect.w) * scale),
            snap((draw.rect.y + draw.rect.h) * scale),
        ];
        let clip = if slot.clip[2] > 0.0 && slot.clip[3] > 0.0 {
            [
                slot.clip[0] * scale,
                slot.clip[1] * scale,
                (slot.clip[0] + slot.clip[2]) * scale,
                (slot.clip[1] + slot.clip[3]) * scale,
            ]
        } else {
            [0.0, 0.0, viewport.0, viewport.1]
        };
        let s = draw.src;
        Self {
            rect: [
                low[0] + shift[0],
                low[1] + shift[1],
                high[0] + shift[0],
                high[1] + shift[1],
            ],
            clip,
            uv: [s.x, s.y, s.x + s.w, s.y + s.h],
            shape: [
                draw.radius.max(0.0) * scale,
                (draw.opacity * slot.opacity).clamp(0.0, 1.0),
                viewport.0,
                viewport.1,
            ],
        }
    }
}

/// Encodes one image draw: the caller has bound the image pipeline.
pub(super) fn encode(
    encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
    texture: &MetalTexture,
    params: &Params,
    preceding: u32,
) {
    // SAFETY: `params` is 64 bytes, copied by the call; the texture is
    // live and kept alive by the frame's retained images; the image
    // pipeline is bound, and takes `ImageParams` at vertex index `PARAMS`
    // and a texture at fragment index `TEXTURE`.
    unsafe {
        encoder.setVertexBytes_length_atIndex(
            NonNull::from(params).cast(),
            size_of::<Params>(),
            PARAMS,
        );
        encoder.setFragmentTexture_atIndex(Some(&texture.0), TEXTURE);
        // the single instance's id carries its position in retained
        // paint order. Image coordinates still use vertex ids 0 through 3.
        encoder.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
            objc2_metal::MTLPrimitiveType::TriangleStrip,
            0,
            4,
            1,
            preceding as usize,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::{Point, Rect};
    use crate::image::ImageKey;

    #[test]
    fn neighbors_share_an_edge_at_a_fractional_scale() {
        // two tiles 100.3 wide side by side at scale 1.5
        let a = ImageDraw::new(Rect::new(0.0, 0.0, 100.3, 10.0), ImageKey(1));
        let b = ImageDraw::new(Rect::new(100.3, 0.0, 100.3, 10.0), ImageKey(2));
        let slot = Slot::new(Point::new(3.3, 0.0), Rect::default(), 1.0);
        let (pa, pb) = (
            Params::new(&a, &slot, 1.5, (800.0, 600.0)),
            Params::new(&b, &slot, 1.5, (800.0, 600.0)),
        );
        assert!((pa.rect[2] - pb.rect[0]).abs() < f32::EPSILON);
        // the slot moves by whole device pixels
        assert!((pa.rect[0] - 5.0).abs() < f32::EPSILON);
    }
}
