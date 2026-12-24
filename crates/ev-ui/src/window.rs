//! Configuration shared by the native single-window launchers.

use std::num::{NonZeroU32, NonZeroUsize};

use ev_draw::text::Shaper;
use ev_host::WindowOptions;

/// Startup settings for one native window. The renderer never reads these
/// settings during a frame. Keep a separate driver for each open window.
#[derive(Clone, Debug)]
pub struct WindowConfig {
    /// Title, dimensions, drawable count and frame pacing.
    pub options: WindowOptions,
    /// TrueType or OpenType files registered in order before app creation.
    /// Registration failures fall back to the backend’s default fonts.
    pub fonts: Vec<&'static [u8]>,
    /// Instances per arena block. Large retained chunks span blocks.
    /// Each instance takes 32 bytes. More blocks are allocated on demand.
    /// a block is resident in full once a frame reads it, so its size is
    /// what the smallest window costs: the default holds 524,288 instances
    /// (16 MiB), some four times what a full window uses. preparation workers
    /// [help reclaim](ev_draw::arena::Arena::with_worker_uploads) up to 65,536 proven ranges
    /// per upload. a longer backlog can still require another block.
    pub arena_block_instances: NonZeroU32,
    /// workers shared by surface rows and large text fields. the window
    /// driver retains the pool, even if the app has no surfaces.
    pub prepare_threads: NonZeroUsize,
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            options: WindowOptions::default(),
            fonts: Vec::new(),
            arena_block_instances: NonZeroU32::new(1 << 19).unwrap(),
            prepare_threads: NonZeroUsize::new(pool_threads()).unwrap(),
        }
    }
}

/// Registers `fonts` with `shaper`, each once, before a font is requested.
/// A file the backend refuses is reported and skipped: text then draws in
/// the system font, which is a worse window and not a reason to stop.
pub(crate) fn register_fonts(shaper: &dyn Shaper, fonts: &[&'static [u8]]) {
    for (n, bytes) in fonts.iter().enumerate() {
        if let Err(error) = shaper.register(bytes) {
            eprintln!("ev-ui: font {n} not registered: {error}");
        }
    }
}

fn pool_threads() -> usize {
    let cores = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
    (cores / 2).saturating_sub(1).max(2)
}
