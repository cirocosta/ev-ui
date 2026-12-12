//! The renderer's exclusive SDL OpenGL checkout.

use super::sdl::DetachedGl;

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

    pub(super) fn make_current(&self) -> Result<(), String> {
        self.checkout.make_current()
    }
}
