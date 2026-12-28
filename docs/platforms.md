# Platforms and integration

EV UI separates application declarations from the native host and the renderer. The same Rust `App` can run on either supported host; window-system capabilities differ.

```mermaid
flowchart TD
    A[Application: state and declarations] --> U[ev-ui: driver, widgets, layout and surfaces]
    U --> D[ev-draw: instances, text and retained chunks]
    U --> H[ev-host: input, windowing and scheduling]
    D --> M[macOS: Core Text and Metal]
    H --> P[macOS: AppKit]
    D --> G[Linux preview: OpenGL worker]
    U --> X[Linux preview: SDL2 and X11 integration]
```

`ev-ui` re-exports `draw` and `host` for custom drawing and integration. The workspace also contains `ev-fonts` (bundled fonts) and `ev-gauge` (measurement). The standalone [EV Profiler](https://github.com/cirocosta/ev-profiler) reads and analyzes recordings from the toolkit.

## macOS

Use macOS 14 (Sonoma) or newer. Install Rust and the macOS development toolchain. The normal native launcher is `WindowConfig::run`, called on the main thread. `WindowConfig::fonts` registers your font files before creating the application; rejected fonts fall back to the backend's default. Text layout is currently left-to-right.

For accessibility, supply semantics with `Ui::set_semantics` and handle `Event::Semantic`. The native host exposes the described semantics, not an automatically inferred tree for arbitrary custom painting.

### More than one window

When integrating into an existing native loop, retain a `Driver` for each window created using `WindowConfig::open`. Route window events by window ID and driver timers by `driver.frame_timer()`. Deliver process-wide wakes to each driver's `Handler::wake`.

Opening a window creates resources synchronously. The [window opening example](../crates/ev-ui/examples/window_open.rs) shows how to schedule an open immediately after forwarding an animating window's next frame. Do not wait for a frame from a hidden or idle window. Measure arena and preparation-pool choices per window.

Close and quit are separate actions. Before checking for unsaved text, flush pending input with `driver.flush_pending_input(host)`. Before parking or closing it, call `driver.cancel_frame_timer(host)`. A close should not accidentally quit other open windows.

The native application menu owns About, Hide, Hide Others, Show All and Quit. Cmd-Q, menu/Dock Quit and logout deliver `Command::QuitRequested`; a custom Cmd-Q menu action will not run unless `host.set_quit_key(false)` released the key. The default `App::command` accepts quit. To implement confirmation or saving, handle this centrally, flush and check all windows, and only then call `host.quit()`. Omit that call to veto quit.

## Linux (experimental)

Enable the `linux-preview` feature. A native run needs an X11/XWayland display, SDL2, a thread-enabled libX11, and OpenGL 4.3. In a mixed desktop where SDL selects a different backend, set `SDL_VIDEODRIVER=x11` before launch.

The Linux `WindowConfig::run` is **unsafe**. Call it on the initial process thread before any Xlib or SDL video use. Until the call returns, the launcher must exclusively own SDL video, event queue/filter, native window and GL context, including in application callbacks and other threads. It rejects an existing SDL event filter and installing its own filter clears queued SDL events; runtime checks cannot prove prior Xlib access did not occur. The [toggle example](../crates/ev-ui/examples/toggle.rs) shows the explicit unsafe boundary.

A standalone executable can instead use `WindowConfig::run_with_close_source` with a caller-owned Unix stream reader, under the same unsafe startup contract. Data on that stream requests an ordinary close; EOF detaches it. The host takes exclusive ownership of the reader and makes it nonblocking. Keep notification writes nonblocking and decide signal policy before SDL startup. This API installs no process-wide signal handlers and does not change signal masks. Ordinary `run` does not use a close stream.

What the preview provides:

- One window; pointer, keyboard, scroll, committed text, preedit and caret geometry, resize and close. SDL 2.0.22 or newer is needed for long preedits. X11 text commits have no originating key ID, so a same-character commit after a shortcut can be ambiguous.
- Ctrl-A/C/X/V, Ctrl-Z/Shift-Z, word movement/deletion with Ctrl and document edges via Ctrl-Home/End. Terminal grids use Ctrl-Shift-C/V and receive plain Ctrl keys. The system text clipboard is read asynchronously (UTF-8, up to 16 MiB, one-second timeout). A new edit or focus change cancels a pending paste; use the widget clipboard API instead of synchronous `Host::clipboard_text`, which returns `None` here.
- Activation, hide, minimize, maximize and desktop fullscreen subject to the window manager. Initial sizes and fullscreen display axes are limited to 4096 pixels. If a window manager resizes beyond that, drawing continues within the driver's viewport limit of 16383 pixels per axis; beyond that it keeps the last picture until the size is supported.
- Registered Ctrl and Meta menu shortcuts produce `Command::Menu`; Ctrl-Alt is left for keyboard layouts. HTTP, HTTPS and mailto URLs use `xdg-open`.

What it does not provide: multiple native windows, a graphical menu bar, native browser views, clipboard images, accessibility, OS-level secure keyboard input, or physical presentation feedback. Masked text fields still mask their content. The software timer tracks the XRandR mode at the window center, falling back to SDL's refresh rate or 60 Hz. SDL input timestamps have millisecond resolution; transparent titlebars, drawable counts, frame lead and sync changes are ignored. Software timer cadence is not physical FPS.

See [the Linux launcher contract](../crates/ev-ui/src/linux/mod.rs) and [testing and performance](05-testing-and-performance.md) for native and headless verification.

## Use one toolkit revision per application

Prefer `ev_ui::draw` and `ev_ui::host` re-exports. If you use other toolkit crates directly, pin all of them to the same Git URL and revision so that shared Rust types are identical. For cross-project development, patch every directly used toolkit dependency to the same local checkout. Remove local patches and check the lockfile before publishing an application.
