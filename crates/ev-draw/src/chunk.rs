//! Chunks: an immutable run of instances in local coordinates, with its
//! hit regions and text layouts beside it. A chunk has two sublayers,
//! `back` (backgrounds) and `fore` (text and icons), and its instances live
//! in the arena, so a frame refers to them by range and never copies them.
//! Dropping a chunk releases its ranges; the arena frees them once the
//! frames that could still read them are done.
//!
//! A [`ChunkBuilder`] is reusable: keep one per prepare thread. `finish`
//! allocates only the boxed slices that the chunk keeps (hits, texts and
//! image draws), and nothing when a chunk has none.
//!
//! Staleness: glyph and image instances name atlas slots, and an atlas that
//! runs out of pages starts a new epoch (see `crate::atlas`), after which
//! those slots draw nothing. A chunk records the epoch it read before it
//! asked for its first slot; [`Chunk::is_stale`] tells its owner to build
//! it again. A chunk without atlas slots is never stale.
//!
//! Limits: chunk-local coordinates are `f32`; text placed in a chunk is
//! left to right.

use std::any::Any;
use std::sync::Arc;

use crate::arena::{Arena, Lease, Range};
use crate::atlas::{Atlas, GlyphKey, GlyphMiss, GlyphSlot, ReadyGlyph, SlotEntry};
use crate::geom::{Point, Rect, Scale, Size};
use crate::image::{ImageDraw, ImageKey, ImageRegistration};
use crate::instance::Instance;
use crate::text::{Line, Lines, Shaped, Shaper};

/// A region that answers pointer input with an id.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Hit {
    pub rect: Rect,
    pub id: u64,
}

/// A text kept with its chunk, for hit testing, carets and selection.
#[derive(Clone)]
pub struct PlacedText {
    /// Where the text's top-left corner sits in chunk-local coordinates.
    pub origin: Point,
    pub shaped: Arc<Shaped>,
    pub lines: Arc<Lines>,
    /// Byte offset in the row's selectable text, when this is content.
    pub selection_start: Option<u32>,
    /// Text in distinct groups can be selected independently.
    pub selection_group: u8,
    /// Optional left and right bounds in row-local coordinates.
    pub selection_bounds: Option<[f32; 2]>,
}

/// What a [`Mark`] is.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MarkKind {
    /// A rectangle: a background, a rule, a border.
    Box,
    /// A glyph or image instance added with [`ChunkBuilder::fore`] or
    /// [`ChunkBuilder::back`] (text goes through `text`): an icon.
    Icon,
    /// A picture added with [`ChunkBuilder::image`].
    Image,
}

/// A shape of a chunk, kept only when tracing is on (see [`set_trace`]),
/// for the layout dump and the guides.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Mark {
    pub kind: MarkKind,
    /// Chunk-local logical pixels.
    pub rect: Rect,
}

static TRACE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Makes the builders created from now on keep a [`Mark`] for each shape
/// they are given, so that a layout dump can see inside retained rows.
/// Off by default: a builder then does one boolean test per shape and
/// keeps nothing. Chunks already built have no marks.
pub fn set_trace(on: bool) {
    TRACE.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Identity, local size and prepared layout of a tiled image before clipping.
pub struct ImageContent {
    pub key: ImageKey,
    pub size: Size,
    /// Device-pixel dimensions and tile counts from preparation, not the live scale.
    pub raster: [u32; 4],
    pub factor: f32,
    pub first: usize,
    /// Application-owned layout shared by this drawing and its higher-resolution views.
    pub layout: Arc<dyn Any + Send + Sync>,
}

impl ImageContent {
    pub fn layout<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        Arc::clone(&self.layout).downcast().ok()
    }
}

/// An immutable run of instances in local coordinates.
pub struct Chunk {
    // each lease releases its range when the chunk drops
    back: Lease,
    fore: Lease,
    size: Size,
    hits: Box<[Hit]>,
    texts: Box<[PlacedText]>,
    images: Box<[ImageDraw]>,
    image_content: Option<Box<ImageContent>>,
    _image_registrations: Box<[ImageRegistration]>,
    marks: Box<[Mark]>,
    epoch: Option<u64>,
    /// One more than the highest atlas slot id an instance names, or 0.
    slot_limit: u32,
    #[cfg(all(target_os = "linux", feature = "linux-preview"))]
    slot_min: u32,
    conditional_copy: bool,
}

