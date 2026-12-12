//! A two-case demo: `cargo run --release -p ev-gauge --example demo`.
//! The baseline path comes from `EV_GAUGE_BASELINE`.

use ev_gauge::alloc::Counting;
use ev_gauge::{Case, Run};

#[global_allocator]
static ALLOC: Counting = Counting;

fn allocating(run: &mut Run) {
    for _ in 0..200 {
        run.sample(|| std::hint::black_box(vec![0u8; 256]));
    }
    run.note("frames", 200.0);
}

fn quiet(run: &mut Run) {
    for _ in 0..200 {
        run.sample(|| (0..1000u64).fold(0, |a, i| std::hint::black_box(a + i)));
    }
}

fn main() {
    let cases = [
        Case::new("demo.allocating", 1_000, allocating),
        Case::new("demo.quiet", 1_000, quiet).zero_alloc(),
    ];
    let path = std::env::var("EV_GAUGE_BASELINE")
        .unwrap_or_else(|_| "/tmp/ev-gauge-demo-baseline.json".into());
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(i32::from(ev_gauge::main(
        &cases,
        std::path::Path::new(&path),
        &args,
    )));
}
