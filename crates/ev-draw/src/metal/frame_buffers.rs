//! The buffers a frame writes: a ring of small per-frame buffers (palette,
//! uniforms, slot table, transient entries and instances) and the
//! persistent index list of `back` and `fore` spans.
//!
//! No buffer is ever waited for. A buffer is written only when the serial
//! of the last frame that used it is at most the completed serial, that
//! is, when that frame's command buffer has finished. When none is free
//! the pool grows by one, so its size settles at the number of frames in
//! flight.

use super::blocks::Mapped;
use super::{Device, MetalError};
use crate::arena::Range;
use crate::frame::{Frame, Span};

/// Offsets in a frame buffer are 256-byte aligned, the widest alignment
/// any Metal GPU asks of a buffer binding.
const ALIGN: usize = 256;
const FIRST_FRAME_BYTES: usize = 64 * 1024;

pub(super) const PALETTE_OFFSET: usize = 0;
pub(super) const PALETTE_BYTES: usize = 256 * 4;
pub(super) const UNIFORMS_OFFSET: usize = PALETTE_OFFSET + PALETTE_BYTES;
pub(super) const SLOTS_OFFSET: usize = UNIFORMS_OFFSET + ALIGN;

fn align(n: usize) -> usize {
    n.div_ceil(ALIGN) * ALIGN
}

/// Where each part of a frame buffer starts, for one frame's counts.
#[derive(Copy, Clone)]
pub(super) struct Layout {
    pub index: usize,
    pub instances: usize,
    pub total: usize,
}

impl Layout {
    pub(super) fn new(slots: usize, transients: usize) -> Self {
        // at least one slot, so that a transient clamped to slot 0 reads
        // inside the buffer when the frame has no slots at all
        let slots = slots.max(1);
        let index = align(SLOTS_OFFSET + slots * 32);
        let instances = align(index + transients * 8);
        Self {
            index,
            instances,
            total: instances + transients * 32,
        }
    }
}

struct Entry {
    mapped: Mapped,
    serial: u64,
}

/// The per-frame buffers.
#[derive(Default)]
pub(super) struct Ring {
    entries: Vec<Entry>,
    /// The entry `take` returned last, for `mark_taken`.
    taken: Option<usize>,
}

impl Ring {
    /// A buffer of at least `bytes` that no unfinished frame uses. It
    /// keeps its old serial until [`Ring::mark_taken`]: a frame that is
    /// skipped submits nothing, so nothing would ever complete a serial
    /// it was tagged with, and the buffer would stay "in flight" for good.
    pub(super) fn take(
        &mut self,
        device: &Device,
        bytes: usize,
        completed: u64,
    ) -> Result<&mut Mapped, MetalError> {
        let at = if let Some(at) = self.entries.iter().position(|e| e.serial <= completed) {
            at
        } else {
            let mapped = Mapped::new(device, bytes.max(FIRST_FRAME_BYTES), "a frame buffer")?;
            // free (serial 0) until the frame that uses it is submitted
            self.entries.push(Entry { mapped, serial: 0 });
            self.entries.len() - 1
        };
        let entry = &mut self.entries[at];
        if entry.mapped.len() < bytes {
            // the old buffer stays alive in any command buffer that bound it
            let grown = (entry.mapped.len() * 2).max(bytes);
            entry.mapped = Mapped::new(device, grown, "a frame buffer")?;
        }
        self.taken = Some(at);
        Ok(&mut entry.mapped)
    }

    /// Marks the buffer `take` returned as used by submitted frame
    /// `serial`.
    pub(super) fn mark_taken(&mut self, serial: u64) {
        if let Some(entry) = self.taken.take().and_then(|at| self.entries.get_mut(at)) {
            entry.serial = serial;
        }
    }

    /// Buffers allocated so far.
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }
}

/// Consecutive entries of the index list that read one arena block.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) struct Run {
    pub block: u16,
    pub first: u32,
    pub count: u32,
}

struct List {
    mapped: Mapped,
    serial: u64,
}

