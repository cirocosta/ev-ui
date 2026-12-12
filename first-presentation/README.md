# Will the new window show its first frame?

We opened a static secondary window 12 times while another window
animated. The secondary consumed all of its input and never asked for a
second frame. Each case used a fresh process. The control already aligns
the first draw with the display clock. The candidate also watches for an
explicit zero-time Metal receipt and requests one retry on a fresh tick.

| Trigger and behavior | Positive feedback | First draws dropped | Retry draws shown | Primary gap at most 1.5 refreshes | Median open |
| --- | ---: | ---: | ---: | ---: | ---: |
| After frame, control | 3/12 | 9 | 0 | 12/12 | 7.392 ms |
| After frame, retry | 12/12 | 9 | 9 | 12/12 | 5.272 ms |
| Timer, control | 2/12 | 10 | 0 | 8/12 | 5.006 ms |
| Timer, retry | 12/12 | 10 | 10 | 9/12 | 4.098 ms |

The retry recovered all 19 first-frame drops. A separate comparison
with an immediate retry recovered only 5 of 9. None of these runs can
establish a general worst-case bound on synchronous AppKit work.

## Frame-aligned open

| Control | Wait for the next tick on a drop |
| --- | --- |
| [![Three first presentations](before.png)](before.png) | [![Nine retry callbacks](profile.png)](profile.png) |

These are ev-ui profiler screenshots of measured wall time in synchronous
open calls and callbacks. A wider bar means more total time. Count actual
presentations in the table above. Receipt status identifies the outcome
of each submitted serial, without claiming what its pixels looked like.

## Timer open

| Primary presentation intervals, control | Primary presentation intervals, retry |
| --- | --- |
| [![Timer control](timer-before.png)](timer-before.png) | [![Timer opens can still miss](timer-after.png)](timer-after.png) |

A short open can still miss the deadline if it starts late in a refresh.
The measured period begins with the last primary presentation before
the call and continues for at least eight refreshes after it returns.
It excludes waiting for the opening opportunity. The public example
also records that wait and starts checking gaps at the request.

## Replay

```sh
profiler load single-tick-after.json --track 1 --compare single-control-after.json --baseline-track 1
profiler load single-tick-direct.json --track 2 --compare single-control-direct.json --baseline-track 2
```

These Trace Event recordings contain only the measurement labels, open
indices, serials, feedback and relative clocks. The clock callback labels
include the recorded cause and feedback. Track 2 contains elapsed time
between primary presentations and cannot measure CPU utilization.

## Conditions

Apple M6, macOS 27.2.1, 60 Hz, 2x scale. Rust 1.99.1 release with
`perf`. The 300 by 180 and 240 by 156 point windows were visible in
opposite corners, non-key and click-through. Each trial kept the new
window open for 340 ms. The primary animated for 900 ms before the first
open. One-minute machine loads at launch were 6.65, 7.05, 6.03 and 6.39.
No selected serial was missing or evicted. These conditions isolate the
renderer from the focus transition of a normal keyboard window.

Diagnostic builds used `0b42a91bdb4ca6e167e310a2cab80e30a75b1a7d`
and `13ceac38adfdeba22bf68a3bd2454bd674a9bf6c` with a fresh-tick
retry. Both included the host opening change from
`1754469676dc75deabad5343eafe17ebfd17adc0` and the same window
adapter. The clock retry prototype preceded the signed implementation
in `a497b0917201a3a54babffaf9401aabfee9fa24f`.

| Input | SHA-256 |
| --- | --- |
| Static harness | `139e1910d6375faa189d2368ecf6bf8eb4ab9615c976e7d4fd9acbd63b75bbea` |
| Control binary | `d4afa7112764f4cc9fd87418a0f4e33755015849938c5cfc8bc94c34e489332d` |
| Retry binary | `3a28a7c0c67eb12e138a6fa846b5f4873bdeacce5fc86c450bf0e1ab1cae2f33` |
| Prototype diff | `dd0ff14de0c460a355ee51856950107ce635b86b2e668c3fb7ef09a819c7acf4` |
