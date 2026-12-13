# Frame clock on a 60 Hz Mac

[Change under test](https://github.com/cirocosta/ev-ui/pull/66). Three matched one-minute tests injected a single missed target. In every control the extra refresh of latency persisted through the end. With the change it cleared after seven late draws in each trial. All three controls failed the latency gate. **Two of the three candidate runs failed the cadence gate.** The third passed both gates.

## See the queue recover

The same 420–1,010 ms window in pair A. Each span shows how long a frame remained on screen until the next presentation. Pink means its dispatch-to-display time was at least 2.1 refreshes. Width encodes display time.

| [Main](live-a-2-main-miss.json.gz) | [PR](live-a-3-head-miss.json.gz) |
| --- | --- |
| [![Frames remain late after the miss](live-a-2-main-miss.png)](live-a-2-main-miss.png) | [![The display recovers after seven late frames](live-a-3-head-miss.png)](live-a-3-head-miss.png) |

[Profiler build](https://github.com/cirocosta/ev-ui/commit/805f3d6f5ab4bb281af79ea77f66f920716fd553). Open any of these recordings locally with the example. Pick track 1 for time in the renderer, 2 for intervals between display timestamps and 3 for the age of displayed content.

```sh
cargo build --release -p ev-ui --example profiler
p=target/release/examples/profiler
"$p" load live-a-3-head-miss.json.gz --track 3 --timeline --range-ms 420..1010
"$p" load live-a-3-head-miss.json.gz --track 2 --timeline --range-ms 37220..37560
"$p" load live-a-3-head-miss.json.gz --track 1 --timeline --range-ms 37353.75..37353.90
```

## Every result

Pairs used three drawables and a 10,000 µs lead. The left number is always main. Time is measured at host dispatch and at Metal presentation. Rates use distinct display timestamps, including both edges of the fixed interval. The counts here are the 60 s windows. [Output and exit codes](checks) include sub-millisecond render and drawable waits and the latency ratios printed by the harness. No missing feedback, skipped submissions or explicit drops in the measured samples. Other work ran on this machine.

| Test | Distinct presentations | Dispatch to display p95, ms | Render median, µs | Largest non-trigger gap, ms | Gate |
| --- | ---: | ---: | ---: | ---: | --- |
| Steady | 3600 / 3600 | 26.376 / 26.413 | 34.7 / 58.2 | 16.668 / 16.668 | pass / pass |
| Miss A | 3599 / 3598 | 43.100 / 26.478 | 74.0 / 77.3 | 16.668 / 33.336 | latency / gap |
| Wake | 3599 / 3599 | 26.395 / 26.484 | 76.4 / 68.6 | 16.668 / 16.668 | pass / pass |
| Idle wake | 3598 / 3599 | 59.497 / 26.418 | 50.2 / 71.3 | 33.336 / 16.670 | gap and latency / pass |
| Miss B, PR first | 3599 / 3598 | 43.197 / 26.506 | 147.3 / 138.5 | 16.668 / 33.335 | latency / gap |
| Miss C | 3599 / 3599 | 43.180 / 26.466 | 163.6 / 63.4 | 16.669 / 16.668 | latency / pass |

The first changed frame following the immediate draw arrived on candidate serial 92 in each wake test. Wake handling to display was 36.66 / 37.91 ms with a redraw already requested and 36.24 / 38.03 ms when idle. These are individual observations. The improvement here concerned subsequent queueing.

### Two additional missed refreshes

The extra gaps on the PR are real. At serials 2300 in A and 3210 in B the target advanced one refresh, the display two. The commit calls ended 8.37 and 9.15 ms before their targets. The clock skipped a target seven draws later, at serials 2307 and 3217, while presentations stayed one refresh apart. The skipped tick therefore cannot explain the earlier display gap. The receipts alone do not establish its cause.

| [Extra gap in A](gap.png) | [The corresponding render call](submit.png) |
| --- | --- |
| ![A 33.336 ms display interval](gap.png) | ![74.6 microseconds in the render call](submit.png) |

### Reproduce

- [Main at 57cf89b3](https://github.com/cirocosta/ev-ui/commit/57cf89b3be48a85fc591bb4a99c349e735d69e6e) and [PR at c417c6d8](https://github.com/cirocosta/ev-ui/commit/c417c6d80fb8420b5ef183c1dfaca3a08c25fcc5) used identical [frame_pacing](https://github.com/cirocosta/ev-ui/tree/c417c6d80fb8420b5ef183c1dfaca3a08c25fcc5/crates/ev-ui/examples/frame_pacing) source and instrumentation, optimized builds and a non-activating 244 by 126 point floating window on a visible desktop. A ran steady, miss, wake, idle in that order and main first. B reversed the miss pair. C repeated it main first. These measurements do not cover a 120 Hz panel or variable refresh.
- In an ev-ui checkout with the example run `cargo build --locked -p ev-ui --release --features perf --example frame_pacing`. Use `target/release/examples/frame_pacing miss --seconds 60 --drawables 3 --lead-us 10000 --trace miss.json --check`. Repeat with `steady`, `wake` and `idle`, changing the output file each time. The stock example uses a larger window.
- [age.py](age.py) requires complete increasing feedback. It leaves the two exported tracks intact and classifies each interval from the preceding frame’s age at presentation. It omits the last open interval. Run `python3 age.py miss.json aged.json.gz`. [Streaks](streaks.txt) include warmup context and the end of feedback collection.

## Same-pool resize and composition

In a separate inactive window the first immediate submission allocated 720 by 440 pixels. The next draw submitted a 560 by 360 viewport in the same pool. The backing pool later shrank without another submission. Serial 4 stayed current. The probe sent marked text and an unmark to its own view. Serial 6 removed the 164-pixel underline. It did not change any input source.

| Before shrink | Smaller viewport | Marked | Cleared |
| --- | --- | --- | --- |
| ![Large viewport](native/pixels/Primary-s3-p864471595631667.png) | ![Small viewport](native/pixels/Viewport-s4-p864471612299458.png) | ![Composition underline](native/pixels/Marked-s5-p864471928988500.png) | ![Underline removed](native/pixels/Cleared-s6-p864471945656292.png) |

The [first readback](native/rejected-timing.json) missed the resize deadline by 0.451 ms and the verifier rejected it. Its serial-only control passed. I reran both with the same binary. [Both passed](native/verified.json). The images show each submitted drawable. They cannot establish what the compositor showed after trimming. This checks the scripted native client, without a hardware keyboard or installed conversion engine.

Run `python3 native/verify.py native/serial native/pixels` to verify the saved pair. The [probe patch](native/probe.patch.gz) applies to `c417c6d8`. Its copies and timing instrumentation are excluded from the cadence comparisons.
