//! What a row painter calls from `prepare` to put an image in a row.
//!
//! [`place_image`] adds the image's draw to the chunk, and a placeholder of
//! the right size under it while the pixels are not ready, so the row's
//! layout does not change when the image arrives. The chunk holds the draw
//! by key: when the image becomes ready, the frame draws it with no new
//! prepare. A row must be prepared again only when the placement depended
//! on something the store did not know yet:
//!
//! - **The size was unknown** (`Placed::Pending { reprepare: true }`): the
//!   row guessed a height, so it will be prepared again once the store
//!   reports the key.
//! - **The image fails or arrives at another size** (`Placed::Pending` with
//!   `reprepare: false`, a size the application knew from metadata): the
//!   store reports the key then, and not otherwise. `Placed::Failed` is
//!   the failure seen at placement: the caller draws its message.
//!
//! The store is asked to remember every pending placement ([`watch`]).
//!
//! How a row learns it must be prepared again, with no row polling: the
//! application keeps a map from key to the rows that placed it while it was
//! `Pending` (it writes the entry when `place_image` says `Pending`); the
//! store's waker wakes the UI thread; `App::wake` calls `drain_changed`
//! (O(changed keys), nothing when nothing changed) and bumps the local
//! revision of each mapped row; the surface prepares those rows again,
//! keeping their old chunks on screen until the new ones are ready. A key
//! shows up there when its load fails, when its size becomes known, or
//! when the image arrives at a size other than the one placed; not when
//! it arrives at the size the row already holds, so an arriving picture
//! costs no prepare.
//!
//! [`watch`]: ImageStore::watch

use std::sync::Arc;

use super::{ImageDraw, ImageKey, ImageState, ImageStore};
use crate::chunk::ChunkBuilder;
use crate::color::{Paint, Rgba};
use crate::geom::Rect;
use crate::instance::Instance;

/// How an image fills its rectangle.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Fit {
    /// Stretch to the rectangle: the caller sized it from the image.
    #[default]
    Fill,
    /// The whole image, as large as fits, centered.
    Contain,
    /// Fill the rectangle, cropping the image's middle.
    Cover,
}

/// How an image is drawn and what stands in for it.
#[derive(Copy, Clone, Debug)]
pub struct ImageStyle {
    pub radius: f32,
    pub opacity: f32,
    pub fit: Fit,
    /// The placeholder's paint, drawn under the image until it is ready.
    /// The chunk keeps it after the image arrives, so an image with
    /// transparent pixels or rounded corners shows it through: use a
    /// transparent paint for those.
    pub placeholder: Paint,
    /// Drawn while the image is not ready: the last picture of the same
    /// thing, at another scale or in another theme.
    pub fallback: ImageKey,
    /// Do not start loading the image here: it was registered with
    /// `ImageStore::register` and loads when a frame draws it or comes
    /// near drawing it (the tiles of a big diagram).
    pub lazy: bool,
}

impl Default for ImageStyle {
    fn default() -> Self {
        Self {
            radius: 0.0,
            opacity: 1.0,
            fit: Fit::Fill,
            // a translucent gray reads on light and dark grounds
            placeholder: Paint::Literal(Rgba::new(128, 128, 128, 40)),
            fallback: ImageKey::NONE,
            lazy: false,
        }
    }
}

/// What `place_image` did.
#[derive(Clone, Debug, PartialEq)]
pub enum Placed {
    /// The image is ready; its draw is in the chunk.
    Ready,
    /// A placeholder and the draw are in the chunk; the draw shows the
    /// image when it is ready. When `reprepare` is true the row guessed
    /// the size and must be prepared again once the store reports the key;
    /// when false the store reports the key only if the image fails or
    /// arrives at another size. Either way, map the key to the row.
    Pending { reprepare: bool },
    /// The image cannot be shown. Nothing is in the chunk; the caller
    /// draws the reason.
    Failed(Arc<str>),
}

impl Placed {
    /// Whether the row must be prepared again when the key changes.
    pub fn needs_prepare(&self) -> bool {
        matches!(self, Self::Pending { reprepare: true })
    }
}

