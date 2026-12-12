# When 60 FPS still feels a frame behind

A queue can add one refresh of latency without changing throughput.
Both sides presented 299 distinct timestamps in each five-second run.
The traces show wall time inside real render calls, including time
blocked in `nextDrawable`. The display track records confirmed presentation
times independently.

| Trigger | Median render before / after | Median drawable wait before / after | p95 dispatch to screen before / after |
| --- | ---: | ---: | ---: |
| Miss once | 16.621 / 0.328 ms | 16.554 / 0.284 ms | 49.061 / 32.826 ms |
| Wake from idle | 16.621 / 0.387 ms | 16.553 / 0.323 ms | 49.050 / 32.821 ms |

These rollups use frames dispatched after the trigger. They exclude
one deliberate wait and include the recovery. No post-trigger frames
dropped, went unsubmitted or lacked feedback. These short captures
illustrate the transition. Use a full minute to check sustained pacing.

## A missed target

| Before | After |
| --- | --- |
| [![Continuous waits](before.png)](before.png) | [![One recovery](profile.png)](profile.png) |

In the selected 375 ms the UI thread spent 282.92 ms acquiring drawables
before the fix and 18.34 ms after. The first long orange block is enough
to detect a backlog. The following tick keeps demand pending while the
display catches up.

## New demand after an immediate draw

| Before | After |
| --- | --- |
| [![Extra immediate](wake-before.png)](wake-before.png) | [![Wake on the next refresh](wake-after.png)](wake-after.png) |

The host delivered actual data wakes 146 and 118 microseconds after
the immediate dispatch, before its target in both cases. The rendering
cost in the selected 375 ms fell from 243.09 to 8.35 ms.

## Inspect the captures

Use the `profiler` example from the profiler-workbench branch at
`31f51c6a843034f06d3ecbe0c84fea3b0b97af94` or its successor.
Open the JSON files directly. The time window is in milliseconds.
The full recordings include the lead-in and final drain.

```sh
profiler load miss-after.json --compare miss-before.json --track 1 --baseline-track 1 --timeline --range-ms 430..805
profiler load idle-after.json --compare idle-before.json --track 1 --baseline-track 1 --timeline --range-ms 430..805
profiler load miss-after.json --track 2 --timeline
```

## Conditions

Apple M6, macOS, 60 Hz, 2x scale, two drawables, default frame lead.
Rust release with `perf`. Both runs used the same 244 by 126 point
click-through, non-key, floating test window and the same pacing example
and trace writer from `4937d4c26774c009e9713998c7704b53e16a4268`.
Before uses `f9f5d9a52f3e84e0694c6deee97cfe6e2c4fb746` with that
exporter. After uses `4937d4c26774c009e9713998c7704b53e16a4268`.
One-minute load at launch ranged from 15.13 to 19.22. This measures
frame dispatch through scanout feedback, excluding waiting for delivery
of input. It does not measure CPU utilization. The trace format contains
only fixed event names and relative timings.
