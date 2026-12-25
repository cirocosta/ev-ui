# Platforms and integration

## macOS: the native host

`WindowConfig::run` runs one AppKit window on the main thread and sets up
CoreText and Metal. Set `WindowConfig::fonts` to register your own fonts;
[ev-fonts] supplies IBM Plex. Text layout is
currently left-to-right. To expose accessible children in the window group,
provide a snapshot with [`Ui::set_semantics`] and handle `Event::Semantic`.
The host exposes only the elements the application describes.

If you own the host loop, use [`WindowConfig::open`] and retain one driver
per window. Route events by window ID and timers by `driver.frame_timer()`.
Forward process-wide wakes to each driver's `Handler::wake`.

- Intercept `CloseRequested` so closing one window keeps its peers running.
  Call [`driver.flush_pending_input(host)`] **before** checking for unsaved
  edits. A text field can still have a keystroke waiting for its next frame.
  Call `driver.cancel_frame_timer(host)` before parking or closing the window.
- Cmd-Q, Quit in the application menu, Quit in the Dock and a logout
  each deliver `Command::QuitRequested`. The host owns the application
  menu (About, Hide, Hide Others, Show All, Quit): a menu item of yours on
  Cmd-Q never runs, unless `host.set_quit_key(false)` frees the key for an
  application that lets people rebind Quit.
- The default `App::command` accepts `Command::QuitRequested`. If you need
  to save or ask first, handle quit centrally. Flush each driver's input,
  check all windows and save before calling `host.quit()`. Omit that call
  to keep the app running.

Opening a window builds renderer resources synchronously. If an existing
window is already animating, the [second-window example] shows how to
open just after forwarding its next frame. Don't wait for a frame from an
idle or hidden window. Budget arena blocks and prepare workers per window
rather than tuning them by guesswork.

## Linux: experimental X11 preview

Enable `linux-preview`. The launcher needs an X11 display, SDL2,
thread-enabled libX11 and OpenGL 4.3. Use the same app and theme factories
as the Mac, with this difference: `WindowConfig::run` is unsafe on Linux.

The launcher requests X11, including XWayland on mixed desktops. If
SDL picks another backend, set `SDL_VIDEODRIVER=x11` before launch.

Call it on the initial process thread **before any Xlib or SDL video use**.
Until it returns, leave SDL video, its event queue and filter, the native
window and the GL context exclusively to the launcher, including in
callbacks and other threads. It rejects an existing filter, and setting
its own filter clears queued SDL events. Runtime checks cannot prove
that no Xlib call already happened. See the [to-do startup code].

The host can hide, activate, minimize, maximize and toggle desktop
fullscreen. The window manager controls placement. Fullscreen requires
a display no larger than 4096 pixels on either axis. Windows ask for the
same maximum, but still draw if a window manager makes them larger. The
limit is then the driver's viewport size, up to 16383 pixels per axis.
Over that limit the app keeps running, but the window keeps its last
picture until it is small enough again.

Text fields support Ctrl-A/C/X/V, Ctrl-Z and Ctrl-Shift-Z. Hold Ctrl to
move or delete by word with the arrow keys, Backspace and Delete.
Ctrl-Home and Ctrl-End reach the document edges. Copy and paste
use the system text clipboard. A worker reads UTF-8 selections up to
16 MiB with a one-second timeout. New editing input or a focus change
cancels a pending paste. Use the widget clipboard API. The synchronous
`Host::clipboard_text` returns `None` on Linux.
Terminal grids use Ctrl-Shift-C/V
for copy and paste and still receive plain Ctrl keys.

Registered Ctrl and Meta menu shortcuts deliver `Command::Menu` with
the declared modifiers. Ctrl-Alt stays available for keyboard layouts.
`Host::open_url` uses `xdg-open` for HTTP, HTTPS and mailto links.

Committed text, keyboard, pointer, scroll, resize and close work in this
preview. The host forwards SDL preedit and caret rectangles. Use SDL
2.0.22 or later for long preedits. Clipboard images, accessibility, browser views,
a graphical menu bar, and multi-window `open` do not. Masked fields do not enable
OS-level secure keyboard input. X11/SDL text commits have no originating
key ID, so a same-character commit immediately after a shortcut can be
ambiguous. Input timestamps are in milliseconds. The software frame
timer follows the XRandR mode at the window center. It falls back to
SDL's refresh rate or 60 Hz when the mode has no timing. Use it to
check interaction. It cannot report physical FPS.

## Use one toolkit revision per application

Prefer the toolkit's `ev_ui::draw` and `ev_ui::host` re-exports. If you
take direct dependencies on other toolkit crates, pin the same Git URL
and revision for all of them. For a local cross-repo experiment, patch
every directly used toolkit crate to the matching local checkout, then
remove the patches and check your lockfile before publishing.

[`WindowConfig::open`]: ../crates/ev-ui/src/mac/mod.rs
[`Ui::set_semantics`]: ../crates/ev-ui/src/ui.rs
[`driver.flush_pending_input(host)`]: ../crates/ev-ui/src/driver.rs
[ev-fonts]: ../crates/ev-fonts/src/lib.rs
[second-window example]: ../crates/ev-ui/examples/window_open.rs
[to-do startup code]: ../crates/ev-ui/examples/todo_list.rs

[Home](../README.md)
