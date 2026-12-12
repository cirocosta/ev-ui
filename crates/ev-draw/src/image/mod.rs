//! Images: large pixel buffers that draw as textures, not as atlas glyphs.
//!
//! The pieces:
//!
//! - [`ImageKey`] names an image by content (a blob reference or a hash),
//!   so one image shown in two rows or two tabs is one texture.
//! - [`ImageStore`] decodes and uploads on its own worker threads (the UI
//!   thread never waits), keeps what it made within two byte budgets,
//!   evicts the least recently drawn, and says what state each key is in
//!   ([`ImageState`]). The size of an image is known as early as the
//!   loader can tell it, so a row can reserve its space before pixels exist.
//! - [`Image`] is a cheap handle on one ready texture. The texture lives
//!   until the last handle drops. A renderer holds the handles of the
//!   images a frame draws until that frame has left the GPU, so evicting or
//!   dropping an image never touches a frame in flight.
//! - [`ImageDraw`] is one draw: a rectangle, a key, a source rectangle, a
//!   corner radius, and an opacity. A chunk holds draws by key, never the
//!   image itself, so retained chunks do not pin textures: the budgets
//!   hold, and an evicted image that comes back into view loads again
//!   while the frame draws nothing (or its fallback) in its place.
//! - [`place_image`] is what a row painter calls from `prepare`.
//!
//! Paint order: within a layer a frame draws `back`, the images, `mid`,
//! `fore`, `over`, so a card's background sits under its picture and a
//! border or caption sits over it. Rows of one list never overlap.
//!
//! Colors: pixels are 8-bit sRGB values, premultiplied, blended in gamma
//! space like every color in this crate; nothing converts to linear.
//! Embedded color profiles are not applied.

mod pass;
mod place;
mod store;

use std::any::Any;
use std::hash::Hasher;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rustc_hash::FxHasher;

use crate::geom::Rect;

pub use pass::{FrameImages, ResolvedImage};
pub use place::{Fit, ImageStyle, Placed, place_image, place_image_with};
pub use store::{
    Budgets, DecodedReservation, Demand, ImageRegistration, ImageStats, ImageStore, LoadCtx,
    Loader, RetiredImage, TextureFactory,
};

/// The longest side of an image, in pixels: what Metal textures allow.
pub const MAX_SIDE: u32 = 16_384;

/// Names an image by content. Zero is reserved for "none".
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ImageKey(pub u64);

impl ImageKey {
    /// No image: a draw's `fallback` when it has none.
    pub const NONE: ImageKey = ImageKey(0);

    /// A key from the bytes of a blob reference or of the content itself.
    pub fn of(bytes: &[u8]) -> Self {
        let mut hasher = FxHasher::default();
        hasher.write(bytes);
        hasher.write_usize(bytes.len());
        Self(hasher.finish().max(1))
    }

    /// A key for a variant of this image (a scale, a theme, a tile): the
    /// same inputs always give the same key.
    #[must_use]
    pub fn derive(self, parts: &[u64]) -> Self {
        let mut hasher = FxHasher::default();
        hasher.write_u64(self.0);
        for part in parts {
            hasher.write_u64(*part);
        }
        Self(hasher.finish().max(1))
    }

    pub fn is_none(self) -> bool {
        self.0 == 0
    }
}

/// Decoded pixels: 8-bit RGBA, premultiplied, rows packed.
pub struct Pixels {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

impl Pixels {
    fn check(width: u32, height: u32, len: usize) -> Result<(), String> {
        if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
            return Err(format!(
                "an image of {width}x{height} pixels cannot be drawn"
            ));
        }
        if len != width as usize * height as usize * 4 {
            return Err(format!(
                "{len} bytes do not make a {width}x{height} RGBA image"
            ));
        }
        Ok(())
    }

    /// Pixels whose color channels are already multiplied by alpha.
    pub fn from_premultiplied(width: u32, height: u32, data: Vec<u8>) -> Result<Self, String> {
        Self::check(width, height, data.len())?;
        Ok(Self {
            width,
            height,
            data,
        })
    }

