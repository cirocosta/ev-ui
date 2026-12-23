# Profile the work behind a frame

Use the EV UI profiler to find an expensive path, then verify the change
with an unprofiled run. [Testing and performance] explains which frame
measurements can answer which questions. A stack profile is not a
presentation trace.

## Install

An application that pins ev-ui by revision can install the profiler by
package name, at the revision it pins. Cargo puts `profiler` in its bin
directory.

```sh
cargo install --locked --git https://github.com/cirocosta/ev-ui --rev REV ev-profiler
```

If cargo fails to authenticate when it downloads a private repository,
set `CARGO_NET_GIT_FETCH_WITH_CLI=true`, or `net.git-fetch-with-cli` in
the Cargo configuration. Cargo then fetches with the system `git` and
its credentials.

## Record, inspect, compare

From the repository root:

```sh
cargo build --locked --release -p ev-profiler
profiler="$PWD/target/release/profiler"
"$profiler" --help
"$profiler" record -- "$profiler" --benchmark --null --frames 24000
```

Replace the command after `--` with your repeatable workload. Keep symbols.
On macOS, recording uses Xcode's Time Profiler. Linux uses `perf` and needs
the host's profiling permission. To choose a destination, put `--output`
before `--` and use a new `.trace` path on macOS or a new `.perf` path on
Linux. If Linux export fails, the error identifies the saved recording.

If `xctrace` exits with an error after saving a trace, the profiler
returns a failure. Inspect the existing file without rerunning the
workload or opening a window. The trace may be incomplete.

```sh
"$profiler" load run.trace --summary
"$profiler" load run.trace --track 3 --range-ms 150..300 --summary
```

On X11 or XWayland, enable the [Linux preview](../../docs/platforms.md)
to open frame recordings and stack profiles in a window. Add `--summary`
to keep the command headless. Live recording of the inspector and
the profiler's `--screenshot` option still require macOS.

```sh
cargo run --locked --release -p ev-profiler --features linux-preview -- load run.perf
```

To inspect an existing Linux `perf.data`, export the samples first.

```sh
perf script --ns -i perf.data -F comm,pid,tid,cpu,time,event,ip,sym,dso > run.perf
"$profiler" load run.perf --summary
```

On either platform, use `--summary` to find the one-based track numbers.
Each sampled track lists its full sample times on the recording clock,
from the first sample to one nanosecond past the last. These bounds
exclude markers. The selected range applies to the table below the list.

Create a report in a **new** directory. For example, to compare the same
worker in two Instruments XML exports, use its track number in each file.

```sh
"$profiler" after.xml --track 3 --compare before.xml --baseline-track 2 --report comparison
```

Match the workload, thread and units across comparisons. Linux perf events
and modifiers must also match. Reports include a Markdown summary and, on
macOS, screenshots. Review paths, symbols and labels before sharing. The
tool keeps the report local.

### Combine sequential workers

A workload can start a fresh worker for each round. Check each recording's
track numbers and sample times first. Select the rounds you want in time
order, omitting any warm-up. For example, these commands select three
workers in each recording.

```sh
"$profiler" load after.xml --track 11,15,20 --summary
"$profiler" load after.xml --track 11,15,20 --compare before.xml \
  --baseline-track 11,15,19 --report workers
```

A list adds a temporary track labeled with its member numbers. Reuse
the list to reproduce the selection. The profiler sums sample weights
and keeps timestamps and gaps on the original clock. The usual
`--range-ms` filter applies to that clock. Confirm the workers belong
to the workload you intend to compare. The profiler uses the numbers
you give it and never groups by name.

Lists require matching units and perf events, disjoint sample times,
and nonempty point tracks without markers or thread CPU deltas. When
either side uses a list, specify both selectors. One side can be a
single track.

## Read a draw trace

A Chrome trace written by the toolkit's draw measurement prints a
Presentation section in `--summary`. A draw is on time when it was shown
at most 1.5 refreshes after its `target_ns`; a healthy draw is shown
about one refresh after. The host applies this rule to clock frames.
The summary also applies it to immediate and resize frames, whose target
is an estimate. In the recordings so far, immediate draws were shown
about one refresh after that estimate, as clock draws are. Resize frames
have not been measured.

A report made with `--report` carries the same section above its
selection, also for the whole recording.

The rows count draws that were late, dropped, missing a report, or never
submitted, and the distinct display times. The `Repeated` row counts
draws eligible for the driver reuse gate, not skipped submissions: measured
draws still reach the presenter. The row is omitted if any draw lacks the
flag (for example, in an older trace). A run of late draws ends only
at an on-time draw. The host resets its own late state at a missing or
dropped receipt, because it acts only on adjacent late receipts. The
summary is for diagnosis: a draw that was not shown does not show that
the display caught up. A shown draw without a refresh interval, such as
a synchronous flush, is counted apart and not judged. A trace that says
whether each draw asked for the next frame also counts `Not dispatched`
refreshes. A refresh counts when it got no dispatch although a draw had
asked for the next frame and had ended its render call at least one
interval before the refresh's target, so the application was waiting.
A refresh that the asking draw ran past does not count. The row cannot
tell a missed dispatch from a hidden window or from a host that skips a
tick on purpose. The gap table lists the ten longest intervals between
display times that span at least 1.5 times the largest nonzero
`interval_ns` shown at either time, each with the draw that ended it.

## Explore a recording on macOS

Open a timestamped stack profile in the interactive viewer. Choose the
track you identified in the summary.

```sh
"$profiler" run.json.gz --summary
"$profiler" run.json.gz --track 1 --timeline
```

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

[Testing and performance]: ../../docs/05-testing-and-performance.md
