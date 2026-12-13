//! Offscreen targets for tests, screenshots, and perf cases: a texture the
//! renderer draws into, and a readback of its pixels.
//!
//! The target owns what makes the readback sound. It is made by the
//! renderer, always `BGRA8Unorm` in shared storage, at a size whose pixel
//! count and byte count are computed with checked arithmetic. Rendering
//! into it goes through `Target::Offscreen`, and the renderer records the
//! command buffer of that frame inside the target: the target tracks its
//! own latest submission, and nothing is passed in by the caller. only
//! the same queue may submit again before that command finishes. `read`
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

use super::{CommandBuffer, Device, MetalError, MetalRenderer, PIXEL_FORMAT, Target};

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
    // the latest submission covers prior writes only in queue order.
    // a second queue can complete first and leave both readback and
    // partial redraw using a fence that misses an outstanding writer.
    pub(super) fn check_writer(&self, target: &Target<'_>) -> Result<(), MetalError> {
        if let Target::Offscreen(offscreen) = target
            && let Some(last) = &offscreen.latest
            && !matches!(
                last.status(),
                MTLCommandBufferStatus::Completed | MTLCommandBufferStatus::Error
            )
            && Retained::as_ptr(&last.commandQueue()) != Retained::as_ptr(&self.queue)
        {
            return Err(MetalError::new(
                "offscreen target has a pending write on another queue",
            ));
        }
        Ok(())
    }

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
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use objc2_metal::MTLCommandQueue;

    use super::*;
    use crate::arena::{Arena, HeapBlocks};
    use crate::atlas::Atlas;
    use crate::chunk::ChunkBuilder;
    use crate::color::{Palette, Rgba};
    use crate::frame::{Frame, Slot};
    use crate::geom::{Point, Rect, Scale, Size};
    use crate::instance::Instance;
    use crate::metal::{MetalBlocks, Present};
    use crate::render::NullRenderer;

    #[test]
    fn a_window_on_a_larger_target_clears_and_clips_to_the_visible_pixels() {
        let Some(device) = MetalRenderer::system_device() else {
            eprintln!("skipped: no Metal device");
            return;
        };
        let blocks = Arc::new(MetalBlocks::new(device.clone()));
        let arena = Arena::new(blocks.clone(), 32);
        let mut renderer = MetalRenderer::new(device, arena, blocks, Atlas::default()).unwrap();
        let mut target = renderer.create_offscreen(40, 32).unwrap();
        let mut frame = Frame::new();
        let palette = Palette::default();
        for (points, scale, width, height) in [
            ((16., 12.), 1., 16, 12),
            ((16., 12.), 2., 32, 24),
            ((17., 13.), 1.5, 26, 20),
            // the drawable can lag on one axis when the other shrinks.
            ((32., 12.), 2., 40, 24),
            ((16., 25.), 2., 32, 32),
            ((20., 16.), 2., 40, 32),
        ] {
            frame.begin(
                Size::new(points.0, points.1),
                Scale(scale),
                Rgba::hex(0x0000_00ff),
            );
            let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.));
            frame.over(
                Instance::quad(Rect::new(0., 0., 48., 48.), Rgba::hex(0xffff_ffff).into()),
                slot,
            );

            // use a readable texture in place of a drawable.
            let (_, command) = renderer
                .encode(
                    &frame,
                    &palette,
                    &mut Target::Offscreen(&mut target),
                    Present::InTransaction,
                    Some(crate::metal::window_pixels(&frame)),
                    #[cfg(feature = "perf")]
                    None,
                )
                .unwrap();
            target.latest = command;
            let bytes = target.read().unwrap();
            for (index, pixel) in bytes.as_chunks::<4>().0.iter().enumerate() {
                let (x, y) = (index % 40, index / 40);
                let expected = if x < width && y < height {
                    [255; 4]
                } else {
                    [0, 0, 0, 255]
                };
                assert_eq!(*pixel, expected, "{points:?} @{scale}x at ({x},{y})");
            }

            // an ordinary offscreen render owns the whole texture.
            renderer.render_to(
                &frame,
                &palette,
                Target::Offscreen(&mut target),
                Present::Now,
            );
            assert_eq!(target.read().unwrap(), [255; 40 * 32 * 4]);
        }
    }

    #[test]
    fn a_metal_timeline_requires_its_own_blocks_and_rejects_headless_readers() {
        let Some(device) = MetalRenderer::system_device() else {
            eprintln!("skipped: no Metal device");
            return;
        };
        let blocks = Arc::new(MetalBlocks::new(device.clone()));
        let arena = Arena::new(blocks.clone(), 1);
        let foreign = Arc::new(MetalBlocks::new(device.clone()));
        assert!(
            MetalRenderer::new(device.clone(), arena.clone(), foreign, Atlas::default()).is_err()
        );
        let _renderer =
            MetalRenderer::new(device, arena.clone(), blocks, Atlas::default()).unwrap();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            NullRenderer::new(arena, Arc::new(HeapBlocks::new()), Atlas::default())
        }));
        assert!(result.is_err());
    }

    #[test]
    fn a_metal_timeline_lasts_until_the_last_command_completion() {
        let Some(device) = MetalRenderer::system_device() else {
            eprintln!("skipped: no Metal device");
            return;
        };
        let blocks = Arc::new(MetalBlocks::new(device.clone()));
        let arena = Arena::new(blocks.clone(), 1);
        let open = |atlas| MetalRenderer::new(device.clone(), arena.clone(), blocks.clone(), atlas);
        assert!(open(Atlas::with_page_limit(64, 17)).is_err());
        let mut first = open(Atlas::default()).unwrap();
        assert!(open(Atlas::default()).is_err());

        let mut target = first.create_offscreen(1, 1).unwrap();
        let frame = temporary_quad(&arena);
        // reserve the preceding queue position so the frame cannot finish
        // before we try to start a new renderer.
        let gate = first.queue.commandBuffer().unwrap();
        gate.enqueue();
        let stats = first.render_to(
            &frame,
            &Palette::default(),
            Target::Offscreen(&mut target),
            Present::Now,
        );
        drop(first);
        let premature = open(Atlas::default());
        let pending = arena.stats().pending;
        gate.commit();
        assert_eq!(stats.instances, 1);
        assert!(premature.is_err());
        assert_eq!(pending, 1);
        let pixels = target.read().unwrap();
        assert_eq!(pixels, [0, 0, 255, 255]);
        let _second = open(Atlas::default()).unwrap();
        assert_eq!(target.read().unwrap(), pixels);
    }

    #[test]
    fn a_queue_handoff_cannot_lose_a_pending_target_writer() {
        // release the reserved position even on a failed assertion.
        struct Gate(CommandBuffer);
        impl Drop for Gate {
            fn drop(&mut self) {
                self.0.commit();
            }
        }

        fn finished(renderer: &MetalRenderer) -> bool {
            let start = Instant::now();
            while renderer.completed_serial() < renderer.submitted_serial() {
                if start.elapsed() > Duration::from_secs(5) {
                    return false;
                }
                std::thread::sleep(Duration::from_micros(100));
            }
            true
        }

        let Some(device) = MetalRenderer::system_device() else {
            eprintln!("skipped: no Metal device");
            return;
        };
        let open = || {
            let blocks = Arc::new(MetalBlocks::new(device.clone()));
            let arena = Arena::new(blocks.clone(), 1);
            MetalRenderer::new(device.clone(), arena, blocks, Atlas::default()).unwrap()
        };
        let (mut a, mut b) = (open(), open());
        let mut target = a.create_offscreen(32, 32).unwrap();
        let palette = Palette::default();
        let draw = |renderer: &mut MetalRenderer, frame: &Frame, target: &mut OffscreenTarget| {
            renderer.render_to(frame, &palette, Target::Offscreen(target), Present::Now)
        };
        let size = Size::new(32.0, 32.0);
        let mut frame = Frame::new();
        let gate = Gate(a.queue.commandBuffer().unwrap());
        gate.0.enqueue();
        frame.begin(size, Scale(1.0), Rgba::hex(0xff00_00ff));
        draw(&mut a, &frame, &mut target);
        draw(&mut a, &frame, &mut target);
        assert_eq!(a.submitted_serial(), 2, "same queue stays pipelined");
        let red = target.latest.clone().unwrap();
        frame.begin(size, Scale(1.0), Rgba::hex(0x0000_ffff));
        draw(&mut b, &frame, &mut target);
        let error = b.take_error();
        let submitted = b.submitted_serial();
        let done = finished(&b);
        let preserved = std::ptr::eq(Retained::as_ptr(&red), target.latest.as_deref().unwrap());
        drop(gate);
        assert!(done && finished(&a));

        // if blue completed ahead of red, scissoring to the caret now
        // leaves a red corner outside the damage rectangle.
        let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
        frame.over(
            Instance::quad(Rect::new(0.0, 0.0, 1.0, 1.0), Rgba::hex(0xffff_ffff).into()),
            slot,
        );
        let stats = draw(&mut b, &frame, &mut target);
        assert!(b.take_error().is_none() && finished(&b));
        let pixels = target.read().unwrap();
        assert_eq!(&pixels[..4], &[255; 4]);
        assert_eq!(&pixels[pixels.len() - 4..], &[255, 0, 0, 255]);
        assert_eq!(stats.draw_calls, 1, "full redraw after handoff");
        assert!(preserved);
        assert_eq!(
            error.unwrap().to_string(),
            "offscreen target has a pending write on another queue"
        );
        assert_eq!(submitted, 0);
        frame.slot_mut(slot).offset[0] = 1.0;
        let moved = draw(&mut b, &frame, &mut target);
        assert_eq!(moved.draw_calls, 2, "partial redraw on the same queue");
        assert!(finished(&b));
        assert_eq!(&target.read().unwrap()[..4], &[255, 0, 0, 255]);
    }

    fn temporary_quad(arena: &Arena) -> Frame {
        let size = Size::new(1.0, 1.0);
        let mut frame = Frame::new();
        frame.begin(size, Scale(1.0), Rgba::TRANSPARENT);
        let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
        let mut builder = ChunkBuilder::new();
        builder.back(Instance::quad(
            Rect::new(0.0, 0.0, 1.0, 1.0),
            Rgba::hex(0xff00_00ff).into(),
        ));
        frame.draw(&builder.finish(size, arena), slot);
        frame
    }

    fn draw_quad(renderer: &mut MetalRenderer, frame: &Frame) {
        let mut target = renderer.create_offscreen(1, 1).unwrap();
        let stats = renderer.render_to(
            frame,
            &Palette::default(),
            Target::Offscreen(&mut target),
            Present::Now,
        );
        assert_eq!(stats.instances, 1);
        assert_eq!(target.read().unwrap(), [0, 0, 255, 255]);
    }

    #[test]
    fn metal_handoffs_reclaim_the_previous_renderers_ranges() {
        let Some(device) = MetalRenderer::system_device() else {
            eprintln!("skipped: no Metal device");
            return;
        };
        let blocks = Arc::new(MetalBlocks::new(device.clone()));
        let arena = Arena::new(blocks.clone(), 1);
        for serial in 1..=6 {
            let mut renderer = MetalRenderer::new(
                device.clone(),
                arena.clone(),
                blocks.clone(),
                Atlas::default(),
            )
            .unwrap();
            assert_eq!(renderer.submitted_serial(), 0);
            assert_eq!(renderer.completed_serial(), 0);
            assert_eq!(renderer.last_gpu_time(), None);
            draw_quad(&mut renderer, &temporary_quad(&arena));
            assert_eq!(renderer.submitted_serial(), serial);
            assert_eq!(renderer.completed_serial(), serial);
        }
        // each upload precedes the first collection on the new queue.
        assert_eq!(arena.stats().blocks, 2);
        assert_eq!(arena.stats().pending, 1);
    }

    #[test]
    fn metal_handoff_reserves_replay_before_collection_and_honors_discard() {
        let Some(device) = MetalRenderer::system_device() else {
            eprintln!("skipped: no Metal device");
            return;
        };
        let blocks = Arc::new(MetalBlocks::new(device.clone()));
        let arena = Arena::new(blocks.clone(), 1);
        let open = || {
            MetalRenderer::new(
                device.clone(),
                arena.clone(),
                blocks.clone(),
                Atlas::default(),
            )
            .unwrap()
        };
        let mut frame = temporary_quad(&arena);
        draw_quad(&mut open(), &frame);
        draw_quad(&mut open(), &frame);
        assert_eq!(arena.stats().pending, 1);
        let mut final_renderer = open();
        final_renderer.discard_frame(&mut frame);
        assert_eq!(arena.stats().pending, 0);
        assert_eq!(final_renderer.submitted_serial(), 0);
        assert_eq!(final_renderer.completed_serial(), 0);
    }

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