/// The runs of one layer's `back` and `fore` segments, as ranges of
/// `IndexLists::runs`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct LayerRuns {
    pub back: std::ops::Range<usize>,
    pub fore: std::ops::Range<usize>,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Allocation {
    New,
    Grow,
}

/// The index list of every layer's `back` then `fore` instances (`[L0
/// back][L0 fore][L1 back]...`), as (instance index in its block, slot)
/// pairs, kept while the frame's spans signature, spans and layer
/// boundaries stay the same. A rewrite goes to another buffer than the
/// current one, and only to one whose last frame has completed, so a frame
/// in flight keeps reading the list it started with.
#[derive(Default)]
pub(super) struct IndexLists {
    #[cfg(test)]
    pub(super) fail_allocation: Option<Allocation>,
    pool: Vec<List>,
    current: Option<usize>,
    signature: Option<u64>,
    // the spans the current list was built from: a matching hash is not
    // proof, so a reuse compares these exactly
    built_back: Vec<Span>,
    built_fore: Vec<Span>,
    // and how many spans of each kind a layer held
    built_layers: Vec<[u32; 2]>,
    // and what they were checked against: a block that opens later makes a
    // span valid that was not
    built_bounds: Option<(usize, usize)>,
    /// Every segment's runs, in list order; `layers` says which are whose.
    pub runs: Vec<Run>,
    pub layers: Vec<LayerRuns>,
}

fn layer_counts(layer: crate::frame::Layer<'_>) -> [u32; 2] {
    [
        u32::try_from(layer.back.len()).unwrap_or(u32::MAX),
        u32::try_from(layer.fore.len()).unwrap_or(u32::MAX),
    ]
}

/// What a span must stay inside: the instances of each arena block the
/// renderer has bound, and the frame's slot table. A frame can name spans
/// outside them (a chunk of another arena, a `SlotId` made by hand), and
/// the GPU does not check what it reads, so the renderer does: a span
/// outside draws nothing.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) struct Bounds<'a> {
    /// Instances in each block buffer, by block id.
    pub blocks: &'a [u32],
    /// Entries in the frame's slot table.
    pub slots: usize,
}

impl Bounds<'_> {
    /// The instances of `span` to draw: all of them when the span lies
    /// inside its block and names a slot of the table, none otherwise.
    pub(super) fn count(&self, span: &Span) -> u32 {
        let Range { block, start, len } = span.range;
        let inside = self
            .blocks
            .get(usize::from(block))
            .is_some_and(|&capacity| start.checked_add(len).is_some_and(|end| end <= capacity));
        if inside && (span.slot.0 as usize) < self.slots {
            len
        } else {
            0
        }
    }
}

/// Appends the runs of one segment; a run never spans two segments, which
/// the transients of a layer may separate in draw order.
fn push_runs(
    runs: &mut Vec<Run>,
    spans: &[Span],
    first: &mut u32,
    bounds: Bounds<'_>,
) -> Result<(), MetalError> {
    let start = runs.len();
    for span in spans {
        let (block, count) = (span.range.block, bounds.count(span));
        if count == 0 {
            continue;
        }
        // repeated draws of the same chunk can outgrow the index list
        // even though every individual span fits its block.
        let end = first
            .checked_add(count)
            .ok_or_else(|| MetalError::new("too many entries in the Metal index list"))?;
        let open = runs.len() > start;
        match runs.last_mut() {
            Some(run) if open && run.block == block => run.count = end - run.first,
            _ => runs.push(Run {
                block,
                first: *first,
                count,
            }),
        }
        *first = end;
    }
    Ok(())
}

impl IndexLists {
    /// Images and transients occupy no retained entries. Consecutive
    /// backs on either side of them can share the opaque draw, even
    /// across layers. A fore entry or a block switch breaks the run.
    pub(super) fn opaque_runs(&self) -> impl Iterator<Item = Run> {
        let mut runs = self
            .layers
            .iter()
            .flat_map(|layer| &self.runs[layer.back.clone()])
            .copied()
            .peekable();
        std::iter::from_fn(move || {
            let mut run = runs.next()?;
            while let Some(next) =
                runs.next_if(|next| next.block == run.block && next.first == run.first + run.count)
            {
                run.count += next.count;
            }
            Some(run)
        })
    }