impl Chunk {
    pub fn back(&self) -> Range {
        self.back.range()
    }

    pub fn fore(&self) -> Range {
        self.fore.range()
    }

    pub fn size(&self) -> Size {
        self.size
    }

    /// The id of the hit region at `local`; the one added last wins.
    pub fn hit(&self, local: Point) -> Option<u64> {
        self.hits
            .iter()
            .rev()
            .find(|h| h.rect.contains(local))
            .map(|h| h.id)
    }

    /// The row-local rectangle of the last region with this id.
    pub fn hit_rect(&self, id: u64) -> Option<Rect> {
        self.hits
            .iter()
            .rev()
            .find(|hit| hit.id == id)
            .map(|hit| hit.rect)
    }

    pub fn texts(&self) -> &[PlacedText] {
        &self.texts
    }

    /// Whether this chunk shows text that another presentation of the row may hide.
    pub fn conditional_copy(&self) -> bool {
        self.conditional_copy
    }

    /// The shapes added to the builder, when tracing was on (empty
    /// otherwise).
    pub fn marks(&self) -> &[Mark] {
        &self.marks
    }

    /// The image draws, in paint order: after `back`, before `fore`. They
    /// name images by key; the renderer finds the pixels.
    pub fn images(&self) -> &[ImageDraw] {
        &self.images
    }

    pub fn image_content(&self) -> Option<&ImageContent> {
        self.image_content.as_deref()
    }

    /// The atlas epoch the chunk was built in, or `None` when it holds no
    /// atlas slots.
    pub fn atlas_epoch(&self) -> Option<u64> {
        self.epoch
    }

    /// One more than the highest atlas slot id any instance of the chunk
    /// names, or 0 when it names none. A frame passes the largest of these
    /// to the renderer so that every glyph it draws is uploaded first.
    pub fn atlas_slot_limit(&self) -> u32 {
        self.slot_limit
    }

    /// Lowest named slot plus one, or zero if there are no glyphs.
    #[cfg(all(target_os = "linux", feature = "linux-preview"))]
    pub(crate) fn atlas_slot_min(&self) -> u32 {
        self.slot_min
    }

    /// True when `atlas` started a new epoch since the chunk was built: its
    /// glyphs and images draw nothing until it is built again.
    pub fn is_stale(&self, atlas: &Atlas) -> bool {
        self.epoch.is_some_and(|epoch| epoch != atlas.epoch())
    }

    /// Instances in both sublayers.
    pub fn instance_count(&self) -> u32 {
        self.back.range().len + self.fore.range().len
    }
}

/// Where one line of text sits in the chunk, in chunk-local logical pixels.
struct LinePlace {
    top: f32,
    baseline: f32,
    height: f32,
    /// Where the line's last glyph that is not a hanging space ends.
    end: f32,
    scale: f32,
}

/// Collects instances, hit regions and texts for one chunk at a time.
pub struct ChunkBuilder {
    back: Vec<Instance>,
    fore: Vec<Instance>,
    hits: Vec<Hit>,
    texts: Vec<PlacedText>,
    images: Vec<ImageDraw>,
    image_content: Option<ImageContent>,
    image_registrations: Vec<ImageRegistration>,
    marks: Vec<Mark>,
    /// Whether `marks` is kept: [`set_trace`] when the builder was made.
    trace: bool,
    conditional_copy: bool,
    epoch: Option<u64>,
    /// How far down everything added from now on is placed: a row that
    /// starts below its top (the gap above it) paints from its own top.
    dy: f32,
}

