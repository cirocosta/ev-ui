# 5. Test and measure

Start with a promise you can observe: “Enter only submits the text before
it,” or “a wheel event moves the visible row without a long frame.” Test the
behavior first, then use the smallest tool that measures the right boundary.

| Question | Tool | What it can prove |
| --- | --- | --- |
| Did the right row receive input? | Scripted host and `NullPresenter` | State, input order, geometry and redraw demand without a display |
| What changed in render cost? | `make perf` on macOS | Headless CPU work and offscreen Metal work, not display cadence |
| When did a real input reach the screen? | Visible native window and presentation timestamps | Observed input-to-presentation latency and gaps between presented frames |

From the checkout:

```sh
cargo test --locked -p ev-ui --test ui todo_list
make check                # formatting, lints, rustdoc and tests
make native               # macOS, visible and unlocked
make perf                 # macOS, headless/offscreen measurements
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

For native input latency, run the gallery on a visible Mac:

```sh
cargo run --locked --release -p ev-ui --features perf --example gallery -- --latency
```

This injects timestamped wheel events into the native view, bypassing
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

Targeted probes:

- [Resize]: compare `timer` with a fixed `hold` control. Keep gaps separate
  from plain CPU work; a held window is not a moving-window sample.
- [Second window]: compare default opening after a frame with `--direct`.
  Use `--serials` to inspect which submitted draws reached the display.
- [Profiler]: use a stack profile to explain where work went; validate
  the timing change again without sampling overhead.

[to-do tests]: ../crates/ev-ui/tests/ui/todo_list.rs
[Resize]: ../crates/ev-ui/examples/resize_present.rs
[Second window]: ../crates/ev-ui/examples/window_open.rs
[Profiler]: ../crates/ev-ui/examples/profiler/README.md

[Platform details](platforms.md) · [Home](../README.md)
