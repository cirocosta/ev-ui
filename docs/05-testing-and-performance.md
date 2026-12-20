# 5. Test and measure

Start with a promise you can observe: “Enter only submits the text before
it,” or “a wheel event moves the visible row without a long frame.” Test the
behavior first, then use the smallest tool that measures the right boundary.

| Question | Tool | What it can prove |
| --- | --- | --- |
| Did the right row receive input? | Scripted host and `NullPresenter` | State, input order, geometry and redraw demand without a display |
| What changed in render cost? | `make perf` on macOS | Headless CPU work and offscreen Metal work, not display cadence |
| When did the response to an event reach the screen? | Visible native window and presentation timestamps | Observed input-to-presentation latency and gaps between presented frames |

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
the worker returns. Run timing comparisons without PNG encoding.

Run the gallery on a visible Mac to measure synthetic scroll latency.

```sh
cargo run --locked --release -p ev-ui --features perf --example gallery -- --latency
```

The [injector] sends timestamped wheel events to the native view, bypassing
physical input and WindowServer delivery. It measures the oldest routed
input to known presentation for frames with feedback. “Late frames” uses
the run's median lag from the refresh target, not gaps between presentations.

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

[Platform details](platforms.md) · [Home](../README.md)
