# Interrupted atlas uploads

On [1d51066d2bf7311a9dd3564bdd99fef7eeec7590](https://github.com/cirocosta/ev-ui/tree/1d51066d2bf7311a9dd3564bdd99fef7eeec7590),
the first frame displayed the 16 × 16 blue icon ahead of eight older
256 × 256 color images. Seven upload attempts preserved the blue pixels.
The scene reversed the stripe order on attempt 4. Attempt 8 displayed the
reversed stripes on all three paths.

| Attempt | Scene requested | Center 16 × 16 pixels | Metal upload | Metal serial |
| --- | --- | --- | ---: | ---: |
| 0 | Icon | Solid blue | 1,024 B | 1 |
| 1–3 | Stripes in original order | Solid blue | 262,144 B each | 1 |
| 4–7 | Stripes in reverse order | Solid blue | 262,144 B each | 1 |
| 8 | Stripes in reverse order | Red levels 39 through 32 | 262,144 B | 2 |

Each RGB file contains 768 bytes in row-major order. The probes check every
pixel against the expected colors. The files match across Metal, the
OpenGL worker and the stock SDL/X11 launcher. The test compares the center
crop of a 512 × 384 scene at 1×.

## Inspect the recordings

- [Offscreen Metal](metal/profile/README.md) records render-thread intervals
  from `render_measured`. [The CSV](metal/replay.csv) includes the outstanding
  prefix at cold dependency lookup, actual upload bytes and submission
  serial. A warm prefix or sparse cache hit skips lookup and reports zero
  prefix and visible bytes. The first 1,024 bytes
  came from a 2,098,176-byte prefix. Only attempts 0 and 8 reached command
  buffer creation, encoding and commit.
- [OpenGL worker](linux/worker/profile/README.md) measures elapsed time from
  `try_submit` through the wake and `try_reap` on Xvfb with software Mesa.
  The worker returned [seven atlas discards](linux/worker/run.log).
  Packet numbers count attempts. Ready-prefix counts and image dimensions
  establish the expected bytes on Linux. Only Metal measured upload bytes.
- [Stock SDL/X11 launcher](linux/launcher/run.log) used
  `WindowConfig::run` and one application frame request. No input drove
  the retries. An external process sampled the private Xvfb display. The
  final wake closed the app after it had verified the reversed pixels.

The two profiler traces measure different intervals. The worker interval
includes scheduling and waiting. The Metal trace covers the named CPU
stages. Pixel readback happens outside those intervals. Neither recording
measures display latency or sustainable frame rate.

The 256 KiB ceiling covers dirty pixel uploads in a presentation attempt.
A sparse high slot can still grow the slot table, initialize its gaps or
copy existing entries. OpenGL can allocate a larger texture array and copy
resident layers on the GPU. Those costs fall outside the pixel budget.

## Recovery under pressure

In [six stock launcher runs](linux/pressure/repeats.log), the window opened
blank. A wake after 250 ms started a fresh 512 × 512 image on each paint.
The launcher stopped after ten attempts in epoch 0. One subsequent wake
selected a fixed image. Four more attempts completed it. All 256 sampled
pixels [turned green](linux/pressure/recovered.rgb) and no extra paint
followed during the 160 ms observation window. An earlier probe on
[ed2e9b61](https://github.com/cirocosta/ev-ui/tree/ed2e9b610b1465561daaec27b20a8d207bd90bc4)
started pressure during native window creation and counted ten or eleven
paints. The extra paint broke that probe's exact-count assertion. Starting
after window creation isolates the upload sequence.

The driver allows eight restarts as epochs change or custom paint
references higher slots. Alternating existing subsets leaves the count
unchanged. A stable upload has no frame limit. Retained labels and
fields can extend an upload while they rasterize visible glyphs in the
same epoch. A quiet tick after exhaustion does not renew the allowance.

The [scripted driver tests](https://github.com/cirocosta/ev-ui/blob/1d51066d2bf7311a9dd3564bdd99fef7eeec7590/crates/ev-ui/tests/ui/latency/drops.rs)
also exercise a missing drawable, 64 more deferred upload steps and a
second unavailable drawable. The driver parks after that miss. A dropped
follow-up that needs more uploads keeps the startup allowance only while
the window is still on its first retry. The Linux launcher waits for the
current graphics worker reply to confirm a submission.

## Cold labels

A separate [stock launcher probe](linux/cold/run.log) uses bundled Plex
Mono, 20 lines of 64 characters at sizes from 8 to 12.75 in increments of
0.25, and ten prepacked 256 × 256 icons. The [previous build](linux/cold/control.log)
at [601ae5a4](https://github.com/cirocosta/ev-ui/tree/601ae5a4925b7ff52de581318b8ed8887772a20d)
stopped after paint 10. The watchdog ended that run after three seconds.
The same probe now rasterized 128 glyphs on each of ten paints and made
all 1,290 slots ready on paint 11 without new input. All 2,560 sampled
[icon pixels](linux/cold/complete.rgb) were green. The [five repeats](linux/cold/repeats.log)
matched, and no extra paint occurred in the 160 ms observation window.

The offscreen Metal release tests use a deterministic shaper with ten
128-glyph labels in a column or floating layer, then forty 32-glyph
labels without icons. They also cover alternating image replacement,
a two-glyph label too large for its atlas, and long steady uploads.

## Interaction and mixed work

[The 62-frame Metal sequence](atlas-timing.csv) scrolls, resizes and changes
the font weight and theme. It holds 256 earlier 128 × 128 images (16 MiB)
at zero background quota. Every frame matched a simultaneously rendered
control with no backlog. [Frame hashes](interaction.sha256) also match
the earlier 680 × 366 BGRA captures. The [restyle probe](cold-style.log)
records cold, restyled, recolored and resized workloads.

[A separate driver test](joint.log) adds a 321-glyph cold label to eight
color pages. It checks deferred capture, progress without new input and
the latest stripe order. It has different frame counts from the small
icon replay above.

## Verify and rerun

In this evidence directory, run `shasum -a 256 -c SHA256SUMS` and
`python3 verify`. [Revision and platform details](revision.txt) and
[test totals](checks.txt) accompany the recordings. The test totals include
overlapping focused runs.

From an ev-ui checkout containing the recorded revision, set `proof` to the
absolute path of this directory. The following commands inspect the saved
traces using the project's profiler.

```sh
cargo build --locked --release -p ev-ui --example profiler
target/release/examples/profiler load "$proof/metal/metal.trace.json" --summary
target/release/examples/profiler load "$proof/linux/worker/worker.trace.json" --summary
```

Run `bash "$proof/reproduce"` from the checkout to build the recorded
revision in a fresh temporary directory. The script prints the output
directory and retains all samples. On macOS it needs Metal and CoreText.
System fonts and OS versions can affect the historical BGRA hashes.
On Linux it needs SDL2, X11, Xvfb, Mesa with GLX, glxinfo, xdotool,
ImageMagick 7, timeout and sha256sum. Xvfb supplies a private display for
each Linux run.
