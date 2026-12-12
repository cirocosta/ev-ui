//! Helpers for the Metal tests: an environment, offscreen rendering, pixel
//! readback, and an oracle that rasterizes a resolved draw list on the CPU.

// helpers shared by two test crates: each uses a subset; and pixel arithmetic on small values
#![allow(dead_code)]
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::many_single_char_names,
    clippy::unused_self,
    clippy::chunks_exact_to_as_chunks
)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use ev_draw::arena::Arena;
use ev_draw::atlas::Atlas;
use ev_draw::chunk::{Chunk, ChunkBuilder};
use ev_draw::color::{Paint, Palette, Rgba};
use ev_draw::frame::{Frame, Slot, SlotId};
use ev_draw::geom::{Point, Rect, Scale, Size};
use ev_draw::instance::Instance;
use ev_draw::metal::{Device, MetalBlocks, MetalRenderer, OffscreenTarget, Present, Target};
use ev_draw::render::RenderStats;
use ev_draw::text::{FixedShaper, FontId, Lines, Shaped, StyleRun, TextStyle, shape};

pub const WHITE: Rgba = Rgba::new(255, 255, 255, 255);
pub const BLACK: Rgba = Rgba::new(0, 0, 0, 255);
pub const RED: Rgba = Rgba::new(255, 0, 0, 255);
pub const GREEN: Rgba = Rgba::new(0, 255, 0, 255);
pub const BLUE: Rgba = Rgba::new(0, 0, 255, 255);

pub struct Env {
    pub device: Device,
    pub arena: Arena,
    pub atlas: Atlas,
    pub renderer: MetalRenderer,
    pub frame: Frame,
    pub frames: u64,
}

/// `None` (with a message) when the machine has no Metal device.
pub fn env(block_capacity: u32, atlas_page: u16) -> Option<Env> {
    env_with_page_limit(block_capacity, atlas_page, 16)
}

/// Like [`env`], with at most `max_pages` atlas pages per kind.
pub fn env_with_page_limit(block_capacity: u32, atlas_page: u16, max_pages: u16) -> Option<Env> {
    let Some(device) = MetalRenderer::system_device() else {
        eprintln!("skipped: no Metal device on this machine");
        return None;
    };
    let blocks = Arc::new(MetalBlocks::new(device.clone()));
    let arena = Arena::new(blocks.clone(), block_capacity);
    let atlas = Atlas::with_page_limit(atlas_page, max_pages);
    let renderer = MetalRenderer::new(device.clone(), arena.clone(), blocks, atlas.clone())
        .unwrap_or_else(|e| panic!("renderer: {e}"));
    Some(Env {
        device,
        arena,
        atlas,
        renderer,
        frame: Frame::new(),
        frames: 0,
    })
}

/// Read back pixels, as straight RGBA at each position.
pub struct Pixels {
    pub w: usize,
    pub h: usize,
    data: Vec<u8>,
}

impl Pixels {
    pub fn at(&self, x: usize, y: usize) -> Rgba {
        let i = (y * self.w + x) * 4;
        Rgba::new(
            self.data[i + 2],
            self.data[i + 1],
            self.data[i],
            self.data[i + 3],
        )
    }

    /// Pixels that differ from `other` by more than `tolerance` in any
    /// channel, with the first few for the message.
    pub fn diff(&self, other: &Pixels, tolerance: u8) -> Vec<(usize, usize, Rgba, Rgba)> {
        let mut out = Vec::new();
        for y in 0..self.h {
            for x in 0..self.w {
                let (a, b) = (self.at(x, y), other.at(x, y));
                let far = |p: u8, q: u8| p.abs_diff(q) > tolerance;
                if far(a.r, b.r) || far(a.g, b.g) || far(a.b, b.b) || far(a.a, b.a) {
                    out.push((x, y, a, b));
                }
            }
        }
        out
    }

    pub fn assert_same(&self, expected: &Pixels, what: &str) {
        let wrong = self.diff(expected, 0);
        assert!(
            wrong.is_empty(),
            "{what}: {} pixels differ, first (x, y, got, expected): {:?}",
            wrong.len(),
            &wrong[..wrong.len().min(5)]
        );
    }
}

fn read(target: &mut OffscreenTarget) -> Pixels {
    Pixels {
        w: target.width(),
        h: target.height(),
        data: target.read().unwrap_or_else(|e| panic!("read: {e}")),
    }
}

impl Env {
    pub fn begin(&mut self, w: f32, h: f32, scale: f32, clear: Rgba) {
        self.frame.begin(Size::new(w, h), Scale(scale), clear);
    }

    /// A slot with no clip.
    pub fn slot(&mut self, x: f32, y: f32) -> SlotId {
        self.frame
            .slot(Slot::new(Point::new(x, y), Rect::default(), 1.0))
    }

    /// Renders the current frame to a fresh texture of the frame's
    /// device-pixel size, waits for completion, and reads it back.
    pub fn render(&mut self, palette: &Palette) -> (Pixels, RenderStats) {
        let scale = self.frame.scale().0;
        let w = (self.frame.size().w * scale).round() as usize;
        let h = (self.frame.size().h * scale).round() as usize;
        let mut target = self.target(w, h);
        let stats = self.render_into(&mut target, palette);
        self.wait();
        (read(&mut target), stats)
    }

    /// A new offscreen target of `w` by `h` device pixels.
    pub fn target(&self, w: usize, h: usize) -> OffscreenTarget {
        self.renderer
            .create_offscreen(w, h)
            .unwrap_or_else(|e| panic!("target: {e}"))
    }

