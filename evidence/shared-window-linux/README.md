# Shared Linux launcher smoke

Launcher `dfc7cae41af21a27c6b436550c68824a29fe5f52` and stacked app `8ec78f29dbb65aa7fe96fcd309976274a782ef66`. No physical display evidence. An isolated scratch patch substitutes SDL offscreen initialization and the idle wake descriptor (no real X11 connection), enables framebuffer dumps, and injects SDL packets on the same SDL thread using application timers. The shared `WindowConfig::run`, Host, EV Driver and retained software-Mesa OpenGL worker still perform actual input routing, builds, submissions, and retirement. This is distinct from the earlier Script-only capture on #53.

- Text and Enter created a row and cleared the draft. [Serial 7](checked.png) shows mouse activation checked it; the log shows Space returned the same row to incomplete.
- Eleven further items yielded a 12-row list. The wheel moved the viewport from items 01–05 to 06–11; [serial 47](scrolled.png) shows the latter.
- A 420×360 to 400×350 change published new geometry and rejected one superseded old-size packet. [Serial 50](resized.png) is the new size. The SDL Close event reached the driver and main returned normally.
- This run deliberately waits at startup and stages cases so that each action encounters the expected current geometry. No performance or frame-pacing conclusions. Stock X11 and macOS desktop checks remain.

Reproduce from a fresh checkout of the stacked app commit: apply [the scratch patch](scratch-smoke.patch), create the output directory, then run:

```sh
mkdir -p /tmp/ev-ui-shared-win
SDL_VIDEODRIVER=offscreen LIBGL_ALWAYS_SOFTWARE=1 MESA_SHADER_CACHE_DISABLE=true \\
  EV_UI_SMOKE_FRAMES=/tmp/ev-ui-shared-win \\
  cargo run --release -p ev-ui --features linux-preview --example todo_list
```

The log and RGBA buffers name every completed submission; the PNGs flip GL’s bottom-first row order. This patch must not be applied to the PR branch.
