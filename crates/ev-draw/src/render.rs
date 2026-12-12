//! Renderers. [`Renderer`] is what a backend implements; [`NullRenderer`]
//! is the headless one: it validates a frame against the arena and atlas
//! and counts what a GPU backend would do, so tests and perf cases need no
//! GPU.
//!
//! The index list is a list of (instance index, slot) pairs, 8 bytes each,
//! laid out layer by layer: `[L0 back][L0 fore][L1 back][L1 fore]...`.
//! It is kept while the frame's spans and layer boundaries stay the same.
//! An instance index counts across blocks (`block * block_capacity + at`);
//! transient `mid` and `over` instances have the top bit set and index a
//! separate buffer. Limit: this flat format addresses 2^31 instances, which
//! the arena enforces (`arena::MAX_INSTANCES`). A GPU backend may use any
//! index format it likes, such as one buffer binding per block.

use std::sync::Arc;

use crate::arena::{Arena, Completed, HeapBlocks, Range, RendererClaim};
use crate::atlas::{Atlas, AtlasUpdates};
use crate::color::Palette;
use crate::frame::{Frame, Slot, Span};
use crate::image::{FrameImages, ImageDraw, ImageKey, ImageStore};
use crate::instance::Instance;

const TRANSIENT: u32 = 1 << 31;

/// What a render pass did, or would have done on a GPU.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct RenderStats {
    /// Draws issued, including images and arena block switches. Metal
    /// issues one extra draw per contiguous run of back entries in the
    /// same block when depth testing is enabled and one scissored clear
    /// when updating part of an offscreen target.
    pub draw_calls: u32,
    /// Logical instances, counted once across rendering passes.
    pub instances: u32,
    /// Index bytes written this frame: everything after a change of
    /// spans, only the transients when the list is reused.
    pub index_bytes: u32,
    /// The slot table, uploaded every frame.
    pub slot_bytes: u32,
    /// Atlas pixels uploaded this frame.
    pub atlas_bytes: u32,
    /// a skipped attempt advanced required atlas uploads. try the newest
    /// scene on the next presentation opportunity, even without new input.
    pub atlas_pending: bool,
    pub index_list_reused: bool,
    /// Image draws that found their image (or its fallback) this frame.
    pub images: u32,
    /// Visible image draws with nothing to draw yet: they asked the store
    /// to load, and draw nothing this frame.
    pub images_missing: u32,
    /// What resolving and encoding the frame's images cost the render
    /// thread, in nanoseconds.
    pub image_nanos: u64,
    /// no drawable was available or needed, required uploads are still
    /// pending (see [`Self::atlas_pending`]), or the headless renderer
    /// rejected a frame with stale or foreign instance ranges.
    pub skipped: bool,
}

/// Marks around one call on the render thread, in the native display timebase.
#[cfg(feature = "perf")]
#[derive(Copy, Clone, Debug)]
pub struct RenderInterval {
    pub begin: std::time::Duration,
    pub end: std::time::Duration,
}

/// Render-thread stages from one diagnostic attempt. Absent stages did not run.
#[cfg(feature = "perf")]
#[derive(Copy, Clone, Debug, Default)]
pub struct RenderTiming {
    pub atlas: Option<RenderInterval>,
    pub atlas_lock_wait: std::time::Duration,
    pub atlas_uploaded_bytes: usize,
    pub drawable: Option<RenderInterval>,
    pub command_buffer: Option<RenderInterval>,
    pub encode: Option<RenderInterval>,
    pub commit: Option<RenderInterval>,
    pub resize_wait: Option<RenderInterval>,
}

/// A backend that draws a [`Frame`].
pub trait Renderer {
    fn render(&mut self, frame: &Frame, palette: &Palette) -> RenderStats;
}

/// Validates and counts. Each render counts a frame submitted and treats
/// the previous one as complete, as a GPU backend does when its command
/// buffer finishes.
pub struct NullRenderer {
    arena: Arena,
    _claim: Arc<RendererClaim>,
    blocks: Arc<HeapBlocks>,
    atlas: Atlas,
    updates: AtlasUpdates,
    // the index list of spans, layer by layer: back, fore, back, fore...
    list: Vec<(u32, u32)>,
    // where each of those segments is in `list`, and the draws it takes
    segments: Vec<Segment>,
    // the transients of the last frame, layer by layer: mid, over, mid...
    transients: Vec<(u32, u32)>,
    transient_segments: Vec<Segment>,
    signature: Option<u64>,
    // what the index list was built from, to confirm a signature: the
    // spans, and how many of each a layer holds
    spans_back: Vec<Span>,
    spans_fore: Vec<Span>,
    layer_spans: Vec<[u32; 2]>,
    transient: Vec<Instance>,
    slots: Vec<Slot>,
    store: Option<ImageStore>,
    images: FrameImages,
}

