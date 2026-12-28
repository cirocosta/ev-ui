# ev-host

Window, input and frame scheduling interfaces for [EV UI](https://github.com/cirocosta/ev-ui). Applications use `ev_ui::host`.

A main-thread `Handler` receives commands and per-window events. It requests frames, sets timers and reads time through `Host`. A `Waker` coalesces notifications from other threads.

AppKit drives the macOS event loop. Tests use `Script` to inject events and advance time deterministically. The Linux preview loop lives in `ev-ui`.
