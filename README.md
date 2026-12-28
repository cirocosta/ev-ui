# EV UI

EV UI is a Rust toolkit for building native desktop interfaces with custom GPU drawing. Applications own their state and describe the interface each time a frame is needed. The toolkit handles layout, input, text, retained drawing and presentation. A window at rest does not need to render continuously.

The native host on macOS 14 (Sonoma) or newer uses AppKit, Core Text and Metal. An experimental Linux host uses SDL2, X11 and OpenGL 4.3. See [platform support](docs/platforms.md) for prerequisites and differences.

## Add EV UI

EV UI requires Rust 1.99.1 or newer.

```sh
cargo add ev-ui --git https://github.com/cirocosta/ev-ui
```

On Linux append `--features linux-preview`. Import `ev_ui::draw` and `ev_ui::host` through the same dependency. After the first crates.io release, use `cargo add ev-ui` for the registry version.

## Try it

With Rust installed, clone this repository and run its to-do example from the repository root. The checkout selects its Rust toolchain automatically.

```sh
# macOS
cargo run --locked --release -p ev-ui --example todo_list

# Linux (X11 or XWayland; SDL2 and OpenGL 4.3 required)
cargo run --locked --release -p ev-ui --features linux-preview --example todo_list
```

Focus the input, type a task, press Enter, then click a row to mark it complete. See [all examples](docs/examples.md) for scripted capture, the virtualized gallery and performance probes.

![To-do example running on the Linux X11 host](docs/media/todo-x11.gif)

The recording shows interaction on Xvfb with software OpenGL, not physical display performance.

## Learn more

- [Build your first window](docs/01-first-window.md)
- [Understand frames, state and input](docs/02-frame-and-input.md)
- [Draw custom content](docs/03-custom-drawing.md)
- [Trace a list row from CPU to GPU](docs/rendering.md)
- [Build a virtualized list](docs/04-surfaces.md)
- [Test and measure](docs/05-testing-and-performance.md)
- [Platforms and integration](docs/platforms.md)
- [Contributing](CONTRIBUTING.md)

The API is evolving. The [examples](crates/ev-ui/examples) and documentation describe the current checkout.

## License

[MIT](LICENSE). Bundled IBM Plex fonts use the [SIL Open Font License 1.1](crates/ev-fonts/fonts/OFL.txt).