/// One draw of a frame, in the order it paints.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum Drawn {
    Instance(Instance, Slot),
    /// An image draw, and the key it resolved to (the draw's fallback when
    /// the primary was not ready).
    Image(ImageDraw, Slot, ImageKey),
}

/// A run of entries of a list and the draws it takes.
#[derive(Copy, Clone, Default)]
struct Segment {
    start: u32,
    len: u32,
    draws: u32,
}

impl NullRenderer {
    /// uses the arena's heap blocks to read back the resolved draws.
    ///
    /// # Panics
    /// panics if `blocks` is not the provider of `arena` or the arena
    /// already has a renderer.
    pub fn new(arena: Arena, blocks: Arc<HeapBlocks>, atlas: Atlas) -> Self {
        Self {
            _claim: arena
                .claim_renderer(blocks.as_ref())
                .expect("null renderer"),
            arena,
            blocks,
            atlas,
            updates: AtlasUpdates::default(),
            list: Vec::new(),
            segments: Vec::new(),
            transients: Vec::new(),
            transient_segments: Vec::new(),
            signature: None,
            spans_back: Vec::new(),
            spans_fore: Vec::new(),
            layer_spans: Vec::new(),
            transient: Vec::new(),
            slots: Vec::new(),
            store: None,
            images: FrameImages::new(),
        }
    }

    /// Resolves image draws through `store`.
    #[must_use]
    pub fn with_images(mut self, store: ImageStore) -> Self {
        self.store = Some(store);
        self
    }

    /// a visible image was refused a queue slot and one has since opened.
    /// check on a store wake. the next render replaces this demand.
    pub fn images_need_retry(&self) -> bool {
        self.images.needs_retry(self.store.as_ref())
    }

    /// Frames whose images are still held, as a GPU would hold them.
    pub fn images_in_flight(&self) -> usize {
        self.images.in_flight()
    }

    /// The last frame's draws in paint order: per layer, its `back`
    /// instances, its images, its `mid` instances, its `fore` instances,
    /// its `over` instances. Images that did not resolve are absent.
    pub fn resolved_all(&self) -> Vec<Drawn> {
        let mut out = Vec::new();
        let capacity = self.arena.block_capacity();
        let read = |list: &[(u32, u32)], seg: Segment, out: &mut Vec<Drawn>| {
            for &(index, slot) in &list[seg.start as usize..(seg.start + seg.len) as usize] {
                let instance = if index & TRANSIENT == 0 {
                    let block = u16::try_from(index / capacity).unwrap_or(u16::MAX);
                    self.blocks.get(block, index % capacity)
                } else {
                    self.transient.get((index & !TRANSIENT) as usize).copied()
                };
                let slot = self.slots.get(slot as usize).copied().unwrap_or_default();
                out.push(Drawn::Instance(instance.unwrap_or_default(), slot));
            }
        };
        for layer in 0..self.segments.len() / 2 {
            read(&self.list, self.segments[layer * 2], &mut out);
            for r in self.images.layer(layer) {
                out.push(Drawn::Image(r.draw, r.slot, r.image.key()));
            }
            read(
                &self.transients,
                self.transient_segments[layer * 2],
                &mut out,
            );
            read(&self.list, self.segments[layer * 2 + 1], &mut out);
            read(
                &self.transients,
                self.transient_segments[layer * 2 + 1],
                &mut out,
            );
        }
        out
    }

