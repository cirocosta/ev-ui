# ev-gauge

Benchmark harness for [EV UI](https://github.com/cirocosta/ev-ui). A `Case` records samples through `Run`. Install `Counting` as the global allocator to track allocations.

The harness compares timings against per-case p95 budgets and a saved baseline. Median and p95 come from the best round. Tail metrics pool all timed rounds. See the [two-case example](https://github.com/cirocosta/ev-ui/blob/main/crates/ev-gauge/examples/demo.rs).
