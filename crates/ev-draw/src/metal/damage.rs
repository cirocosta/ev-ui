//! Only an owned target has a provable starting image. Core Animation
//! pools drawable textures but gives no content guarantee on reacquisition.

use std::ptr;

use objc2_metal::{MTLCommandBuffer, MTLCommandBufferStatus, MTLScissorRect};

#[cfg(debug_assertions)]
use super::{Buffer, Layout, MetalError, OffscreenTarget};
use super::{CommandBuffer, MetalRenderer, Present, Target};
use crate::color::Palette;
use crate::damage::{changed, same_palette};
use crate::frame::{Frame, SlotId};
use crate::instance::Instance;

#[derive(Default)]
pub(super) struct History {
    fence: Option<CommandBuffer>,
    frame: Frame,
    palette: Palette,
    atlas: (u32, u32),
    contrast: u32,
}

impl MetalRenderer {
    pub(super) fn damage(
        &mut self,
        target: &Target<'_>,
        present: Present,
        frame: &Frame,
        palette: &Palette,
        command: &CommandBuffer,
        reused: bool,
    ) -> Option<MTLScissorRect> {
        let target = match (target, present) {
            (Target::Offscreen(target), Present::Now) if frame.image_draws().is_empty() => target,
            _ => {
                self.history = None;
                return None;
            }
        };
        let last = self.history.get_or_insert_with(Box::default);
        // check the installed table. Workers can already be assembling
        // a later epoch than the renderer took for this frame.
        let atlas = (self.pages.slot_base(), self.pages.slot_count());
        let contrast = self.text_contrast.to_bits();
        // both fences are retained, so identity proves the previous
        // successful submission went to this exact target. Never wait.
        let same_target = last
            .fence
            .as_deref()
            .zip(target.latest.as_deref())
            .is_some_and(|(a, b)| ptr::eq(a, b) && a.status() == MTLCommandBufferStatus::Completed);
        let old = &last.frame;
        let rect = if same_target
            && last.atlas == atlas
            && self.atlas_cost.uploaded_bytes == 0
            && last.contrast == contrast
            && same_palette(&last.palette, palette)
            && old.size() == frame.size()
            && old.scale() == frame.scale()
            && old.clear() == frame.clear()
        {
            // index list reuse proves the spans and layer counts match.
            // slots and owner generations can change independently.
            let same_retained = reused
                && old.arena_id == frame.arena_id
                && old.slots() == frame.slots()
                && old.owners == frame.owners;
            if same_retained
                && old
                    .layers()
                    .zip(frame.layers())
                    .all(|(a, b)| same_transients(a.mid, b.mid) && same_transients(a.over, b.over))
            {
                // explicit submissions still render. keep the snapshot.
                last.fence = Some(command.clone());
                return None;
            }
            changed(old, frame, target.width(), target.height(), same_retained)
                .filter(|area| !area.is_empty())
                .map(|area| {
                    let (width, height) = area.size();
                    MTLScissorRect {
                        x: area.left,
                        y: area.top,
                        width,
                        height,
                    }
                })
        } else {
            None
        };
        if same_target && reused {
            last.frame.copy_except_spans(frame);
        } else {
            last.frame.copy_submission_from(frame);
        }
        last.palette.clone_from(palette);
        last.atlas = atlas;
        last.contrast = contrast;
        last.fence = Some(command.clone());
        rect
    }

    #[cfg(debug_assertions)]
    pub(super) fn reference(
        &mut self,
        damage: Option<MTLScissorRect>,
        command: &CommandBuffer,
        frame: &Frame,
        input: (&Buffer, &Layout),
        size: (usize, usize),
    ) -> Result<Option<OffscreenTarget>, MetalError> {
        static VERIFY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if damage.is_none()
            || !VERIFY.get_or_init(|| std::env::var("EV_DRAW_VERIFY_DAMAGE").as_deref() == Ok("1"))
        {
            return Ok(None);
        }
        let reference = self.create_offscreen(size.0, size.1)?;
        self.attachment.setTexture(Some(&reference.texture));
        self.encode_pass(
            command,
            frame,
            input,
            size,
            None,
            #[cfg(feature = "perf")]
            &mut None,
        )?;
        Ok(Some(reference))
    }
}

// compare exact words in registers and stop at the first changed transient.
fn same_transients(a: &[(Instance, SlotId)], b: &[(Instance, SlotId)]) -> bool {
    fn bits(&(instance, id): &(Instance, SlotId)) -> [u32; 9] {
        let Instance {
            rect,
            fill,
            border,
            glyph,
            shape,
        } = instance;
        let [x, y, w, h] = rect.map(f32::to_bits);
        [x, y, w, h, fill, border, glyph, shape, id.0]
    }
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(a, b)| bits(a).into_iter().zip(bits(b)).all(|(x, y)| x == y))
}

// both passes used the same immutable frame buffers, resolved images and
// atlas. A second submission could take newer uploads and skew the check.
#[cfg(debug_assertions)]
pub(super) fn compare(
    target: &mut OffscreenTarget,
    mut reference: OffscreenTarget,
    command: &CommandBuffer,
) {
    target.latest = Some(command.clone());
    reference.latest = Some(command.clone());
    let actual = target.read().expect("reading partial frame");
    let expected = reference.read().expect("reading full frame");
    if let Some(i) = actual.iter().zip(&expected).position(|(a, b)| a != b) {
        let pixel = i / 4;
        panic!(
            "partial frame differs at ({}, {}) byte {i}, got {} instead of {}",
            pixel % target.width(),
            pixel / target.width(),
            actual[i],
            expected[i]
        );
    }
}

#[test]
fn transient_comparison_preserves_signed_zero_and_nan_payloads() {
    let mut instance = Instance::default();
    instance.rect[0] = f32::from_bits(0x7fc0_0001);
    let a = [(instance, SlotId(0))];
    let mut b = a;
    assert!(same_transients(&a, &b));
    b[0].0.rect[1] = -0.0;
    assert!(!same_transients(&a, &b));
    b = a;
    b[0].0.rect[0] = f32::from_bits(0x7fc0_0002);
    assert!(!same_transients(&a, &b));
}
