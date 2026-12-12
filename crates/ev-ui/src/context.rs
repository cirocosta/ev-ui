//! What an application needs to build surfaces and row painters.

use std::sync::Arc;

use ev_draw::arena::Arena;
use ev_draw::atlas::Atlas;
use ev_draw::text::{ShapeCache, Shaper};
use ev_host::{Appearance, Waker};

use crate::surface::Pool;

/// The shared machinery of one window: the text backend, the cache
/// of shaped text, the glyph atlas, the instance arena, the prepare pool,
/// the display scale, and the handle that wakes the UI thread.
///
/// Cloning is cheap and shares everything. A prepare running on the pool
/// uses `shaper`, `shapes`, `atlas` and `arena` (a `PrepareCx` carries
/// them); the application keeps a clone for what it builds itself, such as
/// the first layout of a theme.
///
/// Waking: the pool calls `waker.wake()` when results are ready, which
/// reaches [`App::wake`](crate::App::wake) on the UI thread; the
/// application returns true there to get a frame. Any other thread that
/// publishes state the UI shows does the same through a clone of `waker`.
#[derive(Clone)]
pub struct Context {
    /// The text backend.
    pub shaper: Arc<dyn Shaper>,
    /// Shaped text kept across rows and frames.
    pub shapes: Arc<ShapeCache>,
    /// The glyph atlas the renderer draws from.
    pub atlas: Atlas,
    /// The instance arena the renderer draws from.
    pub arena: Arena,
    /// The prepare pool.
    pub pool: Arc<Pool>,
    /// Device pixels per logical pixel of the window when it opened; the
    /// scale a surface prepares for comes from the window at layout time.
    pub scale: f32,
    /// Wakes the UI thread from any thread.
    pub waker: Waker,
    /// The system appearance when the stack started.
    pub appearance: Appearance,
}

impl Context {
    /// A built-in theme matching the appearance at window creation.
    /// Handle later appearance changes in [`crate::App::event`].
    pub fn system_theme(&self) -> crate::Theme {
        match self.appearance {
            Appearance::Dark => crate::Theme::dark(&*self.shaper),
            Appearance::Light => crate::Theme::light(&*self.shaper),
        }
    }
}
