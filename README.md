# EV UI

EV UI is a Rust toolkit for building native desktop interfaces with custom GPU drawing. Applications own their state and describe the interface each time a frame is needed. The toolkit handles layout, input, text, retained drawing and presentation. A window at rest does not need to render continuously.

[![Release checklist with spring-loaded rows and a radial progress meter](docs/media/spring-list.webp)](docs/media/spring-list-120.mp4?raw=true)

[Download the 120 fps MP4](docs/media/spring-list-120.mp4?raw=true) · [Example source](crates/ev-ui/examples/spring_list/checklist.rs)

The native host on macOS 14 (Sonoma) or newer uses AppKit, Core Text and Metal. An experimental Linux host uses SDL2, X11 and OpenGL 4.3. See [platform support](docs/platforms.md) for prerequisites and differences.

## Add EV UI

EV UI requires Rust 1.99.1 or newer.

```sh
cargo add ev-ui --git https://github.com/cirocosta/ev-ui
```

On Linux append `--features linux-preview`. Import `ev_ui::draw` and `ev_ui::host` through the same dependency. After the first crates.io release, use `cargo add ev-ui` for the registry version.

## Try it

Run the checklist from the repository root. The checkout selects its Rust toolchain automatically.

```sh
# macOS
cargo run --locked --release -p ev-ui --example spring_list

# Linux (X11 or XWayland; SDL2 and OpenGL 4.3 required)
cargo run --locked --release -p ev-ui --features linux-preview --example spring_list
```

Click a task, then click it again while it moves. The spring keeps its velocity as it reverses. Once the list settles, it stops requesting frames.

See the [starter to-do list](docs/01-first-window.md) or [all examples](docs/examples.md).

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
