# Build your first window

The smallest EV UI application has two parts: a Rust value holding application state, and a window host that calls your application when it needs a frame. You do not create operating-system widgets individually.

## Start with a working example

From the repository root:

```sh
# macOS
cargo run --locked --release -p ev-ui --example toggle

# Linux/X11 preview
cargo run --locked --release -p ev-ui --features linux-preview --example toggle
```

Read the complete [toggle example](../crates/ev-ui/examples/toggle.rs). It changes one boolean when the button is activated. The Linux entry point has an additional safety contract; read the [platform guide](platforms.md) before embedding that launcher.

Here is the application portion of the example:

```rust
use ev_ui::{App, Id, Style, Ui};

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
```

- `Toggle` owns the boolean. You decide how application state changes and how long it lives.
- `build` declares a column, its style and a button. It can be called many times; it is not a constructor.
- `Id` names an interaction target. The button keeps the same ID whether its label is On or Off.
- `clicks()` reports activations that reached this build. A batch may contain several, so parity determines whether the boolean changes.
- The label was chosen before reading the clicks; `request_frame` asks to show the updated label on the next frame. No click means no continuous redraw request.

On macOS the entry point can be as small as:

```rust
fn main() -> Result<(), String> {
    ev_ui::WindowConfig::default().run(|_| Toggle(false), ev_ui::Context::system_theme)
}
```

On Linux the launcher is unsafe. The process must start it before using SDL video or Xlib, and no other code, including your callbacks and other threads, may use SDL video, its events, the window or the GL context while it runs. See [the full contract](platforms.md#linux-experimental).

```rust
#[allow(unsafe_code)]
fn main() -> Result<(), String> {
    // SAFETY: main runs on the initial thread, before any SDL video or
    // Xlib use. Until `run` returns, no callback or other thread uses SDL
    // video, its event queue or filter, the window or its GL context.
    unsafe {
        ev_ui::WindowConfig::default().run(|_| Toggle(false), ev_ui::Context::system_theme)
    }
}
```

Use Rust 1.99.1 or newer. From a directory outside the workspace, create an application with one dependency.

```sh
cargo new --edition 2024 my-ui
cd my-ui
cargo add ev-ui --git https://github.com/cirocosta/ev-ui
```

On Linux, add `--features linux-preview` to the `cargo add` command and use the Linux entry point above. Put the application and the entry point for your platform in `src/main.rs`. Do not copy the whole toggle example: its `linux-preview` checks refer to a feature that a new application does not have. For reproducible Git builds add `--rev <commit>`. To test local changes from a sibling application, use `cargo add ev-ui --path ../ev-ui/crates/ev-ui` instead. The repo's `rust-toolchain.toml` selects the toolchain for this checkout, not for downstream crates. Do not duplicate the toolkit's internal crates at incompatible revisions; see [integration](platforms.md#use-one-toolkit-revision-per-application).

## From one button to a form

Run the [to-do example](../crates/ev-ui/examples/todo_list.rs) using `todo_list` in place of `toggle`. Enter adds a task; a click or Space on a focused row toggles it. The app now owns a draft and a list of tasks rather than a single boolean. It handles Enter in the field's input hook so multiple submitted drafts in one frame are not lost.

![The to-do example on X11](media/todo-x11.gif)

This recording was made on Xvfb with software OpenGL. It illustrates the interaction, not native screen timing.

[Next: frames, state and input](02-frame-and-input.md)
