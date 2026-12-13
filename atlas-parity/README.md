# A small visible icon ahead of 2 MiB of pending images

These captures use [the integrated PR head](https://github.com/cirocosta/ev-ui/tree/41dabd5e5062aa4829ba5548ddcc4e1554dd3918)
on [macOS with Metal and Linux with Xvfb](revision.txt). The same
512 x 384 scene produced identical 16 x 16 RGB crops in three independent
paths. The launcher received one application frame request and no input
during retries. On attempt 4 we reversed the target stripe order.

| Attempt | Visible 16 x 16 crop on all paths | Metal pixels uploaded | Metal submission serial |
| --- | --- | ---: | ---: |
| 0 | Blue icon | 1,024 B | 1 |
| 1 to 3 | Blue icon | 262,144 B each | 1 |
| 4 to 7 | Blue icon | 262,144 B each | 1 |
| 8 | Reversed stripes | 262,144 B | 2 |

The first frame referenced a 1 KiB icon behind eight older 256 x 256 RGBA
images. The [measured replay](metal/replay.csv) records 2,098,176 B in that
dirty prefix. Only the icon uploaded. A later draw needed the eight images
and took eight bounded steps. The 256 KiB allowance covers dirty atlas
pixels per attempt. Slot metadata, texture growth copies and other work
have separate costs.

## Read the two profiles

[![Offscreen Metal render stages](metal/profile/profile.png)](metal/profile/README.md)

[Metal trace](metal/metal.trace.json) covers render-thread stages, with
359,750 ns in atlas work across all nine attempts. Only the first and
last attempted frames reached encoding and commit. The GPU readback used
to verify pixels happens outside these stages.

[![X11 OpenGL worker return intervals](linux/worker/profile/profile.png)](linux/worker/profile/README.md)

[The worker trace](linux/worker/worker.trace.json) measures submit through
reap on software Mesa, including scheduling. [Worker reports](linux/worker/run.log)
show seven deferred packets. [Stock SDL/X11](linux/launcher/run.log) used
`WindowConfig::run` with an external reader on the private X display.
The worker and Metal timings measure different work. Neither trace
establishes hardware FPS or end-to-end display latency.

## Progress and correctness

* [62 scroll, resize and style frames](atlas-timing.csv) matched the
  [control frame hashes](interaction.sha256) with 16 MiB of older images.
  [Cold and warm controls](cold-style.log) distinguish a cold lookup from a
  warm cache hit. [Mixed text and images](joint.log) finished on attempt 9.
* [Cold X11 window](linux/cold/run.log) finished 1,280 glyphs and ten icons
  by paint 11. [Replacement pressure](linux/pressure/run.log) parked after
  ten attempts. A single independent wake completed a stable image in four.
* [Mac check](checks.txt) passed 2,126 tests with four ignored. The
  [release run](release.txt) passed 144 UI and 65 drawing tests. On Linux
  [1,903 passed and 19 were ignored](linux/suite.txt). The separate
  [X11](linux/x11-tests.txt) and [focused](linux/targeted.txt) runs
  passed 16 and 138 respectively. Focused counts overlap the suites.

The [owner and background wake probes](wakes/README.md) cover 24 additional
launches. Run `python3 wakes/verify` to check them.

## Verify

From this folder run `shasum -a 256 -c SHA256SUMS` and `python3 verify`.
The verifier checks the 27 raw RGB samples against the expected colors,
the cross-platform deferred sequence, trace durations and recovery images.

To rebuild the probes from an ev-ui checkout containing the recorded
commit, set `proof` to this folder's absolute path. Run
`bash "$proof/reproduce"` from the checkout. It builds an archive in a new
temporary folder and leaves the output there. On macOS it needs Metal and
CoreText. Fonts can affect exact BGRA hashes. On Linux it needs SDL2,
X11, Xvfb, Mesa with GLX, glxinfo, xdotool, ImageMagick 7, timeout and
sha256sum. Open a recording with
`cargo run --locked --release -p ev-ui --example profiler -- load "$proof/metal/metal.trace.json" --timeline --track 1`.
