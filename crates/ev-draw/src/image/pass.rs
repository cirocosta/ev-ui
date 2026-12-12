//! What a renderer does with a frame's image draws, shared by the headless
//! and the Metal renderer: decide which are on or near the screen, look
//! their images up, and keep the images a frame draws alive until that
//! frame has left the GPU.
//!
//! A draw whose rectangle (moved by its slot, cut by the slot's clip)
//! meets the window is `Visible`: it resolves to an image, or to its
//! fallback, or draws nothing and asks the store to load it. One within
//! [`NEAR`] logical pixels is `Near`: it only asks, so the tiles a scroll
//! is about to reveal are ready before they are needed. Others are skipped
//! without a lookup.

use std::collections::VecDeque;
use std::ops::Range;
use std::time::Instant;

use super::{Demand, Image, ImageDraw, ImageStore};
use crate::frame::{Frame, Slot};
use crate::geom::Size;

/// prefetch distance in logical pixels. both the draw and any explicit
/// clip must come within this distance of the window.
pub const NEAR: f32 = 256.0;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Reach {
    Off,
    Near,
    Visible,
}

fn reach(draw: &ImageDraw, slot: &Slot, view: Size) -> Reach {
    let (x0, y0) = (draw.rect.x + slot.offset[0], draw.rect.y + slot.offset[1]);
    let (x1, y1) = (x0 + draw.rect.w, y0 + draw.rect.h);
    let [x, y, w, h] = slot.clip;
    let clipped = w > 0.0 && h > 0.0;
    let (left, top, right, bottom) = if clipped {
        (
            x.max(0.0),
            y.max(0.0),
            (x + w).min(view.w),
            (y + h).min(view.h),
        )
    } else {
        (0.0, 0.0, view.w, view.h)
    };
    let meets = |margin: f32| {
        // a wide draw can span a gap between the clip and the window.
        // allow just one margin for that gap.
        (!clipped || (left < right + margin && top < bottom + margin))
            && x0 < right + margin
            && x1 > left - margin
            && y0 < bottom + margin
            && y1 > top - margin
    };
    if meets(0.0) {
        Reach::Visible
    } else if meets(NEAR) {
        Reach::Near
    } else {
        Reach::Off
    }
}

/// An image draw ready to encode: the draw, its slot, and the image that
/// answers it (the fallback's when the key is not ready).
pub struct ResolvedImage {
    pub draw: ImageDraw,
    pub slot: Slot,
    pub image: Image,
}

/// The images of one frame, and of the frames still in flight.
#[derive(Default)]
pub struct FrameImages {
    resolved: Vec<ResolvedImage>,
    layers: Vec<Range<usize>>,
    flight: VecDeque<(u64, Vec<Image>)>,
    spare: Vec<Vec<Image>>,
    drawn: u32,
    missing: u32,
    pub(crate) deferred_at: Option<u64>,
    nanos: u64,
}

impl FrameImages {
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts a new pass without resolving any image layers.
    pub(crate) fn begin_frame(&mut self, store: Option<&ImageStore>) {
        self.resolved.clear();
        self.layers.clear();
        self.drawn = 0;
        self.missing = 0;
        self.deferred_at = None;
        self.nanos = 0;
        if let Some(store) = store {
            store.advance_frame();
        }
    }

    /// Resolves the frame's image draws, layer by layer, and starts the
    /// store's next frame. Without a store every draw counts as missing.
    pub fn resolve(&mut self, store: Option<&ImageStore>, frame: &Frame) {
        let started = Instant::now();
        self.begin_frame(store);
        // layer() already returns an empty slice for missing ranges.
        if !frame.image_draws().is_empty() {
            self.resolve_layers(store, frame);
        }
        self.nanos = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
    }

