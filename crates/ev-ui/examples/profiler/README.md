# Profile the work behind a frame

Use the EV UI profiler to find an expensive path, then verify the change
with an unprofiled run. [Testing and performance] explains which frame
measurements can answer which questions. A stack profile is not a
presentation trace.

## Record, inspect, compare

From the repository root:

```sh
cargo build --locked --release -p ev-ui --example profiler
profiler="$PWD/target/release/examples/profiler"
"$profiler" --help
"$profiler" record -- "$profiler" --benchmark --null --frames 24000
```

Replace the command after `--` with your own repeatable workload. Keep
symbols. On macOS, recording uses Xcode's Time Profiler; on Linux, it uses
`perf` and needs the host's profiling permission. Choose `--output` to
save somewhere other than the current directory. If Linux export fails,
the error identifies the saved recording.

```sh
"$profiler" load run.json.gz --summary
"$profiler" run.json.gz --track 1 --timeline
"$profiler" after.xml --track 3 --compare before.xml --baseline-track 2 --report comparison
```

The summary tells you the one-based track numbers. Match the workload,
thread and units across comparisons; Linux perf events and modifiers
must also match. Review report paths, symbols and labels before sharing.
The tool does not upload them.

| View | Read it as |
| --- | --- |
| Flame graph | Combined call paths. Width is accumulated sample weight, not clock time. Double-click a path to focus it. |
| Stack chart | Time order for a timed recording. Drag the overview to narrow the interval. |
| Function list | Self cost belongs to the leaf; total includes callees. |
| Call tree / inverted | Follow callers down, or work back from a sampled leaf. |

Use `G` to switch charts, `T` for tracks, and `Esc` to step back. Folded
stacks have no time axis. Supported imports include Instruments traces
and Time Profiler XML, `sample`, `perf script` output, folded stacks,
speedscope, Chrome Trace, V8, and processed Firefox Profiler or Samply
JSON. Inputs and decompressed exports are capped at 256 MiB.

## Use the viewer itself as a workload

On macOS, `"$profiler" --live --save live.jsonl` opens the live viewer.
Space pauses, W picks the slowest visible frame, and B pins a selection.
Close the window to save the run.

For measurements without a display, keep the backend and workload fixed:

```sh
"$profiler" --benchmark --null --frames 2000 --save before.jsonl
# Rebuild the changed version, then run the same workload.
"$profiler" --benchmark --null --frames 2000 --save after.jsonl
"$profiler" after.jsonl --compare before.jsonl --report frame-cost
```

The null backend isolates CPU work, not GPU completion or presentation.
The explorer benchmark on an imported profile can exercise zoom, pan and
scroll; its logs do not support `--compare`.

[Testing and performance]: ../../../../docs/05-testing-and-performance.md
