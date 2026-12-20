# EV UI

Build native Rust windows with widgets and custom drawing in the same frame.
Describe the UI you want now; the driver reuses layout and draw work where it
can. An idle window does not need a redraw loop.

Start with the [to-do app](crates/ev-ui/examples/todo_list.rs): one source file,
with text input, Enter to add a task, and click or Space to toggle it.

```sh
# macOS
cargo run --locked --release -p ev-ui --example todo_list

# Linux with X11 or XWayland, SDL2 and OpenGL 4.3
SDL_VIDEODRIVER=x11 cargo run --locked --release -p ev-ui --features linux-preview --example todo_list
```

Try `field_demo`, `toggle` or `gallery` in place of `todo_list` on either platform.

[Watch the same app on Linux/X11](https://github.com/cirocosta/ev-ui/blob/0687f88f72369eac1cf2b452ca66341000d65462/x11-todo-final/selection-33b83273.gif).
That recording uses SDL2, Xvfb and software OpenGL. It shows interaction, not
physical display timing.

## Learn by building

1. [Open a window](docs/01-first-window.md). Run the to-do app, then make a
   button from scratch.
2. [Follow a frame](docs/02-frame-and-input.md). Learn which state you own,
   what a widget remembers, and when to ask for another frame.
3. [Paint your own content](docs/03-custom-drawing.md). Give a chart a place
   in the layout, then draw only inside it.
4. [Make a large list](docs/04-surfaces.md). Replace a growing widget tree
   with a window onto immutable rows.
5. [Test and measure](docs/05-testing-and-performance.md). Separate input,
   app work, renderer submission, and what actually reaches the screen.

[Platform and integration guide](docs/platforms.md): macOS, experimental
Linux/X11, dependency pins, and hosting more than one window.

The API is evolving. Use the [shipped examples](crates/ev-ui/examples) and
source links in the guides for this checkout's API.
