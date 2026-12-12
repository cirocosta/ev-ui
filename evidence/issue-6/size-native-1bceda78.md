# Long-draft native resize on 1bceda78

All 48 scripted width changes produced correct visible line breaks and an in-clip caret on the first submission. Metal returned a positive presentation timestamp for every one of those 48 serials before the next width request. The p95 time from a programmatic resize request to reported presentation was 38.945 ms, with a worst of 40.392 ms.

This run used `1bceda789a0f4a4b69c9eb596b0edde8b251ef46`, tree `20f6508e63f4831ce19b848362f42512e860418a`, including the field painter from `0defef1d` and the new column layout and IME placement commits. Optimized build, arm64 macOS 27.2.1, CoreText and Metal. The machine had other work running. One-minute load averages were 5.40 before and 6.52 after the probe.

## What the first submission showed

The same test source and renderer instrumentation ran on `d74c41b0` and `1bceda78`. Each case had a prewarmed eight-line field in a full-width column with 18 pt text on 23 pt lines. A timer changed the AppKit window size 12 times per case, alternating viewport widths of 480 and 560 pt. The first three drafts contained numbered 63-byte ASCII paragraphs followed by one newline each, including a final empty paragraph. The fourth used a single 65,536-byte paragraph. Each request kept the insertion byte near the end, reset blink in the application, and held the new size for 125 ms after the first correct draw. The window stayed non-key, ignored mouse events and used an accessory host with no process activation. No system input, desktop capture or GPU readback ran during measurement.

The paint callback checked the target width of every visible paragraph and the caret paragraph. It compared the caret x to an independent full wrap of that paragraph and checked that the snapped caret instance lay in the current viewport clip. All cases retained the expected byte and y = 161 pt. Each recorded serial had the correct width, caret and clip on its first submission. All 24 narrower and 24 wider changes had positive presentation receipts. These checks pair submitted geometry with Metal's drawable timestamp. The probe does not inspect screen pixels.

| Draft | Insertion byte | Old first correct / total | New first correct / total | New positive / zero / absent | New request to reported presentation p50 / p95 / p99 / worst, ms |
| --- | ---: | ---: | ---: | ---: | --- |
| 1k paragraphs | 63,998 | 0 / 12 | 12 / 12 | 12 / 0 / 0 | 28.270 / 40.392 / 40.392 / 40.392 |
| 10k paragraphs | 639,998 | 0 / 12 | 12 / 12 | 12 / 0 / 0 | 37.899 / 38.643 / 38.643 / 38.643 |
| 50k paragraphs | 3,199,998 | 0 / 12 | 12 / 12 | 12 / 0 / 0 | 38.017 / 38.945 / 38.945 / 38.945 |
| 64 KiB paragraph | 65,535 | 0 / 12 | 12 / 12 | 12 / 0 / 0 | 28.383 / 39.277 / 39.277 / 39.277 |

On `d74c41b0` all initial submissions used old geometry. Metal confirmed 47 initial images, 16 of the next corrected images, and 27 changes with any corrected image including later draws. On `1bceda78` the first and corrected submission refer to the same drawable for each request. The two CSV columns identify one receipt per change. There is no extra correction frame and no first-to-correction presentation interval to estimate.

## Timing and work

Times are milliseconds. The table uses nearest-rank percentiles, so p99 equals the maximum for 48 samples. Submission times were taken after the driver frame call returned. The programmatic resize path used 36 Immediate and 12 Clock first submissions. Live dragging can follow a different host path. This test does not establish sustained resize FPS or measure a human drag.

| Interval | n | p50 | p95 | p99 | Worst |
| --- | ---: | ---: | ---: | ---: | ---: |
| Request to resize event | 48 | 0.569 | 0.625 | 0.751 | 0.751 |
| Resize event to correct submission | 48 | 5.371 | 6.329 | 7.845 | 7.845 |
| Request to correct submission | 48 | 5.924 | 6.917 | 8.333 | 8.333 |
| First to correct submission, same serial | 48 | 0 | 0 | 0 | 0 |
| Submission to reported presentation | 48 | 31.887 | 32.144 | 32.206 | 32.206 |
| Resize event to reported presentation | 48 | 37.289 | 38.357 | 39.904 | 39.904 |
| Request to reported presentation | 48 | 37.890 | 38.945 | 40.392 | 40.392 |
| Driver frame call | 48 | 0.989 | 6.318 | 7.841 | 7.841 |
| Build | 48 | 0.050 | 0.134 | 0.174 | 0.174 |
| Paint | 48 | 0.013 | 0.021 | 0.021 | 0.021 |
| Render | 48 | 0.907 | 6.233 | 7.768 | 7.768 |
| Between positive receipts within the same request | 9 | 16.668 | 16.668 | 16.668 | 16.668 |

