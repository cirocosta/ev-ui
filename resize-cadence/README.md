# What reached the display during a resize

In a 10 s timer-driven sweep, 40 of 600 draws reached the display before the change, and 600 of 600 with reuse. Metal explicitly dropped the other 560 control submissions. Every submitted draw has an outcome.

| 60 Hz, 2x scale | [Control](https://github.com/cirocosta/ev-ui/commit/0b42a91bdb4ca6e167e310a2cab80e30a75b1a7d) | [Resize pool](https://github.com/cirocosta/ev-ui/commit/7255ccb162a7fc6da2e0a65a9ad5623ce364d54a) |
|---|---:|---:|
| Shown while dimensions changed | 8 / 542 | 542 / 542 |
| Shown at unchanged dimensions | 32 / 58 | 58 / 58 |
| Longest interval between confirmations | 1,183.420 ms | 16.668 ms |
| Intervals longer than 1.5 refreshes | 8 | 0 |
| Render time for dropped draws | 639.20 ms | 0 |
| Separate fixed-size run | 600 / 600 | 599 / 599 |

## Between presentation timestamps

[Control profile](control.json) and [resize profile](resize.json) contain complete trace events from the same observation code. Track 2 spans consecutive positive Metal presentation timestamps. There are 39 intervals before and 599 after. Interval width is real elapsed time between confirmations. The eight wide gaps cover 9.467 of the 9.984 seconds between first and last confirmation. No artificial interval extends to the start or end of a recording.

![Control with eight long gaps](before.png)

![Resize pool with continuous presentation](profile.png)

## Work that made it to the screen

Track 1 spans each measured render call, grouped by its own Metal receipt. Times are wall times and include waiting. The relative clock starts at the first measured dispatch for each run.

![Control render intervals](render-before.png)

![Pooled render intervals](render.png)

## Repeat the comparison

Open the JSON files with the [ev-ui profiler](https://github.com/cirocosta/ev-ui/tree/0fea958c1bcddc07acef385b5288fc13acf6485b/crates/ev-ui/examples/profiler). From this directory, use the release example binary on your path.

```sh
profiler load resize.json --track 2 --compare control.json --baseline-track 2 --timeline --report display
profiler load resize.json --track 1 --compare control.json --baseline-track 1 --timeline --report renders
```

The two release builds used one identical CSV probe (SHA-256 `eca77697ad337d53c33f474285e681f31f4b7056093f26bd841c77c4fe728551`) with a visible nonactivating, click-through window, 380 × 240 down to 220 × 150 points. A timer outside the frame callback drove the sizes. Both had 600 ticks, no skipped draws, no evictions and no transaction presents. We retained the 600 active rows and excluded the 400 ms drain that followed. Both builds used the same 60 Hz display. To repeat the workload with the checked-in example at its larger default size, run the commands below at 7255ccb1 or later.

```sh
cargo run --release --locked -p ev-ui --features perf --example resize_present -- timer
cargo run --release --locked -p ev-ui --features perf --example resize_present -- hold
```

This comparison covers programmatic changes. Hand dragging and the last pixels after the backing shrinks need separate checks. The idle-settlement revision follows this pair.