    /// The last frame's draw list in draw order, each instance with its
    /// slot, read back from the arena.
    pub fn resolved(&self) -> impl Iterator<Item = (Instance, Slot)> + '_ {
        let capacity = self.arena.block_capacity();
        // per layer: back, mid, fore, over
        let draws = (0..self.segments.len() / 2).flat_map(move |layer| {
            let (back, fore) = (self.segments[layer * 2], self.segments[layer * 2 + 1]);
            let (mid, over) = (
                self.transient_segments[layer * 2],
                self.transient_segments[layer * 2 + 1],
            );
            [
                (&self.list, back),
                (&self.transients, mid),
                (&self.list, fore),
                (&self.transients, over),
            ]
        });
        draws
            .flat_map(|(list, seg)| list[seg.start as usize..(seg.start + seg.len) as usize].iter())
            .map(move |&(index, slot)| {
                let instance = if index & TRANSIENT == 0 {
                    let block = u16::try_from(index / capacity).unwrap_or(u16::MAX);
                    self.blocks.get(block, index % capacity)
                } else {
                    self.transient.get((index & !TRANSIENT) as usize).copied()
                };
                (
                    instance.unwrap_or_default(),
                    self.slots.get(slot as usize).copied().unwrap_or_default(),
                )
            })
    }

    /// Panics on a span outside its block or a slot outside the table.
    fn validate(&self, frame: &Frame) {
        let capacity = u64::from(self.arena.block_capacity());
        for span in frame.back().iter().chain(frame.fore()) {
            let Range { block, start, len } = span.range;
            assert!(
                self.arena.has_block(block) && u64::from(start) + u64::from(len) <= capacity,
                "span {:?} lies outside the arena",
                span.range
            );
            assert!(
                (span.slot.0 as usize) < frame.slots().len(),
                "span uses slot {} but the frame has {}",
                span.slot.0,
                frame.slots().len()
            );
        }
        for (draw, slot) in frame.image_draws() {
            assert!(
                (slot.0 as usize) < frame.slots().len(),
                "image uses slot {} but the frame has {}",
                slot.0,
                frame.slots().len()
            );
            assert!(
                draw.is_valid_in(frame.slots()[slot.0 as usize]),
                "invalid image draw {draw:?}"
            );
        }
        for (_, slot) in frame.mid_instances().iter().chain(frame.over_instances()) {
            assert!(
                (slot.0 as usize) < frame.slots().len(),
                "transient uses slot {} but the frame has {}",
                slot.0,
                frame.slots().len()
            );
        }
    }

    /// Appends `spans` to `list` and returns the segment they make: one
    /// draw per run of spans in the same block.
    fn index_spans(list: &mut Vec<(u32, u32)>, spans: &[Span], capacity: u32) -> Segment {
        let start = u32::try_from(list.len()).unwrap_or(u32::MAX);
        let mut draws = 0;
        let mut block = None;
        for span in spans {
            if block != Some(span.range.block) {
                block = Some(span.range.block);
                draws += 1;
            }
            let base = u32::from(span.range.block) * capacity + span.range.start;
            debug_assert!(base + span.range.len <= TRANSIENT);
            let slot = span.slot.0;
            list.extend((0..span.range.len).map(|i| (base + i, slot)));
        }
        Segment {
            start,
            len: u32::try_from(list.len()).unwrap_or(u32::MAX) - start,
            draws,
        }
    }

    /// Appends `source` to `list` and the instances to `transient`.
    fn index_transients(
        list: &mut Vec<(u32, u32)>,
        transient: &mut Vec<Instance>,
        source: &[(Instance, crate::frame::SlotId)],
    ) -> Segment {
        let start = u32::try_from(list.len()).unwrap_or(u32::MAX);
        for (instance, slot) in source {
            let at = u32::try_from(transient.len()).unwrap_or(0);
            transient.push(*instance);
            list.push((at | TRANSIENT, slot.0));
        }
        Segment {
            start,
            len: u32::try_from(source.len()).unwrap_or(u32::MAX),
            draws: u32::from(!source.is_empty()),
        }
    }
}