impl Default for ChunkBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl ChunkBuilder {
    pub fn new() -> Self {
        Self {
            back: Vec::new(),
            fore: Vec::new(),
            hits: Vec::new(),
            texts: Vec::new(),
            images: Vec::new(),
            image_content: None,
            image_registrations: Vec::new(),
            marks: Vec::new(),
            trace: TRACE.load(std::sync::atomic::Ordering::Relaxed),
            conditional_copy: false,
            epoch: None,
            dy: 0.0,
        }
    }

    pub fn set_image_content(&mut self, content: ImageContent) {
        self.image_content = Some(content);
    }

    /// Places everything added from now on `dy` logical pixels lower than
    /// the coordinates it is added at, until the chunk is finished.
    pub fn shift(&mut self, dy: f32) {
        self.dy = dy;
    }

    fn note(&mut self, instance: &Instance) {
        let kind = if instance.glyph_slot().is_some() {
            MarkKind::Icon
        } else {
            MarkKind::Box
        };
        self.marks.push(Mark {
            kind,
            rect: instance.rect(),
        });
    }

    /// Adds a background instance.
    pub fn back(&mut self, mut instance: Instance) {
        instance.rect[1] += self.dy;
        if self.trace {
            self.note(&instance);
        }
        self.back.push(instance);
    }

    /// How many background instances there are: a place to put a
    /// background under what was added after it (see
    /// [`ChunkBuilder::back_at`]).
    pub fn back_len(&self) -> usize {
        self.back.len()
    }

    /// Adds background instances so they paint under those added since
    /// `mark` (a [`ChunkBuilder::back_len`]), as a box whose size is known
    /// only after its content is placed.
    pub fn back_at(&mut self, mark: usize, instances: impl IntoIterator<Item = Instance>) {
        let at = mark.min(self.back.len());
        let dy = self.dy;
        let before = self.back.len();
        self.back.splice(
            at..at,
            instances.into_iter().map(move |mut i| {
                i.rect[1] += dy;
                i
            }),
        );
        if self.trace {
            // as `back` and `fore` do: the dump and the guides show them
            for k in at..at + (self.back.len() - before) {
                let instance = self.back[k];
                self.note(&instance);
            }
        }
    }

    /// Adds a foreground instance (a shape or icon).
    pub fn fore(&mut self, mut instance: Instance) {
        instance.rect[1] += self.dy;
        if self.trace {
            self.note(&instance);
        }
        self.fore.push(instance);
    }

    /// How many image draws were added.
    pub fn image_count(&self) -> usize {
        self.images.len()
    }

    /// Adds an image draw. Images paint after the chunk's `back` and
    /// before its `fore`, in the order added.
    pub fn image(&mut self, mut draw: ImageDraw) {
        draw.rect.y += self.dy;
        if self.trace {
            self.marks.push(Mark {
                kind: MarkKind::Image,
                rect: draw.rect,
            });
        }
        self.images.push(draw);
    }

    /// Keeps an image registration with the prepared chunk. Retained
    /// chunks can still reload their images after pixel eviction.
    pub fn keep_image(&mut self, registration: ImageRegistration) {
        self.image_registrations.push(registration);
    }

    /// Records that the chunk uses slots of `atlas`, so that the chunk can
    /// tell when it went stale. Call it before the first slot is asked for
    /// (`text` does); only the first call of a chunk counts, because it
    /// holds the oldest epoch any slot can come from. Call it yourself
    /// before `Atlas::image` or `Atlas::glyph`.
    pub fn use_atlas(&mut self, atlas: &Atlas) {
        self.epoch.get_or_insert_with(|| atlas.epoch());
    }

    /// Adds a hit region; later regions sit above earlier ones.
    pub fn hit(&mut self, rect: Rect, id: u64) {
        let rect = Rect::new(rect.x, rect.y + self.dy, rect.w, rect.h);
        self.hits.push(Hit { rect, id });
    }

