# Metal damage at 8fd42112 under lower load

Caret GPU p50 fell from 137-142 us to 17.6 us in both run orders.
CPU p50 rose by 0.33 and 0.38 us, with about 12.8k extra retired
instructions per frame. Hover also saved GPU time in both orders.
Large scroll results changed direction between runs, so this test does
not establish a fallback speedup. Forced steady CPU p95 rose in both
runs but stayed under 60 us.

Two additional pairs reused the same verified release binaries, Apple M6,
3024 x 1964 offscreen gallery, one warm-up and one timed round per process.
The first pair ran main then PR. The second ran PR then main. Both rows
show `46803f42` full -> `8fd42112` owned, with times in microseconds.
CPU time covers the UI frame through submission. GPU time comes from a
completed submission. The GPU wait is outside CPU timing.

| Scene | Pair | CPU p50 | CPU p95 | CPU kinst | GPU p50 | GPU p95 |
|---|---|---:|---:|---:|---:|---:|
| Caret | 1 | 9.21 -> 9.54 | 13.42 -> 10.54 | 157.4 -> 170.1 | 137.1 -> 17.6 | 456.1 -> 201.1 |
| Caret | 2 | 9.25 -> 9.62 | 10.33 -> 13.50 | 157.3 -> 170.1 | 141.7 -> 17.6 | 456.1 -> 243.2 |
| Hover | 1 | 12.21 -> 9.46 | 14.08 -> 10.08 | 165.8 -> 181.6 | 176.1 -> 27.0 | 486.8 -> 198.5 |
| Hover | 2 | 14.83 -> 22.00 | 82.92 -> 27.67 | 165.8 -> 181.6 | 442.5 -> 81.6 | 1779.0 -> 929.2 |
| Scroll | 1 | 14.67 -> 15.04 | 15.71 -> 16.42 | 209.3 -> 214.9 | 189.2 -> 181.0 | 578.2 -> 508.8 |
| Scroll | 2 | 16.29 -> 12.67 | 24.29 -> 17.08 | 209.4 -> 214.9 | 380.2 -> 449.7 | 827.6 -> 1443.5 |
| Forced steady | 1 | 11.21 -> 13.88 | 18.38 -> 20.54 | 137.6 -> 139.5 | 421.4 -> 420.9 | 1332.1 -> 1409.2 |
| Forced steady | 2 | 10.92 -> 9.29 | 12.71 -> 35.83 | 137.4 -> 139.7 | 180.5 -> 420.9 | 604.2 -> 1095.7 |

The one-minute load ranged from 3.89 to 4.14, below the harness threshold
of 6. Both PR processes passed all four CPU p95 budgets. Main exceeded
the 80 us hover budget once at 82.916 us in the second pair, returning 1.
All other process exit codes were zero. The other p95 budgets were 80 us
for caret, 120 us for scroll and 60 us for forced steady redraw.

Each binary produced 600 timed blinks, 600 scrolls, 1,200 hovers and 1,200
forced steady frames across both pairs. Every timed frame had a GPU
receipt. The counting allocator saw no Rust allocations on the UI thread.
The last-frame draw counts were 4 -> 5 for caret, 7 -> 8 for hover,
6 -> 6 for scroll and 3 -> 3 for forced steady. The extra draw clears
the damaged region. Instruction counts increased in all cases. These
offscreen measurements do not establish live-window FPS or input latency.

The six higher-load pairs, including all timing failures, remain in
`report.md`. No sample from that run was replaced.

### Per-process measurements

Each cell gives CPU p50/p95 in us, retired UI-thread instructions in
thousands, then GPU p50/p95 in us. An asterisk marks a CPU p95 miss.
Rows appear in execution order. The logs and JSON retain full precision.

| Pair | Renderer | Load | Exit | Caret | Hover | Scroll | Steady |
|---:|---|---:|---:|---|---|---|---|
| 1 | Main | 4.14 | 0 | 9.2/13.4, 157.4, 137.1/456.1 | 12.2/14.1, 165.8, 176.1/486.8 | 14.7/15.7, 209.3, 189.2/578.2 | 11.2/18.4, 137.6, 421.4/1332.1 |
| 1 | PR | 3.97 | 0 | 9.5/10.5, 170.1, 17.6/201.1 | 9.5/10.1, 181.6, 27.0/198.5 | 15.0/16.4, 214.9, 181.0/508.8 | 13.9/20.5, 139.5, 420.9/1409.2 |
| 2 | PR | 3.89 | 0 | 9.6/13.5, 170.1, 17.6/243.2 | 22.0/27.7, 181.6, 81.6/929.2 | 12.7/17.1, 214.9, 449.7/1443.5 | 9.3/35.8, 139.7, 420.9/1095.7 |
| 2 | Main | 3.89 | 1 | 9.2/10.3, 157.3, 141.7/456.1 | 14.8/82.9&#42;, 165.8, 442.5/1779.0 | 16.3/24.3, 209.4, 380.2/827.6 | 10.9/12.7, 137.4, 180.5/604.2 |

The source files follow the pattern `quiet-<pair>-<main|head>` with
the extensions `.json`, `.log` and `.exit`.
