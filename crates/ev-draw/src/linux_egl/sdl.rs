//! SDL owns the X11 window and lends its GL context to the graphics worker.
//! ABI definitions follow SDL2's video, mouse, event, timer and error headers
//! and X11's `XKBlib.h`.

use core::ffi::{c_char, c_ulong, c_void};
use std::cell::{Cell, RefCell};
use std::ffi::{CStr, CString};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

mod key_group;
mod refresh;
mod window;
pub use window::WindowAction;

type Handle = *mut c_void;

// One owner at a time: SDL's video subsystem is process-global. The raw
// pointers make the owner !Send and !Sync (all video calls stay on one
// thread). External SDL users must not coexist with this diagnostic.
static VIDEO: AtomicBool = AtomicBool::new(false);
const INIT_VIDEO: u32 = 0x20;
const WINDOW_OPENGL: u32 = 0x2;
const WINDOW_SHOWN: u32 = 0x4;
const WINDOW_HIDDEN: u32 = 0x8;
const WINDOW_RESIZABLE: u32 = 0x20;
const WINDOWPOS_CENTERED: i32 = 0x2fff_0000;
const GL_DOUBLEBUFFER: i32 = 5;
const GL_CONTEXT_MAJOR_VERSION: i32 = 17;
const GL_CONTEXT_MINOR_VERSION: i32 = 18;
const GL_CONTEXT_PROFILE_MASK: i32 = 21;
const GL_CONTEXT_PROFILE_CORE: i32 = 1;

#[link(name = "libSDL2-2.0.so.0", kind = "dylib", modifiers = "+verbatim")]
unsafe extern "C" {
    fn SDL_InitSubSystem(flags: u32) -> i32;
    fn SDL_QuitSubSystem(flags: u32);
    fn SDL_GetVersion(v: *mut u8);
    fn SDL_GetTicks() -> u32;
    fn SDL_WasInit(flags: u32) -> u32;
    fn SDL_GetError() -> *const c_char;
    fn SDL_ClearError();
    fn SDL_GetCurrentVideoDriver() -> *const c_char;
    fn SDL_GL_SetAttribute(attr: i32, value: i32) -> i32;
    fn SDL_CreateWindow(title: *const c_char, x: i32, y: i32, w: i32, h: i32, flags: u32)
    -> Handle;
    fn SDL_DestroyWindow(window: Handle);
    fn SDL_GL_CreateContext(window: Handle) -> Handle;
    fn SDL_GL_DeleteContext(ctx: Handle);
    fn SDL_GL_MakeCurrent(window: Handle, ctx: Handle) -> i32;
    fn SDL_GL_GetDrawableSize(window: Handle, w: *mut i32, h: *mut i32);
    fn SDL_GL_GetProcAddress(procname: *const c_char) -> *const c_void;
    fn SDL_GL_SwapWindow(window: Handle);
    fn SDL_GetWindowID(window: Handle) -> u32;
    fn SDL_StartTextInput();
    fn SDL_SetTextInputRect(rect: *const [i32; 4]);
    fn SDL_SetHintWithPriority(name: *const c_char, value: *const c_char, priority: i32) -> i32;
    fn SDL_HasEvents(low: u32, high: u32) -> i32;
    fn SDL_CreateSystemCursor(id: i32) -> Handle;
    fn SDL_GetDefaultCursor() -> Handle;
    fn SDL_SetCursor(cursor: Handle);
    fn SDL_FreeCursor(cursor: Handle);
    fn SDL_ShowCursor(toggle: i32) -> i32;
    fn SDL_SetClipboardText(text: *const c_char) -> i32;
    fn SDL_StopTextInput();
    fn SDL_GetWindowSize(window: Handle, w: *mut i32, h: *mut i32);
    fn SDL_SetWindowTitle(window: Handle, title: *const c_char);
    fn SDL_SetWindowSize(window: Handle, w: i32, h: i32);
    fn SDL_SetWindowResizable(window: Handle, resizable: i32);
    fn SDL_SetWindowMinimumSize(window: Handle, w: i32, h: i32);
    fn SDL_SetWindowMaximumSize(window: Handle, w: i32, h: i32);
    fn SDL_GL_SetSwapInterval(interval: i32) -> i32;
    fn SDL_PumpEvents();
    fn SDL_PeepEvents(event: *mut RawEvent, count: i32, action: i32, low: u32, high: u32) -> i32;
    fn SDL_free(data: Handle);
}

#[link(name = "libX11.so.6", kind = "dylib", modifiers = "+verbatim")]
unsafe extern "C" {
    fn XInitThreads() -> i32;
    fn XFlush(display: Handle) -> i32;
    fn XkbKeycodeToKeysym(display: Handle, key: u8, group: i32, level: i32) -> c_ulong;
}

// X11 encodes Latin-1 directly and Unicode with bit 24 set. do not
// mistake legacy keysyms or dead keys for Unicode characters.
fn keysym_char(symbol: c_ulong) -> Option<char> {
    let code = match u32::try_from(symbol).ok()? {
        c @ (0x20..=0x7e | 0xa0..=0xff) => c,
        c @ 0x0100_0100..=0x0110_ffff => c & 0x00ff_ffff,
        _ => return None,
    };
    char::from_u32(code)
}

// SDL reports the base symbol, without the X keycode or group. cache
// possible Shift pairs on the same key in the same group at startup
// and on keyboard layout changes. matching text needs no X requests.
unsafe fn shift_pairs(display: Handle) -> Vec<(char, char)> {
    let mut pairs = Vec::new();
    // core X11 keycodes start at 8. XKB allows up to four groups.
    for key in 8..=u8::MAX {
        for group in 0..4 {
            // SAFETY: SDL owns this display. XKB returns NoSymbol for
            // absent keycodes, groups and levels.
            let at = |level| unsafe { keysym_char(XkbKeycodeToKeysym(display, key, group, level)) };
            if let Some(base) = at(0)
                && let Some(shifted) = at(1)
            {
                pairs.push((base, shifted));
            }
        }
    }
    pairs
}

// An exclusive GL checkout. Not an owner of either handle. It cannot be
// constructed outside this module or returned from GraphicsWorker.
pub(super) struct DetachedGl {
    window: Handle,
    spare: Handle,
    context: Handle,
    bound: bool,
}

// SAFETY: creation detaches on the window thread, then moves this
// exclusive access to one thread. GraphicsWorker joins it before the
// window/context owner is destroyed, even on construction failure.
unsafe impl Send for DetachedGl {}

impl DetachedGl {
    pub(super) fn bind(&mut self) -> Result<glow::Context, String> {
        self.make_current()?;
        self.bound = true;
        // SAFETY: current context exclusively belongs to this worker.
        let _ = unsafe { SDL_GL_SetSwapInterval(0) };
        Ok(load_gl())
    }

    pub(super) fn make_current(&self) -> Result<(), String> {
        // SAFETY: valid borrowed handles, no competing GL owner.
        if unsafe { SDL_GL_MakeCurrent(self.window, self.context) } != 0 {
            return Err(error());
        }
        Ok(())
    }

    /// Binds the spare window and then the real one, so that the driver
    /// sizes the back buffer again. This shows nothing. To release and
    /// bind the same window is not enough for Mesa.
    pub(super) fn rebind(&self) -> Result<(), String> {
        // SAFETY: valid borrowed handles, no competing GL owner.
        if unsafe { SDL_GL_MakeCurrent(self.spare, self.context) } != 0 {
            return Err(error());
        }
        self.make_current()?;
        // the interval belongs to the drawable, which a driver may reset.
        // SAFETY: current context exclusively belongs to this worker.
        let _ = unsafe { SDL_GL_SetSwapInterval(0) };
        Ok(())
    }

    pub(super) fn swap(&self) -> Result<(), String> {
        swap(self.window)
    }
}

impl Drop for DetachedGl {
    fn drop(&mut self) {
        if self.bound {
            // SAFETY: release only this thread's current binding. The
            // window thread still owns destruction after it joins us.
            unsafe {
                SDL_GL_MakeCurrent(self.window, null_mut());
            }
        }
    }
}

