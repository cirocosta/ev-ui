//! Only an owned target has a provable starting image. Core Animation
//! pools drawable textures but gives no content guarantee on reacquisition.

use std::ptr;

use objc2_metal::{MTLCommandBuffer, MTLCommandBufferStatus, MTLScissorRect};

#[cfg(debug_assertions)]
use super::{Buffer, Layout, MetalError, OffscreenTarget};
use super::{CommandBuffer, MetalRenderer, Present, Target};
use crate::color::Palette;
use crate::frame::{Frame, Layer, Slot, SlotId};
use crate::instance::{Instance, SEGMENT, SOFT};

// keep subpixel precision in device space. apply the bound to one
// logical pixel too, so flushing a subnormal offset cannot move a draw.
const DEVICE_LIMIT: f32 = 1_048_576.0;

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

// comparing every packed color lets the compiler vectorize this fixed table.
fn same_palette(a: &Palette, b: &Palette) -> bool {
    a.colors
        .iter()
        .zip(&b.colors)
        .fold(true, |same, (a, b)| same & (a.pack() == b.pack()))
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

fn changed(
    old: &Frame,
    new: &Frame,
    width: usize,
    height: usize,
    same_retained: bool,
) -> Option<MTLScissorRect> {
    let scale = old.scale().0;
    if !(f32::MIN_POSITIVE..=DEVICE_LIMIT).contains(&scale) {
        return None;
    }
    let mut area = Area {
        width,
        height,
        left: width,
        top: height,
        right: 0,
        bottom: 0,
        scale,
    };
    area.include_changes(old, new, same_retained)?;
    area.include_changes(new, old, same_retained)?;
    let (w, h) = area.size();
    (w > 0 && h > 0).then_some(MTLScissorRect {
        x: area.left,
        y: area.top,
        width: w,
        height: h,
    })
}

struct Area {
    width: usize,
    height: usize,
    left: usize,
    top: usize,
    right: usize,
    bottom: usize,
    scale: f32,
}

impl Area {
    fn size(&self) -> (usize, usize) {
        (
            self.right.min(self.width).saturating_sub(self.left),
            self.bottom.min(self.height).saturating_sub(self.top),
        )
    }

    // compare corresponding paint positions in each layer and segment.
    // adding a transient can renumber every later slot without moving it.
    fn include_changes(&mut self, frame: &Frame, other: &Frame, same_retained: bool) -> Option<()> {
        let mut layers = other.layers();
        let mut owners = frame.span_owners();
        let mut prior_owners = other.span_owners();
        for layer in frame.layers() {
            let prior = layers.next().unwrap_or(Layer {
                back: &[],
                images: &[],
                mid: &[],
                fore: &[],
                over: &[],
            });
            if !same_retained {
                for (side, (spans, before)) in [(layer.back, prior.back), (layer.fore, prior.fore)]
                    .into_iter()
                    .enumerate()
                {
                    for (index, span) in spans.iter().enumerate() {
                        let slot = frame.slots().get(span.slot.0 as usize)?;
                        // a reclaimed range can reappear with the same address
                        // and slot but different contents. compare generations.
                        let owner = owners[side].next()?;
                        if let Some(old) = before.get(index)
                            && prior_owners[side].next()? == owner
                            && old.range == span.range
                            && other.slots().get(old.slot.0 as usize) == Some(slot)
                        {
                            continue;
                        }
                        self.clip(slot)?;
                    }
                    // leave both iterators at the next layer's first span.
                    for _ in spans.len()..before.len() {
                        prior_owners[side].next()?;
                    }
                }
            }
            for (draws, before) in [(layer.mid, prior.mid), (layer.over, prior.over)] {
                // the caret precedes the stationary focus ring. Match
                // from the end so blinking changes only the caret.
                let mut prior = before.iter().rev();
                for (instance, id) in draws.iter().rev() {
                    let slot = frame.slots().get(id.0 as usize)?;
                    if prior.next().is_some_and(|(old, id)| {
                        old == instance && other.slots().get(id.0 as usize) == Some(slot)
                    }) {
                        continue;
                    }
                    if instance.shape & (SEGMENT | SOFT) != 0 {
                        self.clip(slot)?;
                    } else {
                        self.include(instance.rect, slot.offset)?;
                    }
                }
            }
        }
        Some(())
    }

    fn clip(&mut self, slot: &Slot) -> Option<()> {
        // quads test the logical size, segments the scaled size. If
        // either rounds or flushes to zero the shader disables clipping.
        if slot.clip[2..]
            .iter()
            .any(|&v| v < f32::MIN_POSITIVE || v * self.scale < f32::MIN_POSITIVE)
        {
            return None;
        }
        self.include(slot.clip, [0.0; 2])
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn include(&mut self, rect: [f32; 4], offset: [f32; 2]) -> Option<()> {
        let [x, y, w, h] = rect.map(|v| v * self.scale);
        let [dx, dy] = offset.map(|v| (v * self.scale + 0.5).floor());
        // reserve two pixels for an antialiased edge, glyph snapping and
        // float rounding. Reject coordinates too large for subpixel math.
        if ![x, y, w, h, dx, dy].iter().all(|v| v.abs() <= DEVICE_LIMIT) || w < 0.0 || h < 0.0 {
            return None;
        }
        self.left = self.left.min((x + dx - 2.0).floor() as usize);
        self.top = self.top.min((y + dy - 2.0).floor() as usize);
        self.right = self.right.max((x + dx + w + 2.0).ceil() as usize);
        self.bottom = self.bottom.max((y + dy + h + 2.0).ceil() as usize);
        // the union only grows. on M6 the gallery costs 63% of a full
        // pass at half area and 99% at 90% area. leave margin for scenes
        // with less overdraw and stop here for full-window scrolls.
        let (w, h) = self.size();
        (w * h <= self.width * self.height / 2).then_some(())
    }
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