impl Renderer for NullRenderer {
    /// The palette is not consulted: nothing is drawn, so no color is
    /// resolved.
    fn render(&mut self, frame: &Frame, _palette: &Palette) -> RenderStats {
        if cfg!(debug_assertions) {
            self.validate(frame);
        }
        let Ok(serial) = self.arena.begin_submission(frame) else {
            return RenderStats {
                skipped: true,
                ..RenderStats::default()
            };
        };
        // a frame is complete once the next one begins: nothing is queued
        self.arena
            .collect_frame(Completed::new(serial - 1), &frame.reclaims);
        self.images.collect(serial - 1);
        self.atlas.take_updates(&mut self.updates);

        self.slots.clear();
        self.slots.extend_from_slice(frame.slots());

        let capacity = self.arena.block_capacity();
        // a matching hash is not proof: compare the lists and the layer
        // boundaries themselves
        let counts = |l: crate::frame::Layer<'_>| {
            [
                u32::try_from(l.back.len()).unwrap_or(u32::MAX),
                u32::try_from(l.fore.len()).unwrap_or(u32::MAX),
            ]
        };
        let reused = self.signature == Some(frame.spans_signature())
            && self.spans_back == frame.back()
            && self.spans_fore == frame.fore()
            && self
                .layer_spans
                .iter()
                .copied()
                .eq(frame.layers().map(counts));
        if !reused {
            self.list.clear();
            self.segments.clear();
            self.layer_spans.clear();
            for layer in frame.layers() {
                let back = Self::index_spans(&mut self.list, layer.back, capacity);
                let fore = Self::index_spans(&mut self.list, layer.fore, capacity);
                self.segments.extend([back, fore]);
                self.layer_spans.push(counts(layer));
            }
            self.signature = Some(frame.spans_signature());
            self.spans_back.clear();
            self.spans_back.extend_from_slice(frame.back());
            self.spans_fore.clear();
            self.spans_fore.extend_from_slice(frame.fore());
        }
        self.transient.clear();
        self.transients.clear();
        self.transient_segments.clear();
        for layer in frame.layers() {
            let mid = Self::index_transients(&mut self.transients, &mut self.transient, layer.mid);
            let over =
                Self::index_transients(&mut self.transients, &mut self.transient, layer.over);
            self.transient_segments.extend([mid, over]);
        }

        self.images.resolve(self.store.as_ref(), frame);
        self.images.retain(serial);
        let (drawn, missing) = self.images.counts();
        let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        let instances = count(self.list.len() + self.transients.len());
        let written = if reused {
            self.transients.len()
        } else {
            instances as usize
        };
        RenderStats {
            draw_calls: self
                .segments
                .iter()
                .chain(&self.transient_segments)
                .map(|segment| segment.draws)
                .sum::<u32>()
                + drawn,
            instances,
            index_bytes: count(written * size_of::<(u32, u32)>()),
            slot_bytes: count(self.slots.len() * size_of::<Slot>()),
            atlas_bytes: count(self.updates.bytes.len()),
            atlas_pending: false,
            index_list_reused: reused,
            images: drawn,
            images_missing: missing,
            image_nanos: self.images.nanos(),
            skipped: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunk::ChunkBuilder;
    use crate::frame::SlotId;
    use crate::geom::Size;

    #[test]
    fn retained_span_validation_does_not_wait_for_arena_state() {
        let heap = Arc::new(HeapBlocks::new());
        let arena = Arena::new(heap.clone(), 1);
        let mut renderer = NullRenderer::new(arena.clone(), heap, Atlas::new(64));
        let mut builder = ChunkBuilder::new();
        builder.back(Instance::default());
        builder.fore(Instance::default());
        let mut frame = Frame::new();
        let slot = frame.slot(Slot::default());
        frame.draw(&builder.finish(Size::default(), &arena), slot);
        let palette = Palette::default();
        assert!(!renderer.render(&frame, &palette).skipped);

        // only validation can proceed while reclamation holds the lock.
        // replay still needs it to reserve the dropped chunk's ranges.
        let (done, validated) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let held = arena.hold_state();
            scope.spawn(|| {
                renderer.validate(&frame);
                let _ = done.send(());
            });
            let result = validated.recv_timeout(std::time::Duration::from_secs(5));
            drop(held);
            result.expect("validation waited for allocator state");
        });
        assert!(!renderer.render(&frame, &palette).skipped);
    }

    #[test]
    fn final_retained_index_below_the_transient_bit_is_valid() {
        let capacity = 1 << 15;
        let span = Span {
            range: Range {
                block: u16::MAX,
                start: capacity - 1,
                len: 1,
            },
            slot: SlotId(7),
        };
        let mut list = Vec::new();
        NullRenderer::index_spans(&mut list, &[span], capacity);
        assert_eq!(list, [(TRANSIENT - 1, 7)]);
    }
}
