//! A frame: what one window draws. It is an index list and a slot table:
//! for each chunk in view the UI thread appends the chunk's instance ranges
//! with a slot, which holds the offset, clip, and opacity. Nothing is sorted
//! or flattened, and when the same chunks stay in view a scroll step
//! rewrites only the slot table.
//!
//! A frame is an ordered list of layers, so that overlapping content (a
//! menu above a feed, a button above a surface) paints in the right order.
//! [`Frame::begin`] starts layer 0 and [`Frame::layer`] starts another
//! above all earlier ones; `draw`, `mid` and `over` go to the current
//! layer, and slots stay frame-global, so a slot may be used from any
//! layer.
//!
//! Draw order: for each layer in order, its `back` spans in call order,
//! its image draws in call order (see `crate::image`), its `mid` instances, its `fore` spans in call order, its `over`
//! instances. Within a layer, rows of one list never overlap, so one
//! `back`-then-`fore` pass is right for them; between layers, everything
//! of a higher layer is above everything of a lower one. `mid` and `over`
//! are transient (selection, hover, carets, focus rings): the frame holds
//! the instances themselves, not arena ranges.
//!
//! A `Frame` is reused: `begin` clears it and keeps its capacity, so a
//! steady frame allocates nothing. Layers share flat vectors with
//! per-layer start indexes, not a vector each.

use crate::arena::{FrameReclaims, Range};
use crate::chunk::Chunk;
use crate::color::Rgba;
use crate::geom::{Point, Rect, Scale, Size};
use crate::image::ImageDraw;
use crate::instance::Instance;

/// Per-draw state that retained chunks do not carry.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Slot {
    /// Added to the chunk's local coordinates, in window logical pixels. A
    /// GPU renderer rounds `offset * scale` to whole device pixels (halves
    /// round up) and applies it to every instance of the chunk alike, so
    /// text stays on the pixel grid at any scale (1 logical pixel at scale
    /// 1.5 moves a chunk by 2 device pixels) and a chunk keeps its shape.
    pub offset: [f32; 2],
    /// x, y, w, h in window logical pixels; fragments outside are not
    /// drawn. A width or height of zero or less means no clip at all, so
    /// `Rect::default()` is the unclipped slot. A chunk scrolled entirely
    /// out of its clip must be skipped by the caller, not given an empty
    /// clip.
    pub clip: [f32; 4],
    pub opacity: f32,
    #[allow(clippy::pub_underscore_fields)] // keeps the GPU layout at 32 bytes
    pub _pad: f32,
}

impl Slot {
    pub fn new(offset: Point, clip: Rect, opacity: f32) -> Self {
        Self {
            offset: [offset.x, offset.y],
            clip: [clip.x, clip.y, clip.w, clip.h],
            opacity,
            _pad: 0.0,
        }
    }
}

/// A layer of a frame: its position, counting from the bottom (0).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct LayerId(pub u32);

/// What one layer of a frame holds, in the order it is drawn:
/// `back`, `images`, `mid`, `fore`, `over`.
#[derive(Copy, Clone, Debug)]
pub struct Layer<'a> {
    pub back: &'a [Span],
    pub images: &'a [(ImageDraw, SlotId)],
    pub mid: &'a [(Instance, SlotId)],
    pub fore: &'a [Span],
    pub over: &'a [(Instance, SlotId)],
}

/// Where a layer starts in the frame's flat lists.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
struct Start {
    back: u32,
    image: u32,
    mid: u32,
    fore: u32,
    over: u32,
}

/// The layers of a frame, bottom first: see [`Frame::layers`].
#[derive(Clone)]
pub struct Layers<'a> {
    frame: &'a Frame,
    next: usize,
}

impl<'a> Iterator for Layers<'a> {
    type Item = Layer<'a>;

    fn next(&mut self) -> Option<Layer<'a>> {
        let frame = self.frame;
        let at = self.next;
        let start = *frame.starts.get(at)?;
        // a layer ends where the next begins; the last one at the lists' ends
        let end = frame.starts.get(at + 1).copied().unwrap_or(Start {
            back: len32(frame.back.len()),
            image: len32(frame.images.len()),
            mid: len32(frame.mid.len()),
            fore: len32(frame.fore.len()),
            over: len32(frame.over.len()),
        });
        self.next += 1;
        Some(Layer {
            back: &frame.back[start.back as usize..end.back as usize],
            images: &frame.images[start.image as usize..end.image as usize],
            mid: &frame.mid[start.mid as usize..end.mid as usize],
            fore: &frame.fore[start.fore as usize..end.fore as usize],
            over: &frame.over[start.over as usize..end.over as usize],
        })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = self.frame.starts.len() - self.next;
        (left, Some(left))
    }
}

impl ExactSizeIterator for Layers<'_> {}

fn len32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// An index into the frame's slot table.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct SlotId(pub u32);

/// A chunk's range drawn with a slot.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Span {
    pub range: Range,
    pub slot: SlotId,
}

