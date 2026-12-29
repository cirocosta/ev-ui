//! A checklist with interruptible, display-paced motion.
#[cfg(any(
    test,
    target_os = "macos",
    all(target_os = "linux", feature = "linux-preview")
))]
mod checklist;

#[cfg(target_os = "macos")]
mod playback;
#[cfg(target_os = "macos")]
mod record;

#[cfg(any(
    target_os = "macos",
    all(target_os = "linux", feature = "linux-preview")
))]
fn main() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    match (args.next().as_deref(), args.next()) {
        (None, None) => {}
        #[cfg(target_os = "macos")]
        (Some("--record"), None) => return record::run(),
        _ => return Err("usage: spring_list [--record (macOS)]".into()),
    }
    let window = ev_ui::WindowConfig {
        options: checklist::options(),
        ..Default::default()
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
