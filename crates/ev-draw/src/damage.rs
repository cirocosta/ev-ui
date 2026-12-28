//! The part of a target that a new frame can change. A renderer must know
//! that the target still holds the earlier frame before it draws only this.

use crate::color::Palette;
use crate::frame::{Frame, Layer, Slot};
use crate::instance::{SEGMENT, SOFT};

// keep subpixel precision in device space. apply the bound to one
// logical pixel too, so flushing a subnormal offset cannot move a draw.
const DEVICE_LIMIT: f32 = 1_048_576.0;

// comparing every packed color lets the compiler vectorize this fixed table.
pub(crate) fn same_palette(a: &Palette, b: &Palette) -> bool {
    a.colors
        .iter()
        .zip(&b.colors)
        .fold(true, |same, (a, b)| same & (a.pack() == b.pack()))
}

/// The part that can differ, which is empty if nothing does. `None` if it
/// is too large to be worth finding.
pub(crate) fn changed(
    old: &Frame,
    new: &Frame,
    width: usize,
    height: usize,
    same_retained: bool,
) -> Option<Area> {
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
    Some(area)
}

/// The device pixels that can differ between two frames.
#[derive(Clone, Copy)]
pub(crate) struct Area {
    width: usize,
    height: usize,
    pub left: usize,
    pub top: usize,
    right: usize,
    bottom: usize,
    scale: f32,
}

impl Area {
    pub fn size(&self) -> (usize, usize) {
        (
            self.right.min(self.width).saturating_sub(self.left),
            self.bottom.min(self.height).saturating_sub(self.top),
        )
    }

    pub fn is_empty(&self) -> bool {
        let (width, height) = self.size();
        width == 0 || height == 0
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
