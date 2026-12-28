# ev-ui

Native desktop UI with immediate declaration and retained GPU drawing. Use `ev_ui::draw` for custom geometry and `ev_ui::host` for input and window integration.

`Driver` routes input against the last frame. `App::build` declares widgets with stable IDs. Layout resolves bounds, paint reuses unchanged chunks, and the presenter submits the frame. Use `SurfaceView` for large lists so preparation tracks the viewport.

Requires Rust 1.99.1 or newer. macOS 14+ uses AppKit and Metal. The experimental `linux-preview` feature uses SDL2, X11 and OpenGL 4.3.

[First window](https://github.com/cirocosta/ev-ui/blob/main/docs/01-first-window.md) · [Rendering](https://github.com/cirocosta/ev-ui/blob/main/docs/rendering.md)
