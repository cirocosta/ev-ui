# Testing and measuring performance

A UI that handles a click correctly but takes several refresh intervals to show its response still has a problem. Start by proving behavior, then choose a measurement that covers the path you changed.

| Question | Appropriate experiment |
| --- | --- |
| Did the correct widget receive the right events? | Scripted host and `NullPresenter`: assert input order, state, geometry and demand. |
| Did a cached frame allocate or do extra CPU work? | Headless release benchmark with allocation counts. |
| Does the native renderer produce the expected pixels? | Native capture or Linux Xvfb renderer test, separate from timing. |
| Did the frame reach the screen on time? | A visible native window with presentation feedback. |
| Where did CPU time go during slow frames? | A sampling profile with named phase intervals. |

## Correctness and headless performance

```sh
cargo test --locked -p ev-ui --test ui todo_list
make check
make native
make perf
```

The [to-do tests](../crates/ev-ui/tests/ui/todo_list.rs) demonstrate a scripted host and multiple queued input events. Use deterministic tests for geometry, focus, clipping, ordering and retained behavior. Keep native checks separate: macOS needs a visible unlocked display. Linux `make native` uses Xvfb, xauth, xrandr, xdotool, xclip, Mesa software OpenGL, SDL2 and Python 3 with Pillow/XCB. It checks OpenGL output, mode switching, the to-do application's pixels, resizing and external clipboard exchange on a private display. Screenshots go to `target/x11/`.

On Linux the gallery can also run on your own X11 display:

```sh
cargo run --locked --release -p ev-ui --features linux-preview --example gallery -- --auto
```

Its callbacks use the software timer, and render submission means work sent to the rendering worker, not presentation. Add `--screenshot target/gallery` after `--auto` to request captures. The renderer reads the back buffer before swapping; `App::captured` gets the result. A capture over 64 MiB is refused via `App::capture_failed` without preventing drawing. Keep PNG encoding out of timing runs.

### Compare warm frame work

Discover benchmarks with `--list`; use an isolated baseline file for each experiment. The rows below exercise warm retained trees rather than the cost of opening a window or preparing a cold font cache.

```sh
# macOS; on Linux use --features perf,linux-preview instead.
cargo build --locked --release -p ev-ui --features perf --example perf
EV_UI_BASELINE=target/ui-baseline.json target/release/examples/perf \
  ui.frame.rows_cached ui.frame.big_cached ui.frame.cached ui.frame.steady --rounds=5
EV_UI_BASELINE=target/ui-baseline.json target/release/examples/perf \
  ui.frame.rows_scroll ui.frame.rows_reorder ui.frame.rows_swap_front --rounds=5
EV_UI_BASELINE=target/ui-baseline.json target/release/examples/perf \
  ui.frame.rows_pointer ui.frame.rows_wheel --rounds=5
```

Each `rows_*` case uses 600 cached rows. `rows_cached` leaves their order and position unchanged. `rows_scroll` moves six logical pixels per frame and reverses every 20 frames. `rows_reorder` swaps adjacent rows near the end, outside the viewport. `rows_swap_front` swaps visible rows near the top, leaving a long unchanged suffix. Both swaps alternate between two pairs so each frame buffer sees a change.

`rows_pointer` and `rows_wheel` time a burst of 16 events and the frame that follows. Both rotate through 16 positions in the sidebar. Each wheel event moves one logical pixel and the direction reverses every 20 frames. Use `rows_cached` to see how much time the same frame takes without input.

`cached` counts copied nodes, `emitted` counts instances in rebuilt chunks, and `submitted` counts instances sent to the renderer, including retained instances. Scrolling may submit many instances without emitting any new ones. These workloads use a null renderer. The gauge reports p50/p95 from its best round. The p99, maximum and threshold counts pool all timed rounds.

### Profile animated frames

```sh
cargo run --locked --release -p ev-ui --features perf --example perf_spring_list -- --rounds=5
```

`spring.replay` drives the checklist with the recorder's 60 Hz input sequence. It times only requested frames (240 of 270 ticks in the current sequence). `spring.single` and `spring.overlap` sample the peak with 4,096 and 16,384 live sparks. `spring.settle` samples moving rows after the overlay disappears.

