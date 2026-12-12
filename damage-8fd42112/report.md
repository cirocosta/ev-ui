# Metal damage at 8fd42112

## PR summary

The owned target reduced GPU p50 and p95 for caret and hover in every pair.
The cost was more work on the UI thread. Median instructions rose 7.9% for
caret, 9.4% for hover, 2.6% for a large scroll and 1.5% for forced steady
redraw. The large scroll kept six draws and essentially the same median
GPU time. Live drawables still redraw in full.

With `EV_DRAW_VERIFY_DAMAGE=1` at `8fd42112`, 42 selected library tests,
15 pixel tests and five presentation tests passed. The two-queue test
rejected a pending writer, checked the first full frame after handoff and
then verified partial redraw on the new queue. The pixel oracle compared
the partial frame with a full pass using the same command buffer.

Six alternating release pairs on an Apple M6, `46803f42` full -> `8fd42112`
owned, using the same gallery at 3024 x 1964. Each value is the median of
the six process statistics. Times are microseconds. Instructions are
thousands retired per UI frame. Draw calls refer to the last frame.

| Scene | CPU p50 | CPU p95 | CPU kinst | GPU p50 | GPU p95 | Draw calls |
|---|---:|---:|---:|---:|---:|---:|
| Caret | 14.1 -> 14.0 | 22.1 -> 41.6 | 158.0 -> 170.4 | 455.5 -> 59.4 | 940.2 -> 285.0 | 4 -> 5 |
| Hover | 19.0 -> 13.9 | 60.0 -> 23.6 | 166.4 -> 182.1 | 441.1 -> 91.8 | 1134.2 -> 369.1 | 7 -> 8 |
| Scroll | 20.2 -> 17.8 | 33.6 -> 30.3 | 210.0 -> 215.5 | 449.1 -> 448.7 | 1198.4 -> 898.3 | 6 -> 6 |
| Forced steady | 14.9 -> 13.2 | 27.1 -> 22.6 | 137.9 -> 140.0 | 421.0 -> 420.9 | 1122.4 -> 929.5 | 3 -> 3 |

All 12 processes warned about load (6.11 to 49.88, threshold 6). Both
binaries exceeded CPU p95 budgets in pairs 1 and 2. Pairs 3 through 6
passed all four cases. Caret CPU p95 rose in three pairs and fell in
three. The wall times cannot establish a CPU speedup or rule out a
latency regression. All 21,600 timed frames had GPU receipts, zero
counted UI-thread Rust allocations and CPU samples below 8.333 ms.
The GPU wait falls outside CPU timing. This offscreen test measures
neither display FPS nor input-to-presentation latency.

## Reproduction and verification

- The merge tip is `8fd42112abff637de3f0e770a7eb1647fe44fc59`. Its
  second parent is `46803f42c47b82b7e628358ca46154112e10a21e`.
- macOS 27.2.1, Apple M6, Rust 1.99.1, one Cargo job, incremental
  compilation off, locked offline dependencies. The debug checks used
  all features and a single test thread. The library filter selected
  Metal tests and retained-span validation, leaving 178 other library
  tests out. No selected test was ignored or reported a missing device.
- The release build used the standard `perf_window` example and `perf`
  feature. The main control used main's actual draw and UI code with
  the PR's `perf_window.rs` as its sole source substitution. That makes
  the caret case and GPU receipt accounting identical. Comparison of
  the rustc commands verified identical flags and dependencies after
  normalizing diagnostic and artifact paths. The executables contained
  the expected shader bytes. Only the PR binary contained `clear_vertex`.
- One warm-up and one timed round per case per fresh process. Case order
  was steady, scroll, hover, caret. Each side sampled 300 scrolls,
  300 blinks, 600 hovers and 600 forced steady redraws per pair. CPU
  time spans the scripted driver frame through submission. GPU time
  comes from the completed submission before the next sample.
- The last-frame instance counts matched in every pair. Caret had
  4,194, hover had 4,542, scroll had 4,541 and steady had 4,285.
  The extra draw is the scissored clear. The fixture reports a draw
  count for the last frame only.
- The runner kept the nonzero exit codes. The first main invocation
  exceeded all four limits and stopped the initial script. Its JSON and
  log remain the first observation. The remaining eleven invocations
  resumed in order with each process status retained.

### CPU p95 budgets

| Scene | Budget in us | Main processes over budget | PR processes over budget |
|---|---:|---:|---:|
| Caret | 80 | 1 / 6 | 1 / 6 |
| Hover | 80 | 2 / 6 | 0 / 6 |
| Scroll | 120 | 2 / 6 | 1 / 6 |
| Forced steady | 60 | 2 / 6 | 2 / 6 |

### Renderer creation

A separate release probe timed the public `MetalRenderer::new` call
including pipeline setup. Device acquisition, block, arena and atlas
setup, destruction and autorelease-pool draining stayed outside the
clock. It used 24 alternating fresh-process pairs with existing system
caches, before the external stress interval. The PR adds two clear
pipeline variants. This is the whole constructor cost. It cannot
isolate compilation of a cold shader or the cost of each pipeline.

