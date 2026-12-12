# Long-draft resize on d74c41b0

The first submission used the previous line breaks on all 48 width changes. The next submission placed the caret and wrapped every visible paragraph at the new width in all 48 cases. Metal reported a positive presentation time for 47 initial submissions and 16 corrected submissions. Including subsequent draws at the same width, 27 changes had a confirmed correction before the next resize. The other 21 remain unconfirmed.

The integrated checkout was `d74c41b06fb4622620cb301a40e72d769ef07e95`, tree `14f85ca6a07647847633f45c291c1cf6bdc72e41`, combining `33dd683c` and `0defef1d`. All tests below used optimized builds on arm64 macOS 27.2.1 with CoreText and Metal. This is one scripted native run in a shared environment.

## Native width changes

A nonactivating AppKit window ignored mouse events. A local timer changed its size without moving the pointer or sending system input. The field stayed focused within the application. The window stayed non-key. Each case used a prewarmed eight-line field, 18 pt text on 23 pt lines, and 12 viewport width changes alternating 480 and 560 pt. The first three cases used numbered 63-byte ASCII paragraphs followed by one newline each, including a final empty paragraph. The fourth used one 65,536-byte paragraph. The insertion byte near the end stayed constant per case. The probe reset caret blink before each request and held the target for 125 ms after correcting it. No screen capture or pixel readback ran between submissions.

On the 24 narrower first draws the old caret x fell outside the new clip. Metal reported 23 of them. On all 24 wider first draws the old x stayed in the clip and Metal reported all 24. Corrected draws matched an independent full wrap of the shaped paragraph, retained the same insertion byte at y = 161 pt relative to the viewport, and contained a snapped, in-clip caret instance. Every visible paragraph and the caret paragraph had the target width. The probe checked these conditions in the application paint callback and tagged the first matching submission serial. These checks describe submitted geometry. They do not observe screen pixels.

| Draft | First positive / zero / absent | Corrected positive / zero / absent | Paired positives | Any confirmed correction | Unconfirmed |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1k paragraphs | 11 / 1 / 0 | 4 / 8 / 0 | 3 | 4 | 8 |
| 10k paragraphs | 12 / 0 / 0 | 4 / 8 / 0 | 4 | 7 | 5 |
| 50k paragraphs | 12 / 0 / 0 | 3 / 9 / 0 | 3 | 10 | 2 |
| 64 KiB paragraph | 12 / 0 / 0 | 5 / 7 / 0 | 5 | 6 | 6 |
| Total | 47 / 1 / 0 | 16 / 32 / 0 | 15 | 27 | 21 |

The probe preallocated 8,192 serial slots and saved each draw's raw `presentedTime` bits plus callback arrival time from the existing Metal presentation handler. It kept every slot through the final 751 ms drain. Of 381 submissions, all completed on the GPU. There were 136 positive timestamps, 244 callbacks with exactly zero, one absent callback on the final hold draw (serial 381), and no invalid timestamps, duplicate slots or overflow. Of the 244 explicit zero callbacks, 243 had a later serial with positive presentation time. [Apple documents a zero timestamp when the drawable has not been presented or its frame was dropped](https://developer.apple.com/documentation/metal/mtldrawable/presentedtime?language=objc). Zero cannot prove the reason or establish a presentation interval. All 32 first corrected submissions with zero timestamps changed the expected caret position relative to the first submission.

## Timing

Values are milliseconds using nearest-rank percentiles. Submission times are wall-clock observations taken when the driver's frame call returned. Presentation times are positive Metal timestamps only. The small number of paired receipts limits conclusions about presentation tails. A later corrected receipt is counted separately and never fills a missing pair.