    /// Number of retained entries preceding a run boundary, across all
    /// layers. Empty segments leave the boundary where it was.
    pub(super) fn entries_before(&self, end: usize) -> u32 {
        self.runs[..end]
            .last()
            .map_or(0, |run| run.first + run.count)
    }

    /// Brings the list up to date for `frame`. Returns whether it was
    /// reused and the bytes written. The list is not tagged: the caller
    /// calls [`IndexLists::mark_current`] once the frame is submitted (a
    /// skipped frame completes no serial, so a tag would pin the list).
    pub(super) fn update(
        &mut self,
        device: &Device,
        frame: &Frame,
        completed: u64,
        bounds: Bounds<'_>,
    ) -> Result<(bool, usize), MetalError> {
        let signature = frame.spans_signature();
        let checked = (bounds.blocks.len(), bounds.slots);
        if self.signature == Some(signature)
            && self.built_bounds == Some(checked)
            && self.built_back == frame.back()
            && self.built_fore == frame.fore()
            && self
                .built_layers
                .iter()
                .copied()
                .eq(frame.layers().map(layer_counts))
        {
            return Ok((true, 0));
        }
        // a failed count or allocation can leave the previous buffer with new runs.
        self.signature = None;
        let mut first = 0;
        self.runs.clear();
        self.layers.clear();
        self.built_layers.clear();
        for layer in frame.layers() {
            let begin = self.runs.len();
            push_runs(&mut self.runs, layer.back, &mut first, bounds)?;
            let middle = self.runs.len();
            push_runs(&mut self.runs, layer.fore, &mut first, bounds)?;
            self.layers.push(LayerRuns {
                back: begin..middle,
                fore: middle..self.runs.len(),
            });
            self.built_layers.push(layer_counts(layer));
        }
        self.built_bounds = Some(checked);
        self.built_back.clear();
        self.built_back.extend_from_slice(frame.back());
        self.built_fore.clear();
        self.built_fore.extend_from_slice(frame.fore());
        let entries = first as usize;
        if entries == 0 {
            self.current = None;
            self.signature = Some(signature);
            return Ok((false, 0));
        }

        let bytes = entries * 8;
        let free = |(i, l): (usize, &List)| {
            (Some(i) != self.current && l.serial <= completed).then_some(i)
        };
        let at = if let Some(at) = self.pool.iter().enumerate().find_map(free) {
            at
        } else {
            #[cfg(test)]
            if self.fail_allocation == Some(Allocation::New) {
                self.fail_allocation = None;
                return Err(MetalError::new("injected index list New failure"));
            }
            let mapped = Mapped::new(device, bytes * 2, "the index list")?;
            self.pool.push(List { mapped, serial: 0 });
            self.pool.len() - 1
        };
        let list = &mut self.pool[at];
        if list.mapped.len() < bytes {
            #[cfg(test)]
            if self.fail_allocation == Some(Allocation::Grow) {
                self.fail_allocation = None;
                return Err(MetalError::new("injected index list Grow failure"));
            }
            list.mapped = Mapped::new(device, bytes * 2, "the index list")?;
        }
        let mut pairs = list.mapped.pairs_mut(0, entries).iter_mut();
        for span in frame.layers().flat_map(|l| l.back.iter().chain(l.fore)) {
            let slot = span.slot.0;
            let range = span.range;
            // the range goes first: `zip` would drop a pair when it ends
            let count = bounds.count(span);
            for (index, pair) in (range.start..range.start + count).zip(pairs.by_ref()) {
                *pair = [index, slot];
            }
        }
        self.current = Some(at);
        self.signature = Some(signature);
        Ok((false, bytes))
    }

    /// Marks the current list as used by submitted frame `serial`.
    pub(super) fn mark_current(&mut self, serial: u64) {
        if let Some(current) = self.current {
            self.pool[current].serial = serial;
        }
    }