/// System shapes supported by SDL2, plus a hidden cursor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SdlCursor {
    #[default]
    Arrow,
    IBeam,
    Crosshair,
    Hand,
    ResizeHorizontal,
    ResizeVertical,
    Hidden,
}

// Pair each visible shape with its SDL_SystemCursor ID.
const SYSTEM_CURSORS: [(SdlCursor, i32); 6] = [
    (SdlCursor::Arrow, 0),
    (SdlCursor::IBeam, 1),
    (SdlCursor::Crosshair, 3),
    (SdlCursor::Hand, 11),
    (SdlCursor::ResizeHorizontal, 7),
    (SdlCursor::ResizeVertical, 8),
];

pub(super) struct Sdl {
    window: Handle,
    // never shown. see DetachedGl::rebind.
    spare: Handle,
    context: Handle,
    initialized: bool,
    filter: Option<key_group::Filter>,
    cursors: [(SdlCursor, Handle); SYSTEM_CURSORS.len()],
    cursor: Cell<Option<SdlCursor>>,
    wheel: WheelFields,
    input: Cell<QueuedInput>,
    composing: Cell<bool>,
    events: Option<Events>,
}

// SAFETY: the caller owns SDL video startup.
unsafe fn start_video() -> Result<(), String> {
    // SAFETY: passed on from the caller. the strings are static.
    unsafe {
        // SDL expects a game, and keeps the screen from blanking or
        // locking for as long as video runs. at the default priority the
        // environment variable of the same name still wins.
        SDL_SetHintWithPriority(c"SDL_VIDEO_ALLOW_SCREENSAVER".as_ptr(), c"1".as_ptr(), 0);
        if SDL_InitSubSystem(INIT_VIDEO) != 0 {
            return Err(error());
        }
    }
    Ok(())
}

impl Sdl {
    fn open(w: i32, h: i32, title: &CStr) -> Result<Self, String> {
        if VIDEO.swap(true, Ordering::AcqRel) {
            return Err("the SDL preview only owns one window".into());
        }
        let mut out = Self {
            window: null_mut(),
            spare: null_mut(),
            context: null_mut(),
            initialized: false,
            filter: None,
            cursors: SYSTEM_CURSORS.map(|(shape, _)| (shape, null_mut())),
            cursor: Cell::default(),
            wheel: WheelFields::from_version(linked_version()),
            input: Cell::default(),
            composing: Cell::default(),
            events: None,
        };
        // SAFETY: atomic claim owns the subsystem. Output pointers and
        // strings are valid for each call. Drop handles partial setup.
        unsafe {
            start_video()?;
            out.initialized = true;
            let name = SDL_GetCurrentVideoDriver();
            if name.is_null() {
                return Err(error());
            }
            if CStr::from_ptr(name) != c"x11" {
                return Err("SDL context checkout requires SDL_VIDEODRIVER=x11".into());
            }

            out.filter = Some(key_group::Filter::install()?);
            for (attr, value) in [
                (GL_CONTEXT_MAJOR_VERSION, 4),
                (GL_CONTEXT_MINOR_VERSION, 3),
                (GL_CONTEXT_PROFILE_MASK, GL_CONTEXT_PROFILE_CORE),
                (GL_DOUBLEBUFFER, 1),
            ] {
                if SDL_GL_SetAttribute(attr, value) != 0 {
                    return Err(error());
                }
            }
            out.window = SDL_CreateWindow(
                title.as_ptr(),
                WINDOWPOS_CENTERED,
                WINDOWPOS_CENTERED,
                w,
                h,
                WINDOW_OPENGL | WINDOW_SHOWN | WINDOW_RESIZABLE,
            );
            if out.window.is_null() {
                return Err(error());
            }
            out.spare = SDL_CreateWindow(c"".as_ptr(), 0, 0, 1, 1, WINDOW_OPENGL | WINDOW_HIDDEN);
            if out.spare.is_null() {
                return Err(error());
            }
            out.context = SDL_GL_CreateContext(out.window);
            if out.context.is_null() {
                return Err(error());
            }
            out.make_current()?;
            let (mut real_w, mut real_h) = (0, 0);
            SDL_GL_GetDrawableSize(out.window, &raw mut real_w, &raw mut real_h);
            if (real_w, real_h) != (w, h) {
                return Err(format!(
                    "SDL drawable size: wanted {w}×{h}, got {real_w}×{real_h}"
                ));
            }
            Ok(out)
        }
    }

    // This constructor must be the process's first Xlib use.
    // Reject other SDL backends rather than assuming the X11 handoff is
    // valid on Wayland or a future platform.
    #[cfg(test)]
    pub(super) unsafe fn new_x11_checkout(
        w: i32,
        h: i32,
        title: &CStr,
    ) -> Result<(Self, DetachedGl), String> {
        // SAFETY: the isolated renderer test owns the process's SDL video.
        unsafe { Self::new_x11_checkout_with_options(w, h, title, (420, 360), true) }
    }

    pub(super) unsafe fn new_x11_checkout_with_options(
        w: i32,
        h: i32,
        title: &CStr,
        min_size: (i32, i32),
        resizable: bool,
    ) -> Result<(Self, DetachedGl), String> {
        if std::env::var_os("SDL_VIDEODRIVER").is_some_and(|driver| driver != "x11") {
            return Err("SDL context checkout requires SDL_VIDEODRIVER=x11".into());
        }
        // SAFETY: this queries SDL's subsystem flags before we start video.
        if unsafe { SDL_WasInit(INIT_VIDEO) } != 0 {
            return Err("this launcher requires ownership of SDL video startup".into());
        }
        // SAFETY: requested before the SDL video subsystem initializes.
        if unsafe { XInitThreads() } == 0 {
            return Err("X11 did not enable threaded use".into());
        }
        keep_the_compositor();
        // SAFETY: the caller owns SDL startup. prefer XWayland on mixed
        // desktops without mutating the process environment. open checks
        // the actual backend before creating a window or GL context.
        unsafe { SDL_SetHintWithPriority(c"SDL_VIDEODRIVER".as_ptr(), c"x11".as_ptr(), 0) };
        close_without_quit();
        let owner = Self::open(w, h, title)?;
        double_click_distance();
        // SAFETY: frontend owns the shown SDL window and its event pump.
        unsafe {
            SDL_SetWindowMinimumSize(owner.window, min_size.0, min_size.1);
            SDL_SetWindowResizable(owner.window, i32::from(resizable));
            SDL_SetWindowMaximumSize(owner.window, 4096, 4096);
        }
        if unsafe { SDL_GL_MakeCurrent(owner.window, null_mut()) } != 0 {
            return Err(error());
        }
        let checkout = DetachedGl {
            window: owner.window,
            spare: owner.spare,
            context: owner.context,
            bound: false,
        };
        Ok((owner, checkout))
    }

    pub(super) fn make_current(&self) -> Result<(), String> {
        // SAFETY: handles belong to the owner, on the current OS thread.
        if unsafe { SDL_GL_MakeCurrent(self.window, self.context) } == 0 {
            Ok(())
        } else {
            Err(error())
        }
    }

    pub(super) fn enable_events(&mut self) -> Result<SdlWake, String> {
        if let Some(events) = &self.events {
            return Ok(events.wake.clone());
        }
        // SAFETY: this owner destroys SDL only after the event loop.
        let id = unsafe { SDL_GetWindowID(self.window) };
        if id == 0 {
            return Err(error());
        }
        // SAFETY: the SDL window owner retains the display through the loop.
        let (display, xid) = unsafe { super::x11_wait::display(self.window)? };
        let (wait, signal) = unsafe { super::x11_wait::Wait::new(display)? };
        let wake = SdlWake(signal);
        // Keep committed text separate from physical key events. SDL
        // collects XKB/dead-key text on the video owner, not the GL thread.
        unsafe {
            input_hints();
            SDL_StartTextInput();
            // Loading a theme cursor may talk to the window server. Do it
            // once before input; a missing shape falls back to the arrow.
            self.cursors = SYSTEM_CURSORS.map(|(shape, id)| (shape, SDL_CreateSystemCursor(id)));
        }
        self.events = Some(Events {
            refresh: refresh::watch(xid),
            id,
            display,
            clock: EventClock::default(),
            shifted: RefCell::new(unsafe { shift_pairs(display) }),
            wait,
            pending_close: Cell::new(false),
            wake: wake.clone(),
        });
        Ok(wake)
    }