    /// Pixels with straight (not premultiplied) alpha, as decoders give
    /// them; multiplies in place.
    pub fn from_straight(width: u32, height: u32, mut data: Vec<u8>) -> Result<Self, String> {
        Self::check(width, height, data.len())?;
        for px in data.as_chunks_mut::<4>().0 {
            let a = u32::from(px[3]);
            if a != 255 {
                for c in &mut px[..3] {
                    // a rounded division by 255
                    *c = u8::try_from((u32::from(*c) * a + 127) / 255).unwrap_or(255);
                }
            }
        }
        Ok(Self {
            width,
            height,
            data,
        })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// The premultiplied RGBA bytes, rows packed.
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    pub fn bytes(&self) -> usize {
        self.data.len()
    }
}

/// What a frame draws of an image.
#[derive(Copy, Clone, Debug, PartialEq)]
#[must_use]
pub struct ImageDraw {
    /// Chunk-local logical pixels.
    pub rect: Rect,
    pub key: ImageKey,
    /// Drawn while `key` is not ready, scaled to the same rectangle: the
    /// last theme's or scale's picture while the new one is made.
    pub fallback: ImageKey,
    /// The source UV rectangle: `(0, 0, 1, 1)` is all of the image.
    /// It may extend outside the texture if the slot clips that part of the draw.
    pub src: Rect,
    /// Logical pixels.
    pub radius: f32,
    pub opacity: f32,
}

impl ImageDraw {
    /// All of the image, stretched over `rect`.
    pub fn new(rect: Rect, key: ImageKey) -> Self {
        Self {
            rect,
            key,
            fallback: ImageKey::NONE,
            src: Rect::new(0.0, 0.0, 1.0, 1.0),
            radius: 0.0,
            opacity: 1.0,
        }
    }

    pub fn radius(mut self, radius: f32) -> Self {
        self.radius = radius;
        self
    }

    pub fn opacity(mut self, opacity: f32) -> Self {
        self.opacity = opacity;
        self
    }

    pub fn source(mut self, src: Rect) -> Self {
        self.src = src;
        self
    }

    pub fn fallback(mut self, key: ImageKey) -> Self {
        self.fallback = key;
        self
    }

    /// Whether the numbers can be drawn: finite, a positive rectangle, and
    /// a source rectangle inside the image.
    pub fn is_valid(&self) -> bool {
        self.has_valid_geometry() && Self::uv_in_bounds(self.src)
    }

    pub(crate) fn is_valid_in(&self, slot: crate::frame::Slot) -> bool {
        if self.is_valid() {
            return true;
        }
        let [left, top, width, height] = slot.clip;
        if width <= 0.0 || height <= 0.0 || !self.has_valid_geometry() {
            return false;
        }
        let rect = self.rect.translate(slot.offset[0], slot.offset[1]);
        let visible = rect.intersect(Rect::new(left, top, width, height));
        let src = self.src;
        let (sx, sy) = (src.w / rect.w, src.h / rect.h);
        visible.is_empty()
            || Self::uv_in_bounds(Rect::new(
                src.x + (visible.x - rect.x) * sx,
                src.y + (visible.y - rect.y) * sy,
                visible.w * sx,
                visible.h * sy,
            ))
    }

    fn uv_in_bounds(s: Rect) -> bool {
        s.x >= -1e-4 && s.y >= -1e-4 && s.x + s.w <= 1.0 + 1e-4 && s.y + s.h <= 1.0 + 1e-4
    }

    fn has_valid_geometry(&self) -> bool {
        let finite = |v: f32| v.is_finite();
        let r = self.rect;
        let s = self.src;
        [
            r.x,
            r.y,
            r.w,
            r.h,
            s.x,
            s.y,
            s.w,
            s.h,
            self.radius,
            self.opacity,
        ]
        .into_iter()
        .all(finite)
            && r.w > 0.0
            && r.h > 0.0
            && s.w > 0.0
            && s.h > 0.0
    }
}

/// Counts what images hold, whichever handle holds it.
#[derive(Default)]
pub(crate) struct Live {
    images: AtomicU64,
    bytes: AtomicU64,
}

impl Live {
    pub(crate) fn images(&self) -> u64 {
        self.images.load(Ordering::Relaxed)
    }

    pub(crate) fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }
}

struct ImageData {
    key: ImageKey,
    width: u32,
    height: u32,
    /// The pixels, when no texture holds them (the headless renderer).
    pixels: Option<Arc<Pixels>>,
    gpu: Option<Box<dyn Any + Send + Sync>>,
    live: Arc<Live>,
}

