# ev-ui

Build native Rust windows with declarative controls and custom drawing in
the same frame. The driver retains layout and drawing work across frames.
An idle window needs no redraw loop.

The native window backend targets macOS with AppKit, CoreText and Metal.
The scripted host runs without a display. Text layout currently assumes
left-to-right text. The Linux renderer is experimental.

## First window

Use Rust 2024. From a new binary crate with read access to this repository,
run the following command. Commit the resulting lockfile to keep the same
toolkit revision on every machine.

```sh
cargo add ev-ui --git https://github.com/cirocosta/ev-ui.git
```

Put this in `src/main.rs` and run `cargo run --release` on macOS.

```rust
use ev_ui::{App, Context, Id, Style, Ui, WindowConfig};

struct Toggle(bool);

impl App for Toggle {
    fn build(&mut self, ui: &mut Ui) {
        let page = Style::column().grow().pad(16.0).fill(ui.theme().background);
        ui.container(Id::new("page"), &page, |ui| {
            let text = if self.0 { "On" } else { "Off" };
            if ui.button(Id::new("switch"), text).clicks() % 2 == 1 {
                self.0 = !self.0;
                ui.request_frame();
            }
        });
    }
}

fn main() -> Result<(), String> {
    let mut window = WindowConfig::default();
    window.options.title = "Toggle".into();
    window.run(|_| Toggle(false), Context::system_theme)
}
```

The button has the same identity when its label changes. The click changes
the application state after the label was chosen, so the application asks
for one more frame. The driver coalesces requests.

For a small stateful app, see the [to-do list](crates/ev-ui/examples/todo_list.rs).
Type a task and press Enter to append it; click a row to toggle it. Use
`cargo run --release -p ev-ui --example todo_list` on macOS, or select the
same example with the Linux X11 preview command below.

## Choose an interface

| Task | Start here |
| --- | --- |
| Layout, input and focus | [App and Driver](crates/ev-ui/src/driver.rs), [Ui](crates/ev-ui/src/ui.rs) |
| Editable text, selection and IME | [Text fields](crates/ev-ui/examples/field_demo.rs) |
| Long lists with variable heights | [Surface](crates/ev-ui/src/surface/mod.rs) and the [gallery](crates/ev-ui/examples/gallery) |
| Custom content | Reserve a rectangle with `Ui::reserve`, read it with `PaintCx::rect` and draw in `App::paint` using [ev_ui::draw](crates/ev-draw/src/lib.rs) |
| Multiple windows, input and timers | [ev_ui::host](crates/ev-host/src/lib.rs) and [WindowConfig::open](crates/ev-ui/src/mac/mod.rs) |
| Deterministic tests | [Script](crates/ev-host/src/script.rs), [NullPresenter](crates/ev-ui/src/present.rs) and the [test rig](crates/ev-ui/tests/ui/common/mod.rs) |
| Bundled typefaces | [ev-fonts](crates/ev-fonts/src/lib.rs) supplies IBM Plex under the [SIL Open Font License](crates/ev-fonts/fonts/OFL.txt) |
| Allocation and timing measurements | [ev-gauge](crates/ev-gauge/src/lib.rs) and the optional `perf` feature |
| Inspect a recording or profile your app | [Profiler](crates/ev-ui/examples/profiler/README.md) records a command, explores stacks and exports comparisons |

The `draw` and `host` re-exports use the exact crates linked by the toolkit.
If you depend directly on more than one crate, use the same Git URL and
revision for every crate. The API is still evolving.

## Window lifetime and frame cost

On macOS, use `WindowConfig::run` on the main thread for a single window.
For an existing host loop, call `WindowConfig::open` for each window and retain
the returned driver. Route events by window id and timers by
`Driver::frame_timer()`. Intercept `CloseRequested` in the outer handler.
The single-window driver ends the host loop on an unhandled close. Flush
pending input before checking for unsaved edits. Call
`driver.cancel_frame_timer(host)` before parking a window or closing it.
wakes are process-wide. forward them to each driver's `Handler::wake`.
`SurfaceView` requests a frame only for the window waiting for a visible
row. return true from `App::wake` for changes to the application's own
state.

when painting a visible `Surface` directly, use
`surface.layout_in(cx, rect, budget)`. for separate layout and paint passes,
call `surface.request_progress(cx)` on every visible paint after layout
or successful external placement. both paths schedule the next frame.
`layout.needs_frame` stays true while a row is pending. requesting a frame
unconditionally while `layout.awaiting_worker` is true will poll the worker.

By default, `App::command` accepts a system quit request. An override
owns that decision. Save state before calling `cx.host().quit()` because
AppKit can end the process without returning from the loop.

For custom painting, keep the id from `ui.reserve(...).id()` during build.
It includes the enclosing scopes. In `App::paint`, use `cx.rect(id)` for
placement and `cx.visible_rect(id)` for clipping. Skip drawing when the
visible rectangle is absent. An empty draw slot clip means no clipping.

Build controls from one snapshot. Keep IDs stable across insertions and
moves. Input uses the geometry of the previously committed frame. A
producer can publish a new snapshot and call `Context::waker.wake()`.
Use `Ui::request_frame_at` for a deadline and `Ui::request_frame` while
animating. Keep blocking work off the UI thread.

