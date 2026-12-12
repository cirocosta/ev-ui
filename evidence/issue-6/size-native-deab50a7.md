# Long-draft resize on deab50a7

All 96 first submissions had correct viewport and caret geometry. Metal confirmed presentation of 87 first submissions. Seven more requests had a later confirmed draw with matching geometry before the next resize. Request 37 in each run had no confirmed matching presentation. Both runs failed the requirement for a positive timestamp on every first submission.

Revision `deab50a7c6b48355ac8a20056ec3d4e904f47f13` combines `1bceda78` and `f60344d6`. The same optimized arm64 binary ran twice on macOS 27.2.1 with CoreText and Metal. Each run alternated 480 and 560 pt viewports 12 times per prewarmed draft. The eight-line field sat in a full-width column. A timer held the size for 125 ms after a correct submission. The window stayed non-key. No system input, desktop capture or timed readback was used. One-minute load averages went from 11.47 to 11.77 and from 8.00 to 7.84 on a shared machine.

| Run | Correct first | First positive | Explicit zero on first, by request id | Any matching positive |
| --- | ---: | ---: | --- | ---: |
| 1 | 48/48 | 43/48 | 8, 11, 13, 25, 37 | 47/48 |
| 2 | 48/48 | 44/48 | 4, 13, 25, 37 | 47/48 |

Each first serial equals the first correct serial. The paint callback checked the visible and caret paragraph widths, the insertion byte, caret x against a full reference wrap, y at 161 pt and actual snapped caret placement in the clip. No first draw reshaped a paragraph. Peak wraps were 264, 260, 260 and 1 for the 1k, 10k, 50k and single 64 KiB cases. Separately, all eight offscreen first images matched their next two draws and the corresponding full-image SHA256 on `1bceda78`.

## Timing

Nearest-rank milliseconds across both runs. A zero callback supplies no display time. The two presentation rows report their own observed sample counts. All 96 requests remain in the coverage totals.

| Interval | n | p50 | p95 | p99 | Worst |
| --- | ---: | ---: | ---: | ---: | ---: |
| Request to first correct submission | 96 | 1.428 | 6.674 | 6.958 | 6.958 |
| Driver frame call | 96 | 0.630 | 0.998 | 1.085 | 1.085 |
| Request to presentation of first submission | 87 | 35.592 | 38.526 | 38.850 | 38.850 |
| Request to earliest confirmed matching draw | 94 | 35.592 | 38.665 | 38.901 | 38.901 |

## The two unconfirmed requests

Both were the first 64 KiB change to 480 pt. Serial 273 was correct. A subsequent same-size draw was skipped while feedback was pending. The zero callback arrived after the next width request. All times below are milliseconds from request 37.

| Run | Correct submission | Skipped draw began | Request 38 | Zero callback |
| --- | ---: | ---: | ---: | ---: |
| 1 | 1.317 | 126.851 | 138.762 | 139.613 |
| 2 | 1.174 | 126.220 | 137.284 | 137.931 |

All 44 Clock first draws and 43 of 52 Immediate first draws had positive timestamps. Programmatic `set_size` uses `Present::Now` for both kinds. This sweep has no transactional drag control and cannot identify the cause of a zero. Each run recorded 335 draw callbacks, 51 without a submission, 284 completed submissions, 57 positive timestamps and 227 explicit zeros across all stages. No callback was missing, duplicated or out of range.

The two width CSVs keep one row per request with the original serials and nanosecond timestamps. The file with `-r2` is run 2. Case 1 denotes the single 64 KiB paragraph. First and refined columns refer to the same submission and receipt here. A later matching draw never replaces a zero in these columns.
