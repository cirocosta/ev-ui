# Native Metal scene swap

One instrumented macOS release run at
`20afe9a800faacb4bcc468f3b63b7a9676111dd6` used a 480 x 400 point AppKit
window at 2x scale and a reported refresh interval of 16,667,583 ns.
One-minute system load was 9.17 at launch. The probe supplied synthetic
scroll events to its own driver. It issued no system input and read no
desktop pixels or user data.

A worker prepared two grids of 100,000 one-instance retained chunks each.
The app drew the visible part, moved by four logical pixels per callback,
swapped grids at screen serial 54, and handed the first grid to a worker
to release even cells then odd cells. That drop took 1.296917 ms wall
time. Both grids plus UI occupied four 65,536-instance blocks before the
swap. Peak block count stayed at four.

## Observations

All 74 measured submissions reached the display. Serials 29 through 53
showed the first scene, and 54 through 102 showed the second. The 73
intervals between consecutive drawable presentations had a median of
16.667875 ms and a maximum of 16.668042 ms. The interval from the last
old frame to the first new frame was 16.667833 ms.

| Screen serial | Presented time (ns) | Foreground ranges | Collect CPU (ns) | Wait (ns) | Under lock (ns) |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 53 | 825284538606209 | 0 | 750 | 0 | 542 |
| 54 | 825284555274042 | 0 | 625 | 333 | 42 |
| 55 | 825284571941875 | 256 | 10417 | 0 | 6709 |
| 56 | 825284588609792 | 256 | 5833 | 0 | 3375 |
| 57 | 825284605277792 | 0 | 459 | 0 | 208 |

The release crossed two serials. Each callback that observed a newly
eligible batch reclaimed 256 ranges. The largest eligible backlog after
foreground collection was 77,411. The parked worker reclaimed 99,490
ranges. The totals include the 100,000 grid ranges and two other UI
ranges. At serial 57 pending instances reached zero. Worker uploads
needed no growth assistance in this run. A separate forced-growth test
holds the parked worker and requests a full block.

## Evidence

- `trace.csv` records one row per native display callback. The measured
  phases are `before` and `after`. They have no capture readbacks.
  `presented_ns` comes from `MetalPresenter::presented_at(screen_serial)`
  via Metal drawable `presentedTime`. A zero indicates no confirmed
  timestamp. Two startup rows, one intro row and the last cleanup row
  had no confirmed timestamp. All are outside the measured phases.
- `collect_cpu_ns` is a per-callback delta of calling-thread CPU time
  measured with `CLOCK_THREAD_CPUTIME_ID` around `collect_released`,
  including the wake. This scratch instrumentation adds measurement
  overhead. The tracked source was restored and verified byte for byte.
  `lock_wait_ns` and `collect_wall_locked_ns` are separate wall times.
  Counts include all arena users. The worker can advance between
  sampling the counters and sampling live and pending instances.
- `native-swap-20afe9a.mp4` uses eight selected app frames at illustrative
  speed. Their screen serials are 5, 10, 15, 20, 105, 110, 115 and 120.
  Each has a positive presentation timestamp. `Ui::capture` rendered
  the same scene separately to a private texture during the intro and
  outro. The clip labels the serial and scroll offset of each scene.
- Local scratch files next to this directory hold the probe
  (`native-swap.rs`), temporary instrumentation (`native-probe.patch`),
  active-console check (`unlocked.swift`) and clip encoder
  (`native-clip.swift`).

The run exercised one synthetic swap at this display rate. It cannot
establish timing at other refresh rates or across all applications.