const SEED: u64 = 0x243F_6A88_85A3_08D3;

/// What one window draws.
///
/// drawing records descriptions, without keeping chunks alive. a frame
/// can be submitted repeatedly while its chunks live. after a chunk
/// drops, a submission still protects its ranges through GPU completion
/// if the arena has not reclaimed any of them. once a range is reclaimed,
/// the whole submission fails. rebuild the frame from current chunks.
/// Metal reports the error via `take_error`, Linux returns an error and
/// the headless renderer sets `RenderStats::skipped`.
pub struct Frame {
    pub(crate) reclaims: FrameReclaims,
    size: Size,
    scale: Scale,
    clear: Rgba,
    slots: Vec<Slot>,
    /// Every layer's spans and transients, one after another.
    back: Vec<Span>,
    fore: Vec<Span>,
    // one immutable owner per pair of back and fore spans. the low bits
    // mark which sides exist. index lists only depend on span addresses.
    pub(crate) owners: Vec<u64>,
    // owner tickets are local to an arena. zero with owners means mixed.
    pub(crate) arena_id: u64,
    pub(crate) arena_epoch: u64,
    block_capacity: u32,
    mid: Vec<(Instance, SlotId)>,
    over: Vec<(Instance, SlotId)>,
    images: Vec<(ImageDraw, SlotId)>,
    /// Where each layer starts in the five lists; never empty after `begin`.
    starts: Vec<Start>,
    signature: u64,
    /// One more than the highest atlas slot id any instance names; 0 for
    /// none.
    slot_limit: u32,
    #[cfg(all(target_os = "linux", feature = "linux-preview"))]
    slot_min: u32,
    /// A retained back might write depth. No instance scan at submission.
    #[cfg(target_os = "macos")]
    pub(crate) opaque_candidate: bool,
}

impl Default for Frame {
    fn default() -> Self {
        Self::new()
    }
}

/// A 64-bit mix that order-sensitively folds `a` and `b` into `hash`. Each
/// step multiplies by an odd constant, so every input bit reaches the
/// result. It is still a hash: renderers confirm a match by comparing the
/// span lists themselves.
fn mix(hash: u64, a: u64, b: u64) -> u64 {
    const K1: u64 = 0x9E37_79B9_7F4A_7C15;
    const K2: u64 = 0xC2B2_AE3D_27D4_EB4F;
    let h = (hash ^ a).wrapping_mul(K1);
    let h = (h ^ (h >> 29) ^ b).wrapping_mul(K2);
    h ^ (h >> 32)
}

