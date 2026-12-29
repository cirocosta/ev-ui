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
    let mut args = std::env::args().skip(1);
    let (options, list) = match (args.next().as_deref(), args.next()) {
        (None, None) => (checklist::options(), checklist::List::default()),
        (Some("--gallery"), None) => (
            checklist::gallery::options(),
            checklist::List::with_gallery(),
        ),
        #[cfg(target_os = "macos")]
        (Some("--record"), None) => return record::run(),
        _ => return Err("usage: spring_list [--gallery | --record (macOS)]".into()),
    };
    let window = ev_ui::WindowConfig {
        options,
        ..Default::default()
    };
    #[cfg(target_os = "macos")]
    {
        window.run(move |_| list, |cx| checklist::theme(&*cx.shaper))
    }
    #[cfg(target_os = "linux")]
    #[allow(unsafe_code)]
    // SAFETY: main leaves Xlib, SDL video and GL to the launcher from startup.
    unsafe {
        window.run(move |_| list, |cx| checklist::theme(&*cx.shaper))
    }
}

#[cfg(not(any(
    target_os = "macos",
    all(target_os = "linux", feature = "linux-preview")
)))]
fn main() -> Result<(), &'static str> {
    Err("run on macOS, or enable linux-preview on X11")
}
