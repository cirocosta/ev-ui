# Showing a second window at 60 Hz

Opening the static window just after the primary animation's next callback gave it a confirmed presentation in 12 of 12 trials. The primary kept a one-refresh cadence throughout. This moves the first draw onto the new window's clock, which can add a refresh of latency for opens that would have succeeded on the previous path.

| Warm secondary windows | Aligned prior | Aligned proposed | Timer prior | Timer proposed |
| --- | ---: | ---: | ---: | ---: |
| Confirmed presentations | 6/12 | 12/12 | 7/32 | 32/32 |
| Primary gap within 1.5 refreshes | 12/12 | 12/12 | 19/32 | 27/32 |
| Median synchronous open | 4.749 ms | 4.892 ms | 4.185 ms | 4.139 ms |
| Median first frame callback | 4.523 ms | 0.569 ms | 3.777 ms | 0.424 ms |
| Median open entry to confirmation, successes only | 32.395 ms | 49.078 ms | 38.413 ms | 43.812 ms |
| Sum of all open and secondary frame calls | 126.295 ms | 68.975 ms | 345.831 ms | 190.265 ms |

## Inspect with the ev-ui profiler

The before and after graphs use wall time on the secondary UI track. They show synchronous opens consuming a larger share after the first frame gets cheaper. Their absolute aligned cost remains similar. The timing starts at entry to the open call and excludes waiting for the primary callback. No CPU samples or GPU execution times are implied.

| Before | After |
| --- | --- |
| ![Aligned baseline, 12 opens](aligned-before.png) | ![Aligned clock, 12 opens](aligned-after.png) |
| ![First 70 ms of the aligned baseline](first-before.png) | ![First 70 ms of the aligned clock](first-after.png) |
| ![Timer baseline, 32 opens](timer-before.png) | ![Timer clock, 32 opens](timer-after.png) |

The first detail shows one static panel that previously lost all three submissions. With the new clock the initial draw still drops and the next is confirmed. The bars measure the callbacks, with their later Metal receipt encoded in the name. Track 2 measures elapsed time between positive presentation timestamps of the primary window. A positive timestamp is display feedback, not a screenshot of window contents.

```sh
profiler load aligned-after.json --track 1 --compare aligned-before.json --baseline-track 1 --report aligned
profiler load aligned-after.json --track 1 --timeline --range-ms 0..70 --compare aligned-before.json --baseline-track 1 --report first
profiler load timer-after.json --track 2 --timeline
```

## What ran

These are live captures of the opening change [1ad04d05](https://github.com/cirocosta/ev-ui/commit/1ad04d05f12bc2c273a55443dab8b2e566be1a99) paired with the bounded startup retry [16544431](https://github.com/cirocosta/ev-ui/commit/16544431d947560be3ed9388e92520ef3a0a4839) already applied on both sides. [Aligned conditions](aligned.md), [timer conditions](timer.md) and [public example controls](controls.md) identify the builds, loads and measurement boundaries. The host patch in the tested integration tree `0a15fa59` and the measured pair had the same SHA256, `e4669e2956feb3246519cd07dff1c238697a11121cdc5b96d7eb73d72590f7a3`. The reports contain relative spans. Local CSVs with absolute host times and process IDs stay private. The timer pair was repeated after [an interruption of primary visibility](interrupted.md) in an earlier run. Five of 32 direct opens in the repeat still spanned a double refresh.

The [repeat harness](repeat.rs) used small click-through windows, a static app that consumes events, and Rust release builds. Other processes ran during capture. Measurements describe this display and workload. For an end-to-end check on an idle Mac, including the wait before the call, run the [example](https://github.com/cirocosta/ev-ui/blob/1ad04d05f12bc2c273a55443dab8b2e566be1a99/crates/ev-ui/examples/window_open.rs) with both windows visible.

```sh
cargo run --locked --release -p ev-ui --example window_open -- --serials
cargo run --locked --release -p ev-ui --example window_open -- --direct --serials
```
