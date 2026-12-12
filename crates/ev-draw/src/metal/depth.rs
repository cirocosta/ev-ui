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
            self.texture = texture(device, size, supports_memoryless(device));
        }
        self.attachment.setTexture(self.texture.as_deref());
        self.texture.is_some()
    }
}

fn supports_memoryless(device: &Device) -> bool {
    // older Intel deployments also predate the supportsFamily selector
    objc2::available!(macos = 11.0) && device.supportsFamily(MTLGPUFamily::Apple1)
}

fn texture(device: &Device, (width, height): (usize, usize), memoryless: bool) -> Option<Texture> {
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
    if memoryless {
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
    use crate::arena::Arena;
    use crate::atlas::Atlas;
    use crate::chunk::ChunkBuilder;
    use crate::color::{Palette, Rgba};
    use crate::frame::{Frame, Slot};
    use crate::geom::{Point, Rect, Scale, Size};
    use crate::instance::Instance;
    use crate::metal::{MetalBlocks, MetalRenderer, Present, Target};
    use objc2_metal::MTLResource;
    use std::sync::Arc;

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
        let storage = if supports_memoryless(&device) {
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
        assert!(depth.attach(&device, (32, 16), 1));
        let resized = pass.depthAttachment().texture().unwrap();
        assert_eq!((resized.width(), resized.height()), (32, 16));
        assert!(!depth.attach(&device, (32, 16), 0));
        assert!(pass.depthAttachment().texture().is_none());
    }

    #[test]
    fn private_and_unavailable_depth_keep_the_same_pixels() {
        let Some(device) = MetalRenderer::system_device() else {
            eprintln!("skipped: no Metal device on this machine");
            return;
        };
        let blocks = Arc::new(MetalBlocks::new(device.clone()));
        let arena = Arena::new(blocks.clone(), 64);
        let mut renderer =
            MetalRenderer::new(device.clone(), arena.clone(), blocks, Atlas::new(64)).unwrap();
        let mut target = renderer.create_offscreen(16, 8).unwrap();
        let size = Size::new(16.0, 8.0);
        let mut builder = ChunkBuilder::new();
        for color in [Rgba::hex(0xff00_00ff), Rgba::hex(0x00ff_0080)] {
            builder.back(Instance::quad(Rect::new(0.0, 0.0, 16.0, 8.0), color.into()));
        }
        let chunk = builder.finish(size, &arena);
        let mut frame = Frame::new();
        frame.begin(size, Scale(1.0), Rgba::TRANSPARENT);
        let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
        frame.draw(&chunk, slot);
        let mut draw = |renderer: &mut MetalRenderer, calls| {
            let stats = renderer.render_to(
                &frame,
                &Palette::default(),
                Target::Offscreen(&mut target),
                Present::Now,
            );
            assert!(renderer.take_error().is_none());
            assert_eq!(stats.draw_calls, calls);
            target.read().unwrap()
        };
        let pixels = draw(&mut renderer, 2);
        assert_eq!(&pixels[..4], &[0, 128, 127, 255]);
        renderer.depth.texture = texture(&device, (16, 8), false);
        assert_eq!(
            renderer.depth.texture.as_ref().unwrap().storageMode(),
            MTLStorageMode::Private
        );
        assert_eq!(draw(&mut renderer, 2), pixels);
        // model a failed allocation with the previous texture still attached
        renderer.depth.texture = None;
        assert_eq!(draw(&mut renderer, 1), pixels);
        assert!(renderer.pass.depthAttachment().texture().is_none());
        renderer.depth.texture = texture(&device, (16, 8), false);
        assert_eq!(draw(&mut renderer, 2), pixels);
        renderer.pipelines.depth = None;
        assert_eq!(draw(&mut renderer, 1), pixels);
        assert!(renderer.pass.depthAttachment().texture().is_none());
    }
}
