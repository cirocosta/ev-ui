# EV UI rendering research: damage tracking, target ownership and the cost of a full-window copy

Decision: **do not add unconditional native framebuffer retention, a full-screen copy, speculative tile cache or extra layer.** Investigate only if a representative downstream native workload is GPU-bound on small changes. This is a source and owned offscreen measurement, not an issue reopening or a production patch.

## How real rendering engines keep pixels valid

- [Chromium BufferQueue, pinned f7de62a](https://chromium.googlesource.com/chromium/src/+/f7de62a04f2e19a44660918dc2fd84d98caa6ae3/components/viz/service/display_embedder/buffer_queue.cc#41): the renderer owns SharedImage identities and accumulates damage on displayed, available and in-flight buffers; an unknown next buffer is treated as entirely dirty. Successful swap advances ownership; skipped swap conservatively dirties all. This is more than knowing a drawable's ID.
- [WebKit RemoteLayerBackingStore, pinned b997695](https://github.com/WebKit/WebKit/blob/b9976953010d15d41d87b313d57ff746e81b9625/Source/WebKit/WebProcess/WebPage/RemoteLayerTree/RemoteLayerBackingStore.mm#L174-L188): layer backing has explicit front-buffer availability/volatility state and forwards a dirty region to its owned image-buffer set. Missing front or unsupported partial repaint forces full damage. The layer can be independently updated instead of regenerating an opaque window bitmap.
- [Firefox/WebRender design, pinned 300cd2a](https://github.com/mozilla-firefox/firefox/blob/300cd2a1df86beb0fe2708782c0862fc92b089a3/gfx/docs/RenderingOverview.md#L339-L366): grouping into pictures/slices, retained tiles, and tile-level invalidation localize rasterization; they are separate from compositing. [Servo upstream discussion](https://github.com/servo/servo/issues/48756) distinguishes draw, native and layer compositor modes. No assumption that EV needs a web-sized tile system.
- [Apple load/store guidance](https://developer.apple.com/documentation/metal/setting-load-and-store-actions/): loading preserved values has a memory cost; choose actions to match actual coverage. [CAMetalLayer framebufferOnly](https://developer.apple.com/documentation/quartzcore/cametallayer/framebufferonly) allows display-oriented optimization but forbids read/write or sampling; [onscreen presentation](https://developer.apple.com/documentation/metal/onscreen-presentation) distinguishes app-owned textures from presentable drawable content.

## Current EV UI

Exact main b56ad9b81d06923ed638f13feb11a9e9e10fe673. [Metal damage](https://github.com/cirocosta/ev-ui/blob/b56ad9b81d06923ed638f13feb11a9e9e10fe673/crates/ev-draw/src/metal/damage.rs) is already conservative: only an owned offscreen target whose retained previous command fence is the identical completed buffer, same palette/clear/scale/atlas/contrast and no images can use partial damage. It checks old/new geometry and owner generations; unknown/large regions go full. [Offscreen target](https://github.com/cirocosta/ev-ui/blob/b56ad9b81d06923ed638f13feb11a9e9e10fe673/crates/ev-draw/src/metal/offscreen.rs) is shared BGRA8; [native renderer](https://github.com/cirocosta/ev-ui/blob/b56ad9b81d06923ed638f13feb11a9e9e10fe673/crates/ev-draw/src/metal/mod.rs) chooses framebufferOnly=true. A native drawable pooling identity is not proof of starting pixels; do not extend this algorithm onto it.

## Actual isolated Metal experiment

Mac ARM64, task-owned offscreen only, current ev-draw source unchanged. Add dot_damage_probe.rs to crates/ev-draw/tests in disposable clone, build cargo test --locked --release -p ev-draw --test dot_damage_probe --no-run. Run binary with DOT_DAMAGE_MODE=full/partial DOT_DAMAGE_ROUNDS=300 --exact dot_owned_damage_probe --nocapture --test-threads=1. 12 warm frames, 300 measured each, six AB/BA pairs. Same 3024x1964 @2x frame of 196 static text/background rows, toggle one caret. Full alternates two preallocated targets so previous fence cannot match; partial retains one. Wait for GPU outside timed encode/commit; use actual renderer last_gpu_time. Draw-call assertions on every measured frame guarantee which path ran; compare final pixels to fresh full render on every run; 51-frame control verifies final caret-off pixels too. No window, display, attach to user process, or physical FPS.

Median of six per-run percentiles, microseconds (not pooled percentiles):

| Workload | CPU p50 | CPU p95 | CPU p99 | GPU p50 | GPU p95 | GPU p99 |
|---|---:|---:|---:|---:|---:|---:|
| Full | 8.396 | 9.209 | 10.062 | 258.625 | 338.584 | 548.562 |
| Partial | 10.834 | 11.396 | 13.354 | 43.938 | 80.625 | 153.896 |

GPU median ~215us less for this artificial sparse change; CPU encode adds ~2.4us. Actual EV Profiler 10000 frames per run (self-built binary SHA 33047e1eebd03c106ee6c52a9b12f535a1c539ec4bb3c117fa311f9ec7507183), only owned task PIDs 66984 and 67008. Both 526 total CPU samples; same named test thread 175→208, partial Area::include_changes 29 ms cumulative; GPU measured by renderer completion timestamp, not CPU sampling. Raw trace bundles excluded; gzip XML exports exact. Draw test binary SHA in draw-binary-sha.txt.

## What would get that result to the display?

Separately measured real GPU transfer/composite lower-bound on owned 3024x1964 BGRA8 textures. Native Swift Metal probes only, not app changes. Compile swiftc -O copy.swift -o copy and swiftc -O composite.swift -o composite. Copy shared/private 300, six AB/BA pairs; composite 300 six runs; repeat DOT_TEXTURE_ENTROPY=random (deterministic pixel noise). Wait for successful command and positive hardware GPU times, no display. Solid texture is compressible, random texture is high entropy, not representative workload claims. Median of per-run GPU p50:

| Whole target operation | Clear source | Random source |
|---|---:|---:|
| Shared→private blit | 107.562us | 277.478us |
| Private→private blit | 107.562us | 276.978us |
| Private→render-target textured triangle | 78.791us | 288.187us |

The texture is 23,756,544 bytes (22.66 MiB) per extra window target; a full copy's logical read+write at 120 Hz is ~5.70 GB/s, not measured physical bandwidth. Lower-bound arithmetic (separate submissions, not additive latency proof): sparse update + cheap composite ~123us vs full draw ~259us; sparse + random composite ~332us, worse than direct full. Also loses or changes load/store and native display optimizations; a blit to a drawable would require changing framebufferOnly. GPU DVFS, composition, shared/private storage, images, overlap, resize and actual UI behavior are not controlled by this isolated split.

The best improvement may be no change: the direct renderer is already well-batched. A justified future experiment must use a measured dense/expensive native scene with localized changes, 3-way compare full/direct vs private retained target + shader-copy vs a bounded explicit display-layer backing where there is a genuine independent layer. Reuse existing frame/slot generation ownership and keep full fallbacks, test random/repeated/complex alpha, image and atlas changes, resize, dirty regions and two windows, avoid an extra frame queue or synchronous wait. Measure total CPU, GPU,presented 120Hz pacing/input latency, memory, bandwidth/power and image parity before choosing any change. Do not promise a universally cheaper full-window retained target.

Follow-up: [retained panel translation, alpha and CPU evidence](retained-panel/README.md) (existing slots, no additional texture or render thread).