impl Drop for ImageData {
    fn drop(&mut self) {
        self.live.images.fetch_sub(1, Ordering::Relaxed);
        self.live.bytes.fetch_sub(
            u64::from(self.width) * u64::from(self.height) * 4,
            Ordering::Relaxed,
        );
    }
}

/// A ready image: a texture, or pixels where there is no GPU. Cloning is
/// cheap; the texture is freed when the last handle drops.
#[derive(Clone)]
pub struct Image(Arc<ImageData>);

impl Image {
    pub(crate) fn new(
        key: ImageKey,
        size: (u32, u32),
        pixels: Option<Arc<Pixels>>,
        gpu: Option<Box<dyn Any + Send + Sync>>,
        live: &Arc<Live>,
    ) -> Self {
        live.images.fetch_add(1, Ordering::Relaxed);
        live.bytes
            .fetch_add(u64::from(size.0) * u64::from(size.1) * 4, Ordering::Relaxed);
        Self(Arc::new(ImageData {
            key,
            width: size.0,
            height: size.1,
            pixels,
            gpu,
            live: Arc::clone(live),
        }))
    }

    pub fn key(&self) -> ImageKey {
        self.0.key
    }

    /// Pixels wide and high.
    pub fn size(&self) -> (u32, u32) {
        (self.0.width, self.0.height)
    }

    /// What the texture costs: four bytes a pixel.
    pub fn bytes(&self) -> usize {
        self.0.width as usize * self.0.height as usize * 4
    }

    /// The CPU pixels, when this image was made without a GPU.
    pub fn pixels(&self) -> Option<&Pixels> {
        self.0.pixels.as_deref()
    }

    /// The texture a renderer attached through a [`TextureFactory`], when
    /// it is a `T`.
    pub fn gpu<T: Any>(&self) -> Option<&T> {
        self.0.gpu.as_deref().and_then(|g| g.downcast_ref())
    }

    /// Whether both handles are the same image.
    pub fn same(&self, other: &Image) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Handles to this image, counting the store's and renderers'.
    pub fn handles(&self) -> usize {
        Arc::strong_count(&self.0)
    }
}

/// Where a key stands.
#[derive(Clone)]
pub enum ImageState {
    /// Being made, or not started. `size` is known once the loader has
    /// probed the image, or when the application declared it.
    Pending {
        size: Option<(u32, u32)>,
    },
    Ready(Image),
    /// The reason, as the product words it.
    Failed(Arc<str>),
}

impl ImageState {
    /// The size in pixels, when known.
    pub fn size(&self) -> Option<(u32, u32)> {
        match self {
            Self::Pending { size } => *size,
            Self::Ready(image) => Some(image.size()),
            Self::Failed(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_stable_nonzero_and_derive_apart() {
        let a = ImageKey::of(b"blob:1");
        assert_eq!(a, ImageKey::of(b"blob:1"));
        assert_ne!(a, ImageKey::of(b"blob:2"));
        assert!(!a.is_none() && !ImageKey::of(b"").is_none());
        assert_ne!(a.derive(&[1, 2]), a.derive(&[2, 1]));
        assert_eq!(a.derive(&[7]), a.derive(&[7]));
    }

    #[test]
    fn straight_pixels_premultiply_with_rounding() {
        let p = Pixels::from_straight(2, 1, vec![255, 128, 0, 128, 10, 20, 30, 255]).unwrap();
        assert_eq!(p.data(), [128, 64, 0, 128, 10, 20, 30, 255]);
        assert!(Pixels::from_straight(2, 1, vec![0; 7]).is_err());
        assert!(Pixels::from_straight(0, 1, vec![]).is_err());
        assert!(Pixels::from_premultiplied(MAX_SIDE + 1, 1, vec![]).is_err());
    }

    #[test]
    fn draw_validity() {
        let rect = Rect::new(0.0, 0.0, 10.0, 10.0);
        let key = ImageKey(1);
        assert!(ImageDraw::new(rect, key).is_valid());
        assert!(!ImageDraw::new(Rect::new(0.0, 0.0, 0.0, 10.0), key).is_valid());
        assert!(!ImageDraw::new(rect, key).opacity(f32::NAN).is_valid());
        assert!(
            !ImageDraw::new(rect, key)
                .source(Rect::new(0.5, 0.0, 0.9, 1.0))
                .is_valid()
        );
    }
}
