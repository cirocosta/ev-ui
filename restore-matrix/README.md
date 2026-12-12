# Cold draft restore at `3d3c4115`

A 50,000-line draft took a median 4.41 ms to accept the first scripted edit, down from 506.74 ms. The background worker finished the remaining paragraphs in the same run. A 10,000-line draft became editable earlier but finished later.

## Results

Each cell compares eager layout at `371d103c` with one worker at `3d3c4115`. Values are milliseconds. The first edit includes the first frame and the next callback. The maximum covers any callback in each group. Settlement includes callbacks and waiting for the remaining paragraphs.

| Input | First frame, median | First edit, median | Settle, median | Longest callback |
|---|---:|---:|---:|---:|
| 38-byte composer | 2.044 / 1.951 | 2.305 / 2.187 | 2.306 / 2.188 | 2.232 / 2.218 |
| 64 KiB paragraph | 3.646 / 3.240 | 4.824 / 4.372 | 4.825 / 4.373 | 3.709 / 3.517 |
| 1k lines | 16.532 / 3.321 | 16.783 / 3.585 | 16.784 / 12.025 | 30.180 / 3.783 |
| 10k lines | 118.919 / 3.513 | 119.264 / 3.770 | 119.266 / 126.001 | 130.990 / 3.766 |
| 50k lines | 506.463 / 4.149 | 506.736 / 4.413 | 506.738 / 498.016 | 608.934 / 4.891 |

At 50k, median first-frame UI allocation requests fell from 126.37 to 4.90 MB. Live Rust allocations at settlement fell from 113.82 to 108.65 MB. The one-worker runs used up to 50 snapshots, each at most 65,535 bytes and 1,024 rows. The busiest callback adopted 1,024 rows. None of these runs discarded measured rows. Separate tests cover cancellation and stale work.

## Reproduce

Use optimized Rust, the scripted host, CoreText and offscreen Metal. Configure 18 pt type, 23 pt lines and a 560 × 184 pt viewport at 2x. Generate numbered lines with `{:05}   Wind moved through the cedar trees along the lakeshore.\n`, starting at one. Set the saved selection at byte zero, `len / 2 + 43`, `len - 2` or the empty final paragraph. Use only the end for the two small controls.

In a fresh process, draw once and check the visible geometry against an independent shape. Insert `!` on the next frame. Verify the insertion, selection and caret as worker results arrive. Service requests and wakeups with a 40 µs idle wait until all preparation is complete. Time from after loading the text to settlement before the final GPU wait. Live bytes use a process-wide counting allocator after GPU idle, relative to the loaded draft. Native allocations are excluded.

Rotate the order of eager, direct and pool across three repetitions. Direct uses the same new code with no worker. It accepted the 50k edit in a median 5.46 ms. [All 126 observations](matrix.csv) include work remaining at first paint, callback phases, allocation bytes and adoption counts. [Grouped by caret position](positions.csv).

These are scripted offscreen measurements on Apple M6 under shared load. They do not establish input-to-display latency. Individual hard lines over the 64 KiB worker limit may still require a long synchronous shape.
