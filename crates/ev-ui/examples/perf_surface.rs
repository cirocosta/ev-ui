//! `cargo run --release -p ev-ui --features perf --example perf_surface -- [args]`.
//! The baseline path comes from `EV_SURFACE_BASELINE`.

use ev_gauge::alloc::Counting;

#[global_allocator]
static ALLOC: Counting = Counting;

fn main() {
    let path = std::env::var("EV_SURFACE_BASELINE")
        .unwrap_or_else(|_| "/tmp/ev-surface-baseline.json".into());
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(i32::from(ev_gauge::main(
        ev_ui::perf_surface::CASES,
        std::path::Path::new(&path),
        &args,
    )));
}
