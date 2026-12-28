//! `cargo run --release -p ev-ui --features perf --example perf -- [args]`.
//! The baseline path comes from `EV_UI_BASELINE`.

use ev_gauge::alloc::Counting;

#[global_allocator]
static ALLOC: Counting = Counting;

fn main() {
    let path =
        std::env::var("EV_UI_BASELINE").unwrap_or_else(|_| "/tmp/ev-ui-baseline.json".into());
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(i32::from(ev_gauge::main(
        ev_ui::perf::CASES,
        std::path::Path::new(&path),
        &args,
    )));
}
