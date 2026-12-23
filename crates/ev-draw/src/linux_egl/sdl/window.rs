//! Window manager requests on the SDL video thread.

use super::{Handle, Sdl, error};

#[repr(C)]
#[derive(Default)]
struct DisplayMode {
    format: u32,
    width: i32,
    height: i32,
    refresh: i32,
    data: Handle,
}

#[link(name = "libSDL2-2.0.so.0", kind = "dylib", modifiers = "+verbatim")]
unsafe extern "C" {
    fn SDL_GetWindowDisplayIndex(window: Handle) -> i32;
    fn SDL_GetCurrentDisplayMode(index: i32, mode: *mut DisplayMode) -> i32;
    fn SDL_GetWindowFlags(window: Handle) -> u32;
    fn SDL_ShowWindow(window: Handle);
    fn SDL_HideWindow(window: Handle);
    fn SDL_RaiseWindow(window: Handle);
    fn SDL_MinimizeWindow(window: Handle);
    fn SDL_MaximizeWindow(window: Handle);
    fn SDL_RestoreWindow(window: Handle);
    fn SDL_SetWindowFullscreen(window: Handle, flags: u32) -> i32;
}

const FULLSCREEN: u32 = 1;
const FULLSCREEN_DESKTOP: u32 = FULLSCREEN | 0x1000;
const MINIMIZED: u32 = 0x40;
const MAXIMIZED: u32 = 0x80;

/// Requests to the desktop. A window manager can decline them.
#[derive(Clone, Copy)]
pub enum WindowAction {
    Activate,
    Hide,
    Minimize,
    ToggleMaximize,
    ToggleFullscreen,
}

impl Sdl {
    fn display_mode(&self) -> Option<DisplayMode> {
        let mut mode = DisplayMode::default();
        // SAFETY: the window is live and the output matches SDL_DisplayMode.
        unsafe {
            let index = SDL_GetWindowDisplayIndex(self.window);
            (index >= 0 && SDL_GetCurrentDisplayMode(index, &raw mut mode) == 0).then_some(mode)
        }
    }

    pub(in crate::linux_egl) fn refresh_rate(&self) -> Option<u32> {
        u32::try_from(self.display_mode()?.refresh)
            .ok()
            .filter(|&hz| hz != 0)
    }

    pub(in crate::linux_egl) fn window_action(&self, action: WindowAction) -> Result<(), String> {
        // SAFETY: the video owner keeps the window alive through the call.
        unsafe {
            let flags = SDL_GetWindowFlags(self.window);
            match action {
                WindowAction::Activate => {
                    SDL_ShowWindow(self.window);
                    if flags & MINIMIZED != 0 {
                        SDL_RestoreWindow(self.window);
                    }
                    SDL_RaiseWindow(self.window);
                }
                WindowAction::Hide => SDL_HideWindow(self.window),
                WindowAction::Minimize => SDL_MinimizeWindow(self.window),
                WindowAction::ToggleMaximize if flags & MAXIMIZED != 0 => {
                    SDL_RestoreWindow(self.window);
                }
                WindowAction::ToggleMaximize => SDL_MaximizeWindow(self.window),
                WindowAction::ToggleFullscreen => {
                    let mode = if flags & FULLSCREEN == 0 {
                        let display = self.display_mode().ok_or_else(error)?;
                        if display.width > 4096 || display.height > 4096 {
                            return Err("fullscreen exceeds the 4096 pixel drawable limit".into());
                        }
                        FULLSCREEN_DESKTOP
                    } else {
                        0
                    };
                    if SDL_SetWindowFullscreen(self.window, mode) != 0 {
                        return Err(error());
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a private X11 display with SDL/OpenGL 4.3"]
    fn hide_and_activate_restore_the_same_window() {
        // SAFETY: serial native test on a private display.
        unsafe {
            let (owner, _context) = Sdl::new_x11_checkout(420, 360, c"window actions").unwrap();
            owner.window_action(WindowAction::Hide).unwrap();
            assert_eq!(
                SDL_GetWindowFlags(owner.window) & super::super::WINDOW_SHOWN,
                0
            );
            owner.window_action(WindowAction::Activate).unwrap();
            assert_ne!(
                SDL_GetWindowFlags(owner.window) & super::super::WINDOW_SHOWN,
                0
            );
            owner.window_action(WindowAction::ToggleFullscreen).unwrap();
            assert_ne!(SDL_GetWindowFlags(owner.window) & FULLSCREEN, 0);
            owner.window_action(WindowAction::ToggleFullscreen).unwrap();
            assert_eq!(SDL_GetWindowFlags(owner.window) & FULLSCREEN, 0);
        }
    }
}
