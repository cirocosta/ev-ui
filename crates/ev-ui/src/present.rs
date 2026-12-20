//! Presenters: what turns a [`Frame`] into pixels for a window.
//!
//! A [`Driver`](crate::Driver) hands each finished frame to a
//! [`Presenter`]. [`NullPresenter`] validates and counts (tests, headless
//! perf cases). `MetalPresenter` (macOS) draws into the window's layer, or
//! into an offscreen texture for screenshots and perf cases.
//!
//! Contract: `present` runs on the UI thread inside the frame callback and
//! never waits for the GPU, except for a `FrameKind::Resize` frame, which
//! must be presented inside the resize transaction. The optional methods
//! report what a platform presenter knows; the defaults say "unknown".

use std::sync::Arc;
use std::time::Duration;

use ev_draw::color::Palette;
use ev_draw::frame::Frame;
#[cfg(feature = "perf")]
use ev_draw::render::RenderTiming;
use ev_draw::render::{NullRenderer, RenderStats, Renderer};
use ev_host::{FrameTime, Time, Window};

/// A frame's pixels, read back from the GPU.
pub struct Capture {
    /// Width in device pixels.
    pub width: u32,
    /// Height in device pixels.
    pub height: u32,
    /// `width * height` pixels, `BGRA` order, rows top to bottom.
    pub bgra: Vec<u8>,
}

/// Outcome of one on-screen attempt, before any offscreen capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presentation {
    /// Accepted for drawing. Display time may still be unknown.
    Submitted,
    /// Confirmed occlusion. A visibility change will request a fresh scene.
    Covered,
    /// The drawable was temporarily unavailable. Allow a paced retry.
    Unavailable,
    /// required atlas work advanced. the next frame gets a fresh upload
    /// budget without consuming the retry for a missing drawable.
    Deferred,
    /// This attempt failed permanently. Drop its input attribution.
    Failed,
}

/// Draws frames for a window.
pub trait Presenter {
    /// Opt in at driver creation if the target retains its last submitted
    /// pixels. Leave submitted frame metadata intact in `finish_frame`.
    /// Event-time pointer routing always needs a fresh scene serial.
    fn retains_output(&self) -> bool {
        false
    }

    /// Called only for an identical visible frame after opting in. Return
    /// false without changing the frame if the target or renderer state
    /// requires another draw. On true, release any resources for the
    /// unsubmitted frame here. Neither `present` nor `finish_frame` runs.
    /// Image draws require a backend check for newly resolved textures.
    fn reuse_frame(&mut self, frame: &mut Frame, _window: &mut dyn Window) -> bool {
        frame.image_draws().is_empty()
    }

    /// Draws one frame for a window. `time.kind` says how to present: a
    /// `Resize` frame must be presented inside the resize transaction.
    fn present(
        &mut self,
        frame: &Frame,
        palette: &Palette,
        window: &mut dyn Window,
        time: &FrameTime,
    ) -> RenderStats;

    /// Draws one frame and reports render stages when the backend can time them.
    #[cfg(feature = "perf")]
    fn present_measured(
        &mut self,
        frame: &Frame,
        palette: &Palette,
        window: &mut dyn Window,
        time: &FrameTime,
    ) -> (RenderStats, Option<RenderTiming>) {
        (self.present(frame, palette, window, time), None)
    }

    /// Classifies the result immediately after `present` or `present_measured`.
    /// a skip with atlas progress defers drawing. otherwise, by default,
    /// a skip means a missing drawable. presenters that can
    /// detect occlusion or terminal failure must distinguish those cases
    /// here so the driver can park or abandon the pending submission.
    fn disposition(&self, stats: &RenderStats) -> Presentation {
        if stats.atlas_pending {
            Presentation::Deferred
        } else if stats.skipped {
            Presentation::Unavailable
        } else {
            Presentation::Submitted
        }
    }

    /// whether a visible image turned away by the queue can now retry.
    /// the driver checks this on a host wake or before a queued retry,
    /// without polling the store.
    fn images_need_retry(&self) -> bool {
        false
    }

    /// The most recent submission serial. Advance only for submitted
    /// frames, counting from 1. Return zero without submission tracking.
    fn serial(&self) -> u64 {
        0
    }

    /// When frame `serial` reached the screen, once it did and if the
    /// presenter tracks presentation.
    fn presented_at(&self, _serial: u64) -> Option<Time> {
        None
    }

    /// true only if the display explicitly reported dropping this serial.
    /// leave this false when feedback is missing, delayed or unsupported.
    fn was_dropped(&self, _serial: u64) -> bool {
        false
    }

    /// opt in before a draw by returning true. signal once, after publishing
    /// [`Self::was_dropped`] for that on-screen submission. retain only a weak
    /// reference. a new call replaces the previous watch. `None` cancels it.
    fn wake_on_drop(&mut self, _signal: Option<&Arc<dyn Fn() + Send + Sync>>) -> bool {
        false
    }

    /// Opt in only if pointer events and display feedback use one clock
    /// and the event-time scene can be identified. No default path change.
    fn has_pointer_scene(&self) -> bool {
        false
    }

    /// The serial actually displayed at this event time, or unknown.
    fn pointer_scene_at(&self, _time: Time) -> Option<u64> {
        None
    }

    /// The GPU time of the newest completed frame, if known.
    fn gpu_time(&self) -> Option<Duration> {
        None
    }

    /// Accept a capture before submission for asynchronous delivery by
    /// the native event loop. On true, retain the tag through retries.
    fn queue_capture(&mut self, _tag: u64) -> bool {
        false
    }

    /// Draws into a window-sized offscreen target and waits for readback.
    /// Return `None` if unsupported or no pixels are ready. After a
    /// covered attempt the driver may try again on the next requested
    /// frame, without scheduling one just for capture. A presenter that
    /// never supports capture delivers no callback.
    fn capture(&mut self, _frame: &Frame, _palette: &Palette) -> Option<Capture> {
        None
    }

    /// Called after on-screen drawing and any capture have used the frame.
    fn finish_frame(&mut self, _frame: &mut Frame) {}
}

/// Validates and counts, drawing nothing: for tests and headless cases.
pub struct NullPresenter(pub NullRenderer);

impl Presenter for NullPresenter {
    fn disposition(&self, stats: &RenderStats) -> Presentation {
        // headless rendering has no drawable to wait for. a skip means
        // the frame named stale or foreign ranges that a retry cannot fix.
        if stats.skipped {
            Presentation::Failed
        } else {
            Presentation::Submitted
        }
    }

    fn images_need_retry(&self) -> bool {
        self.0.images_need_retry()
    }

    fn present(
        &mut self,
        frame: &Frame,
        palette: &Palette,
        _window: &mut dyn Window,
        _time: &FrameTime,
    ) -> RenderStats {
        self.0.render(frame, palette)
    }
}
