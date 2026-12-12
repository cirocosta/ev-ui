//! Offscreen targets for tests, screenshots, and perf cases: a texture the
//! renderer draws into, and a readback of its pixels.
//!
//! The target owns what makes the readback sound. It is made by the
//! renderer, always `BGRA8Unorm` in shared storage, at a size whose pixel
//! count and byte count are computed with checked arithmetic. Rendering
//! into it goes through `Target::Offscreen`, and the renderer records the
//! command buffer of that frame inside the target: the target tracks its
//! own latest submission, and nothing is passed in by the caller. `read`
//! takes the target by exclusive reference, so no render can start while
//! it runs, waits for that command buffer (the render path never waits),
//! and copies exactly the checked size.

use std::ptr::NonNull;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_metal::{
    MTLCommandBuffer, MTLCommandBufferStatus, MTLDevice, MTLOrigin, MTLRegion, MTLSize,
    MTLStorageMode, MTLTexture, MTLTextureDescriptor, MTLTextureUsage,
};

use super::{CommandBuffer, Device, MetalError, MetalRenderer, PIXEL_FORMAT};

/// Bytes in one `BGRA8Unorm` pixel.
const BYTES_PER_PIXEL: usize = 4;

/// A `BGRA8Unorm` texture of `width` by `height` device pixels that the
/// renderer draws into (`Target::Offscreen`) and the CPU reads back.
/// Made by [`MetalRenderer::create_offscreen`].
pub struct OffscreenTarget {
    pub(super) texture: Retained<ProtocolObject<dyn MTLTexture>>,
    width: usize,
    height: usize,
    /// Bytes of the whole texture, checked when the target was made.
    bytes: usize,
    /// The command buffer of the latest frame drawn into the target, set
    /// by the renderer; `None` until the first frame.
    pub(super) latest: Option<CommandBuffer>,
}

/// The byte count of a `width` by `height` target, or the reason there is
/// none: a zero side, or a size that overflows.
fn checked_bytes(width: usize, height: usize) -> Result<usize, MetalError> {
    if width == 0 || height == 0 {
        return Err(MetalError::new(format!(
            "an offscreen target of {width}x{height} has no pixels"
        )));
    }
    width
        .checked_mul(BYTES_PER_PIXEL)
        .and_then(|row| row.checked_mul(height))
        .filter(|&bytes| isize::try_from(bytes).is_ok())
        .ok_or_else(|| {
            MetalError::new(format!(
                "an offscreen target of {width}x{height} is too big"
            ))
        })
}

impl OffscreenTarget {
    pub(super) fn new(device: &Device, width: usize, height: usize) -> Result<Self, MetalError> {
        let bytes = checked_bytes(width, height)?;
        // SAFETY: plain values; the size is positive and Metal validates
        // it against the device's limits (a failure is an `Err` below).
        let descriptor = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                PIXEL_FORMAT,
                width,
                height,
                false,
            )
        };
        descriptor.setUsage(MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead);
        descriptor.setStorageMode(MTLStorageMode::Shared);
        let texture = device
            .newTextureWithDescriptor(&descriptor)
            .ok_or_else(|| MetalError::new(format!("creating a {width}x{height} target")))?;
        Ok(Self {
            texture,
            width,
            height,
            bytes,
            latest: None,
        })
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    /// The pixels as rows of BGRA bytes, `width * 4` bytes per row, of the
    /// latest frame drawn into the target. Waits until that frame's
    /// command buffer has completed. `&mut self`: no frame can start
    /// drawing into the target while it reads. Fails when nothing was
    /// drawn into it yet, or when the GPU reported an error for the frame.
    pub fn read(&mut self) -> Result<Vec<u8>, MetalError> {
        let Some(latest) = &self.latest else {
            return Err(MetalError::new("nothing was drawn into the target yet"));
        };
        latest.waitUntilCompleted();
        if latest.status() != MTLCommandBufferStatus::Completed {
            return Err(MetalError::new(format!(
                "the GPU did not complete the frame: {:?}",
                latest.status()
            )));
        }
        let mut data = vec![0u8; self.bytes];
        let region = MTLRegion {
            origin: MTLOrigin { x: 0, y: 0, z: 0 },
            size: MTLSize {
                width: self.width,
                height: self.height,
                depth: 1,
            },
        };
        // SAFETY: `data` holds `bytes = width * height * 4` bytes, which
        // is `height` rows of `width * 4` (checked at creation); the
        // texture is `BGRA8Unorm` (4 bytes per pixel) in shared storage,
        // and `region` is the whole of it. Every write the GPU makes to
        // it comes from a frame the renderer drew into this target, the
        // latest of which just completed (`waitUntilCompleted` above), and
        // `&mut self` keeps another from starting.
        unsafe {
            self.texture.getBytes_bytesPerRow_fromRegion_mipmapLevel(
                NonNull::from(data.as_mut_slice()).cast(),
                self.width * BYTES_PER_PIXEL,
                region,
                0,
            );
        }
        Ok(data)
    }
}

impl MetalRenderer {
    /// A new target of `width` by `height` device pixels for
    /// `Target::Offscreen`. Fails for a zero side, a size whose byte count
    /// overflows, or when Metal cannot make the texture.
    pub fn create_offscreen(
        &self,
        width: usize,
        height: usize,
    ) -> Result<OffscreenTarget, MetalError> {
        OffscreenTarget::new(&self.device, width, height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_checked() {
        assert_eq!(checked_bytes(3, 2), Ok(24));
        assert!(checked_bytes(0, 2).is_err());
        assert!(checked_bytes(2, 0).is_err());
        assert!(checked_bytes(usize::MAX, 2).is_err());
        assert!(checked_bytes(2, usize::MAX).is_err());
        assert!(
            checked_bytes(usize::MAX / 4, 1).is_err(),
            "above isize::MAX"
        );
        assert!(checked_bytes(1 << 31, 1 << 31).is_err());
    }
}
