//! The renderer's exclusive SDL OpenGL checkout.

use super::sdl::DetachedGl;
use glow::HasContext;

pub(super) struct Gl {
    pub(super) gl: glow::Context,
    checkout: DetachedGl,
}

impl Gl {
    pub(super) fn x11_worker(mut checkout: DetachedGl) -> Result<Self, String> {
        let gl = checkout.bind()?;
        Ok(Self { gl, checkout })
    }

    pub(super) fn swap_window(&self) -> Result<(), String> {
        self.checkout.swap()
    }

    pub(super) fn rebind(&self) -> Result<(), String> {
        self.checkout.rebind()?;
        // Mesa reads the new size only when a command needs the buffer. a
        // clear reads it too late: gl_FragCoord still used the old height,
        // so clipped segments and images vanished. a one pixel read first
        // avoids that.
        let mut pixel = [0; 4];
        // SAFETY: the context is current and one RGBA pixel fits.
        unsafe {
            self.gl.read_pixels(
                0,
                0,
                1,
                1,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut pixel)),
            );
        }
        Ok(())
    }

    pub(super) fn make_current(&self) -> Result<(), String> {
        self.checkout.make_current()
    }
}