    pub(super) fn set_close_source(
        &self,
        reader: std::os::unix::net::UnixStream,
    ) -> Result<(), String> {
        let events = self.events.as_ref().ok_or("SDL events not enabled")?;
        events
            .wait
            .set_close_source(reader)
            .map_err(|e| e.to_string())
    }

    pub(super) fn refresh_interval(&self) -> Option<u64> {
        let ns = self.events.as_ref()?.refresh.load(Ordering::Relaxed);
        (ns != 0).then_some(ns)
    }

    pub(super) fn text_rect(&self, rect: [i32; 4]) {
        if self.events.is_some() {
            // SAFETY: SDL_Rect is four consecutive ints, borrowed for this call.
            unsafe {
                SDL_SetTextInputRect(&raw const rect);
            }
        }
    }

    pub(super) fn end_composition(&self) {
        if !self.composing.replace(false) {
            return;
        }
        // SAFETY: only the video owner pumps SDL. stopping X11 input
        // resets its IME but can also flush text, so preserve queued
        // commits and preedits that may already belong to a new owner.
        unsafe {
            if SDL_HasEvents(0x302, 0x305) == 0 {
                SDL_StopTextInput();
                SDL_StartTextInput();
            }
        }
    }

    #[cfg(test)]
    pub(super) fn xid(&self) -> Result<u32, String> {
        // SAFETY: the owner keeps the window alive through the query.
        unsafe { Ok(super::x11_wait::display(self.window)?.1) }
    }

    pub(super) fn set_title(&self, title: &str) {
        if let Ok(title) = std::ffi::CString::new(title) {
            // SAFETY: the UI thread owns the SDL window.
            unsafe {
                SDL_SetWindowTitle(self.window, title.as_ptr());
            }
        }
    }

    pub(super) fn set_window_size(&self, size: (i32, i32)) {
        // SAFETY: the UI thread owns the SDL window. The caller validates dimensions.
        unsafe {
            SDL_SetWindowSize(self.window, size.0, size.1);
        }
    }

    pub(super) fn dimensions(&self) -> SdlSize {
        // SAFETY: queries initialized scalar output parameters; no GL call.
        unsafe {
            let (mut w, mut h, mut dw, mut dh) = (0, 0, 0, 0);
            SDL_GetWindowSize(self.window, &raw mut w, &raw mut h);
            SDL_GL_GetDrawableSize(self.window, &raw mut dw, &raw mut dh);
            SdlSize {
                logical: (w, h),
                pixels: (dw, dh),
            }
        }
    }

    /// The window's pixels in the X server, as BGRX rows from the top.
    #[cfg(test)]
    pub(super) fn shown(&self) -> Vec<[u8; 4]> {
        use x11rb::connection::Connection;
        use x11rb::protocol::xproto::{ConnectionExt, ImageFormat};

        unsafe extern "C" {
            fn XSync(display: Handle, discard: i32) -> i32;
        }
        // SAFETY: the owner keeps the window alive through the calls.
        let xid = unsafe {
            let (display, xid) = super::x11_wait::display(self.window).unwrap();
            // finish this client's swaps before another client looks.
            XSync(display, 0);
            xid
        };
        let (client, _) = x11rb::connect(None).unwrap();
        let size = client.get_geometry(xid).unwrap().reply().unwrap();
        let all = client.get_image(
            ImageFormat::Z_PIXMAP,
            xid,
            0,
            0,
            size.width,
            size.height,
            u32::MAX,
        );
        let image = all.unwrap().reply().unwrap();
        assert_eq!(
            client.setup().image_byte_order,
            x11rb::protocol::xproto::ImageOrder::LSB_FIRST
        );
        image.data.as_chunks::<4>().0.to_vec()
    }

    #[allow(clippy::too_many_lines)] // keep the native poll, event decoding, and timestamps together
    pub(super) fn event(&self, timeout_ms: i32) -> Result<Option<SdlStamped>, String> {
        let events = self.events.as_ref().ok_or("SDL events not enabled")?;
        let wait = &events.wait;
        let close = || {
            Ok(Some(SdlStamped {
                event: SdlEvent::Close,
                modifiers: 0,
                time: Instant::now(),
            }))
        };
        // SAFETY: owned video thread. RawEvent matches SDL2's 56-byte
        // ABI on Linux 32-/64-bit. SDL owns any reported drop data.
        unsafe {
            let mut raw = RawEvent::default();
            SDL_ClearError();
            // SDL owns native input decoding. Only this thread pumps its queue.
            let peek = |event: &mut RawEvent| SDL_PeepEvents(event, 1, 2, 0, 0xffff);
            let ready = peek(&mut raw);
            // The nonblocking path bypasses the native poll. The blocking
            // path already includes the close descriptor, so do not issue
            // another read before entering that wait.
            if ready == 0
                && timeout_ms == 0
                && !events.pending_close.get()
                && wait.close_pending().map_err(|e| e.to_string())?
            {
                events.pending_close.set(true);
            }
            let n = if ready != 0 {
                ready
            } else if timeout_ms == 0 || events.pending_close.get() {
                SDL_PumpEvents();
                peek(&mut raw)
            } else {
                let source = wait.wait(timeout_ms).map_err(|e| e.to_string())?;
                if source.close {
                    events.pending_close.set(true);
                }
                if !source.any {
                    return Ok(None);
                }
                SDL_PumpEvents();
                let n = peek(&mut raw);
                if n == 0 && source.x11 {
                    wait.unproductive_x();
                }
                n
            };
            if n < 0 {
                return Err(error());
            }
            if n == 0 {
                if events.pending_close.replace(false) {
                    return close();
                }
                let msg = SDL_GetError();
                if !msg.is_null() && *msg != 0 {
                    return Err(error());
                }
                return Ok(None);
            }
            let kind = raw.u32(0);
            // SDL_CommonEvent.timestamp is in wrapping SDL_GetTicks milliseconds.
            let time = events
                .clock
                .stamp(raw.u32(4), Instant::now(), || SDL_GetTicks());
            let plain = |event| {
                Ok(Some(SdlStamped {
                    event,
                    modifiers: 0,
                    time,
                }))
            };
            if matches!(kind, 0x305 | 0x1000 | 0x1001) {
                // Extended text preedit and file drops transfer a heap
                // string to the event consumer, even if we ignore it.
                let at = if kind == 0x305 {
                    12usize.next_multiple_of(std::mem::align_of::<Handle>())
                } else {
                    8
                };
                let mut address = [0; size_of::<usize>()];
                address.copy_from_slice(&raw.bytes[at..at + size_of::<usize>()]);
                let address = usize::from_ne_bytes(address);
                if address == 0 {
                    return plain(SdlEvent::Other);
                }
                let event = if kind == 0x305 && raw.u32(8) == events.id {
                    let start = at + size_of::<Handle>();
                    let bytes = CStr::from_ptr(address as *const c_char).to_bytes();
                    preedit(bytes, raw.i32(start), raw.i32(start + 4))
                } else {
                    SdlEvent::Other
                };
                SDL_free(address as Handle);
                self.observe_edit(&event);
                return plain(event);
            }
            if kind == 0x100 {
                return plain(SdlEvent::Close);
            }
            if kind == 0x304 {
                // SDL_KEYMAPCHANGED is global and carries no window id.
                events.shifted.replace(shift_pairs(events.display));
                return plain(SdlEvent::Other);
            }
            if raw.u32(8) != events.id {
                return plain(SdlEvent::Other);
            }
            let mut input = self.input.get();
            if input.observe(&raw) {
                input.resolve_right_alt(|| key_group::right_alt_is_mode(events.display, &raw));
                self.input.set(input);
            }
            let on = match kind {
                0x200 => match raw.bytes[12] {
                    1 | 9 => SdlEvent::Reveal,
                    3 => SdlEvent::Expose,
                    2 | 7 => SdlEvent::Hide,
                    6 => SdlEvent::Resize(self.dimensions()),
                    11 => SdlEvent::Leave,
                    18 => SdlEvent::DisplayChanged,
                    12 => SdlEvent::Focus(true),
                    13 => SdlEvent::Focus(false),
                    14 => SdlEvent::Close,
                    _ => SdlEvent::Other,
                },
                0x300 | 0x301 => SdlEvent::Key {
                    down: kind == 0x300,
                    scancode: raw.i32(16),
                    symbol: raw.i32(20),
                    modifiers: input.modifiers,
                    repeat: raw.bytes[13] != 0,
                },
                0x302 => {
                    let bytes = &raw.bytes[12..44];
                    let len = bytes
                        .iter()
                        .position(|&byte| byte == 0)
                        .unwrap_or(bytes.len());
                    preedit(&bytes[..len], raw.i32(44), raw.i32(48))
                }
                0x303 => parse_text(
                    &raw.bytes[12..44],
                    input.modifiers,
                    &events.shifted.borrow(),
                )
                .map_or(SdlEvent::Other, SdlEvent::Text),
                0x400 => SdlEvent::Motion(raw.i32(20), raw.i32(24)),
                0x401 | 0x402 => SdlEvent::Button {
                    down: kind == 0x401,
                    button: raw.bytes[16],
                    clicks: raw.bytes[18],
                    at: (raw.i32(20), raw.i32(24)),
                },
                0x403 => decode_wheel(&raw, self.wheel, input.position),
                _ => SdlEvent::Other,
            };
            self.observe_edit(&on);
            Ok(Some(SdlStamped {
                event: on,
                modifiers: input.modifiers,
                time,
            }))
        }
    }

