//! `cargo run --release -p ev-ui --features perf --example perf_window`.
//! The baseline path comes from `EV_UI_WINDOW_BASELINE`.

use ev_gauge::alloc::Counting;

#[global_allocator]
static ALLOC: Counting = Counting;

#[cfg(target_os = "macos")]
fn main() {
    let path = std::env::var("EV_UI_WINDOW_BASELINE")
        .unwrap_or_else(|_| "/tmp/ev-window-baseline.json".into());
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(i32::from(ev_gauge::main(
        ev_ui::perf_window::CASES,
        std::path::Path::new(&path),
        &args,
    )));
}

#[cfg(not(target_os = "macos"))]
fn main() -> Result<(), &'static str> {
    Err("the window cases need macOS and Metal")
}
