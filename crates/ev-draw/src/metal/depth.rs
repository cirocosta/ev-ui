//! The depth attachment lives for one render pass. Reuse its texture
//! across frames on the renderer's queue, including after color-only frames.

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_metal::{
    MTLDevice, MTLGPUFamily, MTLLoadAction, MTLPixelFormat, MTLRenderPassDepthAttachmentDescriptor,
    MTLRenderPassDescriptor, MTLStorageMode, MTLStoreAction, MTLTexture, MTLTextureDescriptor,
    MTLTextureUsage,
};

use super::Device;

/// An opaque entry at index i writes (i + 1) / 2^24. The last distinct
/// depth is exactly 1. Images and transients need no additional depths.
pub(super) const MAX_ENTRIES: u32 = 1 << 24;

type Texture = Retained<ProtocolObject<dyn MTLTexture>>;

pub(super) struct DepthTarget {
    attachment: Retained<MTLRenderPassDepthAttachmentDescriptor>,
    size: (usize, usize),
    texture: Option<Texture>,
}

impl DepthTarget {
    pub(super) fn new(pass: &MTLRenderPassDescriptor) -> Self {
        let attachment = pass.depthAttachment();
        attachment.setLoadAction(MTLLoadAction::Clear);
        attachment.setClearDepth(0.0);
        attachment.setStoreAction(MTLStoreAction::DontCare);
        Self {
            attachment,
            size: (0, 0),
            texture: None,
        }
    }

    /// A missing or mismatched texture must never carry depth from a
    /// previous target into a color-only frame.
    pub(super) fn attach(&mut self, device: &Device, size: (usize, usize), entries: u32) -> bool {
        if entries == 0 || entries > MAX_ENTRIES {
            self.attachment.setTexture(None);
            return false;
        }
        if self.size != size {
            // cache a failed allocation too. Keep painting in color
            // until the next resize without retrying on every frame.
            self.size = size;
            self.texture = texture(device, size);
        }
        self.attachment.setTexture(self.texture.as_deref());
        self.texture.is_some()
    }
}

fn texture(device: &Device, (width, height): (usize, usize)) -> Option<Texture> {
    // SAFETY: these are the dimensions of the live color target.
    let descriptor = unsafe {
        MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
            MTLPixelFormat::Depth32Float,
            width,
            height,
            false,
        )
    };
    descriptor.setUsage(MTLTextureUsage::RenderTarget);
    if device.supportsFamily(MTLGPUFamily::Apple1) {
        descriptor.setStorageMode(MTLStorageMode::Memoryless);
        if let Some(texture) = device.newTextureWithDescriptor(&descriptor) {
            return Some(texture);
        }
    }
    descriptor.setStorageMode(MTLStorageMode::Private);
    device.newTextureWithDescriptor(&descriptor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metal::MetalRenderer;
    use objc2_metal::MTLResource;

    #[test]
    fn the_last_exact_depth_fits_and_an_overflow_detaches_it() {
        let Some(device) = MetalRenderer::system_device() else {
            eprintln!("skipped: no Metal device on this machine");
            return;
        };
        let pass = MTLRenderPassDescriptor::new();
        let mut depth = DepthTarget::new(&pass);
        assert!(depth.attach(&device, (16, 8), 1 << 24));
        let first = pass.depthAttachment().texture().unwrap();
        let storage = if device.supportsFamily(MTLGPUFamily::Apple1) {
            MTLStorageMode::Memoryless
        } else {
            MTLStorageMode::Private
        };
        assert_eq!(first.storageMode(), storage);
        assert!(!depth.attach(&device, (16, 8), (1 << 24) + 1));
        assert!(pass.depthAttachment().texture().is_none());
        assert!(depth.attach(&device, (16, 8), 1));
        let reused = pass.depthAttachment().texture().unwrap();
        assert_eq!(Retained::as_ptr(&first), Retained::as_ptr(&reused));
        // model a missing depth texture with the previous one still attached
        depth.texture = None;
        assert!(!depth.attach(&device, (16, 8), 1));
        assert!(pass.depthAttachment().texture().is_none());
        assert!(depth.attach(&device, (32, 16), 1));
        let resized = pass.depthAttachment().texture().unwrap();
        assert_eq!((resized.width(), resized.height()), (32, 16));
        assert!(!depth.attach(&device, (32, 16), 0));
        assert!(pass.depthAttachment().texture().is_none());
    }
}