| Scope | Samples per revision | Median us, main -> PR | Paired median difference us | Paired median extra instructions |
|---|---:|---:|---:|---:|
| First renderer per process | 24 | 3160.8 -> 3292.0 | +6.0 | 546k |
| Next ten per process | 240 | 292.0 -> 323.2 | +27.6 | 594k |

The paired result uses the median within each process for repeated
creation. The first renderer varied from 2.48 to 180.90 ms on main
and 2.54 to 12.44 ms on the PR. It took longer on the PR in 13 of
24 pairs. Repeated creation took longer in 18 pairs and retired more
instructions in all 24. The counting allocator saw three Rust allocations
per constructor on both sides at the median.

### Per-process measurements

Each cell gives CPU p50/p95 in us, retired UI-thread instructions in
thousands, then GPU p50/p95 in us. An asterisk marks a CPU p95 miss.
Rows appear in execution order. The logs and JSON retain full precision.

| Pair | Renderer | Load | Exit | Caret | Hover | Scroll | Steady |
|---:|---|---:|---:|---|---|---|---|
| 1 | Main | 49.88 | 1 | 105.3/468.1&#42;, 167.7, 455.7/1600.0 | 78.5/145.0&#42;, 166.7, 441.2/1252.7 | 93.4/190.1&#42;, 211.9, 449.1/951.7 | 32.7/130.0&#42;, 138.0, 421.0/1033.2 |
| 1 | PR | 36.01 | 1 | 16.5/73.6, 170.8, 59.4/242.1 | 14.5/25.9, 182.1, 91.5/322.4 | 52.6/175.2&#42;, 217.6, 448.1/847.2 | 55.7/112.4&#42;, 140.3, 421.0/1086.5 |
| 2 | PR | 27.13 | 1 | 21.3/95.1&#42;, 171.1, 59.4/327.9 | 31.8/66.6, 182.3, 92.1/418.3 | 38.2/104.8, 216.8, 449.2/1003.8 | 21.1/68.2&#42;, 140.1, 420.9/1030.3 |
| 2 | Main | 27.31 | 1 | 17.8/54.2, 158.0, 455.5/968.5 | 63.8/122.3&#42;, 166.6, 441.1/1102.5 | 74.5/133.3&#42;, 211.3, 450.8/1292.2 | 18.6/75.2&#42;, 138.0, 421.0/1122.7 |
| 3 | Main | 20.82 | 0 | 13.2/19.0, 158.0, 455.4/912.0 | 14.5/47.8, 166.4, 441.0/1166.0 | 16.7/25.8, 209.9, 449.1/1159.7 | 12.3/24.8, 137.9, 420.8/1122.1 |
| 3 | PR | 19.50 | 0 | 15.0/45.7, 170.4, 59.4/395.8 | 14.7/24.1, 182.1, 93.0/415.8 | 19.0/33.8, 215.7, 450.7/1195.1 | 14.5/26.4, 140.1, 421.0/830.2 |
| 4 | PR | 17.38 | 0 | 13.0/18.2, 170.4, 59.4/468.8 | 13.4/18.0, 182.1, 93.8/486.8 | 16.6/26.7, 215.4, 453.6/949.4 | 11.8/18.9, 140.0, 420.9/1028.7 |
| 4 | Main | 13.36 | 0 | 15.0/25.2, 158.0, 455.8/1143.6 | 17.8/72.2, 166.4, 441.1/977.9 | 16.5/31.3, 210.0, 452.3/1237.0 | 12.3/21.3, 137.9, 421.0/1148.2 |
| 5 | Main | 11.13 | 0 | 9.2/11.3, 157.7, 137.2/456.2 | 11.0/26.2, 166.2, 203.2/656.1 | 12.1/13.6, 209.7, 202.6/541.8 | 9.4/12.2, 137.7, 420.9/985.5 |
| 5 | PR | 8.91 | 0 | 9.9/37.4, 170.4, 17.6/217.9 | 9.5/10.6, 181.9, 27.2/226.3 | 15.0/16.2, 215.1, 188.9/520.0 | 11.3/13.4, 139.8, 212.1/761.8 |
| 6 | PR | 7.25 | 0 | 9.6/10.5, 170.4, 17.6/186.2 | 9.6/23.2, 181.9, 27.5/143.8 | 12.4/14.8, 215.2, 184.7/480.2 | 8.4/11.6, 139.8, 180.0/501.7 |
| 6 | Main | 6.11 | 0 | 9.2/10.8, 157.8, 141.3/440.4 | 20.2/44.9, 166.2, 440.0/1665.7 | 23.7/36.0, 209.8, 339.1/1286.9 | 17.5/29.4, 137.7, 421.6/1624.2 |

The source files follow the pattern `window-<pair>-<main|head>` with
the extensions `.json`, `.log` and `.exit`.
