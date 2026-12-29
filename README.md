# EV UI

EV UI is a Rust toolkit for building native desktop apps with GPU rendering.
Your app owns its state and describes the interface whenever a window needs
a frame. EV UI handles input, layout and text, and reuses drawing work
across frames. An idle window can stop drawing entirely.

[![Sparks burst from each checkbox as completed tasks slide down the list](docs/media/spring-list-sparks.webp)](docs/media/spring-list-sparks.mp4?raw=true)

[Download the Sparks demo (60 fps MP4)](docs/media/spring-list-sparks.mp4?raw=true) ·
[Read the checklist source](crates/ev-ui/examples/spring_list/checklist.rs)

## Quick start

Run the checklist above from the repository root with Rust 1.99.1 or newer.
The checkout pins the toolchain through `rustup`.

On **macOS 14 or newer**, EV UI uses AppKit, Core Text and Metal.

```sh
cargo run --locked --release -p ev-ui --example spring_list
```

The **Linux preview** requires X11 or XWayland, SDL2, a thread-enabled
libX11 and OpenGL 4.3. The preview supports one window. See the
[platform guide](docs/platforms.md#linux-experimental) for limitations.

```sh
cargo run --locked --release -p ev-ui --features linux-preview --example spring_list
```

Click **Profile the frame loop**. A burst of 4,096 sparks leaves the checkbox.
Click the moving row again to send it back to the top.

## How a frame works

How does the second click reach the right task while the rows are moving?
Each task has a stable `Id` that stays with it as its position changes.
The checklist owns each task's completion state, position and velocity.

| Step | What happens |
| --- | --- |
| Route input | EV UI looks up the button under the pointer using the row positions from the last frame. |
| Build | In `App::build`, the checklist reads the click by ID and toggles the task. The spring changes its destination while keeping its position and velocity. |
| Request another frame | The checklist calls `ui.request_frame()` while the springs or sparks are active. |
| Draw | `App::paint` draws the dial. `App::paint_float` draws [sparks](docs/03-custom-drawing.md#animate-geometry) above the rows on a layer that lets clicks pass through. |

See [frames, state and input](docs/02-frame-and-input.md) for input routing
and [a list row from CPU to GPU](docs/rendering.md) for how the renderer
reuses work while scrolling.

## Build your first window

Create a project outside the EV UI checkout. On Linux, append
`--features linux-preview` to the `cargo add` command.

```sh
cargo new --edition 2024 my-ui
cd my-ui
cargo add ev-ui --git https://github.com/cirocosta/ev-ui
```

Replace `src/main.rs` with the program below. It uses the macOS entry point.
On Linux, use the [Linux version of `main`](docs/01-first-window.md) instead.
The Linux launcher is `unsafe` and has
[startup and ownership requirements](docs/platforms.md#linux-experimental).

```rust
use ev_ui::{App, Id, Style, Ui};

struct Toggle(bool);

impl App for Toggle {
    fn build(&mut self, ui: &mut Ui) {
        let page = Style::column().grow().pad(16.0).fill(ui.theme().background);
        ui.container(Id::new("page"), &page, |ui| {
            let label = if self.0 { "On" } else { "Off" };
            if ui.button(Id::new("switch"), label).clicks() % 2 == 1 {
                self.0 = !self.0;
                ui.request_frame();
            }
        });
    }
}

fn main() -> Result<(), String> {
    ev_ui::WindowConfig::default().run(|_| Toggle(false), ev_ui::Context::system_theme)
}
```

Start the app with `cargo run` and click the button. Its label changes
from **Off** to **On**, while its ID stays `switch`. Two clicks can arrive
before the next build, so the app flips the boolean only when the click
count is odd. It requests another frame to show the new label.

For custom drawing or window integration, use `ev_ui::draw` and
`ev_ui::host` from the same dependency.

## Examples

From the repository root, substitute an example name for `spring_list`
in the [quick start](#quick-start).

| Example | What to try |
| --- | --- |
| [`toggle`](crates/ev-ui/examples/toggle.rs) | Change a button's label while keeping its identity. |
| [`todo_list`](crates/ev-ui/examples/todo_list.rs) | Add a task with Enter, then focus the row and press Space to toggle it. |
| [`spring_list`](crates/ev-ui/examples/spring_list/checklist.rs) | Interrupt a moving row and watch the progress dial respond. |
| [`field_demo`](crates/ev-ui/examples/field_demo.rs) | Compare Enter and Shift-Enter in a text field. |
| [`gallery`](crates/ev-ui/examples/gallery/main.rs) | Scroll a virtualized feed, switch tabs and resize the window. |

## Learn more

- [Draw custom content](docs/03-custom-drawing.md) and [build a virtualized list](docs/04-surfaces.md)
- [Run scripted examples](docs/examples.md) and [test and measure performance](docs/05-testing-and-performance.md)
- [Platform support and integration](docs/platforms.md)
- [Contributing](CONTRIBUTING.md)

The API is evolving. Use the examples and documentation from the same
revision as your dependency.

## License

EV UI is available under the [MIT License](LICENSE). The bundled IBM Plex
fonts use the [SIL Open Font License 1.1](crates/ev-fonts/fonts/OFL.txt).
