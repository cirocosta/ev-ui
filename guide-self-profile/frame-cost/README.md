# Frame profile · Null

The p95 callback took **0.015 ms** (-0.000 ms vs before).
**Present** had the highest mean self time in the slowest 5% (4.77 us per callback vs 3.60 us overall).

## Callback duration (ms)

| Run | Callbacks | p50 | p95 | p99 | Max | >8.33 | >16.67 | Skipped | Failed |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Before | 2000 | 0.012 | 0.015 | 0.016 | 0.035 | 0 | 0 | 0 | 0 |
| After | 2000 | 0.011 | 0.015 | 0.015 | 0.028 | 0 | 0 | 0 | 0 |

Percentiles use nearest ranks across all callbacks, including skipped and failed presentations. Threshold columns count callbacks strictly over each duration. Callback time alone cannot establish display FPS or GPU time.

## Self time per callback (us)

Each run uses its slowest 5% of callbacks, rounded up. Ties favor the earlier frame number. The current slow group includes **100 of 2000** callbacks. Self time excludes measured children.

| Scope | Before all | Before slow | After all | After slow | Slow change |
| --- | ---: | ---: | ---: | ---: | ---: |
| Present | 3.84 | 5.16 | 3.60 | 4.77 | -0.39 |
| Analyze | 2.77 | 3.28 | 2.78 | 3.16 | -0.12 |
| Bars | 2.05 | 2.75 | 1.88 | 2.61 | -0.14 |
| Table | 1.23 | 1.54 | 1.15 | 1.54 | +0.00 |
| Flame | 1.02 | 1.34 | 0.95 | 1.28 | -0.06 |
| Header | 0.50 | 0.70 | 0.48 | 0.64 | -0.06 |
| Timeline | 0.38 | 0.49 | 0.36 | 0.48 | -0.01 |
| Footer | 0.31 | 0.43 | 0.29 | 0.39 | -0.04 |
| Frame | 0.15 | 0.23 | 0.14 | 0.26 | +0.03 |
| Paint | 0.17 | 0.23 | 0.16 | 0.20 | -0.03 |
| Build | 0.10 | 0.16 | 0.10 | 0.16 | +0.01 |
| Layout | 0.03 | 0.06 | 0.03 | 0.04 | -0.01 |
| Hash | 0.01 | 0.01 | 0.01 | 0.01 | +0.00 |

## Rust heap per callback

| Run | Set | Callbacks | Mean requests | Max requests | Mean bytes | Max bytes |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Before | All | 2000 | 0.00 | 0 | 0.00 | 0 |
| Before | Slow | 100 | 0.00 | 0 | 0.00 | 0 |
| After | All | 2000 | 0.00 | 0 | 0.00 | 0 |
| After | Slow | 100 | 0.00 | 0 | 0.00 | 0 |

[![Frame replay](profile.png)](profile.png)

Review labels, notes and screenshots for sensitive information before sharing.