The default renderer uses two drawables and no frame lead. Each window
has its own arena and preparation pool. For small windows, set
`arena_block_instances` to `NonZeroU32::new(1 << 17).unwrap()` for 4 MiB
blocks instead of the default 128 MiB. Large retained chunks span blocks.
Smaller blocks can require more draw calls. Set `prepare_threads` to a
`NonZeroUsize` to budget workers across windows. Both settings apply only
at startup.

### Linux X11 preview

The Linux launcher uses SDL2, OpenGL 4.3 and a thread-enabled libX11.
Enable `linux-preview` and use the same app and theme factories as on macOS.
On Linux, `WindowConfig::run` is unsafe because startup checks cannot
detect earlier Xlib calls or concurrent SDL users.

Call it on the initial thread before any Xlib or SDL video use. Until
it returns, leave SDL video, the SDL event queue and filter, the native
window and its GL context exclusively to the launcher, including in app
callbacks and on other threads. The launcher rejects an existing event
filter. Installing its filter clears any pending SDL events. The
[toggle example](crates/ev-ui/examples/toggle.rs) makes this call at the
end of `main` on Linux.

```rust
// SAFETY: main is the initial thread and only the launcher uses Xlib and SDL.
unsafe { window.run(|_| Toggle(false), Context::system_theme) }
```

```sh
SDL_VIDEODRIVER=x11 cargo run --release -p ev-ui --features linux-preview --example toggle
```

The preview supports committed text, keyboard, pointer, wheel, resize,
minimize/reveal events and close. SDL text commits carry no key ID. The
launcher pairs a key press with a matching single character immediately
after it in the queue. An independent commit of the same character in
that position is indistinguishable from a shortcut echo. If the X11
keymap is missing or ambiguous, shifted punctuation can arrive separately.

Secret fields mask their contents by default. The preview does not enable
OS-level secure keyboard input. It also lacks native IME preedit, system
clipboard, accessibility, browser, menus and the multi-window
`WindowConfig::open` API.

The launcher ignores `transparent_titlebar`, `frame_lead`, `drawable_count`
and requests to change display sync. Input timestamps use SDL queue time
at millisecond resolution. A software timer paces redraws without physical
display feedback, so do not use it to measure presentation latency.

## Develop and measure

The checkout pins Rust in `rust-toolchain.toml`. From the repository root:

```sh
cargo run --release -p ev-ui --example toggle
cargo run --release -p ev-ui --example gallery
make check
make native
make perf
```

`make check` checks crate boundaries, formatting, Clippy and rustdoc. It
also runs the tests, including steady-frame allocation checks. `make native` needs an unlocked macOS
display. `make perf` measures headless CPU work and offscreen Metal work
on macOS. Use a quiet machine and compare the same workload and build.
For input-to-presentation latency, run the gallery with `-- --latency`
on a visible display. Offscreen timing cannot measure presentation.

On macOS, keep the [frame pacing example](crates/ev-ui/examples/frame_pacing)
visible to measure one minute of redraws after a single missed refresh.

```sh
cargo run -p ev-ui --locked --release --example frame_pacing --features perf -- miss --check --trace miss.json
cargo run -p ev-ui --locked --release --example profiler -- load miss.json --track 1 --timeline
```

`steady` leaves the clock alone. `wake` sends data after an immediate draw
that requested another frame. `idle` wakes a window that would have gone
idle. See the example for the measurement boundaries.

To measure presentation during a resize on macOS, keep the window visible
and run a ten-second sweep. The summary goes to stderr.

```sh
cargo run --release -p ev-ui --features perf --example resize_present -- timer > resize.csv
```

Use `grow` to start small, `hold` for a fixed-size control, or `drag` to
measure a corner drag. The summary separates changing and held frames.
Dropped, skipped and missing frames count against the presentation rate.
The largest gap compares consecutive display times in refresh intervals.

To measure opening a second window on macOS, keep both windows visible
on an idle display and run

```sh
cargo run --locked --release -p ev-ui --example window_open
```

The [handler](crates/ev-ui/examples/window_open.rs) waits for the
animated window's next clock frame, forwards it to its driver, then
opens the static window. This leaves more time for synchronous work
before the next refresh. The probe stops if the frame takes over a
second to arrive. Compare with `-- --direct` to open inside the timer
callback. Use the direct path in apps with an idle or hidden window.

The example reports the wait, both `WindowConfig::open` calls and the
time from the request to the second window's first confirmed
presentation. Use `-- --serials` to see each submitted frame's
presentation time, explicit drop or missing report.

Use a fixed refresh rate. The probe requires eight steady presentation
intervals before the request and checks the animated window's gaps from
the request through eight refreshes after the call returns. It fails if
the second call takes a refresh or more, a gap exceeds 1.5 refreshes,
or either window lacks presentation evidence.

For a local change across repositories, use Cargo's
[patch configuration](https://doc.rust-lang.org/cargo/reference/overriding-dependencies.html#the-patch-section)
in the consumer. Patch each directly used toolkit crate to its local
`crates/<name>` path. Remove the patch and verify the Git revision in the
lockfile before shipping.
