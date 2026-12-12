# Restored draft measurements at `8dbbd97a`

For 50,000 lines, the median time from the start of frame one to accepting an edit fell from 827.560 ms to 7.490 ms with one worker. Finishing all paragraphs took longer, 881.661 ms versus 827.561 ms.

## Reproduction matrix

Use optimized Rust, CoreText and offscreen Metal with the Script host. Eager uses `8cf691fd` plus `9d8040aa`. Pool uses `8dbbd97a` with one prepare worker. Direct uses the same revision with foreground continuations and no worker. All three use the same measurement hooks, 18 pt type, 23 pt lines, a 560 x 184 pt viewport and 2x scale.

Generate 1k, 10k and 50k lines with the Rust format string `{:05}   Wind moved through the cedar trees along the lakeshore.\n`, starting at 1. Select byte 0, `len/2 + 43`, `len - 2` or `len` (the final empty paragraph). Use EOF for the 38-byte composer and the single 64 KiB paragraph. Rotate path order across three repetitions, each in a fresh process. All 126 runs passed.

After loading the text and selection, run the first frame, check visible wrapping and caret geometry against an independent shape, then commit `!` on the next frame. Verify the insertion, selection and stable caret on subsequent frames. Drain requested frames and worker wakes without display pacing, sleeping 40 microseconds when idle. Stop when no pending layout, active layout worker or frame request remains.

Times are medians in ms except the maximum callback. Build is part of frame one. First edit includes frame one and the edit callback. Settle measures elapsed time from the same start, excluding the final GPU wait. First MB counts UI-thread Rust allocation requests during frame one, including full reallocation sizes. Live MB is the change in process-wide live Rust allocations from after loading the text to GPU idle. Both use decimal MB and exclude native allocations.

| Draft | Path | Build | Frame one | First edit | Edit callback | Settle | Max callback | First MB | Live MB |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Composer | eager | 0.309 | 2.934 | 3.341 | 0.337 | 3.342 | 4.215 | 1.191 | 0.978 |
| Composer | direct | 0.489 | 3.344 | 3.711 | 0.358 | 3.713 | 3.484 | 1.191 | 0.978 |
| Composer | pool | 0.444 | 3.211 | 3.596 | 0.375 | 3.598 | 3.219 | 1.191 | 0.978 |
| 64 KiB | eager | 1.131 | 4.498 | 6.565 | 1.922 | 6.566 | 6.634 | 2.333 | 2.387 |
| 64 KiB | direct | 1.071 | 4.084 | 5.825 | 1.732 | 5.826 | 4.366 | 2.333 | 2.321 |
| 64 KiB | pool | 1.201 | 3.792 | 5.904 | 1.883 | 5.906 | 4.395 | 2.333 | 2.321 |
| 1k | eager | 18.723 | 25.706 | 26.177 | 0.367 | 26.178 | 69.060 | 3.111 | 2.915 |
| 1k | direct | 0.738 | 5.539 | 9.015 | 3.402 | 22.615 | 6.294 | 0.805 | 2.896 |
| 1k | pool | 0.736 | 5.840 | 6.325 | 0.408 | 20.970 | 15.723 | 0.916 | 2.898 |
| 10k | eager | 169.297 | 174.720 | 175.378 | 0.563 | 175.380 | 483.707 | 26.592 | 23.289 |
| 10k | direct | 1.066 | 5.758 | 8.378 | 2.757 | 172.425 | 23.739 | 1.546 | 22.282 |
| 10k | pool | 1.045 | 5.809 | 6.316 | 0.497 | 180.259 | 6.336 | 1.661 | 22.284 |
| 50k | eager | 822.359 | 826.857 | 827.560 | 0.752 | 827.561 | 2414.761 | 126.364 | 113.820 |
| 50k | direct | 1.929 | 6.902 | 10.666 | 3.392 | 842.117 | 59.528 | 4.781 | 108.651 |
| 50k | pool | 1.787 | 6.837 | 7.490 | 0.544 | 881.661 | 13.527 | 4.896 | 108.651 |

Each 50k pool run shaped eight paragraphs on frame one and one more on edit. The worker measured 49,993 paragraphs and the UI accepted all of them. Snapshots peaked at 65,535 bytes and 1,024 paragraphs. The slowest post-edit callback took 0.809 ms. A single long paragraph still requires shaping as a unit.

## Replacing a settled 50k draft

Repeat the pool test at the middle position. After GPU idle, call `set_text` and render one frame. Verify text and selection, then wait for the old table to retire. Callback excludes `set_text`. Full spans `set_text` through retirement. Handoffs count runs with retirement still active when the callback returned. Each cell compares `53692f7e` to `8dbbd97a`, three runs per revision and input, 18 fresh processes total.

| New text | Median callback ms | Median full ms | Handoffs |
|---|---:|---:|---:|
| `replacement` | 0.343 to 0.302 | 16.359 to 14.818 | 3/3 to 3/3 |
| `replacement\n` | 16.160 to 0.542 | 16.484 to 18.657 | 0/3 to 3/3 |
| Empty | 16.365 to 0.182 | 16.374 to 13.845 | 0/3 to 3/3 |

Preserving only the final empty paragraph forced the UI to free every other row. The fix retires the whole table when no original bytes remain untouched. Disposal still costs time and falls back to the UI if the retirement slot is busy or no worker exists.

These are offscreen measurements under substantial shared load on Apple silicon. They do not measure display latency or establish a frame-time guarantee. Raw samples are in `matrix-8dbbd97a.csv` and `replacement-8dbbd97a.csv`.
