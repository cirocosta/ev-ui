//! `cargo run --release -p ev-draw --features perf --example perf_draw -- [args]`.
//! The baseline path comes from `EV_DRAW_BASELINE`.
use ev_gauge::alloc::Counting;

#[global_allocator]
static ALLOC: Counting = Counting;

fn main() {
    let path =
        std::env::var("EV_DRAW_BASELINE").unwrap_or_else(|_| "/tmp/ev-draw-baseline.json".into());
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(i32::from(ev_gauge::main(
        ev_draw::perf::CASES,
        std::path::Path::new(&path),
        &args,
    )));
}