    fn observe_edit(&self, event: &SdlEvent) {
        match event {
            SdlEvent::Editing { text, .. } => self.composing.set(!text.is_empty()),
            SdlEvent::Text(_) => self.composing.set(false),
            _ => {}
        }
    }

    pub(super) fn set_cursor(&self, cursor: SdlCursor) {
        let before = self.cursor.replace(Some(cursor));
        if before == Some(cursor) {
            return;
        }
        // SAFETY: all cursors belong to this video owner; SDL calls only
        // happen on the same thread as its event loop, never the GL worker.
        unsafe {
            if cursor == SdlCursor::Hidden {
                SDL_ShowCursor(0);
            } else {
                let owned = self
                    .cursors
                    .iter()
                    .find_map(|&(shape, handle)| (shape == cursor).then_some(handle))
                    .unwrap_or(null_mut());
                let handle = if owned.is_null() {
                    SDL_GetDefaultCursor()
                } else {
                    owned
                };
                if !handle.is_null() {
                    SDL_SetCursor(handle);
                }
                if before == Some(SdlCursor::Hidden) {
                    SDL_ShowCursor(1);
                }
            }
        }
    }

    pub(super) fn publish_copy(&self, text: &str) -> Result<(), String> {
        let text = CString::new(text).map_err(|_| "clipboard text contains a NUL byte")?;
        // SAFETY: SDL video/event owner thread; SDL copies the UTF-8
        // string before returning. No synchronous clipboard read.
        if unsafe { SDL_SetClipboardText(text.as_ptr()) } != 0 {
            return Err(error());
        }
        // SDL can leave the ownership change buffered in Xlib. polling
        // the connection for input won't flush it while the app is idle.
        // SAFETY: the window owner keeps the display alive. a copy can
        // also precede native_events, which caches the display handle.
        let display = match &self.events {
            Some(events) => events.display,
            None => unsafe { super::x11_wait::display(self.window)?.0 },
        };
        // SAFETY: owner thread and live display as above. no round trip.
        unsafe { XFlush(display) };
        Ok(())
    }
}

// ask for the input a desktop application expects, respecting caller hints.
fn input_hints() {
    // SAFETY: the strings are static, and the default priority leaves a
    // hint from the caller or the environment in place.
    unsafe {
        // request whole preedits on SDL 2.0.22+.
        SDL_SetHintWithPriority(c"SDL_IME_SUPPORT_EXTENDED_TEXT".as_ptr(), c"1".as_ptr(), 0);
        // deliver the click that activates the window, as macOS does here.
        // SDL drops a press within 10 ms of the focus change otherwise.
        SDL_SetHintWithPriority(c"SDL_MOUSE_FOCUS_CLICKTHROUGH".as_ptr(), c"1".as_ptr(), 0);
    }
}

fn load_gl() -> glow::Context {
    // SAFETY: the caller bound a context on this thread and the SDL video
    // subsystem stays initialized for the returned context's lifetime.
    unsafe {
        glow::Context::from_loader_function(|symbol| {
            let symbol = CString::new(symbol).expect("GL symbol");
            SDL_GL_GetProcAddress(symbol.as_ptr())
        })
    }
}

/// SDL follows the close event of the last window with a quit event. both
/// ask the application to close, so one click would ask twice. signals
/// still arrive as a quit event. SDL before 2.0.22 ignores this.
fn close_without_quit() {
    // SAFETY: the strings are static, and the default priority leaves a
    // hint from the caller or the environment in place.
    unsafe {
        SDL_SetHintWithPriority(c"SDL_QUIT_ON_LAST_WINDOW_CLOSE".as_ptr(), c"0".as_ptr(), 0);
    }
}

fn swap(window: Handle) -> Result<(), String> {
    // SAFETY: caller made the window's checked-out GL context current.
    unsafe {
        SDL_ClearError();
        SDL_GL_SwapWindow(window);
        let msg = SDL_GetError();
        if !msg.is_null() && *msg != 0 {
            return Err(error());
        }
    }
    Ok(())
}

impl Drop for Sdl {
    fn drop(&mut self) {
        // SAFETY: only releases what this owner successfully created.
        unsafe {
            if self.events.is_some() {
                let default = SDL_GetDefaultCursor();
                if !default.is_null() {
                    SDL_SetCursor(default);
                }
                if self.cursor.get() == Some(SdlCursor::Hidden) {
                    SDL_ShowCursor(1);
                }
                for (_, handle) in self.cursors {
                    if !handle.is_null() {
                        SDL_FreeCursor(handle);
                    }
                }
                SDL_StopTextInput();
            }
            if !self.context.is_null() {
                SDL_GL_DeleteContext(self.context);
            }
            for window in [self.spare, self.window] {
                if !window.is_null() {
                    SDL_DestroyWindow(window);
                }
            }
            if self.initialized {
                drop(self.filter.take());
                SDL_QuitSubSystem(INIT_VIDEO);
            }
        }
        VIDEO.store(false, Ordering::Release);
    }
}

/// SDL counts a press up to 32 pixels from the last one as the same spot,
/// for fingers. with a mouse that joins clicks on two words or two rows.
/// use the distance of GTK and Qt.
fn double_click_distance() {
    // SAFETY: the strings are static, and the default priority leaves a
    // hint from the caller or the environment in place.
    unsafe {
        SDL_SetHintWithPriority(c"SDL_MOUSE_DOUBLE_CLICK_RADIUS".as_ptr(), c"5".as_ptr(), 0);
    }
}

fn error() -> String {
    // SAFETY: SDL's per-thread error string is read immediately.
    unsafe {
        let p = SDL_GetError();
        if p.is_null() {
            "SDL video error".into()
        } else {
            CStr::from_ptr(p).to_string_lossy().into_owned()
        }
    }
}

/// One SDL window event routed by the preview.
#[derive(Debug, Clone)]
pub enum SdlEvent {
    Other,
    Close,
    Text(SdlText),
    Editing {
        text: String,
        start: i32,
        length: i32,
    },
    Key {
        down: bool,
        scancode: i32,
        symbol: i32,
        modifiers: u16,
        repeat: bool,
    },
    Reveal,
    Expose,
    Hide,
    Leave,
    DisplayChanged,
    Resize(SdlSize),
    Focus(bool),
    Motion(i32, i32),
    Button {
        down: bool,
        button: u8,
        clicks: u8,
        at: (i32, i32),
    },
    Wheel {
        delta: (f32, f32),
        at: (i32, i32),
    },
}

/// `SDL_TextInputEvent`'s inline, null-terminated UTF-8, without a heap
/// allocation until the EV host takes ownership of the decoded commit.
#[derive(Debug, Clone, Copy)]
pub struct SdlText {
    bytes: [u8; 32],
    len: u8,
    symbol: Option<char>,
}

