# Inspect EV UI recordings

The EV UI workspace includes a trace inspector named **`profiler`** (Cargo package `ev-profiler`). It is distinct from the standalone [EV Profiler](https://github.com/cirocosta/ev-profiler) binary `ev-profiler`. Use the workspace inspector for EV UI draw and presentation traces; use a sampling profile to attribute CPU work. The [performance guide](../../docs/05-testing-and-performance.md) explains the measurement boundaries.

## Build and inspect

From the workspace root:

```sh
cargo build --locked --release -p ev-profiler
profiler="$PWD/target/release/profiler"
"$profiler" --help
"$profiler" load run.trace --summary
"$profiler" load run.trace --track 3 --range-ms 150..300 --summary
```

Substitute your recorded file. Track numbers start at one. The summary's full sample bounds run from the first sample to one ns past the last, excluding markers. The selected range affects the result, not those full bounds.

For a downstream application pinning the toolkit, `cargo install --locked --git https://github.com/cirocosta/ev-ui --rev REV ev-profiler` installs the inspector at that same revision (replace `REV`). Cargo's `CARGO_NET_GIT_FETCH_WITH_CLI=true` can use Git authentication when access is required.

Supported inputs include Instruments bundles/XML, macOS sample, perf-script output, folded stacks, speedscope, Chrome Trace, V8 profiles and processed Firefox/Samply JSON, bounded at 256 MiB of input/expanded data. On Linux, enable `linux-preview` to open files in an X11/XWayland window. `--summary` remains headless. The live inspector and screenshot option require macOS.

```sh
perf script --ns -i perf.data -F comm,pid,tid,cpu,time,event,ip,sym,dso > run.perf
"$profiler" load run.perf --summary
# With the Linux preview enabled:
cargo run --locked --release -p ev-profiler --features linux-preview -- load run.perf
```

## Capture and compare

```sh
"$profiler" record -- "$profiler" --benchmark --null --frames 24000
```

Replace the command after `--` with a representative workload; keep release symbols. Xcode's Time Profiler on macOS or Linux `perf` needs the corresponding installation and sampling permission. Use `--output` before `--` with a new `.trace` (Mac) or `.perf` (Linux) path. A saved capture can remain after failure, including incomplete traces or a failed perf export; inspect the error and existing file before retrying. Do not mistake a recorder error for a healthy result.

For comparisons, choose matching measurement unit, workload and thread; perf events/modifiers must also match. A report requires a new directory and includes Markdown and, on macOS, screenshots. Check symbols, paths and labels for private data before sharing.

```sh
"$profiler" after.xml --track 3 --compare before.xml --baseline-track 2 --report comparison
```

When each round uses a fresh worker, combine sequential workers with an explicit track list:

```sh
"$profiler" load after.xml --track 11,15,20 --summary
"$profiler" load after.xml --track 11,15,20 --compare before.xml \
  --baseline-track 11,15,19 --report workers
```

Lists construct a temporary track, keeping original clock positions and gaps. The range filter uses that clock. Track lists must have compatible units/events, nonempty timed point measurements, disjoint sample times and no marks or thread CPU deltas; with either side using a list, explicitly select both sides (one may be a single track). Verify the workload's track membership; names are never used to combine them automatically.

## Read a presentation trace

For Chrome traces emitted by the toolkit, `--summary` and the report include whole-recording presentation diagnostics. A clock draw is on time if presentation is no more than 1.5 refresh intervals after its target; a normal draw may be shown approximately one interval after its target. The inspector applies this rule to immediate/resize estimates too, so don't confuse estimated targets with clock-frame measurements.

- The table distinguishes late, dropped, missing feedback and never-submitted draws. It also counts distinct presentation times. A draw without known refresh interval is shown separately, not judged. Missing feedback is not proof of on-time presentation.
- `Repeated` counts draws eligible for the reuse gate, not skipped native submissions. Older traces omitting that flag do not show the count. The inspector's run of late draws ends only at a known on-time draw; the host's own operational late state resets at missing/dropped receipts.
- `Not dispatched` is available when redraw demand is recorded. It counts a refresh with unmet pending demand when the prior render ended at least one interval before the next target. It does not distinguish hidden windows or intentional host skipping from missed dispatches.
- The gap table ranks the ten longest gaps of at least 1.5 times the largest nonzero refresh interval at either endpoint. Gaps can include idle or missing feedback; inspect the surrounding trace before interpreting them.

See [frame pacing](../ev-ui/examples/frame_pacing/README.md) for a controlled native experiment.

## Explore and benchmark the inspector

For a recorded profile, `--timeline` opens the timed chart. Flame widths are accumulated weights, not time; double-click a path to focus. Stack charts show time order, the function list shows own/inclusive cost, and call tree/inverted views show caller/callee relationships. Use G for charts, T for tracks and Esc to step back. Folded stacks are untimed.

On macOS, `"$profiler" --live --save live.jsonl` opens a live viewer; Space pauses, W selects the slowest visible frame, B pins selection, and close saves. To benchmark the CPU frame path reproducibly without displaying anything:

```sh
"$profiler" --benchmark --null --frames 2000 --save before.jsonl
# Rebuild the candidate, repeat the same run.
"$profiler" --benchmark --null --frames 2000 --save after.jsonl
"$profiler" after.jsonl --compare before.jsonl --report frame-cost
```

The null backend does not measure GPU completion or presentation. An imported-profile explorer benchmark also supports zoom/pan/scroll, but its logs cannot be compared using `--compare`.