impl Frame {
    /// Reserve a batch of visible rows before emitting it, but only when
    /// the slot table would otherwise grow. `max_rows` is an upper bound
    /// on the iterator's length; if the slot table has that much room,
    /// skip the scan even if another table will grow. Each item is one
    /// clipped row; None is a placeholder. Actual chunk ranges determine
    /// the other table counts.
    pub fn reserve_row_batch<'a>(
        &mut self,
        max_rows: usize,
        rows: impl Iterator<Item = Option<&'a Chunk>>,
    ) {
        // Preserve geometric headroom from ordinary Vec pushes instead
        // of reserving exactly the current batch and growing on the next
        // slightly denser frame.
        fn reserve_batch<T>(list: &mut Vec<T>, additional: usize) {
            let need = list.len().saturating_add(additional);
            if need > list.capacity() {
                let target = need.checked_next_power_of_two().unwrap_or(need);
                list.reserve(target - list.len());
            }
        }
        if self.slots.capacity() - self.slots.len() >= max_rows {
            return;
        }
        let (mut slots, mut backs, mut fores, mut owners, mut mids, mut images) =
            (0, 0, 0, 0, 0, 0);
        for row in rows {
            slots += 1;
            if let Some(chunk) = row {
                let back = chunk.back_ranges().len();
                let fore = chunk.fore_ranges().len();
                backs += back;
                fores += fore;
                if chunk.instance_id != 0 {
                    owners += back.max(fore).max(1);
                }
                images += chunk.images().len();
            } else {
                mids += 1;
            }
        }
        reserve_batch(&mut self.slots, slots);
        reserve_batch(&mut self.back, backs);
        reserve_batch(&mut self.fore, fores);
        reserve_batch(&mut self.owners, owners);
        reserve_batch(&mut self.mid, mids);
        // Unlike per-instance pushes, images are appended in bulk;
        // preserve their existing reservation behavior.
        self.images.reserve(images);
    }

    #[cfg(all(target_os = "linux", feature = "linux-preview"))]
    pub(crate) fn reserve_retained(&mut self, count: usize) {
        self.back.reserve(count);
        self.fore.reserve(count);
        self.owners.reserve(count);
        self.slots.reserve(count);
    }

    /// Warm retained submission metadata between uses of a packet, off
    /// the UI thread. Round only already observed lengths, not predicted
    /// viewport density or the builder's potentially larger capacity.
    #[cfg(all(target_os = "linux", feature = "linux-preview"))]
    pub(crate) fn warm_retained_packet(&mut self) {
        fn warm<T>(list: &mut Vec<T>) {
            let len = list.len();
            let target = len.checked_next_power_of_two().unwrap_or(len);
            if len != 0 && target > list.capacity() {
                list.reserve_exact(target - len);
            }
        }
        warm(&mut self.back);
        warm(&mut self.fore);
        warm(&mut self.owners);
        warm(&mut self.slots);
    }

    // copies only metadata. treat the old ranges as comparison keys unless
    // the caller has reserved their lifetime for a later submission.
    #[cfg(any(
        target_os = "macos",
        all(target_os = "linux", feature = "linux-preview")
    ))]
    pub(crate) fn copy_submission_from(&mut self, src: &Self) {
        self.back.clone_from(&src.back);
        self.fore.clone_from(&src.fore);
        self.copy_except_spans(src);
    }

    // Metal can keep the old spans when it has already compared them.
    #[cfg(any(
        target_os = "macos",
        all(target_os = "linux", feature = "linux-preview")
    ))]
    pub(crate) fn copy_except_spans(&mut self, src: &Self) {
        debug_assert_eq!(self.back, src.back);
        debug_assert_eq!(self.fore, src.fore);
        self.reclaims = FrameReclaims::default();
        self.size = src.size;
        self.scale = src.scale;
        self.clear = src.clear;
        self.slots.clone_from(&src.slots);
        self.owners.clone_from(&src.owners);
        self.arena_id = src.arena_id;
        self.arena_epoch = src.arena_epoch;
        self.block_capacity = src.block_capacity;
        self.mid.clone_from(&src.mid);
        self.over.clone_from(&src.over);
        self.images.clone_from(&src.images);
        self.starts.clone_from(&src.starts);
        self.signature = src.signature;
        self.slot_limit = src.slot_limit;
        #[cfg(target_os = "macos")]
        {
            self.opaque_candidate = src.opaque_candidate;
        }
        #[cfg(all(target_os = "linux", feature = "linux-preview"))]
        {
            self.slot_min = src.slot_min;
        }
    }

    pub fn new() -> Self {
        // A reusable submission packet can see its first overlay well
        // into a scroll, even after another packet has drawn the same UI.
        // a menu with a tooltip over it needs a third and a fourth.
        let mut starts = Vec::with_capacity(4);
        starts.push(Start::default());
        Self {
            reclaims: FrameReclaims::default(),
            size: Size::default(),
            scale: Scale::default(),
            clear: Rgba::TRANSPARENT,
            slots: Vec::new(),
            back: Vec::new(),
            fore: Vec::new(),
            owners: Vec::new(),
            arena_id: 0,
            arena_epoch: 0,
            block_capacity: 0,
            mid: Vec::new(),
            over: Vec::new(),
            images: Vec::new(),
            starts,
            signature: SEED,
            slot_limit: 0,
            #[cfg(all(target_os = "linux", feature = "linux-preview"))]
            slot_min: 0,
            #[cfg(target_os = "macos")]
            opaque_candidate: false,
        }
    }

    /// Starts a frame for a window of `size` logical pixels, keeping the
    /// buffers' capacity. The frame has one layer, layer 0.
    /// render attempts, capture and discard share one arena reclamation
    /// budget until the next call to `begin`.
    pub fn begin(&mut self, size: Size, scale: Scale, clear: Rgba) {
        self.reclaims = FrameReclaims::default();
        self.size = size;
        self.scale = scale;
        self.clear = clear;
        self.clear_draws();
    }

    /// discard invalidates CPU references without starting a fresh budget.
    pub(crate) fn clear_draws(&mut self) {
        self.slots.clear();
        self.back.clear();
        self.fore.clear();
        self.owners.clear();
        self.arena_id = 0;
        self.arena_epoch = 0;
        self.block_capacity = 0;
        self.mid.clear();
        self.over.clear();
        self.images.clear();
        self.starts.clear();
        self.starts.push(Start::default());
        self.signature = SEED;
        self.slot_limit = 0;
        #[cfg(target_os = "macos")]
        {
            self.opaque_candidate = false;
        }
        #[cfg(all(target_os = "linux", feature = "linux-preview"))]
        {
            self.slot_min = 0;
        }
    }

    /// Starts a new layer above all earlier ones, which becomes the
    /// current layer: later `draw`, `mid` and `over` calls go to it. A
    /// layer left empty draws nothing.
    pub fn layer(&mut self) -> LayerId {
        let start = Start {
            back: len32(self.back.len()),
            image: len32(self.images.len()),
            mid: len32(self.mid.len()),
            fore: len32(self.fore.len()),
            over: len32(self.over.len()),
        };
        self.starts.push(start);
        let id = self.starts.len() - 1;
        // the boundary is part of the signature: moving a span to another
        // layer changes the paint order
        self.signature = mix(
            self.signature,
            3 << 48 | id as u64,
            u64::from(start.back) << 32 | u64::from(start.fore),
        );
        LayerId(len32(id))
    }

    /// The layer that `draw`, `mid` and `over` add to now.
    pub fn current_layer(&self) -> LayerId {
        LayerId(len32(self.starts.len() - 1))
    }

    /// The layers, bottom first; at least one. A renderer draws, for each,
    /// its `back` spans, `mid`, `fore` spans, then `over`.
    pub fn layers(&self) -> Layers<'_> {
        Layers {
            frame: self,
            next: 0,
        }
    }

    /// Adds a slot and returns its id.
    pub fn slot(&mut self, slot: Slot) -> SlotId {
        let id = SlotId(u32::try_from(self.slots.len()).unwrap_or(u32::MAX));
        self.slots.push(slot);
        id
    }

    /// A slot to rewrite: the latest scroll offset can be latched just
    /// before the frame is committed. Panics on an id this frame never
    /// returned.
    pub fn slot_mut(&mut self, id: SlotId) -> &mut Slot {
        &mut self.slots[id.0 as usize]
    }

    /// Appends the chunk's back and fore ranges to the current layer,
    /// skipping empty ones. use chunks from the renderer's arena as
    /// described by [`Self::draw_spans`].
    #[inline]
    pub fn draw(&mut self, chunk: &Chunk, slot: SlotId) {
        self.draw_spans(chunk, slot);
        self.images(chunk.images(), slot);
    }

    /// appends all instance ranges in paint order, leaving images to the caller.
    ///
    /// the first nonempty chunk selects the arena. a different renderer
    /// arena or mixed ownership rejects the whole submission. as with
    /// out-of-bounds spans in Metal, subsequent foreign chunks whose
    /// ranges all extend past the block capacity are culled instead.
    #[inline]
    pub fn draw_spans(&mut self, chunk: &Chunk, slot: SlotId) {
        let backs = chunk.back_ranges();
        let fores = chunk.fore_ranges();
        if chunk.instance_id != 0 {
            let arena = chunk.arena();
            if self.owners.is_empty() {
                self.arena_id = arena.id();
                self.arena_epoch = arena.epoch();
                self.block_capacity = arena.block_capacity();
            } else if self.arena_id != arena.id() {
                if chunk
                    .back_ranges()
                    .chain(chunk.fore_ranges())
                    .all(|r| r.start + r.len > self.block_capacity)
                {
                    return;
                }
                self.arena_id = 0;
            }
            self.owners.push(chunk.instance_id);
            // a split sublayer can continue after its partner ends.
            for i in 1..backs.len().max(fores.len()) {
                let sides = u64::from(i < backs.len()) | (u64::from(i < fores.len()) << 1);
                self.owners.push((chunk.instance_id & !3) | sides);
            }
        }
        self.slot_limit = self.slot_limit.max(chunk.atlas_slot_limit());
        #[cfg(all(target_os = "linux", feature = "linux-preview"))]
        self.note_slot_min(chunk.atlas_slot_min());
        #[cfg(target_os = "macos")]
        {
            self.opaque_candidate |= chunk.opaque_candidate;
        }
        for back in backs {
            self.back.push(Span { range: back, slot });
            self.signature = fold(self.signature, 1, back, slot);
        }
        for fore in fores {
            self.fore.push(Span { range: fore, slot });
            self.signature = fold(self.signature, 2, fore, slot);
        }
    }

    pub fn images(&mut self, draws: &[ImageDraw], slot: SlotId) {
        self.images.extend(draws.iter().map(|draw| (*draw, slot)));
    }

    /// An image draw of the current layer, between its backs and its
    /// transient `mid` instances: a picture that belongs to no chunk.
    pub fn image(&mut self, draw: ImageDraw, slot: SlotId) {
        self.images.push((draw, slot));
    }

    /// The image draws of every layer, bottom layer first.
    pub fn image_draws(&self) -> &[(ImageDraw, SlotId)] {
        &self.images
    }

    /// A transient instance of the current layer, between its backs and
    /// its fores, such as a selection or hover highlight.
    #[inline]
    pub fn mid(&mut self, instance: Instance, slot: SlotId) {
        self.note_glyph(&instance);
        self.mid.push((instance, slot));
    }

    /// A transient instance of the current layer, above its fores, such as
    /// a caret or focus ring. A higher layer still draws above it.
    #[inline]
    pub fn over(&mut self, instance: Instance, slot: SlotId) {
        self.note_glyph(&instance);
        self.over.push((instance, slot));
    }

    #[inline]
    fn note_glyph(&mut self, instance: &Instance) {
        self.slot_limit = self.slot_limit.max(instance.glyph);
        #[cfg(all(target_os = "linux", feature = "linux-preview"))]
        self.note_slot_min(instance.glyph);
    }

    #[cfg(all(target_os = "linux", feature = "linux-preview"))]
    fn note_slot_min(&mut self, id: u32) {
        if id != 0 && (self.slot_min == 0 || id < self.slot_min) {
            self.slot_min = id;
        }
    }

    /// Inclusive bounds on slot IDs plus one. Zero means no glyphs.
    #[cfg(all(target_os = "linux", feature = "linux-preview"))]
    pub(crate) fn atlas_slot_bounds(&self) -> (u32, u32) {
        (self.slot_min, self.slot_limit)
    }

    /// One more than the highest atlas slot id any chunk or transient of
    /// this frame names, or 0 when none names one. a renderer with a
    /// resident prefix up to this limit can skip exact dependency lookup.
    pub fn atlas_slot_limit(&self) -> u32 {
        self.slot_limit
    }

    /// A hash of the back and fore span lists and of where the layers
    /// begin in them (not slot values, not transients). Different
    /// signatures mean different span lists or layers. Equal ones almost
    /// always mean equal ones: a renderer that keeps its index list must
    /// also compare the spans and the layers' span counts themselves.
    pub fn spans_signature(&self) -> u64 {
        self.signature
    }

    /// compares the commands, layer boundaries and chunk identities
    /// without reading arena memory. the caller must separately check
    /// atlas, image and palette changes.
    pub fn same_draws(&self, other: &Self) -> bool {
        fn bits(slot: &Slot) -> [u32; 8] {
            let Slot {
                offset: [dx, dy],
                clip: [left, top, width, height],
                opacity,
                _pad: pad,
            } = *slot;
            [dx, dy, left, top, width, height, opacity, pad].map(f32::to_bits)
        }
        self.signature == other.signature
            && self.arena_id == other.arena_id
            && (self.arena_id != 0 || self.owners.is_empty())
            && self.size == other.size
            && self.scale == other.scale
            && self.clear == other.clear
            && self.slot_limit == other.slot_limit
            && self.starts == other.starts
            && self.slots.len() == other.slots.len()
            && self.slots.iter().map(bits).eq(other.slots.iter().map(bits))
            && self.back == other.back
            && self.fore == other.fore
            && self.owners == other.owners
            && self.mid == other.mid
            && self.over == other.over
            && self.images == other.images
    }

    pub fn slots(&self) -> &[Slot] {
        &self.slots
    }

    // split chunks can end one side early. filtering on its side bit
    // yields exactly one owner ticket per span, in paint order.
    #[cfg(any(
        target_os = "macos",
        all(target_os = "linux", feature = "linux-preview")
    ))]
    pub(crate) fn span_owners(&self) -> [impl Iterator<Item = u64> + '_; 2] {
        [1, 2].map(|side| self.owners.iter().copied().filter(move |id| id & side != 0))
    }

    /// The `back` spans of every layer, bottom layer first.
    pub fn back(&self) -> &[Span] {
        &self.back
    }

    /// The `fore` spans of every layer, bottom layer first.
    pub fn fore(&self) -> &[Span] {
        &self.fore
    }

    /// The `mid` transients of every layer, bottom layer first.
    pub fn mid_instances(&self) -> &[(Instance, SlotId)] {
        &self.mid
    }

    /// The `over` transients of every layer, bottom layer first.
    pub fn over_instances(&self) -> &[(Instance, SlotId)] {
        &self.over
    }

    pub fn size(&self) -> Size {
        self.size
    }

    pub fn scale(&self) -> Scale {
        self.scale
    }

    pub fn clear(&self) -> Rgba {
        self.clear
    }
}

