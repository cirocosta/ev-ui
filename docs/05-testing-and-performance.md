# 5. Test and measure

Start with a promise you can observe: “Enter only submits the text before
it,” or “a wheel event moves the visible row without a long frame.” Test the
behavior first, then use the smallest tool that measures the right boundary.

| Question | Tool | What it can prove |
| --- | --- | --- |
| Did the right row receive input? | Scripted host and `NullPresenter` | State, input order, geometry and redraw demand without a display |
| What changed in render cost? | `make perf` on macOS | Headless CPU work and offscreen Metal work, not display cadence |
| When did the response to an event reach the screen? | Visible native window and presentation timestamps | Observed input-to-presentation latency and gaps between presented frames |
| Which code ran during the slow frames? | Time Profiler recording with `EV_UI_SIGNPOSTS=1`, on macOS | CPU samples per frame and phase, not presentation |

From the checkout:

```sh
cargo test --locked -p ev-ui --test ui todo_list
make check                # formatting, lints, rustdoc and tests
make native               # Linux on Xvfb or macOS visible and unlocked
make perf                 # headless cases plus Xvfb gallery or Metal
```

On Linux, install Xvfb, xauth, xrandr, xdotool, xclip, Mesa software OpenGL,
SDL2 and Python 3 with Pillow's XCB support. `make native` runs the
OpenGL pixel tests and a 60/120 Hz mode switch serially, then drives the release to-do example on
a private display. It checks the clipboard against another process and
checks visible window pixels before and after a click and resize.
Look in `target/x11/` for the PNGs. This verifies software rendering,
not hardware performance or physical presentation.

On Linux, `make perf` checks the headless CPU and allocation budgets,
then runs the release gallery on a private Xvfb display. To measure
the UI thread on your own X11 display, run the gallery directly.
The script checks idle redraws and counts UI allocations during steady
frames, scrolling and sidebar motion. Callback gaps refer to software timer
intervals. Render submit covers submission to the render worker.

```sh
cargo run --locked --release -p ev-ui --features linux-preview --example gallery -- --auto
```

The [to-do tests] use a scripted clock to queue multiple events in one
frame. Use the same style to check focus, overflow, or an input arriving
during a pending update. Pixels or a screenshot complement those state
assertions, not replace them.

## Profile cached frames on Linux