    /// Lists allocated so far.
    pub(super) fn len(&self) -> usize {
        self.pool.len()
    }

    /// The buffer holding the current list.
    pub(super) fn current(&self) -> Option<&Mapped> {
        self.current.map(|i| &self.pool[i].mapped)
    }
}

#[cfg(test)]
mod index_retry {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use super::Allocation;
    use crate::arena::Arena;
    use crate::atlas::Atlas;
    use crate::chunk::{Chunk, ChunkBuilder};
    use crate::color::{Palette, Rgba};
    use crate::frame::{Frame, Slot, SlotId};
    use crate::geom::{Point, Rect, Scale, Size};
    use crate::instance::Instance;
    use crate::metal::{MetalBlocks, MetalRenderer, OffscreenTarget, Present, Target};

    #[test]
    fn repeated_spans_cannot_wrap_the_retained_entry_count() {
        let span = super::Span {
            range: super::Range {
                block: 0,
                start: 0,
                len: 1 << 31,
            },
            slot: SlotId(0),
        };
        let bounds = super::Bounds {
            blocks: &[1 << 31],
            slots: 1,
        };
        let mut end = 0;
        let mut runs = Vec::new();
        let result = super::push_runs(&mut runs, &[span, span], &mut end, bounds);
        assert!(result.is_err());
        assert_eq!(end, 1 << 31);
        assert_eq!(runs[0].count, 1 << 31);
    }

    const SIZE: Size = Size::new(32.0, 16.0);
    const BLACK: Rgba = Rgba::hex(0x0000_00ff);
    const RED: Rgba = Rgba::hex(0xff00_00ff);
    const GREEN: Rgba = Rgba::hex(0x00ff_00ff);
    const BLUE: Rgba = Rgba::hex(0x0000_ffff);

    fn quad(x: f32, width: f32, color: Rgba) -> Instance {
        Instance::quad(Rect::new(x, 2.0, width, 8.0), color.into())
    }

    fn frame(chunk: Option<&Chunk>) -> Frame {
        let mut frame = Frame::new();
        frame.begin(SIZE, Scale(1.0), BLACK);
        if let Some(chunk) = chunk {
            let slot = frame.slot(Slot::new(Point::new(0.0, 0.0), Rect::default(), 1.0));
            frame.draw(chunk, slot);
        }
        frame
    }

    fn draw(
        renderer: &mut MetalRenderer,
        target: &mut OffscreenTarget,
        frame: &Frame,
    ) -> crate::render::RenderStats {
        renderer.render_to(
            frame,
            &Palette::default(),
            Target::Offscreen(target),
            Present::Now,
        )
    }

