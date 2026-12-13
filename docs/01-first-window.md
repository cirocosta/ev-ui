# 1. Open a window

EV UI uses a Rust `App` for state and a `WindowConfig` to start the native
host. Begin with a complete example, then remove everything but one button.

## Run and change the to-do app

```sh
# macOS
cargo run --locked --release -p ev-ui --example todo_list

# Linux/X11 preview (see platform requirements)
SDL_VIDEODRIVER=x11 cargo run --locked --release -p ev-ui --features linux-preview --example todo_list
```

Click the field, type a task, press Enter, then click the row. Focus a row
and press Space to toggle it without the mouse. In the [example source],
change the page gap and run it again. The style changes arrangement; the
task vector and the text field state still belong to `Todo`.

![The to-do app selects a draft, types a task and marks it complete on X11](media/todo-x11.gif)

Recorded from the real SDL/X11 launcher using Xvfb and software OpenGL.
The same Rust app runs on both hosts. Only the [startup contract] differs.

## Make the smallest useful app

In a new Rust 2024 binary crate on macOS, add the dependency with
`cargo add ev-ui --git https://github.com/cirocosta/ev-ui.git`. You need
read access to the repository. Use the [tested Rust toolchain]
(`cargo +1.99.1`); a dependency's toolchain file does not select yours.
Commit `Cargo.lock` so others get the same revision. Put this in
`src/main.rs` and run `cargo +1.99.1 run --release`.

```rust
use ev_ui::{App, Context, Id, Style, Ui, WindowConfig};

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
    WindowConfig::default().run(|_| Toggle(false), Context::system_theme)
}
```

`build` declares a column and a button. The button's ID stays the same
when its label changes. The click is read **after** we chose the label, so
we ask for a follow-up frame. With no click, this app does not keep asking.

Change the label to include a count, but keep the ID fixed. Then look at how
the [to-do app] declares the checkmark *after* consuming the click: the
changed decoration can appear in that same frame.

[Next: follow a frame](02-frame-and-input.md) · [Home](../README.md)

[example source]: ../crates/ev-ui/examples/todo_list.rs
[to-do app]: ../crates/ev-ui/examples/todo_list.rs
[startup contract]: platforms.md

[tested Rust toolchain]: ../rust-toolchain.toml