    /// Emits one glyph instance per visible glyph into `fore` and keeps
    /// the text for hit testing and selection. Each line starts at
    /// `origin.x + line.left`, so `Lines::align` aligns a block.
    ///
    /// Runs whose style asks for them also get a background, into `back`:
    /// a rectangle as tall as the line, from the run's first glyph to its
    /// last (hanging spaces at a line's end excluded). And an underline
    /// or strikethrough, into `fore` after the line's glyphs: a rectangle
    /// over the same span, placed by the font's [`crate::text::LineMetrics`] times the
    /// size, in the run's paint. Its vertical edges snap to whole device
    /// pixels and it is at least one device pixel thick, so it stays
    /// crisp.
    ///
    /// Placement: the pen is `(origin + glyph position) * scale` in device
    /// pixels. Its fractional x picks the quarter-pixel variant, its y
    /// rounds to a whole pixel, and the instance is the bitmap's rectangle
    /// (`left`, `top`, `w`, `h` in device pixels) converted back to logical
    /// pixels. Glyphs with empty bitmaps (spaces) emit nothing. Atlas hits
    /// cost one shard read lock each and no allocation.
    pub fn text(
        &mut self,
        origin: Point,
        shaped: &Arc<Shaped>,
        lines: &Arc<Lines>,
        backend: &dyn Shaper,
        atlas: &Atlas,
        scale: Scale,
    ) {
        self.text_lines(origin, shaped, &lines.lines, backend, atlas, scale);
        self.texts.push(PlacedText {
            origin: Point::new(origin.x, origin.y + self.dy),
            shaped: Arc::clone(shaped),
            lines: Arc::clone(lines),
            selection_start: None,
            selection_group: 0,
            selection_bounds: None,
        });
    }

    /// paints a slice of the lines of `shaped` with the glyphs and decorations
    /// of [`Self::text`]. pass the origin of the full text. each line keeps
    /// its original position and its glyph range must index `shaped`.
    ///
    /// the caller owns hit testing and selection. this adds no [`PlacedText`]
    /// to the chunk, so [`Self::select_last_text`] still refers to the last
    /// placement made by [`Self::text`].
    pub fn text_lines(
        &mut self,
        origin: Point,
        shaped: &Shaped,
        lines: &[Line],
        backend: &dyn Shaper,
        atlas: &Atlas,
        scale: Scale,
    ) {
        self.use_atlas(atlas);
        let Ok(()) = self.place_lines(origin, shaped, lines, backend, scale, |key, _| {
            Ok::<_, std::convert::Infallible>(Some(
                atlas.glyph_entry(key, &mut |bitmap| backend.rasterize(key, bitmap)),
            ))
        });
    }

