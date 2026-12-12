# Reproducing the native depth trace

The source is `450362f4d8860bd6823fedfd95d650add4ecd698`. The E binary retains the integrated shader, renderer and color-only fallback. Its off control supplies zero entries to DepthTarget::attach, so it leaves the color pipeline active and skips the opaque draws. Both controls build the same pipelines, compute eligibility and use the same vertex code. This isolates activating the depth path including attachment setup. It does not compare against a pre-depth revision.

The G binary adds only the separate singleton-area experiment to the same instrumented source. G skips depth for multiple background runs when each chunk with a possible plain fill has a single background and the largest such area, rounded up in point space and scaled by the square of display scale, is below 2048 device pixels. Multi-background candidates and a single run still use E. E and G are separate process launches. Within each process, depth values compare a forced color-only path with ordinary eligibility. Use G's own off control when interpreting differences between launches.

## Display protocol

One borderless, keyless, mouse-ignoring, inactive accessory window uses the production two-drawable Metal layer and display link. The probe does not activate the app, inspect other windows, inject system input, read the desktop image or read back GPU pixels. The initial content area is 960 by 600 pt. The harness checks focus, activation, visibility, requested size, actual drawable size and a new serial for every sampled frame. A 40-second watchdog bounds each full trace and a separate deadline bounds the process. The host drains callbacks for 750 ms before closing. These measurements concern macOS drawable presentation receipts. There was no physical display or camera timing.

The resize fixture invokes the same lifecycle as crates/ev-host/tests/mac_window/probes.rs. It sends viewWillStartLiveResize, changes the native NSWindow content size and ends with viewDidEndLiveResize. This exercises real window geometry, the production external resize branch in sync_layer and the host's resize clock. It avoids Window::set_size, which sets a programmatic flag and bypasses that branch. The gesture counter must increase at the start and record an end time after release. AppKit's own NSWindow.inLiveResize value is logged independently. The trace is a scripted lifecycle replay. A user dragging a window edge can take a different path.

Each resize request is scheduled 1.5 ms after the preceding sample. It waits for the matching Resized event before accepting a frame. A rapid sweep changes content dimensions by 4 by 2 points per clock frame for 24 steps up and 24 down. A second sweep changes dimensions by 8 by 4 points for 8 steps up and 8 down, holding each new size for three draws. Four changes of 24 by 12 points hold each new size for six draws. Six final draws at the settled size follow release. Repeated samples with the same dimensions belong to the current request until the next size or release.

## Other scenes

Gallery uses the real application and Driver with frozen status, the perf_window inline preparation pool, and a forced presentation for every draw. It prewalks 104 steps, returns to row 150000, warms eight frames and moves by 40 points per sample for 96 frames. Resizing starts at that same row with no scrolling. The direct controls build a frame on each callback and submit through MetalPresenter. Tiny moves 256 singleton 16 by 16 point opaque fills in separate one-instance blocks. Packed uses identical geometry in one block. Mixed adds eight overlapping large, opaque rounded cards in their own blocks. The slot moves 0 through 7 pt repeatedly. Tiny and Mixed run 64 measured frames per block and Packed runs 40. E runs off/on/on/off per scene. G reverses the first pair to on/off and omits resize. All phases, including warmup, remain in the raw files.

## Clocks

All raw times use nanoseconds in the native media timebase, except raw_present_bits, which contains the original double-precision seconds as bits. callback_ns spans the host handler's frame body including preparation, input changes, driver or direct draw and next-step scheduling. driver_ns covers the Gallery driver call or the direct frame construction and presentation. render_ns and paint_ns come from Gallery phases and are unused on direct scenes. metal_ns covers the renderer call. drawable_ns measures nextDrawable. attach_ns includes target creation and assignment. creation_ns includes texture allocation and replacement only when the target changes. made counts successful creations. encode_ns covers immediately after encoder creation through endEncoding. It excludes allocation, acquisition, commit and GPU execution. The request-to-submit endpoint is the driver return.

The assigned receipt slot follows each specific renderer serial through both asynchronous callbacks. gpu_ns is GPUEndTime minus GPUStartTime. present_ns is the drawable's presentedTime. A positive timestamp confirms presentation. A callback reporting zero and a callback absent at drain are separate outcomes. A missing latency is never replaced by zero. The analyzer reports the first positive for each request and whether it occurred by the next request or release. Pooled and per-block quantiles use nearest ranks. Paired deltas subtract the off value from the on value for equal scene, phase and step within each pair. The paired count checks report any geometry, kind, anchor, instance or placeholder mismatch.

The callback duration includes the probe checks, preparing the next sample and any inline pool work. allocs counts thread allocations inside driver_ns only. Each launch uses three renderers with independent serials. Gallery handles Scroll and Resize, the one-instance-block renderer handles Tiny and Mixed, and the larger-block renderer handles Packed. The global id is unique within a launch. The zero callback and completion counts in the raw files would indicate missing callbacks, while positive callback counts with a zero presentedTime indicate explicit zero reports.

The analyzer writes quantiles.csv and coverage.csv per block and pooled, pairs.csv for mismatches, paired.csv for matched deltas, resizes.csv for each size request and first.csv for first-presentation summaries. In gestures.csv the counts and worst samples cover every draw from first request through settled. The largest interval between positive timestamps includes the warm-up to capture the gap across the first size change. The first-request-to-positive metric allows subsequent sizes and identifies the next confirmed frame of any size, unlike first.csv. The release metric requires a new settled submission. IDs in gestures.csv and resizes.csv refer to the launch CSV.

## Replay

Place the flat bundle together in `.agi.local/native-depth-share` in a clone with the pinned commit, locked Cargo dependencies cached and a fresh replay directory. Run the build commands from the clone root. Building opens no windows.

```bash
set -eo pipefail
bundle=.agi.local/native-depth-share
(cd "$bundle" && shasum -a 256 -c checksums.sha256)
bash "$bundle/replay.sh"
```

To reanalyze just the supplied traces, use a fresh directory without launching the host.

```bash
mkdir .agi.local/depth-analysis
rustc --edition 2024 "$bundle/analyze.rs" -o .agi.local/depth-analysis/analyze
cp "$bundle/E.csv" "$bundle/G.csv" .agi.local/depth-analysis/
(cd .agi.local/depth-analysis && ./analyze E G)
for name in quantiles coverage pairs paired resizes first gestures; do
    cmp "$bundle/$name.csv" ".agi.local/depth-analysis/$name.csv"
done
```

The next command opens two successive accessory windows. Run it only in an unlocked interactive desktop session with a free display and GPU.

```bash
cd .agi.local/native-depth-replay
bash run.sh visible-accessory
(cd results && ../bin/analyze E G)
```
