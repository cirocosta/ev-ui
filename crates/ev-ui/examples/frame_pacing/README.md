# Measure native macOS frame pacing

This example animates color in a real native window and records dispatch and presentation feedback. Keep the window uncovered, use a stable refresh rate and run a release build. The test measures programmed frame demand, not physical input delivery.

```sh
cargo build -p ev-ui --locked --release --features perf --example frame_pacing
cargo build -p ev-profiler --locked --release
target/release/examples/frame_pacing miss --trace miss.json --check
target/release/profiler load miss.json --track 3 --timeline
target/release/examples/frame_pacing idle --trace idle.json --check
target/release/examples/frame_pacing steady --seconds 10 --lead-us 4000 --drawables 2
```

Trace destinations must be new paths. The positional argument chooses the trigger after warm-up:

| Trigger | Behavior |
| --- | --- |
| `steady` | Continuous demand through each refresh |
| `miss` | Sleep through one target before dispatching the driver |
| `wake` | Pause, request an immediate draw, deliver data before its target; immediate draw also requests a next frame |
| `idle` | Same delivery, but no outstanding demand after the immediate draw |

The wake cases change the red channel while normal animation varies blue. The probe requires same-refresh delivery, tracks the first build containing the update and the first displayed serial containing it. It measures elapsed time from entry to the host wake handler, not from physical input. A later draw may show the update after an earlier drop; `--check` rejects the drop separately.

## Measurement window and gates

The default duration is 60 seconds (`--seconds` accepts 2–60). Capture reserves 32,768 draws before measurement and fails on overflow or receipt eviction. `--lead-us` overrides frame lead, and `--drawables` accepts 2 or 3. Shorter lead leaves less submission time but more opportunity for recent input. Feedback drains for 250 ms after demand stops.

The trigger starts a fixed measurement window. Presentation count deduplicates timestamps; longest gap includes both window edges. Render/acquisition medians and dispatch-to-display p95 use frames dispatched after the trigger, excluding input queue delay.

`--check` asserts:

- refresh interval stable to 1%; render median < 1 ms; dispatch-to-display p95 < 2.1 refresh intervals;
- no dropped, missing or unsubmitted post-trigger draws; aggregate count allows two presentations of slack for deliberate miss/boundaries;
- every complete display gap at fixed refresh is < 1.5 refreshes, except the gaps immediately before and after the marked trigger presentation in miss/wake/idle, which get one extra refresh.

A short run is not proof of a sustained frame-rate guarantee.

## Inspect the trace

The trace includes half a second before the trigger. UI-thread `frame` spans include build, layout, hash, paint and render. Under render, `nextDrawable` identifies time waiting for a layer drawable; counters include GPU call/instance/byte submission work. Display-track spans use actual presentation timestamps and include idle gaps. The inspector labels gaps ≥1.5 refreshes; these may include deliberate pauses or missing feedback. `target_ns` and `presented_ns` use the first dispatch's origin.

Track 3 (**Age at display**) uses each displayed frame's age at presentation to color a bar: over budget is already 2.1 refreshes old. Its width is time until the next presentation. Stable presentation frequency can still show old frames; unknown intervals, missing receipts and duplicate timestamps leave blanks. Track 1 shows render timing, track 2 presentation gaps. `profiler load miss.json --summary` lists the ten longest gaps with the draw ending each.

The experiment records elapsed timing, not sampled CPU activity. File output happens after collection. See [testing and performance](../../../../docs/05-testing-and-performance.md) for sampling attribution and other probes.
