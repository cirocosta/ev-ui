//! The gallery: a complete toolkit window, with synthetic
//! content and real fonts. Run it with
//!
//! ```sh
//! cargo run --release -p ev-ui --example gallery
//! cargo run --release -p ev-ui --example gallery -- --auto --screenshot /tmp/ev-gallery
//! ```
//!
//! `--auto` runs scripted phases and prints a report, with no human; with
//! `--screenshot DIR` it also writes PNG files of the window's content at
//! a few moments of the run into `DIR` (and nowhere else).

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

/// The frame lead the gallery uses unless `--lead-ms` says otherwise: none.
/// With real wheel events (`--latency`), no lead had the tightest spread.
#[cfg(target_os = "macos")]
const DEFAULT_LEAD: Option<std::time::Duration> = None;

#[cfg(target_os = "macos")]
fn write_png(dir: &std::path::Path, name: &str, capture: &ev_ui::Capture) -> std::io::Result<()> {
    use std::io::BufWriter;
    let file = std::fs::File::create(dir.join(format!("{name}.png")))?;
    let mut encoder = png::Encoder::new(BufWriter::new(file), capture.width, capture.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    // the pixels are BGRA with an opaque alpha
    let (pixels, _) = capture.bgra.as_chunks::<4>();
    let rgba: Vec<u8> = pixels
        .iter()
        .flat_map(|p| [p[2], p[1], p[0], 255])
        .collect();
    let mut writer = encoder.write_header().map_err(std::io::Error::other)?;
    writer
        .write_image_data(&rgba)
        .map_err(std::io::Error::other)
}

#[cfg(target_os = "macos")]
fn main() {
    use ev_host::WindowOptions;

    let args: Vec<String> = std::env::args().skip(1).collect();
    let auto = args.iter().any(|a| a == "--auto");
    let latency = args.iter().any(|a| a == "--latency");
    let flag = |name: &str| {
        args.iter()
            .find_map(|a| a.strip_prefix(name).map(str::to_owned))
    };
    let lead = flag("--lead-ms=").map_or(DEFAULT_LEAD, |v| {
        v.parse::<u64>().ok().map(std::time::Duration::from_millis)
    });
    let drawables = flag("--drawables=")
        .and_then(|v| v.parse::<u8>().ok())
        .unwrap_or(2);
    let shots = args
        .iter()
        .position(|a| a == "--screenshot")
        .and_then(|i| args.get(i + 1))
        .map(std::path::PathBuf::from);
    if let Some(dir) = &shots
        && let Err(e) = std::fs::create_dir_all(dir)
    {
        eprintln!("gallery: cannot create {}: {e}", dir.display());
        std::process::exit(2);
    }
    let options = WindowOptions {
        title: "ev-ui gallery".into(),
        size: (1400.0, 900.0),
        frame_lead: lead,
        drawable_count: drawables,
        ..WindowOptions::default()
    };
    let label = format!(
        "lead {} ms, {drawables} drawables",
        lead.map_or("none".into(), |l| l.as_millis().to_string())
    );

    let screenshots = shots.is_some();
    ev_ui::run(
        move |cx| {
            let mut gallery = app::Gallery::new(cx);
            // made here, after the application exists
            if let Some(run) = latency.then(|| latency::LatencyRun::new(label)).flatten() {
                gallery.set_script(Box::new(run));
            } else if auto {
                gallery.set_script(Box::new(auto::Auto::new(screenshots)));
            }
            if let Some(dir) = shots {
                gallery.set_sink(Box::new(move |tag, capture| {
                    let name = auto::shot_name(tag);
                    if let Err(e) = write_png(&dir, name, capture) {
                        eprintln!("gallery: cannot write {name}: {e}");
                    }
                }));
            }
            gallery
        },
        options,
        |cx| app::make_theme(cx, cx.appearance == ev_host::Appearance::Dark),
    )
}

#[cfg(all(target_os = "linux", feature = "linux-preview"))]
#[allow(unsafe_code)]
fn main() -> Result<(), String> {
    let mut auto = false;
    for arg in std::env::args().skip(1) {
        if arg != "--auto" {
            return Err(format!("unsupported Linux gallery argument {arg}"));
        }
        auto = true;
    }
    let mut window = ev_ui::WindowConfig::default();
    window.options.title = "ev-ui gallery".into();
    window.options.size = (1400.0, 900.0);
    // SAFETY: main leaves Xlib, SDL video and GL to the launcher from startup.
    unsafe {
        window.run(
            move |cx| {
                let mut gallery = app::Gallery::new(cx);
                if auto {
                    gallery.set_script(Box::new(auto::Auto::new(false)));
                }
                gallery
            },
            |cx| app::make_theme(cx, cx.appearance == ev_host::Appearance::Dark),
        )
    }
}

#[cfg(not(any(
    target_os = "macos",
    all(target_os = "linux", feature = "linux-preview")
)))]
fn main() {
    eprintln!("run on macOS, or enable linux-preview on X11");
}