| Interval | n | p50 | p95 | p99 | Worst |
| --- | ---: | ---: | ---: | ---: | ---: |
| Request to resize event | 48 | 1.832 | 2.568 | 2.639 | 2.639 |
| Resize event to corrected submission | 48 | 20.985 | 22.395 | 22.835 | 22.835 |
| Request to corrected submission | 48 | 22.391 | 24.201 | 24.569 | 24.569 |
| First to corrected submission | 48 | 16.346 | 17.085 | 17.429 | 17.429 |
| First to corrected presentation, both reported | 15 | 16.668 | 16.668 | 16.668 | 16.668 |
| Request to first corrected serial's presentation | 16 | 54.042 | 55.133 | 55.133 | 55.133 |
| Request to earliest confirmed correction, including later draws | 27 | 54.541 | 137.668 | 170.669 | 170.669 |
| Between consecutive positive receipts at the same request | 79 | 16.668 | 66.671 | 133.342 | 133.342 |
| Between positive receipts on adjacent serials at the same request | 64 | 16.668 | 16.668 | 16.668 | 16.668 |
| First frame driver call | 48 | 1.099 | 5.120 | 5.738 | 5.738 |
| Corrected frame driver call | 48 | 1.463 | 2.270 | 2.359 | 2.359 |
| Corrected frame build | 48 | 0.243 | 0.639 | 0.683 | 0.683 |
| Corrected frame paint | 48 | 0.045 | 0.099 | 0.110 | 0.110 |
| Corrected frame render | 48 | 1.136 | 1.850 | 1.915 | 1.915 |

| Draft | First to corrected submission p50 / p95 / p99 / worst, ms | Worst corrected wraps | Worst corrected shapes | Peak allocation calls | Peak requested bytes |
| --- | --- | ---: | ---: | ---: | ---: |
| 1k paragraphs | 10.211 / 16.707 / 16.707 / 16.707 | 264 | 0 | 12 | 5,252 |
| 10k paragraphs | 16.913 / 17.429 / 17.429 / 17.429 | 260 | 0 | 12 | 5,252 |
| 50k paragraphs | 16.749 / 17.085 / 17.085 / 17.085 | 260 | 0 | 11 | 5,252 |
| 64 KiB paragraph | 10.457 / 16.797 / 16.797 / 16.797 | 1 | 0 | 4 | 57,714 |

Each row represents 12 changes. The p95 and p99 equal the maximum at this sample size. Allocation columns count Rust allocator activity in the driver call for the corrected frame, excluding native framework allocations and retained memory. The interval rows exclude cross-request idle gaps and warmup draws. These scheduled changes do not measure sustained drag FPS.

## Cold field layout

One separate offscreen Metal run per case measured a new field's first scripted frame at 560 pt, then unpaced draws until no frame was requested, followed by a GPU idle wait. The renderer, text, insertion point and reference geometry were prepared before timing. First-frame duration covers the measured driver call. Elapsed-to-correct and elapsed-to-settled include the measuring harness around those calls. No presentation timestamps exist for offscreen frames.

| Draft | First build, ms | First frame, ms | First correct, ms | Settled submission, ms | GPU idle, ms | Frames | First frame allocation calls / bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1k paragraphs | 14.967 | 23.573 | 24.328 | 24.879 | 26.856 | 5 | 7,447 / 4,971,751 |
| 10k paragraphs | 142.207 | 143.663 | 143.869 | 149.348 | 153.544 | 41 | 70,526 / 28,520,078 |
| 50k paragraphs | 696.065 | 698.189 | 698.561 | 722.676 | 733.119 | 197 | 350,770 / 127,199,319 |
| 64 KiB paragraph | 0.913 | 2.056 | 2.360 | 2.360 | 3.909 | 2 | 276 / 2,711,787 |

The first correct geometry appeared on draw two in each case. The first draw synchronously shaped every hard paragraph. The cold totals exclude application launch, field assignment, and any display pacing.

## Data

- `size-native-d74c41b0-widths.csv` contains each request, event, first and corrected serial, submission times and reported display times.
- `size-native-d74c41b0-draws.csv` contains every draw. Join on serial to distinguish an explicit zero from a missing callback. Request id 0 identifies warmup and transition draws. A case value of 1 is the single 64 KiB paragraph. The `actual` column records a caret instance inside its clip. The `refined` column requires that instance, expected caret and target wraps, independent of outstanding offscreen work.
- `size-cold-d74c41b0.csv` contains each unpaced cold draw. The `correct` flag includes a visible caret, so a later blink can change it even after geometry settles. The `pending` column tracks outstanding rewrap work.
- All CSV times and phase durations are in nanoseconds except `raw_seconds_bits`, the IEEE 754 bits of the original presentation timestamp in seconds. Coordinates are logical points.
