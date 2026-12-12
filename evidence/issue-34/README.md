# Metal depth and rounded fill comparison

Depth reduced pooled median GPU time across four Gallery scripts by 27 to 33%. With both changes, the median fell by 33 to 35% and p95 by 14 to 36%. Adding the rounded shader to depth reduced median GPU time for steady and hover frames by 10.5%, scroll by 8.1%, and eight cards over a page by 20.3%. Streaming stayed within 0.4% of depth alone in all three trials.

| Cell | Source | Change |
|---|---|---|
| A | e4491dbdfcaf360f8e52e2dfef8132a2dabc8e70 | baseline |
| B | 8a51cc138c4a3bd686ba0cdf5ba22cc1fa155680 | depth for opaque backgrounds |
| C | 30be39a5987e1591f8073a6454691fa81838ba53 | one-quad rounded shader |
| D | B plus combined-from-B.patch | both |

The only manual resolution in D kept B's generic submit helper in perf_metal.rs and adapted the two calls in C's cards benchmark to use a closure. The source patches and replay script reconstruct the exact trees from A.

## Scope and uncertainty

The test ran on one Apple M6 with 12 CPU cores and 16 GiB of memory, macOS 27.2.1 build 26B131 and rustc 1.99.1. It measured completed offscreen Metal work on 3024 by 1964 textures at scale 2. It cannot establish native frame pacing, drawable wait times, presentation delays, dropped frames or input latency. The machine was busy. One-minute load averages ranged from 18.88 to 24.81. See load.csv for each scene start.

Absolute times shifted between rounds. For example, D versus A on Gallery stream improved median GPU time by about 33% every round, while the p95 improvement ranged from 2 to 47%. On the small rounded control, D reduced the median by 21% but increased pooled p95 by 39%. Pooled quantiles use all samples. The ranges across three rounds describe variability without assigning statistical confidence.

## Controls and costs

* Four overlapping opaque fills moved each frame. B drew twice for four logical instances. Against A, GPU p50 / p95 fell from 1215 / 1588 to 315 / 511 microseconds. CPU encode rose from 3.08 / 8.71 to 3.88 / 11.50 microseconds.
* Four translucent fills and four large-radius fills each moved with no eligible depth candidates. B and A each drew once for four logical instances. Pooled GPU medians agreed within 0.1%. For alpha, A and B encode p50 / p95 were 3.96 / 10.92 and 4.00 / 10.83 microseconds. For large radii, they were 3.67 / 10.17 and 3.63 / 9.87.
* A single rounded card with either opaque or half-alpha fill took one draw and one instance in every variant. C improved median GPU time 6% here. C saved 21% on 6000 small rounded controls and 26% on four high-radius fills. Plain translucent and stacked fills each cost about 0.5% more GPU time in C by pooled median.
* A mixed scene had 178 logical instances, two images, three layers, masked glyphs, clips, shadows, transient fills and a changing palette and opacity. B took 11 draws versus 9 for A. Three fragmented layouts moved the large overlapping fills before, among or after 32 tiny chunks. B took 85 draws versus 49. Depth still saved at least 63% median GPU time in every fragmented trial.
* With one small square per buffer and 256 buffers, B doubled draws from 256 to 512 and raised CPU encode from 28.46 / 82.75 to 49.04 / 134.88 microseconds. GPU medians differed by 0.6%. This stress case shows a real CPU cost.
* All direct samples had zero counted Rust allocations. Gallery streaming reached 16 in a sample in all variants. A and C each had one Gallery scroll sample with two allocations out of 1800. See allocations.csv.

## Method and files

The driver links the four versions in one process with common optimized dependencies and separate crate metadata. It uses the repository's Gallery app with the scripted offscreen presenter, plus direct Metal controls. Each of three rounds ran 40 warm-up events followed by 600 events per scene per variant. The 16 scenes rotated between rounds. Each matched tick ran in one of four orders, ABDC, BCAD, CDBA, DACB. Every implementation went first 150 times per scene per round.

Each of 115,200 timed frames had to advance the submitted serial by one, report a non-skipped render, and complete its own serial before reading GPU time. No readback or explicit GPU completion wait is in the CPU measurement. Gallery samples measured the scripted frame call, with driver render and paint phases. Direct samples measured render_measured. Its CPU encode interval starts after creating the Metal render encoder and ends just after endEncoding. It includes state binding and draw calls. Attachment setup, encoder creation and command buffer commit are outside this interval. Gallery does not expose that interval. Empty fields mean unavailable.

Separate readbacks compared all raw BGRA bytes at scales 1, 1.5 and 2, including fractional geometry, late slot shifts, fractional clips, high opacity below one, palette alpha changes and very large extents. Each variant made 189 captures. All 2,034,525,276 compared pixels matched A. The 64-bit hashes in captures.csv are diagnostic labels. Capture-only timings include different work and are excluded from the measurements.

* tables.md gives pooled p50 and p95 in microseconds, draw counts, logical instances and peak allocations.
* summary.csv gives per-round and pooled nearest-rank quantiles, geometry, counts, retained bytes for direct scenes, index uploads and reuse.
* comparisons.csv gives differences between quantiles in microseconds. The phase field names the source counter. The interaction is D minus C minus B plus A.
* spread.csv gives each percentage change by round and pooled. For B-A the denominator is A. For D-B the denominator is B. A negative value means faster.
* The replay writes all per-frame samples locally in nanoseconds. The shared files contain bounded, per-round aggregates.

## Repeat

Place the files together in the ignored directory shown below. Run from the root of an ev-ui repository containing A on macOS with Metal and the locked Cargo dependencies cached. The script requires a fresh replay directory. It extracts only the supplied experiment and archived source trees. It leaves the checkout and Git state unchanged.

```bash
set -eo pipefail
bundle=.agi.local/four-way-share
(cd "$bundle" && shasum -a 256 -c checksums.sha256)
bash "$bundle/replay.sh"
d=.agi.local/four-way-replay
for step in dependencies libraries fixture link; do bash "$d/$step.sh"; done
bash "$d/measure.sh" capture
for n in 1 2 3; do bash "$d/measure.sh" round "$n"; done
bash "$d/measure.sh" analyze
bash "$d/verify.sh" main
awk -f "$d/spread.awk" "$d/results/comparisons.csv" > "$d/results/spread.csv"
```
