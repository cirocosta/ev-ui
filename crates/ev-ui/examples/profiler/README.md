# Profiler

Run a program once, inspect where it spent time and share a comparison.
The viewer is an ev-ui application. It can also record the cost of its
own interactions.

Build it from the repository root.

```sh
cargo build --release --locked -p ev-ui --example profiler
profiler="$PWD/target/release/examples/profiler"
"$profiler" --help
```

## Try it on itself

On macOS, start with the live viewer. Press Space to pause, W to select the
slowest visible frame, and B to pin the selection for comparison. Use the
arrow keys to step through frames. Close the window to save the recording.

```sh
"$profiler" --live --save live.jsonl
"$profiler" live.jsonl
```

To see the functions behind those costs, record a separate run of the same
executable. The outer process samples the inner process. Options after the
program name go to the program.

```sh
"$profiler" record -- "$profiler" --benchmark --null --frames 24000
```

Replace the command after `--` with your own release binary and its normal
arguments. Pick a workload you can repeat. Include symbols when building
the target. On macOS, `record` uses Xcode's Time Profiler and opens the
result. On Linux it uses `perf` with user-space CPU clock samples and DWARF
call chains, then prints a summary. The host must allow profiling. The
recording stays in the current directory unless you choose a new path with
`--output` (`.trace` on macOS or `.perf` on Linux).
If the Linux export fails or cannot be imported, the error gives the path
to the saved `perf.data` file so you can retry the export.

## Read a stack profile

```sh
"$profiler" load run.json.gz --summary
"$profiler" run.json.gz --track 1 --timeline
"$profiler" run.json.gz --track 1 --range-ms 500..1500 --report slow-second
```

The summary lists 1-based track numbers. The time range starts at the
recording's first timestamp, spans all threads and excludes its right
edge. Drag on the overview to select an interval. Press T for the thread
list, or [ and ] for adjacent threads. Timed threads keep the same range.

- **Flame graph** combines identical paths. Width is accumulated weight.
  Double-click to focus a path. Escape steps back.
- **Stack chart** preserves clock order. Press G to switch charts. Use
  + and - to zoom, Shift with Left or Right to pan, and 0 to fit. Left
  and Right step through observations, including ones in the same pixel.
  Enter applies the visible interval to the tables.
- **Function list** ranks functions by cost. Self cost belongs to the leaf. Total
  includes work in callees and counts a recursive function once
  per observation. Sort by name, self or total. Expand a function for its
  individual sites.
- **Call tree** follows callers down to their children. **Inverted** walks
  from a sampled leaf back to the callers responsible for its cost.
  **Events** lists individual observations and markers on timed tracks.

A sample's weight is an estimate. A blocked stack can be wide without using
much CPU. An interval is elapsed time. Folded stacks have no clock, so they
open in the flame graph.

### Inputs

Open a local Instruments `.trace` bundle on macOS with Xcode installed,
or use a Time Profiler XML export. The importer also accepts macOS
`sample` output, Linux `perf script`, folded stacks, speedscope, V8
`.cpuprofile`, Chrome Trace Event JSON, and processed Firefox Profiler
or Samply JSON. Save a local profile with symbols resolved if available.
The viewer reads the names in the file. Input files and decompressed
exports are limited to 256 MiB. Check the import notes for missing stacks
or unsupported data.

To export an existing Linux recording, run this in its directory.

```sh
perf script --ns -i perf.data -F comm,pid,tid,cpu,time,event,ip,sym,dso > run.perf
"$profiler" run.perf --summary
```

### Share a comparison

```sh
"$profiler" after.xml --track 3 --compare before.xml --baseline-track 2 --report comparison
```

Use a new directory. Inspect `comparison/README.md` and the linked PNGs
(macOS) before sharing. Symbols, filenames, paths and process labels can be
private. The profiler does not upload the report.

Match the same workload, thread and units. For Linux perf, the event and
its modifiers must also match. Choose the two track numbers independently.
If the executable was renamed, use `--image-alias old=new`
to pair the old and new module labels for comparison. Check ambiguous
labels and sample counts. Changes in share are percentage points. Verify
the effect on latency with a separate unprofiled timing run.

## Measure the viewer

```sh
"$profiler" after.xml --track 3 --benchmark --frames 200 --save viewer.jsonl
"$profiler" viewer.jsonl --report viewer-cost
```

The script warms the viewer, then sends a repeating 20-event sequence.
It hovers, zooms, pans, scrolls and, where possible, changes charts,
ranges and tracks. Start on a timed track without a custom range to
exercise the full sequence. The report separates input dispatch from
the ensuing frame callback and counts heap requests on the calling
thread. GPU completion waits are outside the callback. Offscreen timing
cannot establish display FPS.

Use `--null` to isolate CPU work. The explorer benchmark defaults to
offscreen Metal on macOS and the null renderer elsewhere. To compare
recordings of the built-in frame workload, use the same backend, size
and scale for both runs. Explorer logs lack a profile identity, so
`--compare` rejects those.

```sh
"$profiler" --benchmark --null --frames 2000 --save before.jsonl
# Run the changed build with the same workload and a new output path.
"$profiler" --benchmark --null --frames 2000 --save after.jsonl
"$profiler" after.jsonl --compare before.jsonl --report frame-cost
```