| Draft | Driver call p50 / p95 / p99 / worst, ms | Peak wraps | Peak shapes | Peak allocation calls | Peak requested bytes |
| --- | --- | ---: | ---: | ---: | ---: |
| 1k paragraphs | 0.409 / 7.841 / 7.841 / 7.841 | 264 | 0 | 21 | 6,788 |
| 10k paragraphs | 0.989 / 5.962 / 5.962 / 5.962 | 260 | 0 | 13 | 5,348 |
| 50k paragraphs | 1.018 / 6.318 / 6.318 / 6.318 | 260 | 0 | 12 | 5,348 |
| 64 KiB paragraph | 0.489 / 6.911 / 6.911 / 6.911 | 1 | 0 | 5 | 57,810 |

Per-draft n = 12. Allocation counts are from the Rust allocator in the driver call. They exclude native framework allocation and do not measure retained memory. The same work bounds apply to each first correct frame. Build and paint are only part of wall-clock latency. The old case used two distinct submissions with different timing characteristics, and load varied between runs.

## Receipt coverage

The probe reserved 8,192 slots by submission serial and recorded raw Metal timestamp bits and callback arrival times. No slots overflowed or received duplicate callbacks. All 332 submissions completed on the GPU. The window remained unfocused. The probe kept slots through a 751 ms final drain.

| Stage | Positive | Explicit callback zero | Absent at timeout |
| --- | ---: | ---: | ---: |
| First draws at requested width | 48 | 0 | 0 |
| Later draws at the held width | 9 | 201 | 1 |
| Warmup and transitions | 4 | 69 | 0 |
| Whole sweep | 61 | 270 | 1 |

All 270 explicit zeros were followed by a higher serial with a positive timestamp. The final held-width draw, serial 332, had no callback before timeout. [Apple documents a zero timestamp when the drawable has not been presented or its frame was dropped](https://developer.apple.com/documentation/metal/mtldrawable/presentedtime?language=objc). These data do not establish why any particular zero occurred. The nine within-request intervals all came from the 1k case and had adjacent positive serials. Cross-request intervals include deliberate idle holds.

## Cold field layout, separate offscreen run

One unpaced scripted Metal run per case used a new field at 560 pt. Fixture construction, text assignment, reference wrapping and renderer startup preceded timing. Each new field established the target wraps in the first draw. The second draw showed the focused caret and wrapped zero paragraphs. First-frame duration measures the driver call. Elapsed-to-settled includes the timing harness. Offscreen frames have no display timestamps.

| Draft | First build, ms | First frame, ms | Settled with caret, ms | GPU idle, ms | Old to new total wraps | Old to new draw count |
| --- | ---: | ---: | ---: | ---: | --- | --- |
| 1k paragraphs | 9.893 | 13.006 | 13.732 | 14.753 | 2,002 to 1,001 | 5 to 2 |
| 10k paragraphs | 95.020 | 95.896 | 96.023 | 97.300 | 20,002 to 10,001 | 41 to 2 |
| 50k paragraphs | 468.916 | 469.946 | 470.061 | 471.599 | 100,002 to 50,001 | 197 to 2 |
| 64 KiB paragraph | 0.829 | 1.448 | 1.558 | 3.091 | 2 to 1 | 2 to 2 |

The initial build still shapes every hard paragraph. For 50k paragraphs that build took about 469 ms and the first frame requested 127,199,319 bytes in 350,770 Rust allocator calls. The work-count reduction removes a redundant wrap pass. The shared machine's varying load prevents attributing the timing difference to the patch from one run per case. Layouts with unresolved widths, including rows, fitted parents, floats and logical flows, retain a second-pass fallback. Very large paragraphs above 65,536 glyphs keep their previous complete geometry while rewrapping in slices.

## Data files

- `size-native-1bceda78-widths.csv` gives the 48 request ids, event and submission times and positive presentation timestamps. First and refined columns alias the same serial on this revision.
- `size-native-1bceda78-draws.csv` gives every submission, slot result and geometry checks. Request id 0 indicates warmup or transition draws. Case 1 denotes the single 64 KiB paragraph. `actual` checks the caret inside the clip and `refined` also requires current wraps and the expected caret. `pending` refers to outstanding offscreen work.
- `size-cold-1bceda78.csv` gives all eight offscreen cold draws. `correct` requires a visible, focused caret.
- CSV times and phase durations are nanoseconds except for `raw_seconds_bits`, the IEEE 754 bit pattern of the original presentation timestamp in seconds. Coordinates are logical points.
