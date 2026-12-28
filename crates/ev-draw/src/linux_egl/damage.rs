//! Shows a small change without a swap. A swap leaves the back buffer
//! undefined, so the next frame has to shade every pixel, even to blink a
//! caret. `GLX_MESA_copy_sub_buffer` copies one part to the window and
//! keeps the back buffer. SDL has no call for it.

use core::ffi::{CStr, c_char, c_int, c_ulong, c_void};

use crate::color::Palette;
use crate::damage::{Area, changed, same_palette};
use crate::frame::Frame;

/// How much of a frame to draw, and how to show it.
#[derive(Clone, Copy)]
pub(super) enum Redraw {
    /// draw every pixel, then swap
    Swap,
    /// draw every pixel and copy them all, to keep the back buffer
    Keep,
    /// draw and copy only this part of the kept back buffer
    Part(Area),
    /// draw nothing: the window already shows this frame
    Nothing,
}

pub(super) struct Damage {
    copy: CopySubBuffer,
    /// the last frame that was drawn
    frame: Frame,
    palette: Palette,
    slot_base: u32,
    /// the back buffer holds the last frame
    kept: bool,
    /// the window shows the last frame, unless its owner lost it
    shown: bool,
}

impl Damage {
    pub(super) fn new(copy: CopySubBuffer) -> Self {
        Self {
            copy,
            frame: Frame::default(),
            palette: Palette::default(),
            slot_base: 0,
            kept: false,
            shown: false,
        }
    }

    /// The next frame has to reach the window, even if it changes nothing.
    /// Returns whether the back buffer holds the last frame.
    pub(super) fn redraw_whole(&mut self) -> bool {
        self.shown = false;
        self.kept
    }

    /// Records the frame that the caller draws next. `kept` is false if the
    /// back buffer can hold something other than the last frame.
    ///
    /// The worker draws a frame only once all its glyphs are resident, so
    /// a glyph upload under the same slot base changes no earlier pixel.
    /// Images can change on their own, so they always take a swap.
    pub(super) fn plan(
        &mut self,
        frame: &Frame,
        palette: &Palette,
        slot_base: u32,
        (width, height): (usize, usize),
        kept: bool,
    ) -> Redraw {
        let old = &self.frame;
        let area = if self.slot_base == slot_base
            && old.image_draws().is_empty()
            && frame.image_draws().is_empty()
            && old.size() == frame.size()
            && old.scale() == frame.scale()
            && old.clear() == frame.clear()
            && same_palette(&self.palette, palette)
        {
            changed(old, frame, width, height, false)
        } else {
            None
        };
        self.frame.copy_submission_from(frame);
        self.palette.clone_from(palette);
        self.slot_base = slot_base;
        let had = std::mem::replace(&mut self.kept, area.is_some()) && kept;
        let shown = std::mem::replace(&mut self.shown, true) && kept;
        match area {
            None => Redraw::Swap,
            Some(area) if shown && area.is_empty() => {
                // a swap showed the last frame, but lost the back buffer.
                self.kept = had;
                Redraw::Nothing
            }
            Some(area) if had => Redraw::Part(area),
            Some(_) => Redraw::Keep,
        }
    }

    /// Copies a part of the back buffer to the window, from the bottom left.
    ///
    /// # Safety
    /// The context from [`CopySubBuffer::load`] is current on this thread.
    pub(super) unsafe fn show(&self, [x, y, width, height]: [i32; 4]) {
        // SAFETY: the current display and drawable belong to this context.
        unsafe {
            let (display, drawable) = ((self.copy.display)(), (self.copy.drawable)());
            (self.copy.copy)(display, drawable, x, y, width, height);
        }
    }
}

type Handle = *mut c_void;

unsafe extern "C" {
    fn dlopen(name: *const c_char, flags: c_int) -> Handle;
    fn dlsym(library: Handle, name: *const c_char) -> Handle;
}

const RTLD_LAZY: c_int = 0x1;
const RTLD_NOLOAD: c_int = 0x4;

#[link(name = "libX11.so.6", kind = "dylib", modifiers = "+verbatim")]
unsafe extern "C" {
    fn XDefaultScreen(display: Handle) -> c_int;
}

type Display = unsafe extern "C" fn() -> Handle;
type Drawable = unsafe extern "C" fn() -> c_ulong;
type CopyPart = unsafe extern "C" fn(Handle, c_ulong, c_int, c_int, c_int, c_int);
type Extensions = unsafe extern "C" fn(Handle, c_int) -> *const c_char;
type Lookup = unsafe extern "C" fn(*const c_char) -> Handle;

pub(super) struct CopySubBuffer {
    display: Display,
    drawable: Drawable,
    copy: CopyPart,
}

impl CopySubBuffer {
    /// `None` without the extension, or if SDL uses EGL instead of GLX.
    ///
    /// # Safety
    /// This thread has a current SDL context.
    pub(super) unsafe fn load() -> Option<Self> {
        // SAFETY: NOLOAD only finds the library that SDL has open. each
        // symbol gets the type that GLX declares for it.
        unsafe {
            let library = dlopen(c"libGL.so.1".as_ptr(), RTLD_LAZY | RTLD_NOLOAD);
            if library.is_null() {
                return None;
            }
            let found = |symbol: Handle| (!symbol.is_null()).then_some(symbol);
            let symbol = |name: &CStr| found(dlsym(library, name.as_ptr()));
            let lookup: Lookup = std::mem::transmute(symbol(c"glXGetProcAddressARB")?);
            let extensions: Extensions = std::mem::transmute(symbol(c"glXQueryExtensionsString")?);
            let display: Display = std::mem::transmute(symbol(c"glXGetCurrentDisplay")?);
            let drawable: Drawable = std::mem::transmute(symbol(c"glXGetCurrentDrawable")?);
            let copy: CopyPart =
                std::mem::transmute(found(lookup(c"glXCopySubBufferMESA".as_ptr()))?);
            let current = display();
            if current.is_null() || drawable() == 0 {
                return None;
            }
            let names = extensions(current, XDefaultScreen(current));
            (!names.is_null()
                && CStr::from_ptr(names)
                    .to_bytes()
                    .split(|&byte| byte == b' ')
                    .any(|name| name == b"GLX_MESA_copy_sub_buffer"))
            .then_some(Self {
                display,
                drawable,
                copy,
            })
        }
    }
}