    fn resolve_layers(&mut self, store: Option<&ImageStore>, frame: &Frame) {
        for layer in frame.layers() {
            let first = self.resolved.len();
            for (draw, slot_id) in layer.images {
                let Some(slot) = frame.slots().get(slot_id.0 as usize) else {
                    self.missing += 1;
                    continue;
                };
                if !draw.is_valid_in(*slot) {
                    self.missing += 1;
                    continue;
                }
                let seen = reach(draw, slot, frame.size());
                if seen == Reach::Off {
                    continue;
                }
                let Some(store) = store else {
                    if seen == Reach::Visible {
                        self.missing += 1;
                    }
                    continue;
                };
                let image = store.resolve(draw.key);
                if image.is_none() {
                    // sample before admission so a worker that immediately
                    // releases a slot cannot slip past this frame's wait.
                    let epoch = store.capacity_epoch();
                    if store.try_demand(draw.key) == Demand::Deferred && seen == Reach::Visible {
                        self.deferred_at.get_or_insert(epoch);
                    }
                }
                if seen == Reach::Near {
                    continue;
                }
                let image = image.or_else(|| {
                    (!draw.fallback.is_none())
                        .then(|| store.resolve(draw.fallback))
                        .flatten()
                });
                match image {
                    Some(image) => {
                        self.resolved.push(ResolvedImage {
                            draw: *draw,
                            slot: *slot,
                            image,
                        });
                        self.drawn += 1;
                    }
                    None => self.missing += 1,
                }
            }
            self.layers.push(first..self.resolved.len());
        }
    }

    pub(crate) fn needs_retry(&self, store: Option<&ImageStore>) -> bool {
        self.deferred_at
            .is_some_and(|epoch| store.is_some_and(|s| s.capacity_epoch() != epoch))
    }

    /// The resolved draws of layer `index`, in paint order.
    pub fn layer(&self, index: usize) -> &[ResolvedImage] {
        self.layers
            .get(index)
            .map_or(&[], |range| &self.resolved[range.clone()])
    }

    /// Every resolved draw, bottom layer first.
    pub fn all(&self) -> &[ResolvedImage] {
        &self.resolved
    }

    /// Draws that found an image, and visible draws that did not.
    pub fn counts(&self) -> (u32, u32) {
        (self.drawn, self.missing)
    }

    /// Time the last `resolve` took, in nanoseconds.
    pub fn nanos(&self) -> u64 {
        self.nanos
    }

    /// Keeps the images of this frame alive until `collect` is told that
    /// frame `serial` is done.
    pub fn retain(&mut self, serial: u64) {
        if self.resolved.is_empty() {
            return;
        }
        let mut held = self.spare.pop().unwrap_or_default();
        held.extend(self.resolved.iter().map(|r| r.image.clone()));
        self.flight.push_back((serial, held));
    }

    /// Lets go of the images of frames up to `completed`.
    pub fn collect(&mut self, completed: u64) {
        while self.flight.front().is_some_and(|(s, _)| *s <= completed) {
            if let Some((_, mut held)) = self.flight.pop_front() {
                held.clear();
                self.spare.push(held);
            }
        }
    }

    /// Frames whose images are still held.
    pub fn in_flight(&self) -> usize {
        self.flight.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::Rect;
    use crate::image::ImageKey;

    #[test]
    fn reach_follows_the_slot_and_the_clip() {
        let draw = ImageDraw::new(Rect::new(0.0, 0.0, 100.0, 100.0), ImageKey(1));
        let view = Size::new(500.0, 500.0);
        let at = |x: f32, y: f32, clip: Rect| Slot::new(crate::geom::Point::new(x, y), clip, 1.0);
        let none = Rect::default();
        assert_eq!(reach(&draw, &at(10.0, 10.0, none), view), Reach::Visible);
        assert_eq!(reach(&draw, &at(0.0, 600.0, none), view), Reach::Near);
        assert_eq!(reach(&draw, &at(0.0, 2000.0, none), view), Reach::Off);
        assert_eq!(reach(&draw, &at(-150.0, 0.0, none), view), Reach::Near);
        for clip in [
            Rect::new(1000.0, 0.0, 0.0, 5.0),
            Rect::new(0.0, 1000.0, 5.0, -1.0),
        ] {
            assert_eq!(reach(&draw, &at(0.0, 0.0, clip), view), Reach::Visible);
        }
        // the clip cuts the window: this rectangle is outside it
        let clip = Rect::new(0.0, 300.0, 500.0, 200.0);
        assert_eq!(reach(&draw, &at(0.0, 0.0, clip), view), Reach::Near);
        assert_eq!(reach(&draw, &at(0.0, 250.0, clip), view), Reach::Visible);
    }
}