Each sample runs the driver through the null renderer with fixed text metrics. It includes queued input processing. The harness injects events, advances the clock and checks the scene outside the timer. The best round supplies the frame count, mean CPU paint and render times in nanoseconds, and peak submitted instance count. The p99 pools all timed rounds.

For a CPU sampling profile on Linux, build a separate symbol-bearing binary and record with the standalone [EV Profiler](https://github.com/cirocosta/ev-profiler) when `perf` is permitted. For environments using gperftools, this alternative records the user-space CPU stack profile (requires libprofiler, Go and binutils):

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
ev-profiler top target/profile/rows.pb.gz --focus sample --limit 10
```

Check unresolved symbols and the call tree before trusting `--focus sample`; this substring filter isolates the benchmark stack only if it actually exists. The sampled weights are estimates. Use matching unprofiled release binaries to compare latency.

## Follow an event to the screen

```mermaid
flowchart LR
    I[Input timestamp] --> B[Build, layout and paint]
    B --> S[Renderer submission]
    S --> G[GPU and compositor]
    G --> P[Presentation feedback]
```

At 60 Hz the entire refresh interval is 16.67 ms; at 120 Hz it is 8.33 ms. Report active motion separately from idle or startup. A render median or FPS average can hide missed refreshes and old queued frames. Report gaps, p95/p99 latency and the count of known and unknown receipts. Missing feedback means unknown presentation, not proof of a drop or success.

On a visible Mac, the gallery can inject synthetic wheel events:

```sh
cargo run --locked --release -p ev-ui --features perf --example gallery -- --latency
```

The injector bypasses physical input and WindowServer delivery. Measurements use the oldest routed input in an input-bearing frame with known feedback. They are not one measurement per injection. Attempts, known pairs and missing receipts are separate; warm or mixed warm input frames and no-input frames are excluded. The drain waits for the last main-queue acknowledgment and the receipt window. Fixed-late counts use clock lag above 1.5 refreshes; relative-late counts compare against median clock lag plus half a refresh, not intervals between presentations. Immediate/resize estimates are excluded from late counts. A timeout fails the run.

### Pacing, resizing and adding windows

The [frame pacing experiment](../crates/ev-ui/examples/frame_pacing/README.md) measures real macOS presentation feedback over a steady workload, a deliberately missed target or a wake. Use the standalone [EV Profiler](https://github.com/cirocosta/ev-profiler) for presentation feedback.

For contention across windows on one UI thread, start a draw-only capture with
`selection_measure::start_draws_for_windows(host, &windows, limit)` (two to four unique open windows).
Each window has its own reserved draw limit and 32 pending presentation receipts. Drain a window with
its own host and presenter; `stop_window` freezes only that window. After the final drains,
`stop_windows` returns one capture for `write_chrome_trace`. Do not replace a presenter during capture.

The multi-window trace retains a shared UI track with window-tagged draw markers, independent display
tracks, and one monotonic clock. Use a standalone EV Profiler version supporting multi-window traces;
older readers intentionally have no combined presentation verdict. A recorded build-to-render
interval is observed work, not a CPU sample or proof of what caused a later dispatch. Reentry while
a selected frame is in flight marks the capture incomplete, including an unselected inner frame.
A wholly unselected outer frame is outside the ledger: its work and reentry are not attributed or
detected. Overlap accounts only for earlier observed selected-window intervals, never total blocked
time. Missing timing, incomplete captures and overflow cannot establish an unambiguous attribution.

```sh
cargo build --locked --release -p ev-ui --features perf --example frame_pacing
target/release/examples/frame_pacing miss --check --trace miss.json
ev-profiler presentation miss.json
```

Use a fresh trace path, an uncovered visible window and a fixed refresh rate. Compare `steady` with `miss`, `wake` and `idle` using the experiment's documented cadence and receipt gates.

Use the [resize probe](../crates/ev-ui/examples/resize_present.rs) to separate static and moving windows:

```sh
cargo run --locked --release -p ev-ui --features perf --example resize_present -- hold hold.json > hold.csv 2> hold.log
cargo run --locked --release -p ev-ui --features perf --example resize_present -- timer timer.json > timer.csv 2> timer.log
cargo run --locked --release -p ev-ui --features perf --example resize_present -- drag drag.json > drag.csv 2> drag.log
```

Use fresh trace paths, the same visible fixed-refresh display and the same workload. `hold` leaves the window static, `timer` drives size changes, and `drag` uses an actual window-edge gesture. For the drag, continuously move the edge for at least ten seconds, then release and allow the 400 ms feedback drain. The first observed live frame is a lower bound on the start, not the native mouse-down timestamp.

The summary separates active dispatch outcomes from unique presentations inside the half-open observed window; a receipt for an active dispatch can arrive after the gesture ends. The interior target-slot estimate is unknown for variable or irregular cadence. `COMPLETE` means the capture is structurally complete, not that the physical acceptance threshold passed. Compare motion span, first/tail delay and largest observed presentation gap with the original physical target. `ev-profiler spans drag.json` inspects the exported intervals, including drain; it is not a verdict on the active gesture.

To run just the resize report tests from `make test`, use

```sh
cargo test --locked -p ev-ui --features perf --example resize_present
```

Use the [window opening probe](../crates/ev-ui/examples/window_open.rs) to compare opening after the first window's next frame, opening directly from a timer, and a primary-only control:

```sh
cargo run --locked --release -p ev-ui --example window_open -- --serials
cargo run --locked --release -p ev-ui --example window_open -- --direct --serials
cargo run --locked --release -p ev-ui --example window_open -- --no-open --serials
```

The probe exits with `missed the budget on this display` if the open takes at least one refresh or a primary presentation gap exceeds 1.5 refreshes. At 120 Hz those limits are 8.33 ms and 12.5 ms. Run the primary-only control under the same conditions.

All three observe twelve measured refresh periods from the request. Four extra refreshes and a 300 ms drain collect boundary and delayed feedback; neither extends the comparison interval. The report separates wait before opening, synchronous open time, primary presentation gaps and the secondary's first confirmed receipt (in-window, late or missing). Late or missing is inconclusive, not a secondary latency guarantee. Require a stable pre-request cadence and both boundary receipts. Keep the windows visible; measurement without sampling and attribution with sampling are separate runs.

## Attribute CPU samples to frame phases

On macOS, set `EV_UI_SIGNPOSTS=1` at process startup to emit intervals named `frame` (labelled `serial=N`), `build`, `layout`, `hash`, `paint` and `render`. These are on the recording's thread and clock, so samples can be selected by phase rather than averaged across unrelated work.

```sh
xcrun xctrace record --template 'Time Profiler' --env EV_UI_SIGNPOSTS=1 \
  --time-limit 30s --output app.trace --launch -- target/release/your-app
ev-profiler spans app.trace
ev-profiler top app.trace --during paint --longer 4ms
```

Replace `your-app` with a real workload and use a nonexistent output bundle. Xcode is required; if command-line tools do not find `xctrace`, set `DEVELOPER_DIR` to the installed Xcode's Developer directory. Attaching to a process that did not start with the signpost variable cannot recover absent intervals. The standalone EV Profiler can read the exported trace and aggregate samples over all matching paint intervals, even when individual intervals contain few samples. Empty span output can indicate the recording lacks such intervals; inspect coverage rather than assuming no work happened.

Driver frame serials count builds; presenter trace serials count submissions. A reused or unsubmitted build need not have a submission. Keep this distinction when correlating data. Application phases can use `ev_ui::signpost::interval(c"rows")` around their own code; keep the guard on the originating thread and avoid using the driver's reserved names. Nest identical names in proper scope order. The [signpost implementation](../crates/ev-ui/src/signpost.rs) defines this contract. Instrumentation itself costs something, so validate a proposed speedup without instrumentation too.

See [CONTRIBUTING](../CONTRIBUTING.md) for what to include with performance changes.
