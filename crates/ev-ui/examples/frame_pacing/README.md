# Frame pacing on macOS

Build the release example, then run it on a visible display. Keep the
test window uncovered. Each run animates a single color and forces real
render calls with the toolkit's optional `perf` measurement hooks.

```sh
cargo build -p ev-ui --locked --release --features perf --example frame_pacing
cargo build -p ev-profiler --locked --release
target/release/examples/frame_pacing miss --trace miss.json --check
target/release/profiler load miss.json --track 3 --timeline
target/release/examples/frame_pacing idle --trace idle.json --check
target/release/examples/frame_pacing steady --seconds 10 --lead-us 4000 --drawables 2
```

Use a new trace path for each run. The first argument selects the trigger.

| Run | What happens once after warm-up |
| --- | --- |
| `steady` | Keep requesting a frame on each refresh. |
| `miss` | Sleep through a clock target before calling the driver. |
| `wake` | Pause, request an immediate frame and send data before its target. The immediate frame also requests another draw. |
| `idle` | Send the same wake with no outstanding request after the immediate frame. |

The probe checks that the trigger submitted and reached the display.
In `wake` and `idle`, the data must arrive in the same refresh.
`App::wake` changes the red channel while the animation varies blue.
The probe records the first build with the new color. It reports the
serial of the first displayed update and the elapsed time from entry
to the host wake handler until that presentation.
A later draw can show the update if the first drops. The separate
`--check` cadence test still rejects drops.

The probe counts distinct presentation timestamps in a fixed
window starting at the trigger. The longest gap includes both edges of
the window. Render and drawable acquisition medians and dispatch-to-screen
p95 use frames dispatched **after** the trigger. Display latency is measured
from the host's dispatch timestamp. It excludes time waiting for input
delivery. The probe lets feedback drain for 250 ms after demand stops.

The default duration is 60 seconds. Set `--seconds` between 2 and 60 for a
shorter run. The probe reserves 32,768 draws before recording, enough for
a minute at 480 Hz plus context. Overflow and feedback eviction fail the run.
The other options override the window's frame lead in microseconds and
its drawable count (2 or 3). A shorter lead buys time for input but leaves
less time for submission.

`--check` requires a stable refresh interval within 1%, a render median
under 1 ms and dispatch-to-screen p95 under 2.1 refreshes. It rejects
drops, missing feedback and unsubmitted draws after the trigger, and
allows two presentations of slack in the aggregate count for the deliberate
miss and measurement boundaries. It also checks every complete gap between
distinct display times. At a fixed refresh rate, a gap of 1.5 refreshes or
more fails. Only the gaps directly before and after the marked presentation
in `miss`, `wake` and `idle` get one additional refresh for the trigger
and recovery. A short run cannot establish sustained throughput.

The Chrome trace includes half a second of context before the trigger.
On the UI thread track, each draw's `frame` span holds its `build`,
`layout`, `hash` and `paint` phases, then `render`. Inspect `nextDrawable`
under `render` to see time blocked on the layer. The render span's
arguments count the draw calls, instances and bytes the call wrote. The
display track shows actual presentation intervals, including idle gaps.
The profiler marks intervals of at least 1.5 refreshes as
`long presentation gap`. These include deliberate pauses and gaps in
feedback. To see the ten longest gaps, each with the draw that ended it,
run `profiler load miss.json --summary`. The dispatch marker's
`target_ns` and `presented_ns` use the first dispatch as their origin.

On track 3, **Age at display**, look for runs of `Over budget` frames.
Each slice starts when a frame reached the display and ends at the next
presentation. Its color says whether the frame was already 2.1 refreshes
old at the start of that slice. Its width shows how long it stayed visible.
A steady display cadence can hide a queue of old frames. Missing receipts,
duplicate times and unknown refresh intervals leave blanks. Select track 1
to see the render calls or track 2 to inspect presentation gaps.

These tracks measure elapsed time. They do not sample CPU usage. All file
output happens after collection.
