# Depth for rounded interiors

E reduced GPU time on large opaque cards without adding draws or changing the instance format. It is a scratch follow-up to the four-way comparison. D combines 8a51cc138c4a3bd686ba0cdf5ba22cc1fa155680 with 30be39a5987e1591f8073a6454691fa81838ba53 via combined-from-B.patch. E adds only rounded-center-from-D.patch.

The plain-fill hint still controls depth attachment. When a pass already runs, its vertex shader can write the center of an unbordered opaque rounded fill with whole-device-pixel geometry. Each side must exceed four radii and area must reach 6400 device pixels. Inset each edge by the rounded-up radius plus a guard pixel, with a minimum two-pixel inset. Apply the slot clip after the inset. The original blended quad still covers the entire rim. The extra guard excludes uncertain edge pixels. Glyphs, shadows, segments, borders and special square ends stay on their existing paths.

| Scene | D GPU p50 / p95 us | E GPU p50 / p95 us | Median change |
|---|---:|---:|---:|
| Gallery steady | 503.8 / 1198.5 | 420.6 / 1137.2 | -16.5% |
| Gallery hover | 504.6 / 562.7 | 421.3 / 523.1 | -16.5% |
| Gallery scroll | 143.6 / 206.2 | 129.5 / 167.8 | -9.9% |
| Gallery stream | 411.5 / 891.8 | 410.2 / 897.5 | -0.3% |
| Eight cards over a page | 470.4 / 472.8 | 302.4 / 302.9 | -35.7% |
| One card alone | 225.5 / 227.2 | 225.5 / 227.1 | 0.0% |
| Mixed | 578.0 / 807.8 | 576.4 / 934.0 | -0.3% |

In each mixed scene half the samples use an opaque card palette and slot. Those samples saved 97 to 106 microseconds at the median. The other half changed palette alpha to 123 or slot opacity to 0.9995. Their medians changed by less than half a microsecond. The split matters when the aggregate median lands between groups. See mixed.csv.

Paired trials alternated DE and ED. Three rounds of 16 scenes, 40 warm and 600 measured samples per scene and variant produced 57,600 serial-checked frames. Draws, logical instances, storage, layer counts, image counts and uploaded index bytes matched. Direct samples counted zero Rust allocations. No visible windows were used. Load averages ranged from 16.82 to 20.36 on one Apple M6. Compare within these pairs. Absolute times varied from the earlier four-way run. The mixed and streaming p95 readings warrant separate native follow-up.

Ordinary 189 captures plus 126 additional captures with a forced opaque backdrop matched byte for byte over 1,130,291,820 pixels. The extra controls require two draws, so late shifts, fractional clips, resize and palette changes exercise active depth. The first draft of that fixture omitted the backdrop from its rescale warm-up. The draw-count assertion caught it and the complete run used the same two chunks on both targets.

## Measurement and reproduction

This was an offscreen Metal comparison on 3024 by 1964 textures at scale 2, using macOS 27.2.1 build 26B131 and rustc 1.99.1. Each timed sample required a new submission, no skipped render and completion of the same serial before reading the GPU interval. CPU time covers the Gallery script frame or direct render_measured call. Direct CPU encode runs from just after the render encoder is created through endEncoding. It excludes attachment setup, command buffer commit and waiting on completion. Gallery exposes render and paint phases. Empty fields indicate unavailable data.

The statistics are nearest-rank quantiles. summary.csv includes pooled values and individual rounds. spread.csv gives the percentage change in each quantile. load.csv contains load at scene start. All completed samples are included. The scripts regenerate raw nanosecond samples. Separate BGRA comparisons at scale 1, 1.5 and 2 are in captures.csv and active.csv and are excluded from the timing results.

Place the bundle files together under the ignored directory below. Run from an ev-ui repository containing e4491dbdfcaf360f8e52e2dfef8132a2dabc8e70. The script expects macOS with Metal, locally cached locked Cargo dependencies and a fresh replay folder. It uses git archive without modifying the checkout or its Git state.

```bash
set -eo pipefail
bundle=.agi.local/center-share
(cd "$bundle" && shasum -a 256 -c checksums.sha256)
bash "$bundle/replay.sh"
d=.agi.local/center-replay
bash "$d/dependencies.sh"
bash "$d/libraries.sh" D
bash "$d/fixture.sh" D
cd "$d"
bash centers/build.sh
bash centers/measure.sh capture
bash centers/active.sh
for n in 1 2 3; do bash centers/measure.sh round "$n"; done
bash centers/measure.sh analyze
bash verify.sh centers
awk -f spread.awk centers/results/comparisons.csv > centers/results/spread.csv
bash centers/mixed.sh
```
