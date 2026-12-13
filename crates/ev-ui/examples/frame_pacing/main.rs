//! Keep a visible Metal window animating and measure a single disruption.
//! See the workspace README for the commands and measurement boundaries.

#[cfg(any(target_os = "macos", test))]
mod metrics;

#[cfg(target_os = "macos")]
mod native;

#[cfg(target_os = "macos")]
fn main() -> Result<(), String> {
    native::run()
}

#[cfg(not(target_os = "macos"))]
fn main() -> Result<(), String> {
    Err("frame_pacing requires macOS and a visible display".into())
}
