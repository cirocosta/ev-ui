//! SDL2 reports both `Alt_R` and `ISO_Level3_Shift` as right Alt. keep
//! the XKB group from the press, even when several groups are queued.

use core::ffi::c_ulong;
use std::cell::Cell;
use std::ptr::null_mut;

use super::{Handle, RawEvent};

const SYSWM: u32 = 0x201;
const KEY_DOWN: u32 = 0x300;
const RIGHT_ALT: u32 = (1 << 30) | 0xe6;
const GROUP_MASK: u32 = 3 << 13; // XkbGroupForCoreState
const UNUSED: usize = 28; // SDL_KeyboardEvent.keysym.unused

type Callback = unsafe extern "C" fn(Handle, *mut RawEvent) -> i32;

#[link(name = "libSDL2-2.0.so.0", kind = "dylib", modifiers = "+verbatim")]
unsafe extern "C" {
    fn SDL_GetEventFilter(filter: *mut Option<Callback>, data: *mut Handle) -> i32;
    fn SDL_SetEventFilter(filter: Option<Callback>, data: Handle);
    fn SDL_EventState(kind: u32, state: i32) -> u8;
}

#[link(name = "libX11.so.6", kind = "dylib", modifiers = "+verbatim")]
unsafe extern "C" {
    fn XKeysymToKeycode(display: Handle, symbol: c_ulong) -> u8;
    fn XkbLookupKeySym(
        display: Handle,
        code: u8,
        state: u32,
        consumed: *mut u32,
        symbol: *mut c_ulong,
    ) -> i32;
}

// SDL_SysWMmsg with the X11 union member, through XKeyEvent.keycode.
#[repr(C)]
#[derive(Default)]
struct Message {
    version: [u8; 3],
    subsystem: i32,
    kind: i32,
    serial: c_ulong,
    send_event: i32,
    display: Handle,
    window: c_ulong,
    root: c_ulong,
    subwindow: c_ulong,
    time: c_ulong,
    position: [i32; 4],
    state: u32,
    code: u32,
}

thread_local! {
    // SDL pumps the X event and its translation on the same thread.
    // never retain SDL's borrowed message or a display pointer.
    static PRESS: Cell<u32> = const { Cell::new(0) };
}

// SAFETY: SDL passes a writable SDL_Event for this callback only.
unsafe extern "C" fn filter(_: Handle, event: *mut RawEvent) -> i32 {
    // SAFETY: read only fields initialized for the active union member.
    // SDL_SysWMEvent.msg follows the 32-bit type and timestamp.
    unsafe {
        let kind = event.cast::<u32>().read();
        if kind == SYSWM {
            let msg = event.byte_add(8).cast::<*const Message>().read();
            let tag = if !msg.is_null()
                && (*msg).subsystem == 2 // SDL_SYSWM_X11
                && (*msg).kind == 2 // KeyPress
                && (8..=255).contains(&(*msg).code)
            {
                (*msg).code | ((*msg).state & GROUP_MASK)
            } else {
                0
            };
            let _ = PRESS.try_with(|pending| pending.set(tag));
            return 0; // no extra queue entries or copies of native messages
        }
        if matches!(kind, 0x200 | 0x300..=0x305) {
            // window, keyboard and text events end the association even
            // if the input method swallowed the preceding native press.
            let tag = PRESS.try_with(Cell::take).unwrap_or_default();
            if kind == KEY_DOWN && event.byte_add(20).cast::<u32>().read() == RIGHT_ALT {
                // SDL2 leaves this field uninitialized. always write it,
                // including a neutral zero when no press matched.
                event.byte_add(UNUSED).cast::<u32>().write(tag);
            }
        }
    }
    1
}

pub(super) struct Filter(u8);

impl Filter {
    // SAFETY: exclusive SDL event ownership through drop. install before
    // creating the window because SDL_SetEventFilter clears pending events.
    pub(super) unsafe fn install() -> Result<Self, String> {
        // SAFETY: SDL video is initialized and no window input exists yet.
        unsafe {
            if SDL_GetEventFilter(null_mut(), null_mut()) != 0 {
                return Err("the SDL preview requires its own event filter".into());
            }
            PRESS.set(0);
            SDL_SetEventFilter(Some(filter), null_mut());
            Ok(Self(SDL_EventState(SYSWM, 1)))
        }
    }
}

