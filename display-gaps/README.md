# Two long intervals in 300 ms of continuous redraw

The earlier three-drawable macOS recording averaged 59.933 Hz over a minute. This 300.021125 ms selection contains **17 distinct presentations**. Intervals 5 and 11 last **33.335667 ms** and **33.335500 ms**. The remaining 14 last about 16.668 ms.

| Output from the ev-ui profiler | Recording |
| --- | --- |
| [Original display labels](original.png) | [Original clip](gaps.json) |
| [Gaps highlighted](highlighted.png) | [Same clip with two intervals labeled](observed.json) |

![Two blue intervals on the Display track](highlighted.png)

The selection runs from 39.402362834 s through 39.702383959 s in the [earlier failing steady run](https://github.com/cirocosta/ev-ui/blob/a94802efa24280b69b2bd7f847b76070c25e05b9/clock-replay/README.md). It includes every presentation between these times. I verified all 155 clip events against the original recording (SHA-256 `f8b8cac7a1779be5a832f0e9d8d53f6d6745d327dd3b7aaa86fe7f2bbf81b582`). The second clip changes only the names of the two intervals that span at least 1.5 refreshes at 60 Hz. Both screenshots use the same profiler. This is a visualization comparison. It measures no change in rendering performance.

A long gap can include deliberate idle time or missing feedback. A gap alone cannot establish a dropped submission. [The exporter at 2764ed4b](https://github.com/cirocosta/ev-ui/blob/2764ed4b494e74a6b7468d529c21d33a2d0bbd13/crates/ev-ui/src/selection_measure/chrome.rs) labels long intervals after capture and records exact per-dispatch receipt data for future runs. The old trace predates those extra fields. No serial numbers have been inferred.

## Reproduce

With the ev-ui profiler on PATH and this directory as the working directory, run

```sh
profiler load gaps.json --track 2 --timeline --report original
profiler load observed.json --track 2 --timeline --report highlighted
```

## Independent gate regression

The synthetic counterexample withholds ticks 10 and 11 in a 20-tick stream. Every submitted frame still reports a presentation. The old checker accepted [50 ms at 60 Hz](old-60.txt) and [25 ms at 120 Hz](old-120.txt). See the [new checker excerpts](checked.txt) and [test assertions](https://github.com/cirocosta/ev-ui/blob/9b79b7e60b0d75db162386596b5c1d11ec506c38/crates/ev-ui/examples/frame_pacing/metrics.rs#L238-L278) for the two rejections and the local allowance for a deliberate perturbation.

Run `cargo test --locked -p ev-ui --features perf --example frame_pacing -- --nocapture` from the ev-ui workspace.