    pub fn render_into(&mut self, target: &mut OffscreenTarget, palette: &Palette) -> RenderStats {
        self.frames += 1;
        let stats = self.renderer.render_to(
            &self.frame,
            palette,
            Target::Offscreen(target),
            Present::Now,
        );
        if let Some(error) = self.renderer.take_error() {
            panic!("render_to failed: {error}");
        }
        stats
    }

    /// The target's pixels; the target waits for its own latest frame.
    pub fn read(&self, target: &mut OffscreenTarget) -> Pixels {
        read(target)
    }

    /// Waits until every frame rendered so far has completed.
    pub fn wait(&self) {
        let start = Instant::now();
        while self.renderer.completed_serial() < self.frames {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "the GPU did not finish frame {}",
                self.frames
            );
            std::thread::sleep(Duration::from_micros(100));
        }
    }

    pub fn quads(&self, quads: &[(Rect, Rgba)]) -> Chunk {
        let mut builder = ChunkBuilder::new();
        for (rect, color) in quads {
            builder.back(Instance::quad(*rect, (*color).into()));
        }
        builder.finish(Size::new(100.0, 100.0), &self.arena)
    }
}

pub fn quad(x: f32, y: f32, w: f32, h: f32, color: Rgba) -> Instance {
    Instance::quad(Rect::new(x, y, w, h), color.into())
}

/// A chunk of `text`, 10 logical pixels tall, in `color` (a palette slot).
pub fn text_chunk(
    arena: &Arena,
    atlas: &Atlas,
    text: &str,
    origin: Point,
    scale: Scale,
    width: Option<f32>,
    paint: Paint,
) -> Chunk {
    let style = TextStyle {
        font: FontId(0),
        size: 10.0,
        line_height: 12.0,
        paint,
        underline: false,
        strike: false,
        background: None,
    };
    let runs = [StyleRun {
        len: u32::try_from(text.len()).expect("short text"),
        style,
    }];
    let shaped: Arc<Shaped> = Arc::new(shape(&FixedShaper, text, &runs));
    let mut lines = Lines::default();
    shaped.wrap(width, &mut lines);
    let mut builder = ChunkBuilder::new();
    builder.text(
        origin,
        &shaped,
        &Arc::new(lines),
        &FixedShaper,
        atlas,
        scale,
    );
    builder.finish(Size::new(400.0, 400.0), arena)
}

/// What the renderer should produce for opaque, whole-pixel quads and
/// glyph boxes: painter's algorithm on the CPU from a resolved draw list.
pub fn oracle(
    list: impl Iterator<Item = (Instance, Slot)>,
    w: usize,
    h: usize,
    scale: f32,
    clear: Rgba,
    palette: &Palette,
) -> Pixels {
    let mut data = vec![0u8; w * h * 4];
    for px in data.chunks_exact_mut(4) {
        px.copy_from_slice(&[clear.b, clear.g, clear.r, clear.a]);
    }
    for (instance, slot) in list {
        let color = match instance.fill_paint() {
            // the headless text backend fills color bitmaps with 0xFF
            _ if instance.is_color_bitmap() => WHITE,
            Paint::Literal(c) => c,
            Paint::Indexed { index, .. } => palette.get(index),
        };
        let snap = |v: f32| (v + 0.5).floor();
        let glyph = instance.glyph_slot().is_some();
        let edge = |v: f32| if glyph { snap(v) } else { v.round() };
        let r = instance.rect();
        // the slot offset moves a chunk by whole device pixels, halves up
        let shift = |v: f32| (v * scale + 0.5).floor();
        let x0 = edge(r.x * scale) + shift(slot.offset[0]);
        let y0 = edge(r.y * scale) + shift(slot.offset[1]);
        let x1 = x0 + (r.w * scale).round();
        let y1 = y0 + (r.h * scale).round();
        let clipped = slot.clip[2] > 0.0 && slot.clip[3] > 0.0;
        let (cx0, cy0) = (slot.clip[0] * scale, slot.clip[1] * scale);
        let (cx1, cy1) = (cx0 + slot.clip[2] * scale, cy0 + slot.clip[3] * scale);
        for y in 0..h {
            for x in 0..w {
                let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                let inside = fx >= x0 && fx < x1 && fy >= y0 && fy < y1;
                let kept = !clipped || (fx >= cx0 && fx < cx1 && fy >= cy0 && fy < cy1);
                if inside && kept {
                    let i = (y * w + x) * 4;
                    data[i..i + 4].copy_from_slice(&[color.b, color.g, color.r, color.a]);
                }
            }
        }
    }
    Pixels { w, h, data }
}

/// The resolved draw list that `NullRenderer` produces for the same text.
pub fn null_scene(scale: f32, text: &str, width: Option<f32>) -> Vec<(Instance, Slot)> {
    use ev_draw::arena::{Arena, HeapBlocks};
    use ev_draw::atlas::Atlas;
    use ev_draw::frame::Frame;
    use ev_draw::geom::Scale;
    use ev_draw::render::{NullRenderer, Renderer};
    let heap = std::sync::Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 12);
    let atlas = Atlas::new(256);
    let chunk = text_chunk(
        &arena,
        &atlas,
        text,
        Point::new(3.0, 2.0),
        Scale(scale),
        width,
        Paint::indexed(7),
    );
    let mut renderer = NullRenderer::new(arena, heap, atlas);
    let mut frame = Frame::new();
    frame.begin(Size::new(120.0, 20.0), Scale(scale), WHITE);
    let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
    frame.draw(&chunk, slot);
    let _ = renderer.render(&frame, &Palette::default());
    renderer.resolved().collect()
}
