# EV UI to-do: Linux readback

Application: [`9fd2dc02`](https://github.com/cirocosta/ev-ui/commit/9fd2dc02195c9f3787ed4d2de3559a8e0d755554), as in PR #53. EV UI Driver, scripted host input, bundled IBM Plex through LinuxShaper, retained OpenGL worker with SDL's offscreen driver and software Mesa. Raw GL RGBA rows were flipped for PNG; no mockup, synthetic browser replica or screen capture. All 89 PNGs came from completed renderer submissions. GIF/clip playback is illustrative, not recorded display cadence. The screenshot is 840×600 pixels (420×300 points at 2×).

The timed variant measured 228 Script frame calls (add and scroll, up to 28 tasks) in Release. p50 = 29.444 μs, p95 = 165.829 μs, max = 2.351 ms. Event enqueue, worker GL execution, wait, pixel encoding, and display were outside the measured interval; capture was serialized after each sample. No FPS or physical latency is inferred.

## Reproduce the same render path

Use a disposable worktree of the application commit above. The scratch-only patch allows SDL offscreen bootstrap and enables the existing test RGBA readback hooks; it does not change paint, shaping, GL shaders, or worker queue behavior. The published example normally uses the stock X11 entry point, without this patch.

```sh
git apply /path/to/scratch-readback.patch
cat /path/to/runner-final.rs >> crates/ev-ui/tests/ui/todo_list.rs
mkdir -p /tmp/ev-ui-todo-evidence
TODO_EVIDENCE=/tmp/ev-ui-todo-evidence SDL_VIDEODRIVER=offscreen \\
  LIBGL_ALWAYS_SOFTWARE=1 MESA_SHADER_CACHE_DISABLE=true \\
  cargo test --release -p ev-ui --features linux-preview --test ui capture_linux_todo -- --nocapture
```

Frame 088 is the screenshot. The native macOS and Linux X11 desktop runs and physical frame pacing are not verified by this capture.