/// Folds one instance range into a frame's signature; `list` tells the
/// back list (1) from the fore list (2), so equal ranges of the two do not
/// cancel out.
fn fold(hash: u64, list: u64, range: Range, slot: SlotId) -> u64 {
    let place = u64::from(range.block) << 32 | u64::from(range.start);
    let extent = u64::from(range.len) << 32 | u64::from(slot.0);
    mix(hash, place ^ list << 48, extent ^ SEED)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::arena::{Arena, HeapBlocks};
    use crate::chunk::ChunkBuilder;
    use crate::color::Paint;

    fn chunk(arena: &Arena, back: usize, fore: usize) -> Chunk {
        let mut b = ChunkBuilder::new();
        let quad = Instance::quad(Rect::new(0.0, 0.0, 1.0, 1.0), Paint::indexed(1));
        (0..back).for_each(|_| b.back(quad));
        (0..fore).for_each(|_| b.fore(quad));
        b.finish(Size::new(1.0, 1.0), arena)
    }

    #[test]
    #[expect(deprecated, reason = "verify single-range compatibility")]
    fn single_range_getters_preserve_empty_and_inline_ranges() {
        let arena = Arena::new(Arc::new(HeapBlocks::new()), 4);
        let a = chunk(&arena, 4, 0);
        assert!(a.back_ranges().eq([a.back()]));
        assert_eq!(a.fore(), Range::EMPTY);
        let b = chunk(&arena, 0, 4);
        assert_eq!(b.back(), Range::EMPTY);
        assert!(b.fore_ranges().eq([b.fore()]));
    }

    #[test]
    #[expect(deprecated, reason = "verify single-range compatibility")]
    #[should_panic(expected = "use Chunk::back_ranges")]
    fn single_background_range_never_returns_a_prefix() {
        let arena = Arena::new(Arc::new(HeapBlocks::new()), 1);
        chunk(&arena, 2, 1).back();
    }

    #[test]
    #[expect(deprecated, reason = "verify single-range compatibility")]
    #[should_panic(expected = "use Chunk::fore_ranges")]
    fn single_foreground_range_never_returns_a_prefix() {
        let arena = Arena::new(Arc::new(HeapBlocks::new()), 1);
        chunk(&arena, 1, 2).fore();
    }

    #[test]
    fn custom_image_append_keeps_retained_draws_unchanged() {
        use crate::image::ImageKey;
        let arena = Arena::new(Arc::new(HeapBlocks::new()), 64);
        let draw = ImageDraw::new(Rect::new(2.0, 3.0, 4.0, 5.0), ImageKey(7));
        let mut builder = ChunkBuilder::new();
        builder.image(draw);
        let chunk = builder.finish(Size::new(10.0, 10.0), &arena);
        let mut frame = Frame::new();
        let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
        frame.draw(&chunk, slot);
        let clipped = frame.slot(Slot::new(
            Point::default(),
            Rect::new(1.0, 2.0, 10.0, 20.0),
            1.0,
        ));
        frame.draw_spans(&chunk, slot);
        let mut image = chunk.images()[0];
        image.rect.w *= 2.0;
        frame.images(&[image], clipped);
        assert_eq!(frame.image_draws().len(), 2);
        assert_eq!(chunk.images(), &[draw], "retained data never changes");
        assert_eq!(frame.image_draws()[0], (draw, slot));
        let (image, mapped) = frame.image_draws()[1];
        assert_eq!(image.rect.w, 8.0);
        assert_eq!(
            frame.slots()[mapped.0 as usize].clip,
            [1.0, 2.0, 10.0, 20.0]
        );
    }

    #[test]
    fn draw_skips_empty_ranges_and_signature_tracks_spans() {
        let arena = Arena::new(Arc::new(HeapBlocks::new()), 64);
        let (a, b) = (chunk(&arena, 2, 0), chunk(&arena, 0, 3));
        let mut frame = Frame::new();
        frame.begin(Size::new(10.0, 10.0), Scale(2.0), Rgba::TRANSPARENT);
        let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
        frame.draw(&a, slot);
        frame.draw(&b, slot);
        assert_eq!((frame.back().len(), frame.fore().len()), (1, 1));
        let sig = frame.spans_signature();

        // slot values and transients do not change it
        frame.slot_mut(slot).offset = [5.0, 5.0];
        frame.mid(Instance::default(), slot);
        assert_eq!(frame.spans_signature(), sig);

        // order and slot do
        frame.begin(Size::new(10.0, 10.0), Scale(2.0), Rgba::TRANSPARENT);
        let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
        frame.draw(&b, slot);
        frame.draw(&a, slot);
        assert_ne!(frame.spans_signature(), sig);
    }

    #[test]
    fn owner_bits_align_each_span_with_its_chunk() {
        let arena = Arena::new(Arc::new(HeapBlocks::new()), 16);
        let back = chunk(&arena, 1, 0);
        let fore = chunk(&arena, 0, 1);
        let both = chunk(&arena, 1, 1);
        let mut frame = Frame::new();
        let slot = frame.slot(Slot::default());
        frame.draw(&back, slot);
        frame.draw(&chunk(&arena, 0, 0), slot);
        frame.draw(&fore, slot);
        frame.layer();
        frame.draw_spans(&both, slot);
        assert_eq!(
            frame.owners,
            [back.instance_id, fore.instance_id, both.instance_id]
        );
        let ids = |bit| frame.owners.iter().copied().filter(move |id| id & bit != 0);
        assert!(ids(1).eq([back.instance_id, both.instance_id]));
        assert!(ids(2).eq([fore.instance_id, both.instance_id]));
        frame.begin(Size::default(), Scale(1.0), Rgba::TRANSPARENT);
        assert_eq!(frame.owners, [] as [u64; 0]);
    }

    #[test]
    fn split_owners_align_even_when_only_one_sublayer_continues() {
        let arena = Arena::new(Arc::new(HeapBlocks::new()), 2);
        let a = chunk(&arena, 5, 3);
        let b = chunk(&arena, 1, 6);
        let mut frame = Frame::new();
        let slot = frame.slot(Slot::default());
        frame.draw(&a, slot);
        frame.layer();
        frame.draw_spans(&b, slot);
        let (a, b) = (a.instance_id & !3, b.instance_id & !3);
        assert_eq!(frame.owners, [a | 3, a | 3, a | 1, b | 3, b | 2, b | 2]);
        assert_eq!((frame.back().len(), frame.fore().len()), (4, 5));
    }

    #[test]
    fn local_tickets_at_the_same_address_in_different_arenas_are_distinct() {
        let make = |chunk: &Chunk| {
            let mut frame = Frame::new();
            let slot = frame.slot(Slot::default());
            frame.draw(chunk, slot);
            frame
        };
        let a = Arena::new(Arc::new(HeapBlocks::new()), 16);
        let b = Arena::new(Arc::new(HeapBlocks::new()), 16);
        let a = chunk(&a, 1, 1);
        let b = chunk(&b, 1, 1);
        let mut first = make(&a);
        let second = make(&b);
        assert_eq!(first.owners, second.owners);
        assert_eq!(first.back(), second.back());
        assert!(!first.same_draws(&second));
        first.begin(Size::default(), Scale::default(), Rgba::TRANSPARENT);
        let slot = first.slot(Slot::default());
        first.draw(&b, slot);
        assert!(first.same_draws(&second));
    }

    #[test]
    fn recycled_ranges_keep_index_layout_but_change_draws() {
        use crate::arena::Completed;
        let make = |chunk: &Chunk| {
            let mut frame = Frame::new();
            let slot = frame.slot(Slot::default());
            frame.draw(chunk, slot);
            frame.layer();
            frame.draw_spans(chunk, slot);
            frame
        };
        for (back, fore) in [(1, 0), (0, 1), (1, 1), (17, 0), (0, 17)] {
            let arena = Arena::new(Arc::new(HeapBlocks::new()), 16);
            let old = chunk(&arena, back, fore);
            // leave the split run's final block with room only for its
            // one-instance tail so the full block gets the same address.
            let _guard = (back + fore > 16).then(|| arena.upload(&[Instance::default(); 15]));
            let prior = make(&old);
            assert!(prior.same_draws(&make(&old)));
            drop(old);
            arena.collect_after_discard(Completed::new(0), &prior.reclaims);
            let replacement = chunk(&arena, back, fore);
            let next = make(&replacement);
            assert_eq!(prior.back(), next.back());
            assert_eq!(prior.fore(), next.fore());
            assert_eq!(prior.spans_signature(), next.spans_signature());
            assert!(!prior.same_draws(&next));
            drop(replacement);
            arena.collect_after_discard(Completed::new(0), &next.reclaims);
        }
    }

    #[test]
    fn matching_signatures_still_compare_every_draw_and_layer_boundary() {
        use crate::image::ImageKey;
        let arena = Arena::new(Arc::new(HeapBlocks::new()), 16);
        let retained = chunk(&arena, 1, 1);
        let make = || {
            let mut frame = Frame::new();
            frame.begin(Size::new(20.0, 20.0), Scale(2.0), Rgba::TRANSPARENT);
            let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
            frame.draw(&retained, slot);
            frame.image(
                ImageDraw::new(Rect::new(1.0, 1.0, 4.0, 4.0), ImageKey(1)),
                slot,
            );
            frame.mid(Instance::default(), slot);
            frame.over(Instance::default(), slot);
            frame.layer();
            frame
        };
        let original = make();
        assert!(original.same_draws(&make()));
        // changing the stored lists without recomputing the hash simulates
        // a collision, including the case where only a layer split moves.
        let changed = |edit: fn(&mut Frame)| {
            let mut next = make();
            edit(&mut next);
            assert_eq!(original.spans_signature(), next.spans_signature());
            assert!(!original.same_draws(&next));
        };
        changed(|f| f.size.w += 1.0);
        changed(|f| f.scale.0 = 1.0);
        changed(|f| f.clear.a = 255);
        changed(|f| f.slots[0].offset[0] = -0.0);
        changed(|f| f.back[0].range.start += 1);
        changed(|f| f.fore[0].slot.0 += 1);
        changed(|f| f.mid[0].0.fill += 1);
        changed(|f| f.over[0].0.rect[0] += 1.0);
        changed(|f| f.images[0].0.key = ImageKey(2));
        changed(|f| f.starts[1].mid = 0);
        changed(|f| f.starts[1].image = 0);
    }

    #[test]
    fn the_atlas_slot_limit_follows_chunks_and_transients_and_resets() {
        use crate::atlas::GlyphSlot;
        let arena = Arena::new(Arc::new(HeapBlocks::new()), 1);
        let glyph = |slot| {
            Instance::glyph(
                Rect::new(0.0, 0.0, 1.0, 1.0),
                GlyphSlot(slot),
                Paint::indexed(1),
            )
        };
        let mut builder = ChunkBuilder::new();
        // both bounds come from later runs.
        builder.back(glyph(6));
        builder.back(glyph(4));
        builder.fore(glyph(8));
        builder.fore(glyph(9));
        let chunk = builder.finish(Size::new(1.0, 1.0), &arena);
        assert_eq!(chunk.atlas_slot_limit(), 10);
        let plain = self::tests::chunk(&arena, 1, 1);
        assert_eq!(plain.atlas_slot_limit(), 0);

        let mut frame = Frame::new();
        frame.begin(Size::new(10.0, 10.0), Scale(1.0), Rgba::TRANSPARENT);
        let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
        assert_eq!(frame.atlas_slot_limit(), 0);
        frame.draw(&plain, slot);
        assert_eq!(frame.atlas_slot_limit(), 0);
        frame.draw(&chunk, slot);
        assert_eq!(frame.atlas_slot_limit(), 10);
        #[cfg(all(target_os = "linux", feature = "linux-preview"))]
        assert_eq!(frame.atlas_slot_bounds(), (5, 10));
        frame.mid(glyph(30), slot);
        assert_eq!(frame.atlas_slot_limit(), 31);
        frame.over(glyph(12), slot);
        assert_eq!(frame.atlas_slot_limit(), 31, "the highest wins");
        frame.begin(Size::new(10.0, 10.0), Scale(1.0), Rgba::TRANSPARENT);
        assert_eq!(frame.atlas_slot_limit(), 0);
    }

    #[test]
    fn every_bit_of_the_slot_id_changes_the_signature() {
        let arena = Arena::new(Arc::new(HeapBlocks::new()), 64);
        let a = chunk(&arena, 2, 2);
        let signature = |id: u32| {
            let mut frame = Frame::new();
            frame.begin(Size::new(10.0, 10.0), Scale(1.0), Rgba::TRANSPARENT);
            let ids: Vec<SlotId> = (0..=id)
                .map(|_| frame.slot(Slot::new(Point::default(), Rect::default(), 1.0)))
                .collect();
            frame.draw(&a, ids[id as usize]);
            frame.spans_signature()
        };
        let all: Vec<u64> = (0..64).map(signature).collect();
        for (i, x) in all.iter().enumerate() {
            for (j, y) in all.iter().enumerate().skip(i + 1) {
                assert_ne!(x, y, "slots {i} and {j} collide");
            }
        }
    }

    #[test]
    fn a_layer_boundary_changes_the_signature_and_begin_resets_it() {
        let arena = Arena::new(Arc::new(HeapBlocks::new()), 64);
        let (a, b) = (chunk(&arena, 1, 1), chunk(&arena, 2, 2));
        let signature = |split: bool| {
            let mut frame = Frame::new();
            frame.begin(Size::new(10.0, 10.0), Scale(1.0), Rgba::TRANSPARENT);
            let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
            frame.draw(&a, slot);
            if split {
                frame.layer();
            }
            frame.draw(&b, slot);
            frame.spans_signature()
        };
        assert_ne!(signature(true), signature(false));
        assert_eq!(signature(true), signature(true));

        let mut frame = Frame::new();
        frame.begin(Size::new(10.0, 10.0), Scale(1.0), Rgba::TRANSPARENT);
        let plain = frame.spans_signature();
        frame.layer();
        assert_ne!(frame.spans_signature(), plain, "an empty layer counts");
        frame.begin(Size::new(10.0, 10.0), Scale(1.0), Rgba::TRANSPARENT);
        assert_eq!(frame.spans_signature(), plain);
        assert_eq!(frame.layers().len(), 1);
    }

    #[cfg(any(
        target_os = "macos",
        all(target_os = "linux", feature = "linux-preview")
    ))]
    #[test]
    fn a_second_packet_can_receive_its_first_overlays_without_growing() {
        let mut frame = Frame::new();
        let mut packet = Frame::new();
        frame.begin(Size::new(10.0, 10.0), Scale(1.0), Rgba::TRANSPARENT);
        packet.copy_submission_from(&frame);
        let capacity = packet.starts.capacity();
        for layers in 2..=4 {
            frame.layer();
            packet.copy_submission_from(&frame);
            assert_eq!(packet.layers().len(), layers);
            assert_eq!(packet.starts.capacity(), capacity);
        }
    }

    #[test]
    fn layers_split_the_flat_lists_without_copying() {
        let arena = Arena::new(Arc::new(HeapBlocks::new()), 64);
        let (a, b, c) = (
            chunk(&arena, 1, 1),
            chunk(&arena, 2, 2),
            chunk(&arena, 3, 3),
        );
        let mut frame = Frame::new();
        frame.begin(Size::new(10.0, 10.0), Scale(1.0), Rgba::TRANSPARENT);
        let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
        frame.draw(&a, slot);
        frame.layer();
        frame.draw(&b, slot);
        frame.draw(&c, slot);
        let lens: Vec<(usize, usize)> = frame
            .layers()
            .map(|l| (l.back.len(), l.fore.len()))
            .collect();
        assert_eq!(lens, vec![(1, 1), (2, 2)]);
        assert_eq!(frame.back().len(), 3);
        let flat: Vec<_> = frame.layers().flat_map(|l| l.back).copied().collect();
        assert_eq!(flat, frame.back());
    }
}
