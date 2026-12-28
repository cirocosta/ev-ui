//! The gallery: a complete toolkit window, with synthetic
//! content and real fonts. Run it with
//!
//! ```sh
//! cargo run --release -p ev-ui --example gallery
//! cargo run --release -p ev-ui --example gallery -- --auto --screenshot /tmp/ev-gallery
//! ```
//!
//! On Linux, add `--features linux-preview`. Both platforms need a display.
//! `--auto` runs scripted phases and prints a report. Add `--screenshot DIR`
//! to capture five frames. Leave it off for timing runs.

// demo arithmetic on small counts and pixel values; rows are synthetic
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::unreadable_literal,
    clippy::too_many_lines
)]

#[cfg(any(
    target_os = "macos",
    all(target_os = "linux", feature = "linux-preview")
))]
mod app;
#[cfg(any(
    target_os = "macos",
    all(target_os = "linux", feature = "linux-preview")
))]
mod auto;
#[cfg(any(
    target_os = "macos",
    all(target_os = "linux", feature = "linux-preview")
))]
mod content;
#[cfg(target_os = "macos")]
mod latency;
#[cfg(any(
    target_os = "macos",
    all(target_os = "linux", feature = "linux-preview")
))]
mod rows;

#[cfg(any(
    target_os = "macos",
    all(target_os = "linux", feature = "linux-preview")
))]
use ev_gauge::alloc::Counting;

#[cfg(any(
    target_os = "macos",
    all(target_os = "linux", feature = "linux-preview")
))]
#[global_allocator]
static ALLOC: Counting = Counting;

#[cfg(any(
    target_os = "macos",
    all(target_os = "linux", feature = "linux-preview")
))]
#[path = "../support/capture.rs"]
mod capture;

#[cfg(any(
    target_os = "macos",
    all(target_os = "linux", feature = "linux-preview")
))]
mod options;

#[cfg(any(
    target_os = "macos",
    all(target_os = "linux", feature = "linux-preview")
))]
fn main() -> Result<(), String> {
    use ev_ui::host::WindowOptions;

    let args = options::parse(std::env::args().skip(1))?;
    if let Some(dir) = &args.shots {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    let options = WindowOptions {
        title: "ev-ui gallery".into(),
        size: (1400.0, 900.0),
        frame_lead: args.lead,
        drawable_count: args.drawables,
        ..WindowOptions::default()
    };
    #[cfg(target_os = "macos")]
    let label = format!(
        "lead {} ms, {} drawables",
        args.lead
            .map_or("none".into(), |l| l.as_millis().to_string()),
        args.drawables
    );

    let app = move |cx: &ev_ui::Context| {
        let mut gallery = app::Gallery::new(cx);
        if args.auto {
            gallery.set_script(Box::new(auto::Auto::new(args.shots)));
        }
        // made here, after the application exists
        #[cfg(target_os = "macos")]
        if args.latency {
            let Some(run) = latency::LatencyRun::new(label) else {
                eprintln!("gallery: could not initialize scroll injection");
                std::process::exit(1);
            };
            gallery.set_script(Box::new(run));
        }
        gallery
    };
    let theme =
        |cx: &ev_ui::Context| app::make_theme(cx, cx.appearance == ev_ui::host::Appearance::Dark);
    let config = ev_ui::WindowConfig {
        options,
        ..Default::default()
    };
    #[cfg(target_os = "macos")]
    {
        config.run(app, theme)
    }
    #[cfg(target_os = "linux")]
    #[allow(unsafe_code)]
    // SAFETY: main leaves Xlib, SDL video and GL to the launcher from startup.
    unsafe {
        config.run(app, theme)
    }
}

#[cfg(not(any(
    target_os = "macos",
    all(target_os = "linux", feature = "linux-preview")
)))]
fn main() -> Result<(), &'static str> {
    Err("run on macOS, or enable linux-preview on X11")
}