impl SdlText {
    pub fn as_str(&self) -> &str {
        // Only parse_text constructs this type.
        std::str::from_utf8(&self.bytes[..usize::from(self.len)])
            .expect("text validated during SDL decoding")
    }

    /// A matching SDL key symbol when Shift changes the character and
    /// the installed X11 layouts agree on the key.
    pub fn shift_symbol(&self) -> Option<char> {
        self.symbol
    }
}

fn shift_symbol(text: &str, modifiers: u16, pairs: &[(char, char)]) -> Option<char> {
    let mut chars = text.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return None;
    };
    let shift = modifiers & 0x0003 != 0;
    let mut symbols = pairs.iter().filter_map(|&(base, shifted)| {
        if shift {
            (shifted == c).then_some(base)
        } else {
            // SDL normalizes AZERTY number keys to their shifted digit.
            (base == c && shifted.is_ascii_digit()).then_some(shifted)
        }
    });
    let symbol = symbols.next()?;
    symbols.all(|other| other == symbol).then_some(symbol)
}

fn preedit(bytes: &[u8], start: i32, length: i32) -> SdlEvent {
    std::str::from_utf8(bytes).map_or(SdlEvent::Other, |text| SdlEvent::Editing {
        text: text.to_owned(),
        start,
        length,
    })
}

fn parse_text(input: &[u8], modifiers: u16, pairs: &[(char, char)]) -> Option<SdlText> {
    let len = input.iter().position(|&b| b == 0)?;
    if len == 0 || len >= 32 {
        return None;
    }
    let text = std::str::from_utf8(&input[..len]).ok()?;
    let mut bytes = [0; 32];
    bytes[..len].copy_from_slice(&input[..len]);
    Some(SdlText {
        bytes,
        len: u8::try_from(len).ok()?,
        symbol: shift_symbol(text, modifiers, pairs),
    })
}

/// A decoded event and its modifiers in SDL dequeue order. Right Alt
/// also carries `KMOD_MODE` when X11 maps it to a level switch.
pub struct SdlStamped {
    pub event: SdlEvent,
    pub modifiers: u16,
    /// SDL's enqueue time on the monotonic clock, at millisecond resolution.
    pub time: Instant,
}

/// SDL asks the window manager to stop compositing for each window, as a
/// game would. on KDE that drops the effects of the whole desktop while the
/// window is open. SDL reads this when it creates the window.
fn keep_the_compositor() {
    const BYPASS: &CStr = c"SDL_VIDEO_X11_NET_WM_BYPASS_COMPOSITOR";
    // SAFETY: the strings are static, and the default priority leaves a
    // hint from the caller or the environment in place.
    unsafe { SDL_SetHintWithPriority(BYPASS.as_ptr(), c"0".as_ptr(), 0) };
}

#[derive(Default)]
struct EventClock {
    last: Cell<Option<(u32, Instant)>>,
}

impl EventClock {
    fn stamp(&self, tick: u32, now: Instant, ticks: impl FnOnce() -> u32) -> Instant {
        // a burst of motion can share a tick. preserve its time even
        // when processing spans frames, and sample SDL just once.
        const MAX_AGE: u32 = u32::MAX / 2;
        if let Some((previous, time)) = self.last.get()
            && tick == previous
            && time <= now
            && now.duration_since(time) <= Duration::from_millis(u64::from(MAX_AGE))
        {
            return time;
        }
        // like SDL_TICKS_PASSED, comparisons are valid within half the
        // counter range. clamp a future or ambiguous stamp to the sample.
        let age = ticks().wrapping_sub(tick);
        let time = if age <= MAX_AGE {
            now.checked_sub(Duration::from_millis(u64::from(age)))
                .unwrap_or(now)
        } else {
            now
        };
        self.last.set(Some((tick, time)));
        time
    }
}

/// SDL appends wheel fields for newer SDL2 library versions. Cache the
/// runtime ABI once, not once per event.
pub(super) fn linked_version() -> [u8; 3] {
    let mut version = [0; 3];
    // SAFETY: SDL_version is three consecutive bytes. No video init needed.
    unsafe { SDL_GetVersion(version.as_mut_ptr()) };
    version
}

/// A wheel event has no key modifiers in the SDL2 ABI. Treat a key event's
/// own snapshot as the modifier state for events that follow it in queue
/// order, not as an instruction to query SDL's already-pumped global state.
#[derive(Clone, Copy, Default)]
struct QueuedInput {
    position: Option<(i32, i32)>,
    modifiers: u16,
    right_alt_mode: Option<bool>,
}

impl QueuedInput {
    fn resolve_right_alt(&mut self, lookup: impl FnOnce() -> bool) {
        const KMOD_RALT: u16 = 0x0200;
        const KMOD_MODE: u16 = 0x4000;
        if self.modifiers & KMOD_RALT == 0 {
            self.right_alt_mode = None;
        } else if *self.right_alt_mode.get_or_insert_with(lookup) {
            self.modifiers |= KMOD_MODE;
        }
    }

    fn observe(&mut self, raw: &RawEvent) -> bool {
        match raw.u32(0) {
            0x300 | 0x301 => {
                self.modifiers = u16::from_ne_bytes([raw.bytes[24], raw.bytes[25]]);
                if key_group::right_alt_press(raw) {
                    self.right_alt_mode = None;
                }
            }
            0x400..=0x402 => {
                self.position = Some((raw.i32(20), raw.i32(24)));
            }
            0x200 if raw.bytes[12] == 13 => {
                *self = Self::default();
            }
            _ => return false,
        }
        true
    }
}

#[derive(Clone, Copy)]
struct WheelFields {
    precise: bool,
    position: bool,
}

impl WheelFields {
    fn from_version(version: [u8; 3]) -> Self {
        Self {
            precise: version >= [2, 0, 18],
            position: version >= [2, 26, 0],
        }
    }
}

