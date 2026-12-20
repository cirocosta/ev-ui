//! Native UI: frame scheduling, layout, widgets, focus and
//! key dispatch, surfaces over snapshots, and the prepare pool.
//!
//! # Contract
//!
//! The chrome of a window is declared again every frame into a flat node
//! table in per-frame memory (`ui`), laid out in a few passes (`layout`),
//! painted into retained chunks that rebuild only when their hash changes
//! (`paint`), and committed as the geometry table that the next frame's
//! input is resolved against (`interact`, `geometry`). A [`Driver`] joins a
//! host window, a renderer and an [`App`]. The `paint` and `layout`
//! modules state exactly what invalidates what and how sizes resolve.
//!
//! Work that did not change is not done again: a frame whose declaration
//! equals the previous one reuses its layout and paint hashes, text
//! shapes only when its string or font changes, and [`Ui::cached`] copies
//! a whole subtree from the frame on screen while its key holds.
//!
//! Input reaches the application in order: [`Ui::events`] lists the
//! frame's events with a consumed flag, widgets consume what they use, and
//! [`App::event`] gets the rest after the frame.
//!
//! Limits: one window per driver; left-to-right text; the node table is
//! meant for chrome (hundreds of nodes, thousands when cached), not for
//! lists that grow without bound, which are surfaces.

// the gallery's modules, shared with the window perf cases, name this
// crate by its public path
extern crate self as ev_ui;

mod context;
mod core;
mod driver;
mod dump;
mod frame_wake;
mod geometry;
pub mod grid;
mod guides;
mod id;
mod input;
mod interact;
mod latency;
mod layout;
#[cfg(all(target_os = "linux", feature = "linux-preview"))]
mod linux;
mod logical_flow;
#[cfg(target_os = "macos")]
mod mac;
mod node;
mod paint;
#[cfg(feature = "perf")]
pub mod perf;
#[cfg(feature = "perf")]
pub mod perf_grid;
#[cfg(feature = "perf")]
pub mod perf_surface;
#[cfg(feature = "perf")]
mod perf_text_field;
#[cfg(all(feature = "perf", target_os = "macos"))]
pub mod perf_window;
pub mod polyline;
mod present;
mod scene_guard;
#[cfg(feature = "perf")]
pub mod selection_measure;
pub mod signpost;
mod state;
mod style;
pub mod surface;
mod text_boundaries;
mod text_cache;
mod text_field;
mod theme;
mod trace;
mod ui;
mod view;
#[cfg(any(
    target_os = "macos",
    all(target_os = "linux", feature = "linux-preview")
))]
mod window;

pub use context::Context;
pub use driver::{App, Cause, Driver, EventCx, FRAME_TIMER, FrameStats, PhaseTimes};
/// Drawing primitives for custom content in [`App::paint`].
pub use ev_draw as draw;
/// Window options, events, the native host and the scripted test host.
pub use ev_host as host;
pub use geometry::{GeoNode, Geometry};
pub use guides::Guides;
pub use id::Id;
pub use input::{Drag, DropState, Input, KeyPress, Response, UiEvent};
pub use latency::{Latency, LatencyCounts, SAMPLES as LATENCY_SAMPLES};
pub use logical_flow::{FlowAnchor, LogicalFlow, LogicalLayoutCx, SpanViewport};
#[cfg(target_os = "macos")]
pub use mac::{MetalPresenter, run, run_with_fonts};
pub use paint::PaintCx;
pub use present::{Capture, NullPresenter, Presentation, Presenter};
pub use style::{Align, Anchor, Direction, Edges, Role, Shadow, Side, Sizing, Style, Truncate};
pub use text_field::{
    ClipboardRequest, Submit, TextFieldHook, TextFieldResponse, TextFieldState, TextFieldStyle,
};
pub use theme::{FocusRing, Theme, slot};
pub use ui::{FocusIndicator, Ui};
pub use view::{Click, FrameRequest, SurfaceView, ViewResponse, inline_budget};
pub use view::{DEFAULT_BUDGET, DEFAULT_LINE, DEFAULT_MARGIN, LINK};
#[cfg(any(
    target_os = "macos",
    all(target_os = "linux", feature = "linux-preview")
))]
pub use window::WindowConfig;
