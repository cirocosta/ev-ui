//! Named intervals of time for a recording of the process: on macOS,
//! `os_signpost` intervals among the points of interest. They are off
//! unless the process was started with `EV_UI_SIGNPOSTS=1`: without it
//! [`begin`] returns `None` for the cost of one atomic load, and a tool
//! that attaches later sees no intervals. See `mac::signpost` for what
//! is emitted and what it costs while on. On other systems there is
//! nothing to emit to: [`begin`] always returns `None`.

#[cfg(target_os = "macos")]
pub use crate::mac::signpost::{Open, begin, begin_serial};
#[cfg(not(target_os = "macos"))]
pub use none::{Open, begin, begin_serial};

#[cfg(not(target_os = "macos"))]
mod none {
    use std::ffi::CStr;

    /// An interval that is open in a recording. There is none here.
    #[derive(Debug)]
    pub struct Open(());

    /// Begins an interval called `name`. Always `None` here.
    pub fn begin(_name: &'static CStr) -> Option<Open> {
        None
    }

    /// [`begin`], with the label `serial=N` on the occurrence.
    pub fn begin_serial(_name: &'static CStr, _serial: u64) -> Option<Open> {
        None
    }

    impl Open {
        /// Ends the interval.
        pub fn end(self) {}
    }
}
