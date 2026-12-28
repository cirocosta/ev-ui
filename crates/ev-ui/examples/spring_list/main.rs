//! A checklist with interruptible, display-paced motion.
#[cfg(any(
    target_os = "macos",
    all(target_os = "linux", feature = "linux-preview")
))]
mod checklist;

#[cfg(target_os = "macos")]
mod record;

#[cfg(any(
    target_os = "macos",
    all(target_os = "linux", feature = "linux-preview")
))]
fn main() -> Result<(), String> {
    use ev_ui::WindowConfig;

    if let Some(arg) = std::env::args().nth(1) {
        #[cfg(target_os = "macos")]
        if arg == "--record" {
            return record::run();
        }
        return Err(format!("unexpected argument: {arg}"));
    }

    let window = WindowConfig {
        options: checklist::options(),
        ..WindowConfig::default()
    };
    #[cfg(target_os = "macos")]
    {
        window.run(
            |_| checklist::List::default(),
            |cx| checklist::theme(&*cx.shaper),
        )
    }
    #[cfg(target_os = "linux")]
    #[allow(unsafe_code)]
    // SAFETY: main leaves Xlib, SDL video and GL to the launcher from startup.
    unsafe {
        window.run(
            |_| checklist::List::default(),
            |cx| checklist::theme(&*cx.shaper),
        )
    }
}

#[cfg(not(any(
    target_os = "macos",
    all(target_os = "linux", feature = "linux-preview")
)))]
fn main() -> Result<(), &'static str> {
    Err("run on macOS, or enable linux-preview on X11")
}