impl Drop for Filter {
    fn drop(&mut self) {
        // SAFETY: the SDL owner removes us before quitting video, even
        // when window or context creation failed.
        unsafe {
            SDL_EventState(SYSWM, i32::from(self.0));
            SDL_SetEventFilter(None, null_mut());
        }
        PRESS.set(0);
    }
}

pub(super) fn right_alt_press(raw: &RawEvent) -> bool {
    raw.u32(0) == KEY_DOWN && raw.u32(20) == RIGHT_ALT
}

pub(super) unsafe fn right_alt_is_mode(display: Handle, raw: &RawEvent) -> bool {
    const ALT_R: c_ulong = 0xffea;
    const ISO_LEVEL3_SHIFT: c_ulong = 0xfe03;
    const MODE_SWITCH: c_ulong = 0xff7e;
    // SAFETY: the caller owns the live SDL display. XKB resolves the
    // recorded group against its map, including single-group keys.
    unsafe {
        if right_alt_press(raw) {
            let tag = raw.u32(UNUSED);
            let mut consumed = 0;
            let mut symbol = 0;
            if let Ok(code @ 8..) = u8::try_from(tag & !GROUP_MASK)
                && XkbLookupKeySym(
                    display,
                    code,
                    tag & GROUP_MASK,
                    &raw mut consumed,
                    &raw mut symbol,
                ) != 0
            {
                match symbol {
                    ISO_LEVEL3_SHIFT | MODE_SWITCH => return true,
                    ALT_R => return false,
                    _ => {}
                }
            }
        }
        // focus may arrive mid-hold without a native press. a virtual
        // level switch alone does not make a US right Alt into AltGr.
        XKeysymToKeycode(display, ALT_R) == 0
            && (XKeysymToKeycode(display, ISO_LEVEL3_SHIFT) != 0
                || XKeysymToKeycode(display, MODE_SWITCH) != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn native(kind: i32, code: u32, state: u32) {
        let msg = Message {
            subsystem: 2,
            kind,
            code,
            state,
            ..Message::default()
        };
        let mut raw = RawEvent::default();
        raw.bytes[..4].copy_from_slice(&SYSWM.to_ne_bytes());
        // SAFETY: the message stays alive until the filter returns.
        unsafe {
            (&raw mut raw)
                .byte_add(8)
                .cast::<*const Message>()
                .write(&raw const msg);
            assert_eq!(filter(null_mut(), &raw mut raw), 0);
        }
    }

    fn queued(kind: u32, symbol: u32) -> RawEvent {
        let mut raw = RawEvent::default();
        raw.bytes[..4].copy_from_slice(&kind.to_ne_bytes());
        raw.bytes[20..24].copy_from_slice(&symbol.to_ne_bytes());
        raw.bytes[UNUSED..UNUSED + 4].fill(0xff);
        // SAFETY: raw contains the initialized event fields.
        assert_eq!(unsafe { filter(null_mut(), &raw mut raw) }, 1);
        raw
    }

    #[test]
    fn queued_right_alt_keeps_the_group_of_each_native_press() {
        for groups in [[0, 1], [1, 0], [2, 3]] {
            let keys = groups.map(|group| {
                native(2, 108, (group << 13) | 0x82);
                queued(KEY_DOWN, RIGHT_ALT)
            });
            for (event, group) in keys.iter().zip(groups) {
                assert_eq!(event.u32(UNUSED), (group << 13) | 0x6c);
            }
        }
    }

    #[test]
    fn unmatched_native_presses_never_leak_into_right_alt() {
        for kind in [0x200, KEY_DOWN, 0x301, 0x303, 0x304] {
            native(2, 108, 0x2000);
            queued(kind, 0x71);
            assert_eq!(queued(KEY_DOWN, RIGHT_ALT).u32(UNUSED), 0);
        }
        native(2, 108, 0x2000);
        native(3, 108, 0x2000);
        assert_eq!(queued(KEY_DOWN, RIGHT_ALT).u32(UNUSED), 0);
        native(2, 108, 0x2000);
        native(2, 134, 0);
        assert_eq!(queued(KEY_DOWN, RIGHT_ALT).u32(UNUSED), 134);
        assert_eq!(queued(KEY_DOWN, RIGHT_ALT).u32(UNUSED), 0);
    }
}