    fn settle(renderer: &MetalRenderer) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while renderer.completed_serial() < renderer.submitted_serial() {
            assert!(Instant::now() < deadline, "missing completion");
            std::thread::yield_now();
        }
    }

    fn pixel(bytes: &[u8], x: usize) -> [u8; 4] {
        let offset = (4 * 32 + x) * 4;
        bytes[offset..offset + 4].try_into().unwrap()
    }

    fn fixture(capacity: u32) -> Option<(Arena, MetalRenderer, OffscreenTarget)> {
        let Some(device) = MetalRenderer::system_device() else {
            eprintln!("skipped: no Metal device");
            return None;
        };
        let blocks = Arc::new(MetalBlocks::new(device.clone()));
        let arena = Arena::new(blocks.clone(), capacity);
        let renderer = MetalRenderer::new(device, arena.clone(), blocks, Atlas::new(64)).unwrap();
        let target = renderer.create_offscreen(32, 16).unwrap();
        Some((arena, renderer, target))
    }

    fn retry(kind: Allocation) {
        let Some((arena, mut renderer, mut target)) = fixture(256) else {
            return;
        };
        let mut seed = ChunkBuilder::new();
        seed.fore(quad(1.0, 5.0, BLUE));
        let seed = seed.finish(SIZE, &arena);
        let mut old = ChunkBuilder::new();
        for x in [1.0, 8.0, 15.0, 22.0] {
            old.fore(quad(x, 6.0, RED));
        }
        let old = old.finish(SIZE, &arena);
        let mut replacement = ChunkBuilder::new();
        replacement.back(quad(1.0, 24.0, BLUE));
        replacement.fore(quad(1.0, 6.0, GREEN));
        replacement.fore(quad(8.0, 6.0, GREEN));
        replacement.fore(quad(15.0, 6.0, GREEN));
        let replacement = replacement.finish(SIZE, &arena);

        if kind == Allocation::Grow {
            assert_eq!(
                draw(&mut renderer, &mut target, &frame(Some(&seed))).index_bytes,
                8
            );
            assert!(renderer.take_error().is_none());
            settle(&renderer);
        }
        assert_eq!(
            draw(&mut renderer, &mut target, &frame(Some(&old))).index_bytes,
            32
        );
        assert!(renderer.take_error().is_none());
        let old_pixels = target.read().unwrap();
        assert_eq!(pixel(&old_pixels, 4), [0, 0, 255, 255]);
        settle(&renderer);
        let old_serial = renderer.submitted_serial();
        let prior = renderer.lists.current.unwrap();
        assert_eq!(renderer.lists.pool[prior].serial, old_serial);

        let next = frame(Some(&replacement));
        renderer.lists.fail_allocation = Some(kind);
        draw(&mut renderer, &mut target, &next);
        assert_eq!(
            renderer.take_error().unwrap().to_string(),
            format!("injected index list {kind:?} failure")
        );
        assert_eq!(renderer.submitted_serial(), old_serial);
        assert_eq!(renderer.lists.current, Some(prior));
        assert_eq!(renderer.lists.pool[prior].serial, old_serial);
        assert_eq!(target.read().unwrap(), old_pixels);

        let stats = draw(&mut renderer, &mut target, &next);
        assert!(renderer.take_error().is_none());
        assert_eq!(renderer.submitted_serial(), old_serial + 1);
        let pixels = target.read().unwrap();
        eprintln!(
            "{kind:?} retry pixel {:?}, {} index bytes, reused {}",
            pixel(&pixels, 4),
            stats.index_bytes,
            stats.index_list_reused
        );
        assert_eq!(
            pixel(&pixels, 4),
            [0, 255, 0, 255],
            "{kind:?} retry drew a stale index list"
        );
        assert_eq!(
            pixel(&pixels, 23),
            [255, 0, 0, 255],
            "replacement back segment"
        );
        assert_eq!(stats.index_bytes, 32);
        assert!(!stats.index_list_reused);

        let buffers = renderer.lists.len();
        let warm = draw(&mut renderer, &mut target, &next);
        assert!(renderer.take_error().is_none());
        assert_eq!(target.read().unwrap(), pixels);
        assert!(warm.index_list_reused);
        assert_eq!(warm.index_bytes, 0);
        assert_eq!(renderer.lists.len(), buffers);

        let empty = frame(None);
        assert!(!draw(&mut renderer, &mut target, &empty).index_list_reused);
        assert!(renderer.lists.current().is_none());
        assert_eq!(pixel(&target.read().unwrap(), 4), [0, 0, 0, 255]);
        assert!(draw(&mut renderer, &mut target, &empty).index_list_reused);
        assert!(renderer.take_error().is_none());
        assert_eq!(draw(&mut renderer, &mut target, &next).index_bytes, 32);
        assert!(renderer.take_error().is_none());
        assert_eq!(target.read().unwrap(), pixels);
    }

    #[test]
    fn retry_when_slot_bounds_change_without_changing_the_signature() {
        let Some((arena, mut renderer, mut target)) = fixture(256) else {
            return;
        };
        let mut quad_builder = ChunkBuilder::new();
        quad_builder.fore(quad(1.0, 6.0, GREEN));
        let chunk = quad_builder.finish(SIZE, &arena);
        let mut frame = frame(None);
        frame.draw(&chunk, SlotId(0));
        let signature = frame.spans_signature();
        assert_eq!(draw(&mut renderer, &mut target, &frame).index_bytes, 0);
        assert!(renderer.take_error().is_none());
        assert_eq!(pixel(&target.read().unwrap(), 4), [0, 0, 0, 255]);

        let serial = renderer.submitted_serial();
        let slot = frame.slot(Slot::new(Point::new(0.0, 0.0), Rect::default(), 1.0));
        assert_eq!(slot.0, 0);
        assert_eq!(frame.spans_signature(), signature);
        renderer.lists.fail_allocation = Some(Allocation::New);
        draw(&mut renderer, &mut target, &frame);
        assert_eq!(
            renderer.take_error().unwrap().to_string(),
            "injected index list New failure"
        );
        assert_eq!(renderer.submitted_serial(), serial);
        assert!(renderer.lists.current.is_none());

        let retry = draw(&mut renderer, &mut target, &frame);
        assert!(renderer.take_error().is_none());
        assert_eq!(renderer.submitted_serial(), serial + 1);
        assert_eq!(pixel(&target.read().unwrap(), 4), [0, 255, 0, 255]);
        assert_eq!(retry.index_bytes, 8);
        assert!(!retry.index_list_reused);

        let buffers = renderer.lists.len();
        let warm = draw(&mut renderer, &mut target, &frame);
        assert!(renderer.take_error().is_none());
        assert!(warm.index_list_reused);
        assert_eq!(warm.index_bytes, 0);
        assert_eq!(renderer.lists.len(), buffers);
    }

    #[test]
    fn retry_after_failed_new_list() {
        retry(Allocation::New);
    }

    #[test]
    fn retry_after_failed_spare_growth() {
        retry(Allocation::Grow);
    }

    fn reject_overflow(split: bool) {
        const BLOCK: u32 = 65_536;
        let Some((arena, mut renderer, mut target)) = fixture(BLOCK) else {
            return;
        };
        let mut builder = ChunkBuilder::new();
        for _ in 0..BLOCK {
            builder.fore(quad(1.0, 5.0, BLUE));
        }
        if split {
            builder.fore(quad(8.0, 5.0, BLUE));
        }
        let large = builder.finish(SIZE, &arena);
        let mut oversized = frame(None);
        let slot = oversized.slot(Slot::default());
        for _ in 0..BLOCK {
            oversized.draw(&large, slot);
        }

        builder.back(quad(1.0, 5.0, RED));
        let small = builder.finish(SIZE, &arena);
        let prior = frame(Some(&small));
        assert_eq!(draw(&mut renderer, &mut target, &prior).index_bytes, 8);
        let pixels = target.read().unwrap();
        assert_eq!(pixel(&pixels, 4), [0, 0, 255, 255]);
        let serial = renderer.submitted_serial();
        let list = renderer.lists.current.unwrap();

        // fail before any attempt to allocate the expanded index list.
        renderer.lists.fail_allocation = Some(Allocation::New);
        draw(&mut renderer, &mut target, &oversized);
        assert_eq!(
            renderer.take_error().unwrap().to_string(),
            "too many entries in the Metal index list"
        );
        assert_eq!(renderer.lists.fail_allocation.take(), Some(Allocation::New));
        assert_eq!(renderer.submitted_serial(), serial);
        assert_eq!(renderer.lists.current, Some(list));
        assert_eq!(renderer.lists.pool[list].serial, serial);
        assert_eq!(target.read().unwrap(), pixels);

        // the failed update changed the runs, so the old list needs rebuilding.
        let retry = draw(&mut renderer, &mut target, &prior);
        assert!(renderer.take_error().is_none());
        assert!(!retry.index_list_reused);
        assert_eq!(retry.index_bytes, 8);
        assert_eq!(target.read().unwrap(), pixels);
        assert!(draw(&mut renderer, &mut target, &prior).index_list_reused);
        assert!(renderer.take_error().is_none());
    }

    #[test]
    fn rejects_index_overflow_within_one_run() {
        reject_overflow(false);
    }

    #[test]
    fn rejects_index_overflow_across_split_runs() {
        reject_overflow(true);
    }
}
