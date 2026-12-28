//! Runs under a private Xvfb server in make native.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn main() -> Result<(), String> {
    // SAFETY: this fresh process leaves all SDL and Xlib use to the launcher.
    unsafe { ev_ui::WindowConfig::default().probe_expose() }
}

#[cfg(not(target_os = "linux"))]
fn main() -> Result<(), &'static str> {
    Err("x11_expose requires Linux and a private Xvfb display")
}
