//! Secure event input: while a secret is typed, no other process can read
//! the keys. The system's switch is process-global and counted (every
//! enable needs its disable), so each window keeps one flag that says
//! whether it holds an enable, and only a change of that flag calls the
//! system. A window holds it while the handler wants it and the window is
//! the key window; losing key, closing and dropping give it back.

use std::cell::Cell;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn EnableSecureEventInput() -> i32;
    fn DisableSecureEventInput() -> i32;
}

/// One window's share of the switch.
#[derive(Default)]
pub(super) struct Secure {
    wanted: Cell<bool>,
    held: Cell<bool>,
}

impl Secure {
    /// The handler asks for the switch, or no longer wants it.
    pub(super) fn want(&self, on: bool, key: bool) {
        self.wanted.set(on);
        self.sync(key);
    }

    /// The window became key or stopped being key.
    pub(super) fn key_changed(&self, key: bool) {
        self.sync(key);
    }

    /// The window is closing: nothing is wanted, nothing is held.
    pub(super) fn release(&self) {
        self.wanted.set(false);
        self.sync(false);
    }

    fn sync(&self, key: bool) {
        let want = self.wanted.get() && key;
        if want == self.held.get() {
            return;
        }
        self.held.set(want);
        // SAFETY: these Carbon calls take no arguments and only change a
        // counter of the process; `held` pairs every enable with one
        // disable, on the main thread.
        unsafe {
            if want {
                EnableSecureEventInput();
            } else {
                DisableSecureEventInput();
            }
        }
    }
}

impl Drop for Secure {
    fn drop(&mut self) {
        self.release();
    }
}
