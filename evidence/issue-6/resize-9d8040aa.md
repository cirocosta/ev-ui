# Draft resize on 9d8040aa

All 48 programmatic resizes produced correct first layouts. Metal confirmed each exact first serial before the next request or final drain. The first correct draw was also the earliest confirmed matching draw in every case.

Revision `9d8040aa8a6ac2c51382860d94aa0a6ee7ab7b2b`, tree `5f182b1e8cc9616bb7a2e00481508e53f7720af2`. The optimized probe used CoreText, Metal and the AppKit host on arm64 macOS 27.2.1. It alternated 480 and 560 pt viewports 12 times in each prewarmed eight-line field. The hold after first correct submission lasted 125 ms. The callback drain lasted 751 ms. The one-minute load average went from 13.39 to 13.42.

| Measurement in ms, nearest rank | n | p50 | p95 | Worst |
| --- | ---: | ---: | ---: | ---: |
| Request to first correct submission | 48 | 1.741 | 7.285 | 8.939 |
| Request to first positive presentation | 48 | 33.323 | 38.639 | 38.762 |
| Request to any matching positive presentation | 48 | 33.323 | 38.639 | 38.762 |

| Draft | Correct first | First positive | Any live positive | Peak first wraps |
| --- | ---: | ---: | ---: | ---: |
| 1k paragraphs | 12/12 | 12/12 | 12/12 | 264 |
| 10k paragraphs | 12/12 | 12/12 | 12/12 | 260 |
| 50k paragraphs | 12/12 | 12/12 | 12/12 | 260 |
| Single 64 KiB paragraph | 12/12 | 12/12 | 12/12 | 1 |

Each first submission matched the requested clip, visible and caret paragraph widths, insertion byte, independently wrapped caret x, y at 161 pt and painted caret in the viewport. None reshaped a paragraph. Request 37 submitted serial 273 at 1.298 ms and presented it at 21.220 ms. The first submissions included 31 immediate and 17 clock-driven frames.

All 284 submissions completed. Across all stages 236 callbacks had positive timestamps and 48 returned explicit zeros, including 27 during warmup and 21 during the hold. None were missing, invalid or duplicated. Another 50 frame calls skipped submission. The widths CSV keeps all requests. The draws CSV keeps all serials and skips. The joined CSV matches requests to exact receipts. Case 1 denotes the single paragraph. Times are nanoseconds except raw seconds encoded as bits. A zero supplies no presentation latency.

## Scope

One completed sweep used a floating, inactive accessory window that ignored mouse events. The 52 observations before each case and after each hold found zero overlapping on-screen rectangles. No desktop capture or timed readback ran. An earlier launch stopped on the input guard after two warmup draws and zero requests. The completed run restricted hover tracking to key windows. The probe never became key. Changes in placement and run conditions prevent attributing the improved receipts over previous revisions to a code change. This programmatic test cannot establish continuous live-drag smoothness or recovery from a dropped first drawable.

## Independent measurements

The offscreen sweep verified 48/48 first layouts. Each of eight first images matched its next two draws and the `1bceda78` reference pixel for pixel. The separate cold 50k first frame took 2,265 ms to establish the full layout. Offscreen rendering supplies no display timestamps.

The release benchmark used fixed text metrics and a null renderer. Each case ran five rounds of 300 samples. Load 12.75 exceeded the harness warning threshold of 6. Timing failures would be warnings under these conditions.

| CPU benchmark | Best-round p95, ms | Pooled p99, ms | Worst, ms |
| --- | ---: | ---: | ---: |
| Type in one 64 KiB paragraph | 1.628 | 2.561 | 3.650 |
| Type in 64 KiB split over 1,024 paragraphs | 0.014 | 0.038 | 0.091 |
| Resize one 64 KiB paragraph | 0.159 | 0.337 | 4.323 |
| Resize 50k paragraphs | 0.082 | 0.198 | 0.729 |

No typing sample exceeded 8.333 ms. Steady fields allocated nothing. Earlier runs had larger outliers, so these measurements do not set a latency bound.