Use the [standalone ev-profiler](https://github.com/cirocosta/ev-profiler)
on your PATH. The workspace also builds an older tool named `profiler`.
For a user-space CPU recording, install gperftools (`libprofiler.so.0`),
Go and binutils. Build with debug information so `go tool pprof` can
resolve Rust functions against the exact executable that ran.

```sh
CARGO_PROFILE_RELEASE_DEBUG=1 cargo build --locked --release \
  -p ev-ui --features perf,linux-preview --example perf
mkdir -p target/profile
cp target/release/examples/perf target/profile/ui-symbols
EV_UI_BASELINE=target/ui-baseline.json LD_PRELOAD=libprofiler.so.0 \
  CPUPROFILE_FREQUENCY=500 CPUPROFILE=target/profile/rows.cpu \
  target/profile/ui-symbols ui.frame.rows_cached --rounds=80
go tool pprof -proto -output=target/profile/rows.pb.gz \
  target/profile/ui-symbols target/profile/rows.cpu
ev-profiler target/profile/rows.pb.gz
ev-profiler top target/profile/rows.pb.gz --focus sample --limit 10
ev-profiler tree target/profile/rows.pb.gz --min 5
```

Check the summary for unresolved addresses. The recording includes setup
and warmup. In the tree, look for the benchmark's `sample` stack before
using `--focus sample`, which matches names by substring. The weights
estimate CPU work across frames. To compare latency, rebuild without the
debug override and run the same cases without the sampler on both revisions.

```sh
cargo build --locked --release -p ev-ui --features perf,linux-preview --example perf
EV_UI_BASELINE=target/ui-baseline.json target/release/examples/perf \
  ui.frame.rows_cached ui.frame.big_cached ui.frame.cached ui.frame.steady --rounds=5
```

A steady list can reuse every part. Measure two changes separately.

```sh
EV_UI_BASELINE=target/ui-baseline.json target/release/examples/perf \
  ui.frame.rows_scroll ui.frame.rows_reorder --rounds=5
```

Both cases use 600 cached rows. The first scrolls six logical pixels per
frame and reverses every 20 frames. The second swaps adjacent rows near
the end of the list, outside the viewport. To profile either change,
replace `ui.frame.rows_cached` in the recording command with that case.

Check p95 and allocations alongside the final frame's counts. `cached`
counts nodes copied from the previous declaration. `emitted` counts
instances in rebuilt chunks. `submitted` counts instances sent to the
renderer, including retained ones. A scroll can submit thousands of
instances without emitting any. A jump can change which parts are
visible and require a new index list even when all parts are warm.

These cases use a null renderer. Run `make native` separately to check
Linux output pixels.

## Use a frame budget, not just an FPS average

```mermaid
flowchart LR
    A["Input timestamp"] --> B["App, layout and paint"]
    B --> C["Renderer submission"]
    C --> D["GPU / compositor"]
    D --> E["Presentation timestamp"]
```

For screenshots on Linux, add `--screenshot target/gallery` after
`--auto`. The GL thread reads the back buffer before swap only on
request. The UI thread receives the pixels in `App::captured` when
the worker returns. A frame over 64 MiB, such as an 8K window, still
shows but is not captured. `App::capture_failed` then gets the request's
tag instead, and prints on stderr unless the application overrides it.
Run timing comparisons without PNG encoding.

Run the gallery on a visible Mac to measure synthetic scroll latency.

```sh
cargo run --locked --release -p ev-ui --features perf --example gallery -- --latency
```

The [injector] sends timestamped wheel events to the native view, bypassing
physical input and WindowServer delivery. It measures the oldest routed
input to known presentation for input-bearing draws with feedback, not
one sample per injection. Post-warm injection attempts, input-bearing
frame attempts, known pairs and unobserved receipts are separate; frames
carrying warm input (including mixed batches) or no input do not enter
the input statistics. The drain waits for the final delivery attempt's
main-queue acknowledgement and the receipt window after the last input. Fixed late means more than 1.5 refresh
intervals behind the clock target, using each draw's interval. Median-relative
late means more than half that draw's refresh interval above the run's
median clock lag, not gaps between presentations. Immediate/resize estimates are excluded from both late
counts. A timed-out run is labelled explicitly and exits unsuccessfully.

Compare Release builds with the same workload and display settings.
At 60 Hz one interval is about 16.7 ms; at 120 Hz it is about 8.3 ms.
Report the worst presentation gap during motion as well as a percentile.
A fast draw call is not a presented frame. Missing feedback does not prove
either a drop or a successful presentation. Keep idle, startup, and active
movement in separate buckets.

For a recent regression, check where the time moved: app work and
allocations, drawable wait, GPU work, or presentation. Keep I/O and
unbounded preparation off the UI thread; measure the cost of adopting the
result as well as creating it.

## Give the samples to a frame

A time profile says which functions are hot, not which frame or phase a
sample fell in. On macOS the driver marks every frame it builds with
signpost intervals: `frame`, labelled `serial=N`, and inside it `build`,
`layout`, `hash`, `paint` and `render`, over the stretches that
`FrameStats::phases` times. They are off unless the process starts with
`EV_UI_SIGNPOSTS=1`. Record with the Time Profiler template and that
variable. The intervals appear as points of interest, on the clock and
the thread of the samples.

```sh
xcrun xctrace record --template 'Time Profiler' --env EV_UI_SIGNPOSTS=1 --time-limit 30s --output app.trace --launch -- target/release/your-app
```

`--output` must name a bundle that does not exist yet. Without
`--time-limit` the recording runs until the application quits. Where
`xcrun` finds only the command line tools (`unable to find utility
"xctrace"`), point it at Xcode:
`DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer`.

A process started without the variable shows no intervals when a tool
attaches to it later.

One sample per millisecond rarely lands in one paint. Pool them: ask
where the time went over every paint longer than 4 ms. The standalone
`ev-profiler`, which is not the `profiler` binary built here, selects
samples by interval.

```sh
ev-profiler spans app.trace
ev-profiler top app.trace --during paint --longer 4ms
```

`spans` lists the intervals that the recording holds, and how long each
took: an empty list means the variable did not reach the process. The
bundle is read through `xctrace export`, which takes a few seconds.

`N` counts the frames of one driver from 1 and equals `FrameStats::frames`
once the frame is done. The `serial` of the `perf` draw trace is another
number, the presenter's submission: a frame that was reused or not
submitted has a frame number and no submission.

Six phases do not say which part of your own build or paint is slow. Open
an interval of your own around it:

```rust
let rows = ev_ui::signpost::interval(c"rows");
declare_rows(ui);
drop(rows);
```

Name it with a C string literal and not with one of the driver's six
names. An interval that opens inside another of the same name must end
first. An idle window emits nothing. Without the variable an interval
costs one atomic load. With it, the six of a frame cost about 2 us at
the median and 10 us for one frame in twenty, whether or not a tool
records. An interval's guard stays on the thread that opened it. See
the [signpost module].

## Follow a missed refresh

Keep the [frame pacing example] visible on macOS to record one minute of
redraws with one deliberate miss. Use a new trace file for each run.

```sh
cargo build --locked --release -p ev-ui --features perf --example frame_pacing
cargo build --locked --release -p ev-profiler
target/release/examples/frame_pacing miss --check --trace miss.json
target/release/profiler load miss.json --track 1 --timeline
target/release/profiler load miss.json --summary
```

The `--summary` section lists the ten longest gaps, each with the draw
that ended it.
Use `steady` as a control. Compare `wake`, where the immediate draw already
requested another frame, with `idle`, where only the update requests one.
Both runs report which draw showed the new color and how long it took
from the wake to that presentation.

## Measure resize and window opening

On a visible Mac, run the [resize probe] twice. The first run holds the size
fixed. The second changes it on a timer. Each writes a CSV to stdout and a
summary to stderr.

```sh
cargo run --locked --release -p ev-ui --features perf --example resize_present -- hold > hold.csv
cargo run --locked --release -p ev-ui --features perf --example resize_present -- timer > resize.csv
```

For a hand drag, use `drag` and move a corner through the sweep. Compare
presentation rates and the largest gap during motion separately from the
time the window spent at rest. A timer sweep and a hand drag exercise
different paths.

Keep both windows visible on a quiet, fixed-refresh display for the
[second-window probe]. The default waits for the animated window's next
frame before opening its peer. Compare it with opening from a timer.

```sh
cargo run --locked --release -p ev-ui --example window_open -- --serials
cargo run --locked --release -p ev-ui --example window_open -- --direct --serials
```

Compare the synchronous open cost, the first window's gaps and the delay
to the second window's first presentation. The serials identify the draws
that reached the display. Use the [profiler] to find expensive calls, then
verify the timing again without sampling.

[injector]: ../crates/ev-host/src/mac/synth.rs
[to-do tests]: ../crates/ev-ui/tests/ui/todo_list.rs
[frame pacing example]: ../crates/ev-ui/examples/frame_pacing/README.md
[resize probe]: ../crates/ev-ui/examples/resize_present.rs
[second-window probe]: ../crates/ev-ui/examples/window_open.rs
[Profiler]: ../crates/ev-profiler/README.md
[signpost module]: ../crates/ev-ui/src/signpost.rs

[Platform details](platforms.md) · [Home](../README.md)
