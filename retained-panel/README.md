# Follow-up: translated geometry for an animated Details-like drawer

**Decision:** Keep an opaque, fixed-width spring-driven overlay on the existing retained chunk/slot path. Do not introduce a second compositor, texture, generalized transform tree, or opacity layer on the strength of this experiment. The measured cost avoided is small in absolute terms; the existing ordinary frame rebuild is already allocation-free and reuses the GPU index list when chunk spans do not change. A special slot-only fast lane needs a demonstrated downstream bottleneck and valid interaction state.

## Reference implementations

- [Qt Quick renderer, batch roots](https://doc.qt.io/qt-6/qtquick-visualcanvas-scenegraph-renderer.html#batch-roots): changing transform nodes with complex descendants can form batches whose geometry lives on the GPU while the root transform changes. New descendants invalidate the affected batch, not every other batch.
- [Qt Quick, layer vs item opacity](https://doc.qt.io/qt-6/qml-qtquick-item.html#layer-opacity-vs-item-opacity): independently fading draws produces overlapping-alpha artifacts; a texture can represent a composed subtree if correct group opacity is required. That is a separate, more costly feature than translation.
- EV UI exact `b56ad9b81d06923ed638f13feb11a9e9e10fe673`: [Frame slots and late rewrite](https://github.com/cirocosta/ev-ui/blob/b56ad9b81d06923ed638f13feb11a9e9e10fe673/crates/ev-draw/src/frame.rs#L33-L58), [Painter::draw](https://github.com/cirocosta/ev-ui/blob/b56ad9b81d06923ed638f13feb11a9e9e10fe673/crates/ev-ui/src/paint.rs#L793-L825), [Metal shader](https://github.com/cirocosta/ev-ui/blob/b56ad9b81d06923ed638f13feb11a9e9e10fe673/crates/ev-draw/src/metal/shader.metal#L121-L147). Painter currently emits per-unit slots and skips empty clip; renderer compares span identities, can reuse its GPU indices and uploads current slots. Shader rounds translations to device pixels. Slot opacity multiplies each primitive's color; a nonopaque fill leaves the eligible opaque-depth path. Metal BGRA8Unorm stores sRGB color values blended in gamma space, not linear-light intensity.

## Actual owned offscreen test

Mac ARM64, release, no production source changes; add the provided `dot_panel_probe.rs` to `crates/ev-draw/tests/` at the exact EV UI revision and build `cargo test --locked --release -p ev-draw --test dot_panel_probe --no-run`. At 1x and 2x, compare 20 actual Metal renders of a small (640x360 logical) opaque panel over retained chat: repeated fractional steps, reversal, almost hidden, completely outside viewport, then reopening. Alternate one stream-tail chunk as a positive invalidation case. `Frame::same_draws` exact parity and pixel-for-pixel comparison against the ordinary rebuilt frame, independently assert the panel edge against the shader's rounded device coordinate. After initialization, the ordinary rebuild and late rewrite both use zero index bytes on unchanged spans; the first submission when a tail chunk changes must rebuild the index list. This proves renderer behavior for the synthetic frame, not click routing or native frame pacing. No window, production data, or systemwide profiling.

At 1x, x=400.00/400.10/400.20/400.30 maps to device 400/400/400/400; at 2x, 800/800/800/801. At full close the red edge is outside the viewport. This is a useful reason to verify near-rest motion and hit testing together, not to change snapping globally.

At opacity 0.5, actual overlapping white draws over black store channel 191; a single white draw stores 128. For the overlap of an opaque white group faded once, the equivalent single white draw gives 128. This is an actual GPU control of per-draw versus group alpha at one pixel; not a separate group-composition texture implementation. No fade on the panel in the translation test; if a scrim is useful, render it separately.

## Actual CPU stage (not whole frame)

Six alternating AB/BA pairs, 100,000 frames per mode per pair. 72 chat chunk placements (shared row plus two alternating tail chunks) + 31 already-prepared panel chunks, all ordinary frame builds and all late-slot updates use the same geometry. Every 16th frame switches a chat tail chunk. Candidate must rebuild on that content change; it cannot retain an outdated frame. Both warm builder paths have 0 thread-local EV Gauge allocations and 0 requested bytes, and exact final frame equality. Each timed sample is the mean of 100 frame constructions, so percentiles describe batch means, not individual frame tails.

| Stage | Rebuild | Late slot (plus rebuild every 16th) |
|---|---:|---:|
| Median of six run batch p50 | 522 ns | 30 ns |
| Median of six run batch p95 | 527 ns | 36 ns |
| Median of six run batch p99 | 573 ns | 37 ns |
| Frames rebuilt per 100k | 100000 | 6249 (first frame warmed) |

~0.49 microseconds avoided in a synthetic frame-list construction step. At 120 Hz that is ~0.006% of the 8.33 ms frame interval, not a demonstrated downstream latency win. Existing cached layout/paint still needs to be measured through the actual UI driver; no additional renderer machinery is justified by this microbenchmark alone.

Self-built `cirocosta/ev-profiler` exact `384f3fc42b9363c68314bda3465e528fc5cad42a`, commands `DOT_PANEL_MODE=rebuild|late DOT_PANEL_ROUNDS=200000 ev-profiler record DIR --time-limit 60s -- BINARY --exact dot_panel_build --nocapture --test-threads=1`, same binary and 20M iterations, own launched PIDs 72625/72729. Selected test thread 10709→788 samples; `Frame::draw_spans` cumulative 7.61 s→544 ms. Build activity began concurrently during the profile capture, so use it to attribute CPU work, not as controlled wall-clock results; the matched runs were before the competing build. Exports and summaries included. Exact-source offscreen test and release binary hashes included. No physical 120 Hz or input-to-display claims.

## Before an actual drawer implementation

- Keep the semantic layout/input position, clip, accessibility frame and drawn panel in agreement. Raw fractional animation position is not automatically the displayed edge. Use an authoritative position and test edges/reversals at 1x/2x and complete-close click-through. This isolated draw test has no interaction model; it cannot provide those results.
- Use a shared display-driven motion clock; stop requesting frames when motion and other changes settle; honor Reduce Motion. If the panel changes width, content, clip visibility, atlas state or layer order, preserve normal invalidation. A new stream chunk must not be missed.
- Use current painter first. Only if a complete native workload shows expensive repeated CPU construction at 120 Hz should a late-slot path be considered. Compare same stream, panel, pointer, native display and run against current builder. Measure actual frame/presentation and input separately from CPU profiling; confirm no new idle wake or allocations.