/// The destination and source rectangles of an image of `size` pixels
/// fitted to `rect`.
fn fitted(rect: Rect, size: Option<(u32, u32)>, fit: Fit) -> (Rect, Rect) {
    let whole = Rect::new(0.0, 0.0, 1.0, 1.0);
    let Some((w, h)) = size.filter(|_| fit != Fit::Fill) else {
        return (rect, whole);
    };
    #[allow(clippy::cast_precision_loss)] // image sides are far below 2^24
    let (iw, ih) = (w.max(1) as f32, h.max(1) as f32);
    let (ratio_image, ratio_rect) = (iw / ih, rect.w / rect.h);
    match fit {
        Fit::Fill => (rect, whole),
        Fit::Contain => {
            let (dw, dh) = if ratio_image > ratio_rect {
                (rect.w, rect.w / ratio_image)
            } else {
                (rect.h * ratio_image, rect.h)
            };
            let dst = Rect::new(
                rect.x + (rect.w - dw) / 2.0,
                rect.y + (rect.h - dh) / 2.0,
                dw,
                dh,
            );
            (dst, whole)
        }
        Fit::Cover => {
            let src = if ratio_image > ratio_rect {
                let sw = ratio_rect / ratio_image;
                Rect::new((1.0 - sw) / 2.0, 0.0, sw, 1.0)
            } else {
                let sh = ratio_image / ratio_rect;
                Rect::new(0.0, (1.0 - sh) / 2.0, 1.0, sh)
            };
            (rect, src)
        }
    }
}

/// Puts image `key` at `rect` of the chunk with the default style.
pub fn place_image(
    builder: &mut ChunkBuilder,
    rect: Rect,
    key: ImageKey,
    store: &ImageStore,
) -> Placed {
    place_image_with(builder, rect, key, store, &ImageStyle::default())
}

/// Puts image `key` at `rect` of the chunk.
pub fn place_image_with(
    builder: &mut ChunkBuilder,
    rect: Rect,
    key: ImageKey,
    store: &ImageStore,
    style: &ImageStyle,
) -> Placed {
    let state = if style.lazy {
        store.peek(key)
    } else {
        store.get(key)
    };
    let placeholder = || Instance::quad(rect, style.placeholder).radius(style.radius);
    let draw = |size, builder: &mut ChunkBuilder| {
        let (dst, src) = fitted(rect, size, style.fit);
        builder.image(
            ImageDraw::new(dst, key)
                .source(src)
                .radius(style.radius)
                .opacity(style.opacity)
                .fallback(style.fallback),
        );
    };
    match state {
        ImageState::Ready(image) => {
            draw(Some(image.size()), builder);
            Placed::Ready
        }
        ImageState::Pending { size } => {
            builder.back(placeholder());
            draw(size, builder);
            store.watch_placed(key, size);
            Placed::Pending {
                reprepare: size.is_none(),
            }
        }
        // the caller draws the reason in the picture's place: a placeholder
        // would peek out from under it
        ImageState::Failed(reason) => Placed::Failed(reason),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contain_and_cover_keep_the_aspect() {
        let rect = Rect::new(10.0, 20.0, 200.0, 100.0);
        // twice as wide as the rectangle's ratio wants
        let (dst, src) = fitted(rect, Some((400, 100)), Fit::Contain);
        assert_eq!(dst, Rect::new(10.0, 45.0, 200.0, 50.0));
        assert_eq!(src, Rect::new(0.0, 0.0, 1.0, 1.0));
        let (dst, src) = fitted(rect, Some((400, 100)), Fit::Cover);
        assert_eq!(dst, rect);
        assert!((src.w - 0.5).abs() < 1e-6 && (src.x - 0.25).abs() < 1e-6);
        let (dst, _) = fitted(rect, Some((100, 400)), Fit::Contain);
        assert!((dst.w - 25.0).abs() < 1e-4 && (dst.x - 97.5).abs() < 1e-4);
        assert_eq!(fitted(rect, None, Fit::Cover).0, rect);
    }
}
