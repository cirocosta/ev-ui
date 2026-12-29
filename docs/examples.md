# Examples

Run from the workspace root. On Linux add `--features linux-preview` before the `--` separator for the interactive demos. See [platform requirements](platforms.md).

```sh
cargo run --locked --release -p ev-ui --example toggle
cargo run --locked --release -p ev-ui --example todo_list
cargo run --locked --release -p ev-ui --example spring_list
cargo run --locked --release -p ev-ui --example field_demo
cargo run --locked --release -p ev-ui --example gallery
```

| Example | What to try |
| --- | --- |
| [toggle](../crates/ev-ui/examples/toggle.rs) | Click the button twice. The state returns to Off. |
| [todo_list](../crates/ev-ui/examples/todo_list.rs) | Focus the input, add tasks with Enter, toggle a row and scroll. [Trace the draw](rendering.md). |
| [spring_list](../crates/ev-ui/examples/spring_list/checklist.rs) | Toggle a task mid-flight. Stable IDs keep the hit targets on the moving rows. |
| [field_demo](../crates/ev-ui/examples/field_demo.rs) | Compare Shift-Enter with Enter. Watch the selection range and submit counter. |
| [gallery](../crates/ev-ui/examples/gallery/main.rs) | Scroll the virtualized feed, change tabs and resize. Watch the placeholder and frame counters. |

### Compare particle effects

```sh
cargo run --locked --release -p ev-ui --example spring_list -- --gallery
```

The checklist defaults to [Sparks](03-custom-drawing.md#animate-geometry)
with 4,096 particles per toggle. In the gallery, pick Magnet, Sparks, Dust
or Orbit and a particle count to replay the same sequence. Click any task
to interrupt playback. Reset clears the list and stops the replay.

## Scripted runs

```sh
# macOS, offscreen Metal
cargo run --locked --release -p ev-ui --example field_demo -- --auto --screenshot target/field.png

# Visible window, macOS or Linux preview
cargo run --locked --release -p ev-ui --example gallery -- --auto --screenshot target/gallery
```

The gallery writes five PNGs and reports each phase. Omit `--screenshot` when measuring. On macOS use [`--latency`](05-testing-and-performance.md#follow-an-event-to-the-screen) separately to inject wheel events.

### Record the checklist

On macOS, [the recorder](../crates/ev-ui/examples/spring_list/record.rs) replays clicks against an offscreen Metal target at 60 fps and streams 1200 x 816 BGRA pixels to FFmpeg.

```sh
cargo run --locked --release -p ev-ui --example spring_list -- --record | \
  ffmpeg -f rawvideo -pixel_format bgra -video_size 1200x816 -framerate 60 -i - \
    -c:v libx264 -preset fast -crf 13 -pix_fmt yuv420p -movflags +faststart target/spring-list.mp4
```

## Benchmarks and probes

```sh
cargo run --locked --release -p ev-gauge --example demo
cargo run --locked --release -p ev-draw --features perf --example perf_draw -- --list
cargo run --locked --release -p ev-ui --features perf --example perf -- --list
cargo run --locked --release -p ev-ui --features perf --example perf_surface -- --list
```

Replace `--list` with a case prefix. Compare [warm and cold work](05-testing-and-performance.md) separately.

| Platform | Target | Scope |
| --- | --- | --- |
| macOS | `ev-ui` / `perf_window` with `perf` | Offscreen Metal gallery |
| macOS | `ev-ui` / `window_open` | Presentation gaps while opening a second window |
| macOS | `ev-ui` / `frame_pacing`, `resize_present`, `covered_capture` with `perf` | [Frame demand](../crates/ev-ui/examples/frame_pacing/README.md), [resize](05-testing-and-performance.md#pacing-resizing-and-adding-windows), capture under occlusion |
| macOS | `ev-host` / [host_demo](../crates/ev-host/examples/host_demo.rs) | Pass `-- idle` for frame demand or `-- events` for input |
| Linux | `ev-ui` / `x11_expose` | Run `make native` for the private Xvfb display and required features |
