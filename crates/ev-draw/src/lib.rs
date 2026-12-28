//! Drawing for native applications: geometry, color, text, the glyph atlas, display
//! chunks, frames, and the renderers.
//!
//! Everything here is platform independent and safe code, except two
//! macOS-only modules that allow unsafe code, each for one reason:
//!
//! - `metal` (the Metal renderer): calls into Metal through `objc2`, whose
//!   encoder and buffer methods are `unsafe` because Metal checks nothing,
//!   and raw reads and writes of shared-storage buffers, which the arena
//!   and the frame ring keep from overlapping with frames in flight.
//! - `text::coretext` (the CoreText backend): CoreText and CoreGraphics are
//!   C APIs reached through `objc2`'s bindings (shaping a `CTLine`,
//!   drawing a glyph into a bitmap context), and the shaper's `Send` and
//!   `Sync` impls rest on CoreText fonts being immutable.
//!
//! Every unsafe block states why it is sound. The workspace lints deny
//! unsafe code everywhere else, and the headless `NullRenderer` and
//! `FixedShaper` need none. The CoreText and Metal backends plug into the
//! `Shaper`, `Blocks`, and `Renderer` traits.

pub mod arena;
#[cfg(test)]
mod arena_tests;
pub mod atlas;
pub mod chunk;
pub mod color;
#[cfg(any(
    target_os = "macos",
    all(target_os = "linux", feature = "linux-preview")
))]
mod damage;
pub mod frame;
pub mod geom;
pub mod image;
pub mod instance;
#[cfg(target_os = "macos")]
pub mod metal;
#[cfg(feature = "perf")]
pub mod perf;
#[cfg(all(feature = "perf", target_os = "macos"))]
mod perf_metal;
#[cfg(all(feature = "perf", target_os = "macos"))]
mod perf_workers;
pub mod render;
pub mod stroke;
pub mod text;

#[cfg(all(target_os = "linux", feature = "linux-preview"))]
pub mod linux_egl;
