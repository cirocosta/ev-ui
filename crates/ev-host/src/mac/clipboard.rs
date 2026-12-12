//! The general pasteboard's plain text and image.

use objc2::rc::Retained;
use objc2_app_kit::{
    NSPasteboard, NSPasteboardTypePNG, NSPasteboardTypeString, NSPasteboardTypeTIFF,
};
use objc2_foundation::{NSData, NSString};

use crate::{ClipboardImage, ImageSource};

use super::guard::try_appkit;

/// The pasteboard's string, if it holds one.
pub(super) fn text() -> Option<String> {
    let board = NSPasteboard::generalPasteboard();
    // SAFETY: reads a constant that AppKit defines and never changes.
    let kind = unsafe { NSPasteboardTypeString };
    try_appkit("pasteboard read", || {
        board.stringForType(kind).map(|s| s.to_string())
    })
    .flatten()
}

/// Replaces the pasteboard's contents with `text`.
pub(super) fn set_text(text: &str) {
    let board = NSPasteboard::generalPasteboard();
    let string = NSString::from_str(text);
    // SAFETY: reads a constant that AppKit defines and never changes.
    let kind = unsafe { NSPasteboardTypeString };
    try_appkit("pasteboard write", || {
        board.clearContents();
        board.setString_forType(&string, kind);
    });
}

/// The general pasteboard's image: see [`image_of`].
pub(super) fn image() -> Option<ClipboardImage> {
    image_of(&NSPasteboard::generalPasteboard())
}

/// The pasteboard's data object, kept as it is: copying it out is the
/// worker's job.
struct Data(Retained<NSData>);

// SAFETY: an `NSData` that nothing mutates (the pasteboard hands out an
// immutable one) is safe to read from any thread.
unsafe impl Send for Data {}
// SAFETY: as above, reads only.
unsafe impl Sync for Data {}

impl ImageSource for Data {
    fn size(&self) -> usize {
        self.0.length()
    }

    fn to_vec(&self) -> Vec<u8> {
        self.0.to_vec()
    }
}

/// The image types the old viewer took off the pasteboard, in its order
/// of preference after PNG (`144c5067:crates/ev-gui/src/platform/mac/
/// platform.rs:631`): JPEG, GIF, WebP and BMP by their type names, then
/// TIFF (what a screenshot copied to the clipboard offers).
const OTHER_KINDS: [&str; 4] = [
    "public.jpeg",
    "com.compuserve.gif",
    "org.webmproject.webp",
    "com.microsoft.bmp",
];

/// A pasteboard's image: PNG, else one of [`OTHER_KINDS`], else TIFF.
/// Nothing is decoded or copied here. Takes the board so a test can read a private one and
/// never touch the user's clipboard.
fn image_of(board: &NSPasteboard) -> Option<ClipboardImage> {
    // SAFETY: reads constants that AppKit defines and never changes.
    let (png, tiff) = unsafe { (NSPasteboardTypePNG, NSPasteboardTypeTIFF) };
    try_appkit("pasteboard image read", || {
        let held = |kind: &objc2_app_kit::NSPasteboardType| board.dataForType(kind);
        held(png)
            .or_else(|| {
                OTHER_KINDS
                    .iter()
                    .find_map(|name| held(&NSString::from_str(name)))
            })
            .or_else(|| held(tiff))
            .map(|data| ClipboardImage::new(Data(data)))
    })
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pasteboard of this test alone, released on drop: the general
    /// one is the user's clipboard and no test touches it.
    struct Private(Retained<NSPasteboard>);

    impl Private {
        fn new() -> Self {
            Self(NSPasteboard::pasteboardWithUniqueName())
        }

        fn put(&self, kind: &objc2_app_kit::NSPasteboardType, bytes: &[u8]) {
            assert!(
                self.0
                    .setData_forType(Some(&NSData::with_bytes(bytes)), kind)
            );
        }
    }

    impl Drop for Private {
        fn drop(&mut self) {
            // SAFETY: `releaseGlobally` takes no arguments and returns
            // nothing; the board is ours and nothing uses it afterwards.
            // The generated bindings leave it out (deprecated).
            unsafe { objc2::msg_send![&*self.0, releaseGlobally] }
        }
    }

    #[test]
    fn a_png_on_a_private_pasteboard_reads_back_as_it_is() {
        let board = Private::new();
        board.put(unsafe { NSPasteboardTypePNG }, b"png bytes");
        assert_eq!(
            image_of(&board.0).map(|i| i.to_vec()).as_deref(),
            Some(&b"png bytes"[..])
        );
    }

    #[test]
    fn the_other_image_types_of_the_old_viewer_read_back_too() {
        for name in OTHER_KINDS {
            let board = Private::new();
            board.put(&NSString::from_str(name), name.as_bytes());
            assert_eq!(
                image_of(&board.0).map(|i| i.to_vec()).as_deref(),
                Some(name.as_bytes()),
                "{name}"
            );
        }
    }

    #[test]
    fn the_png_wins_over_a_jpeg_and_a_jpeg_over_a_tiff() {
        let board = Private::new();
        board.put(unsafe { NSPasteboardTypeTIFF }, b"tiff bytes");
        board.put(&NSString::from_str("public.jpeg"), b"jpeg bytes");
        assert_eq!(
            image_of(&board.0).map(|i| i.to_vec()).as_deref(),
            Some(&b"jpeg bytes"[..])
        );
        board.put(unsafe { NSPasteboardTypePNG }, b"png bytes");
        assert_eq!(
            image_of(&board.0).map(|i| i.to_vec()).as_deref(),
            Some(&b"png bytes"[..])
        );
    }

    #[test]
    fn a_tiff_alone_reads_back_as_it_is() {
        let board = Private::new();
        board.put(unsafe { NSPasteboardTypeTIFF }, b"tiff bytes");
        assert_eq!(
            image_of(&board.0).map(|i| i.to_vec()).as_deref(),
            Some(&b"tiff bytes"[..])
        );
    }

    #[test]
    fn the_png_wins_when_both_are_there() {
        let board = Private::new();
        board.put(unsafe { NSPasteboardTypeTIFF }, b"tiff bytes");
        board.put(unsafe { NSPasteboardTypePNG }, b"png bytes");
        assert_eq!(
            image_of(&board.0).map(|i| i.to_vec()).as_deref(),
            Some(&b"png bytes"[..])
        );
    }

    #[test]
    fn text_alone_is_no_image() {
        let board = Private::new();
        assert!(
            board
                .0
                .setString_forType(&NSString::from_str("words"), unsafe {
                    NSPasteboardTypeString
                })
        );
        assert!(image_of(&board.0).is_none());
    }
}