fn decode_wheel(
    raw: &RawEvent,
    fields: WheelFields,
    queued_position: Option<(i32, i32)>,
) -> SdlEvent {
    let at = if fields.position {
        (raw.i32(36), raw.i32(40))
    } else if let Some(position) = queued_position {
        position
    } else {
        // Older SDL has no wheel coordinates. After blur or startup a
        // later, already-pumped pointer motion may belong to another pane.
        return SdlEvent::Other;
    };
    let sign = if raw.u32(24) == 1 { -1.0 } else { 1.0 };
    #[allow(clippy::cast_precision_loss)]
    // legacy SDL integer wheel deltas use the same f32 units as precise deltas
    let delta = |precise, integer| {
        if fields.precise {
            let value = f32::from_bits(raw.u32(precise));
            if value.is_finite() && value != 0.0 {
                return value * sign;
            }
        }
        raw.i32(integer) as f32 * sign
    };
    SdlEvent::Wheel {
        delta: (delta(28, 16), delta(32, 20)),
        at,
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{
        EventClock, QueuedInput, RawEvent, SdlEvent, WheelFields, decode_wheel, keysym_char,
        parse_text,
    };

    /// What a child of [`in_children`] is to find.
    const EXPECTED: &str = "EV_DRAW_TEST_EXPECTED";

    /// Runs the test `name` again in child processes, with values of `hint`
    /// in the environment and what each must find. hints belong to the
    /// process and start from its environment, where a user can set them.
    fn in_children(name: &str, hint: &str, cases: &[(Option<&str>, &str)]) {
        let name = format!("linux_egl::sdl::tests::{name}");
        for (set, expected) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--include-ignored", "--exact", &name])
                .env(EXPECTED, expected);
            match set {
                Some(value) => child.env(hint, value),
                None => child.env_remove(hint),
            };
            let child = child.output().unwrap();
            let output = [child.stdout, child.stderr].concat();
            let output = String::from_utf8_lossy(&output);
            assert!(child.status.success(), "{set:?}: {output}");
            assert!(output.contains("1 passed"), "{set:?}: {output}");
        }
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn exposure_is_distinct_from_becoming_visible() {
        unsafe extern "C" {
            fn SDL_PushEvent(event: *mut RawEvent) -> i32;
        }
        // SAFETY: this serial test owns SDL and sends window events
        // without any pointers into its queue.
        unsafe {
            let (mut window, _checkout) =
                super::Sdl::new_x11_checkout(420, 360, c"expose").unwrap();
            window.enable_events().unwrap();
            let id = super::SDL_GetWindowID(window.window);
            while window.event(0).unwrap().is_some() {}
            for kind in [1, 3, 9] {
                let mut raw = RawEvent::default();
                raw.bytes[..4].copy_from_slice(&0x200_u32.to_ne_bytes());
                raw.bytes[8..12].copy_from_slice(&id.to_ne_bytes());
                raw.bytes[12] = kind;
                assert_eq!(SDL_PushEvent(&raw mut raw), 1);
            }
            for kind in [1, 3, 9] {
                let event = window.event(0).unwrap().unwrap().event;
                assert!(matches!(
                    (kind, event),
                    (3, SdlEvent::Expose) | (1 | 9, SdlEvent::Reveal)
                ));
            }
        }
    }

    #[test]
    fn a_window_leaves_the_compositor_on() {
        unsafe extern "C" {
            fn SDL_GetHint(name: *const std::ffi::c_char) -> *const std::ffi::c_char;
        }
        if let Ok(expected) = std::env::var(EXPECTED) {
            super::keep_the_compositor();
            // SAFETY: a static string. SDL keeps the value while the hint
            // is set, and this process runs only this test.
            let value = unsafe {
                let hint = SDL_GetHint(c"SDL_VIDEO_X11_NET_WM_BYPASS_COMPOSITOR".as_ptr());
                assert!(!hint.is_null());
                std::ffi::CStr::from_ptr(hint)
            };
            assert_eq!(value.to_str(), Ok(expected.as_str()));
            return;
        }
        in_children(
            "a_window_leaves_the_compositor_on",
            "SDL_VIDEO_X11_NET_WM_BYPASS_COMPOSITOR",
            &[(None, "0"), (Some("0"), "0"), (Some("1"), "1")],
        );
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn a_window_does_not_ask_to_bypass_the_compositor() {
        use x11rb::protocol::xproto::{AtomEnum, ConnectionExt};

        let Ok(expected) = std::env::var(EXPECTED) else {
            in_children(
                "a_window_does_not_ask_to_bypass_the_compositor",
                "SDL_VIDEO_X11_NET_WM_BYPASS_COMPOSITOR",
                &[(None, "(0, 0, [])"), (Some("1"), "(6, 32, [1])")],
            );
            return;
        };

        // SAFETY: this serial test owns SDL and the window.
        let (window, _checkout) =
            unsafe { super::Sdl::new_x11_checkout(420, 360, c"compositor").unwrap() };
        // SAFETY: the window outlives the use of its X11 id.
        let (_, xid) = unsafe { super::super::x11_wait::display(window.window) }.unwrap();
        let (conn, _) = x11rb::connect(None).unwrap();
        let atom = conn.intern_atom(false, b"_NET_WM_BYPASS_COMPOSITOR");
        let atom = atom.unwrap().reply().unwrap().atom;
        let bypass = conn.get_property(false, xid, atom, AtomEnum::ANY, 0, 1);
        let bypass = bypass.unwrap().reply().unwrap();
        // an absent property has neither a type nor a format
        let values: Vec<u32> = bypass.value32().into_iter().flatten().collect();
        let found = (bypass.type_, bypass.format, values);
        assert_eq!(format!("{found:?}"), expected);
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn copy_reaches_another_client_before_the_next_event_pump()
    -> Result<(), Box<dyn std::error::Error>> {
        use x11rb::connection::Connection;
        use x11rb::protocol::xproto::{ConnectionExt, CreateWindowAux, WindowClass};
        use x11rb::{COPY_FROM_PARENT, CURRENT_TIME};

        assert_eq!(std::env::var("EV_UI_TEST_XVFB").as_deref(), Ok("1"));
        // SAFETY: this serial test owns SDL on a private X11 display.
        let (mut window, _checkout) = unsafe { super::Sdl::new_x11_checkout(420, 360, c"copy")? };
        let (client, screen) = x11rb::connect(None)?;
        let requestor = client.generate_id()?;
        client
            .create_window(
                0,
                requestor,
                client.setup().roots[screen].root,
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_OUTPUT,
                COPY_FROM_PARENT,
                &CreateWindowAux::new(),
            )?
            .check()?;
        let clipboard = client.intern_atom(false, b"CLIPBOARD")?.reply()?.atom;
        let utf8 = client.intern_atom(false, b"UTF8_STRING")?.reply()?.atom;
        let owner = || -> Result<_, Box<dyn std::error::Error>> {
            Ok(client.get_selection_owner(clipboard)?.reply()?.owner)
        };
        for value in ["first", "café 東京"] {
            client
                .set_selection_owner(requestor, clipboard, CURRENT_TIME)?
                .check()?;
            assert_eq!(owner()?, requestor);
            window.publish_copy(value)?;
            // only the other client talks to X until it sees the change.
            let deadline = Instant::now() + Duration::from_secs(2);
            while owner()? == requestor {
                assert!(Instant::now() < deadline, "copy still buffered");
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_ne!(owner()?, 0);
            window.enable_events()?;
            client.convert_selection(requestor, clipboard, utf8, utf8, CURRENT_TIME)?;
            client.flush()?;
            loop {
                assert!(Instant::now() < deadline, "missing clipboard reply");
                window.event(5)?;
                if let Some(x11rb::protocol::Event::SelectionNotify(reply)) =
                    client.poll_for_event()?
                {
                    assert_eq!(reply.property, utf8);
                    break;
                }
            }
            let data = client
                .get_property(true, requestor, utf8, utf8, 0, 64)?
                .reply()?;
            assert_eq!(data.value, value.as_bytes());
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn native_queue_preserves_inline_and_extended_preedits() {
        unsafe extern "C" {
            fn SDL_PushEvent(event: *mut RawEvent) -> i32;
            fn SDL_strdup(text: *const super::c_char) -> *mut super::c_char;
        }

        // SAFETY: this serial test owns SDL and transfers a string allocated
        // by SDL to the event consumer, just like SDL_TextEditingExtEvent.
        unsafe {
            let (mut window, _checkout) =
                super::Sdl::new_x11_checkout(420, 360, c"preedit").unwrap();
            window.enable_events().unwrap();
            window.text_rect([10, 12, 1, 18]);
            let id = super::SDL_GetWindowID(window.window);
            for (kind, value) in [
                (0x302_u32, c"短い"),
                (0x305, c"an extended composition longer than 32 bytes"),
                (0x302, c""),
            ] {
                let mut raw = RawEvent::default();
                raw.bytes[..4].copy_from_slice(&kind.to_ne_bytes());
                raw.bytes[8..12].copy_from_slice(&id.to_ne_bytes());
                let offset = if kind == 0x302 {
                    raw.bytes[12..12 + value.count_bytes()].copy_from_slice(value.to_bytes());
                    44
                } else {
                    let at = 12usize.next_multiple_of(align_of::<usize>());
                    let pointer = SDL_strdup(value.as_ptr()) as usize;
                    raw.bytes[at..at + size_of::<usize>()].copy_from_slice(&pointer.to_ne_bytes());
                    at + size_of::<usize>()
                };
                raw.bytes[offset..offset + 4].copy_from_slice(&1i32.to_ne_bytes());
                raw.bytes[offset + 4..offset + 8].copy_from_slice(&(-1i32).to_ne_bytes());
                assert_eq!(SDL_PushEvent(&raw mut raw), 1);
                let editing = (0..64).find_map(|_| match window.event(0).unwrap()?.event {
                    SdlEvent::Editing {
                        text,
                        start: 1,
                        length: -1,
                    } => Some(text),
                    _ => None,
                });
                assert_eq!(editing.as_deref(), value.to_str().ok());
                assert_eq!(window.composing.get(), !value.is_empty());
            }
        }
    }

    #[test]
    fn an_open_window_lets_the_screen_lock() {
        unsafe extern "C" {
            fn SDL_IsScreenSaverEnabled() -> i32;
        }
        const CHILD: &str = "EV_DRAW_TEST_DUMMY_VIDEO";
        if let Ok(expected) = std::env::var(CHILD) {
            // SAFETY: this process runs only this test, on the dummy driver.
            unsafe {
                super::start_video().unwrap();
                assert_eq!(SDL_IsScreenSaverEnabled().to_string(), expected);
                super::SDL_QuitSubSystem(super::INIT_VIDEO);
            }
            return;
        }
        // SDL video belongs to one owner per process, and must not reach
        // the display of whoever runs the tests.
        let name = "linux_egl::sdl::tests::an_open_window_lets_the_screen_lock";
        // the user can still ask SDL to keep the screen on
        for (set, expected) in [(None, "1"), (Some("0"), "0"), (Some("1"), "1")] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", name])
                .env(CHILD, expected)
                .env("SDL_VIDEODRIVER", "dummy");
            match set {
                Some(value) => child.env("SDL_VIDEO_ALLOW_SCREENSAVER", value),
                None => child.env_remove("SDL_VIDEO_ALLOW_SCREENSAVER"),
            };
            let child = child.output().unwrap();
            let output = [child.stdout, child.stderr].concat();
            let output = String::from_utf8_lossy(&output);
            assert!(child.status.success(), "{set:?}: {output}");
            assert!(output.contains("1 passed"), "{set:?}: {output}");
        }
    }

    #[test]
    fn queued_input_keeps_its_age_across_tick_wrap_and_dispatch_delays() {
        let clock = EventClock::default();
        let event = Instant::now();
        let now = event + Duration::from_millis(55);
        let tick = u32::MAX - 49;
        assert_eq!(clock.stamp(tick, now, || 5), event);
        let later = now + Duration::from_millis(20);
        assert_eq!(clock.stamp(tick, later, || panic!("same tick")), event);
        assert_eq!(clock.stamp(5, later, || 25), now);
        assert_eq!(clock.stamp(26, later, || 25), later);
        let wrapped = later + Duration::from_millis(1 << 32);
        assert_eq!(clock.stamp(26, wrapped, || 26), wrapped);
    }

    #[test]
    fn a_double_click_stays_on_one_spot() {
        unsafe extern "C" {
            fn SDL_GetHint(name: *const std::ffi::c_char) -> *const std::ffi::c_char;
        }
        const HINT: &str = "SDL_MOUSE_DOUBLE_CLICK_RADIUS";
        const CHILD: &str = "EV_DRAW_TEST_DOUBLE_CLICK";
        if let Ok(expected) = std::env::var(CHILD) {
            super::double_click_distance();
            // SAFETY: a static string. SDL keeps the value while the hint
            // is set, and this process runs only this test.
            let value = unsafe {
                let hint = SDL_GetHint(c"SDL_MOUSE_DOUBLE_CLICK_RADIUS".as_ptr());
                assert!(!hint.is_null());
                std::ffi::CStr::from_ptr(hint)
            };
            assert_eq!(value.to_str(), Ok(expected.as_str()));
            return;
        }
        // hints belong to the process and start from its environment, where
        // a user can set another value
        let name = "linux_egl::sdl::tests::a_double_click_stays_on_one_spot";
        for (set, expected) in [(None, "5"), (Some("20"), "20")] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", name]).env(CHILD, expected);
            match set {
                Some(value) => child.env(HINT, value),
                None => child.env_remove(HINT),
            };
            let child = child.output().unwrap();
            let output = [child.stdout, child.stderr].concat();
            let output = String::from_utf8_lossy(&output);
            assert!(child.status.success(), "{set:?}: {output}");
            assert!(output.contains("1 passed"), "{set:?}: {output}");
        }
    }

    #[test]
    fn right_alt_uses_the_mapping_at_the_start_of_each_hold() {
        const RALT: u16 = 0x0200;
        const MODE: u16 = 0x4000;
        let mut input = QueuedInput::default();
        let mut modifiers = |raw, mapping: Option<bool>| {
            input.modifiers = raw;
            input.resolve_right_alt(|| mapping.expect("unexpected keymap lookup"));
            input.modifiers
        };
        assert_eq!(modifiers(RALT, Some(false)), RALT);
        assert_eq!(modifiers(RALT | 0x40, None), RALT | 0x40);
        assert_eq!(modifiers(MODE, None), MODE);
        assert_eq!(modifiers(RALT, Some(true)), RALT | MODE);
        assert_eq!(modifiers(RALT | 1, None), RALT | MODE | 1);
        assert_eq!(modifiers(0, None), 0);
        assert_eq!(modifiers(RALT, Some(false)), RALT);
    }

    #[test]
    fn right_alt_rechecks_each_press_when_sdl_combines_the_releases() {
        // SDL may report two nearby presses as one hold with a repeat.
        // the active group can still change between those presses.
        const RALT: u16 = 0x0200;
        const MODE: u16 = 0x4000;
        for groups in [[false, true], [true, false]] {
            let mut input = QueuedInput::default();
            let mut press = RawEvent::default();
            press.bytes[..4].copy_from_slice(&0x300_u32.to_ne_bytes());
            press.bytes[16..20].copy_from_slice(&230_u32.to_ne_bytes());
            press.bytes[20..24].copy_from_slice(&((1_u32 << 30) | 0xe6).to_ne_bytes());
            press.bytes[24..26].copy_from_slice(&RALT.to_ne_bytes());
            for mode in groups {
                assert!(input.observe(&press));
                input.resolve_right_alt(|| mode);
                assert_eq!(input.modifiers & MODE != 0, mode);
                press.bytes[13] = 1;
            }
        }
    }

    #[test]
    fn shift_pairs_use_printable_keysyms_only() {
        assert_eq!(keysym_char(0x21), Some('!'));
        assert_eq!(keysym_char(0xa3), Some('£'));
        assert_eq!(keysym_char(0x0100_20ac), Some('€'));
        for symbol in [0, 0xfe51, 0xffbe, 0x0100_d800] {
            assert_eq!(keysym_char(symbol), None);
        }
    }

    fn wheel(version: [u8; 3], queued_position: Option<(i32, i32)>) {
        let mut raw = RawEvent::default();
        for (at, value) in [
            (16, 2),
            (20, 3),
            (24, 1),
            (28, 1.5_f32.to_bits()),
            (32, 2.5_f32.to_bits()),
            (36, 0),
            (40, 42),
        ] {
            raw.bytes[at..at + 4].copy_from_slice(&value.to_ne_bytes());
        }
        let SdlEvent::Wheel { at, delta } =
            decode_wheel(&raw, WheelFields::from_version(version), queued_position)
        else {
            panic!("wheel event expected");
        };
        assert_eq!(
            at,
            if version >= [2, 26, 0] {
                (0, 42)
            } else {
                (90, 100)
            }
        );
        assert_eq!(
            delta,
            if version >= [2, 0, 18] {
                (-1.5, -2.5)
            } else {
                (-2.0, -3.0)
            }
        );
    }

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn each_close_of_the_window_is_one_event() {
        use x11rb::connection::Connection;
        use x11rb::protocol::xproto::{ClientMessageEvent, ConnectionExt, EventMask};

        let Ok(expected) = std::env::var(EXPECTED) else {
            // a user can ask SDL for a quit as well, so count without that.
            // with it, the count depends on SDL having another window.
            in_children(
                "each_close_of_the_window_is_one_event",
                "SDL_QUIT_ON_LAST_WINDOW_CLOSE",
                &[(None, "1")],
            );
            return;
        };

        // SAFETY: this serial test owns SDL and the window.
        let (mut window, _checkout) =
            unsafe { super::Sdl::new_x11_checkout(420, 360, c"close").unwrap() };
        window.enable_events().unwrap();
        // SAFETY: the window outlives the use of its X11 id.
        let (_, xid) = unsafe { super::super::x11_wait::display(window.window) }.unwrap();
        // the window manager is another client, so be one
        let (conn, _) = x11rb::connect(None).unwrap();
        let atom = |name| conn.intern_atom(false, name).unwrap().reply().unwrap().atom;
        let protocols = atom(b"WM_PROTOCOLS");
        let close = [atom(b"WM_DELETE_WINDOW"), 0, 0, 0, 0];
        let closes = |window: &mut super::Sdl| {
            let end = Instant::now() + Duration::from_millis(200);
            let mut n = 0;
            while Instant::now() < end {
                let event = window.event(20).unwrap();
                n += u32::from(event.is_some_and(|e| matches!(e.event, SdlEvent::Close)));
            }
            n
        };
        assert_eq!(closes(&mut window), 0);
        for _ in 0..2 {
            let event = ClientMessageEvent::new(32, xid, protocols, close);
            conn.send_event(false, xid, EventMask::NO_EVENT, event)
                .unwrap()
                .check()
                .unwrap();
            conn.flush().unwrap();
            assert_eq!(closes(&mut window).to_string(), expected);
        }
    }

    #[test]
    fn sdl_is_asked_not_to_quit_with_the_last_window() {
        unsafe extern "C" {
            fn SDL_GetHint(name: *const std::ffi::c_char) -> *const std::ffi::c_char;
        }
        if let Ok(expected) = std::env::var(EXPECTED) {
            super::close_without_quit();
            // SAFETY: a static string. SDL keeps the value while the hint
            // is set, and this process runs only this test.
            let value = unsafe {
                let hint = SDL_GetHint(c"SDL_QUIT_ON_LAST_WINDOW_CLOSE".as_ptr());
                assert!(!hint.is_null());
                std::ffi::CStr::from_ptr(hint)
            };
            assert_eq!(value.to_str(), Ok(expected.as_str()));
            return;
        }
        in_children(
            "sdl_is_asked_not_to_quit_with_the_last_window",
            "SDL_QUIT_ON_LAST_WINDOW_CLOSE",
            &[(None, "0"), (Some("0"), "0"), (Some("1"), "1")],
        );
    }

    #[test]
    fn native_wheel_uses_enqueued_coordinates_even_at_zero() {
        wheel([2, 26, 0], Some((90, 100)));
        wheel([2, 26, 0], None);
    }

    #[test]
    fn older_sdl_uses_queued_position() {
        wheel([2, 24, 0], Some((90, 100)));
        wheel([2, 0, 17], Some((90, 100)));
    }

    #[test]
    fn queued_shift_wheel_keeps_a_position_and_clears_after_key_up_or_blur() {
        let raw = |kind: u32, x: u32, mods_or_y: u16| {
            let mut evt = RawEvent::default();
            evt.bytes[..4].copy_from_slice(&kind.to_ne_bytes());
            evt.bytes[20..24].copy_from_slice(&x.to_ne_bytes());
            if kind == 0x400 {
                evt.bytes[24..28].copy_from_slice(&u32::from(mods_or_y).to_ne_bytes());
            } else {
                evt.bytes[24..26].copy_from_slice(&mods_or_y.to_ne_bytes());
            }
            evt
        };
        let mut ordered = QueuedInput::default();
        let mut blur = raw(0x200, 0, 0);
        blur.bytes[12] = 13;
        ordered.observe(&raw(0x400, 10, 20)); // pointer over A
        ordered.observe(&raw(0x300, (1 << 30) | 0xe1, 1)); // Shift down
        let wheel = raw(0x403, 1, 0);
        assert!(!ordered.observe(&wheel));
        let fields = WheelFields::from_version([2, 24, 0]);
        let SdlEvent::Wheel { at, .. } = decode_wheel(&wheel, fields, ordered.position) else {
            panic!("expected queued wheel");
        };
        assert_eq!(at, (10, 20));
        assert_eq!(ordered.modifiers, 1);
        ordered.observe(&raw(0x400, 80, 70)); // then pointer moves to B
        ordered.observe(&raw(0x301, (1 << 30) | 0xe1, 0));
        assert_eq!(ordered.position, Some((80, 70)));
        assert_eq!(ordered.modifiers, 0);
        ordered.observe(&raw(0x300, (1 << 30) | 0xe1, 1));
        ordered.observe(&blur);
        assert_eq!(ordered.position, None);
        assert_eq!(ordered.modifiers, 0);
        assert!(matches!(
            decode_wheel(&wheel, fields, ordered.position),
            SdlEvent::Other
        ));
        ordered.observe(&raw(0x400, 0, 40));
        assert!(matches!(
            decode_wheel(&wheel, fields, ordered.position),
            SdlEvent::Wheel { at: (0, 40), .. }
        ));
    }

    #[test]
    fn text_events_preserve_multibyte_utf8_and_reject_invalid_input() {
        let parse = |input| parse_text(input, 0, &[]);
        assert_eq!(
            parse("naïve 🦊\0unused".as_bytes()).unwrap().as_str(),
            "naïve 🦊"
        );
        assert!(parse(&[b'a'; 32]).is_none());
        assert!(parse(&[0]).is_none());
        assert!(parse(&[0xf0, 0x9f, 0]).is_none());
    }

    #[test]
    fn a_window_asks_for_the_click_that_activates_it() {
        unsafe extern "C" {
            fn SDL_GetHint(name: *const std::ffi::c_char) -> *const std::ffi::c_char;
        }
        const HINT: &str = "SDL_MOUSE_FOCUS_CLICKTHROUGH";
        const CHILD: &str = "EV_DRAW_TEST_CLICKTHROUGH";
        if let Ok(expected) = std::env::var(CHILD) {
            super::input_hints();
            // SAFETY: a static string. SDL keeps the value while the hint
            // is set, and this process runs only this test.
            let value = unsafe {
                let hint = SDL_GetHint(c"SDL_MOUSE_FOCUS_CLICKTHROUGH".as_ptr());
                assert!(!hint.is_null());
                std::ffi::CStr::from_ptr(hint)
            };
            assert_eq!(value.to_str(), Ok(expected.as_str()));
            return;
        }
        // hints belong to the process and start from its environment, where
        // a user can set another value
        let name = "linux_egl::sdl::tests::a_window_asks_for_the_click_that_activates_it";
        for (set, expected) in [(None, "1"), (Some("0"), "0"), (Some("1"), "1")] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", name]).env(CHILD, expected);
            match set {
                Some(value) => child.env(HINT, value),
                None => child.env_remove(HINT),
            };
            let child = child.output().unwrap();
            let output = [child.stdout, child.stderr].concat();
            let output = String::from_utf8_lossy(&output);
            assert!(child.status.success(), "{set:?}: {output}");
            assert!(output.contains("1 passed"), "{set:?}: {output}");
        }
    }

    #[test]
    fn shift_symbols_need_one_character_and_an_unambiguous_layout() {
        let pairs = [('1', '!'), ('3', '£'), ('&', '1'), ('/', '?')];
        let key = |text, mask| parse_text(text, mask, &pairs).unwrap().shift_symbol();
        assert_eq!(key(b"!\0", 0x101), Some('1'));
        assert_eq!(key("£\0".as_bytes(), 2), Some('3'));
        assert_eq!(key(b"&\0", 0), Some('1'));
        assert_eq!(key(b"?\0", 1), Some('/'));
        assert_eq!(key(b"!?\0", 1), None);
        assert_eq!(super::shift_symbol("!", 1, &[]), None);
        let conflict = [('1', '!'), ('2', '!')];
        assert_eq!(super::shift_symbol("!", 1, &conflict), None);
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SdlSize {
    pub logical: (i32, i32),
    pub pixels: (i32, i32),
}

struct Events {
    refresh: std::sync::Arc<std::sync::atomic::AtomicU64>,
    id: u32,
    display: Handle,
    clock: EventClock,
    shifted: RefCell<Vec<(char, char)>>,
    wait: super::x11_wait::Wait,
    pending_close: Cell<bool>,
    wake: SdlWake,
}

/// Cloneable private wake signal with no SDL or Xlib handles.
#[derive(Clone)]
pub struct SdlWake(std::sync::Arc<super::x11_wait::Signal>);

impl SdlWake {
    pub fn signal(&self) {
        self.0.notify();
    }
}

#[repr(C, align(8))]
struct RawEvent {
    bytes: [u8; 56],
}

impl Default for RawEvent {
    fn default() -> Self {
        Self { bytes: [0; 56] }
    }
}

impl RawEvent {
    fn u32(&self, at: usize) -> u32 {
        u32::from_ne_bytes(self.bytes[at..at + 4].try_into().unwrap())
    }

    fn i32(&self, at: usize) -> i32 {
        i32::from_ne_bytes(self.bytes[at..at + 4].try_into().unwrap())
    }
}
