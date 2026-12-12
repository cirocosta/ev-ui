# Foreground glyph readiness on offscreen Metal

**One wake restored the full label.** While a worker held the first glyph of "Worker glyph is ready", the foreground returned in 1356.666 us and kept the heading visible. The worker signaled 117.166 us after release. The next frame copied back the complete label at 1009.958 us after release. Exactly two frames ran in this controlled sequence, with no input or additional wake.

[Lossless APNG](glyph-readiness-offscreen-398e2054.apng) | [GIF preview](glyph-readiness-offscreen-398e2054.gif) | [Held](held.png) | [Ready](ready.png)

The scripted host rendered 640 x 192 pixels at 2x with CoreText. A channel held the worker for about 950 ms outside the frame callback so the change is visible. The clip uses the observed 0.961 s and 1.351 s dwell times, including a deliberate pause after the ready frame. The APNG round-tripped both frames without byte changes. The GIF uses a reduced palette.

5,366 pixels changed between held and ready. Both the ready frame and a warm replay matched an independently rendered reference byte for byte. The reference and ready BGRA SHA-256 is `5157827eb57d7032ee779b2674f31e985f710fcf58c3d0d03ee8c53b8052842c`.

## Inspect the two callbacks

![Reference, warm replay and foreground return in the first 8.5 ms](first.png)

![Foreground near the worker's release](wake.png)

![Lookup-only recording](lookup.png)

The images use the ev-ui profiler at [d003fba](https://github.com/cirocosta/ev-ui/tree/d003fbaabc5ac628b25f9d740bc6a982b320230b/crates/ev-ui/examples/profiler). Open the JSON files from this directory in the same viewer.

```sh
profiler load offscreen.chrome.json --timeline --track 1 --range-ms 0..8.5
profiler load wake.chrome.json --timeline --track 1
profiler load lookup.chrome.json --timeline --track 1
```

## Traces

- [Full sequence](offscreen.chrome.json) includes a fresh reference, warm replay, gate, and recovery.
- [Release through readback](wake.chrome.json) isolates the same wake and ready frame.
- [Lookup](lookup.chrome.json) is a separate run of cold and warm lookups. All 16,384 warm glyph hits, 4,096 warm shape hits and 4,096 ink bounds queries with a warm font recorded zero Rust allocations.
- [Capture data](capture.json) gives the measured clock intervals, frame counts and pixel hashes.

Chrome Trace timestamps use microseconds relative to each recording. The clock was CACurrentMediaTime. This is a single offscreen observation with a scripted dispatch and synchronous pixel readback. It excludes native event-loop scheduling, display presentation and user input latency.

## Lookup and worker contention

**High host load.** The harness downgraded timing failures to warnings. Use these figures as observations only. The load averages were 8.16 for atlas cases and 7.00 for clipping.

| Measured work per sample | n | p95 us | p99 us | Worst us | Alloc median | Max | Total |
|---|---:|---:|---:|---:|---:|---:|---:|
| Ordinary hit x 1,000 | 2,100 | 2.792 | 6.292 | 18.042 | 0 | 0 | 0 |
| Foreground hit x 1,000 | 2,100 | 3.208 | 3.375 | 12.250 | 0 | 0 | 0 |
| One cold 26 px CoreText glyph | 2,100 | 2.750 | 3.416 | 102.917 | 1 | 14 | 3,297 |
| Worker-held glyph x 1,000 | 2,100 | 4.666 | 5.166 | 11.291 | 0 | 0 | 0 |
| Register 128 distinct keys per window | 8,400 | 58.417 | 77.250 | 209.375 | 0 | 43 | 560 |
| Register 128 shared keys per window | 8,400 | 60.209 | 79.917 | 177.416 | 0 | 128 | 1,204 |
| Publish 128 unrelated glyphs | 2,100 | 58.792 | 93.500 | 223.500 | 128 | 141 | 269,689 |

Times cover each whole batch. The worker-held case repeatedly looks up one key while its producer is gated. The last three cases exercise four concurrent windows and a worker. [Atlas results](atlas.json) include the extra multithreaded case.

## Clipping probe

| Measured work per sample | n | p95 us | p99 us | Worst us | Alloc median | Max | Total |
|---|---:|---:|---:|---:|---:|---:|---:|
| 900 warm, no clip | 2,100 | 7.167 | 11.833 | 20.875 | 0 | 0 | 0 |
| 900 warm, full clip | 2,100 | 8.708 | 18.416 | 42.959 | 0 | 0 | 0 |
| 128 cold, no clip | 2,100 | 12.250 | 24.667 | 54.792 | 195 | 195 | 409,500 |
| 128 cold, full clip | 2,100 | 15.709 | 28.750 | 48.417 | 195 | 195 | 409,500 |
| 128 cold, 10 visible | 2,100 | 2.417 | 6.208 | 19.709 | 34 | 34 | 71,400 |

[Clipping results](clips.json) use FixedShaper on the same build. The `.before` cases disable clipping. A full clip covers the whole line. The partial clip admits ten of 128 CJK glyphs and asserts the remaining raster budget.

Each case ran seven rounds. The harness selects p95 from the round with the lowest p95. It pools p99, worst, and allocation statistics across all timed samples, excluding warmup. Allocations count the measured thread's Rust allocator only. They exclude native allocations by CoreText and Metal.

Apple M6, macOS 27.2.1, rustc 1.99.1, release build with all features.
The source tree was verified byte for byte before analysis.

- Tree `398e2054ea7c37d9e56158474cb2d69539843f28`
- Base `d003fbaabc5ac628b25f9d740bc6a982b320230b`
- Head `33aadc0f81abce2ca5ce724a713ac4186ec2c237`