    /// foreground variant of [`Self::text_lines`]. each absent glyph spends
    /// one unit of `remaining` on synchronous rasterization. if the budget
    /// runs out or another producer owns a glyph, the builder keeps none
    /// of this call's ink or decorations. retry the whole slice later.
    #[allow(
        clippy::too_many_arguments,
        reason = "same placement inputs as text_lines plus the frame budget"
    )]
    pub fn try_text_lines(
        &mut self,
        origin: Point,
        shaped: &Shaped,
        lines: &[Line],
        backend: &dyn Shaper,
        atlas: &Atlas,
        scale: Scale,
        remaining: &mut usize,
    ) -> Result<(), GlyphMiss> {
        self.try_text_lines_with_clip(
            origin, shaped, lines, backend, atlas, scale, remaining, None,
        )
        .map(drop)
    }

    /// like [`Self::try_text_lines`], with an optional chunk-local clip.
    /// retain a warm label in full for scrolling. after the first cold
    /// omission, skip all ink that cannot reach the clip. returns false
    /// if the resulting chunk depends on this clip for correctness.
    #[allow(
        clippy::too_many_arguments,
        reason = "text placement inputs, budget and clip"
    )]
    pub fn try_text_lines_with_clip(
        &mut self,
        origin: Point,
        shaped: &Shaped,
        lines: &[Line],
        backend: &dyn Shaper,
        atlas: &Atlas,
        scale: Scale,
        remaining: &mut usize,
        clip: Option<Rect>,
    ) -> Result<bool, GlyphMiss> {
        let (back, fore, epoch) = (self.back.len(), self.fore.len(), self.epoch);
        self.use_atlas(atlas);
        let s = scale.0;
        let clip = clip.map(|c| Rect::new(c.x * s, c.y * s, c.w * s, c.h * s));
        let mut pass = |builder: &mut Self| {
            let mut omitted = None;
            builder
                .place_lines(origin, shaped, lines, backend, scale, |key, pen| {
                    if let Some(clip) = clip {
                        // a warm block needs no ink bounds or clip tests.
                        if omitted.is_none()
                            && let Some(ready) = atlas.glyph_if_ready(key)
                        {
                            return Ok(match ready {
                                ReadyGlyph::Slot(slot, entry) => Some((slot, entry)),
                                ReadyGlyph::Unplaceable => None,
                            });
                        }
                        let ink = backend.glyph_bounds(key.size_q).translate(pen.x, pen.y);
                        if ink.intersect(clip).is_empty() {
                            omitted.get_or_insert(key);
                            return Ok(None);
                        }
                    }
                    atlas
                        .try_glyph_entry(key, remaining, &mut |bitmap| {
                            backend.rasterize(key, bitmap);
                        })
                        .map(Some)
                })
                .map(|()| omitted)
        };
        let mut result = pass(self);
        // visible rows can warm the key omitted in earlier overscan.
        // restore full scroll reuse in one pass with the same budget.
        if let Ok(Some(key)) = result
            && atlas.glyph_if_ready(key).is_some()
        {
            self.back.truncate(back);
            self.fore.truncate(fore);
            result = pass(self);
        }
        if result.is_err() {
            self.back.truncate(back);
            self.fore.truncate(fore);
            self.epoch = epoch;
        }
        result.map(|omitted| omitted.is_none())
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // pixel values, clamped
    fn place_lines<E>(
        &mut self,
        origin: Point,
        shaped: &Shaped,
        lines: &[Line],
        backend: &dyn Shaper,
        scale: Scale,
        mut lookup: impl FnMut(GlyphKey, Point) -> Result<Option<(GlyphSlot, SlotEntry)>, E>,
    ) -> Result<(), E> {
        let origin = Point::new(origin.x, origin.y + self.dy);
        let s = scale.0;
        let inverse = 1.0 / s;
        for line in lines {
            let range = line.glyphs.start as usize..line.glyphs.end as usize;
            let mut x = origin.x + line.left;
            let place = LinePlace {
                top: origin.y + line.top,
                baseline: origin.y + line.baseline,
                height: line.height,
                end: x + line.width,
                scale: s,
            };
            let mut run = u16::MAX;
            let mut run_start = x;
            let (mut size_q, mut paint) = (0u16, crate::color::Paint::indexed(0));
            for g in &shaped.glyphs()[range] {
                if g.run != run {
                    self.decorate(shaped, backend, run, (run_start, x), &place);
                    run_start = x;
                    run = g.run;
                    let style = shaped.style(run);
                    size_q = (style.size * s * 4.0).round().clamp(0.0, 65535.0) as u16;
                    paint = style.paint;
                }
                let pen_x = (x + g.x_offset) * s;
                let pen_y = ((origin.y + line.baseline + g.y_offset) * s).round();
                x += g.advance;
                let whole = pen_x.floor();
                let key = GlyphKey {
                    font: g.font,
                    glyph: g.glyph,
                    size_q,
                    subpixel: (((pen_x - whole) * 4.0) as u8).min(3),
                };
                let Some((slot, entry)) = lookup(key, Point::new(whole, pen_y))? else {
                    continue;
                };
                if entry.w == 0 || entry.h == 0 {
                    continue;
                }
                let rect = Rect::new(
                    (whole + f32::from(entry.left)) * inverse,
                    (pen_y - f32::from(entry.top)) * inverse,
                    f32::from(entry.w) * inverse,
                    f32::from(entry.h) * inverse,
                );
                let instance = Instance::glyph(rect, slot, paint);
                self.fore.push(if entry.kind == 1 {
                    instance.color_bitmap()
                } else {
                    instance
                });
            }
            self.decorate(shaped, backend, run, (run_start, x), &place);
        }
        Ok(())
    }

    /// Gives the most recent text placement a position in the row's text.
    pub fn select_last_text(&mut self, start: u32) {
        self.select_last_text_in(0, start, None);
    }

    /// Sets the selection group and row-relative byte offset.
    pub fn select_last_text_in(&mut self, group: u8, start: u32, bounds: Option<[f32; 2]>) {
        if let Some(text) = self.texts.last_mut() {
            text.selection_start = Some(start);
            text.selection_group = group;
            text.selection_bounds = bounds;
        }
    }

    /// Marks selectable text whose copy eligibility depends on its presentation.
    pub fn mark_conditional_copy(&mut self) {
        self.conditional_copy = true;
    }

    /// The background and lines of run `run` over `span` (x from, x to) of
    /// one line, if its style has any. Nothing for no run.
    fn decorate(
        &mut self,
        shaped: &Shaped,
        backend: &dyn Shaper,
        run: u16,
        span: (f32, f32),
        place: &LinePlace,
    ) {
        if run == u16::MAX {
            return;
        }
        let style = shaped.style(run);
        if style.background.is_none() && !style.underline && !style.strike {
            return;
        }
        // spaces that hang at the line's end are not part of the run
        let (from, to) = (span.0, span.1.min(place.end));
        if to <= from {
            return;
        }
        if let Some(paint) = style.background {
            let rect = Rect::new(from, place.top, to - from, place.height);
            self.back.push(Instance::quad(rect, paint));
        }
        if !style.underline && !style.strike {
            return;
        }
        let metrics = backend.line_metrics(style.font);
        let s = place.scale;
        let mut stroke = |top: f32, thickness: f32, center: bool| {
            // whole device pixels, at least one
            let device = (thickness * style.size * s).round().max(1.0);
            let edge = if center {
                // `top` is the stroke's center
                (top * s - device / 2.0).round()
            } else {
                (top * s).round()
            };
            let rect = Rect::new(from, edge / s, to - from, device / s);
            self.fore.push(Instance::quad(rect, style.paint));
        };
        if style.underline {
            let top = place.baseline + metrics.underline_position * style.size;
            stroke(top, metrics.underline_thickness, false);
        }
        if style.strike {
            let center = place.baseline - metrics.strike_position * style.size;
            stroke(center, metrics.strike_thickness, true);
        }
    }

    /// Uploads the instances to `arena`, returns the chunk, and resets the
    /// builder for the next one, keeping its capacity.
    pub fn finish(&mut self, size: Size, arena: &Arena) -> Chunk {
        let glyphs = self.back.iter().chain(&self.fore).map(|item| item.glyph);
        #[cfg(not(all(target_os = "linux", feature = "linux-preview")))]
        let slot_limit = glyphs.max().unwrap_or(0);
        #[cfg(all(target_os = "linux", feature = "linux-preview"))]
        let (slot_min, slot_limit) = {
            let (lo, hi) = glyphs
                .filter(|&id| id != 0)
                .fold((u32::MAX, 0), |(lo, hi), id| (lo.min(id), hi.max(id)));
            (if hi == 0 { 0 } else { lo }, hi)
        };
        let back = arena.upload(&self.back);
        let fore = arena.upload(&self.fore);
        self.back.clear();
        self.fore.clear();
        let hits = Box::from(self.hits.as_slice());
        self.hits.clear();
        let texts = self.texts.drain(..).collect();
        let images = Box::from(self.images.as_slice());
        self.images.clear();
        let marks = Box::from(self.marks.as_slice());
        self.marks.clear();
        self.dy = 0.0;
        Chunk {
            back,
            fore,
            size,
            hits,
            texts,
            images,
            image_content: self.image_content.take().map(Box::new),
            _image_registrations: self.image_registrations.drain(..).collect(),
            marks,
            epoch: self.epoch.take(),
            slot_limit,
            #[cfg(all(target_os = "linux", feature = "linux-preview"))]
            slot_min,
            conditional_copy: std::mem::take(&mut self.conditional_copy),
        }
    }
}
