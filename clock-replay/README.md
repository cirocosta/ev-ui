# When should a clock frame yield a refresh?

These two clips come from the **same failing minute** of continuous drawing
with three drawables on macOS. The run reached 3,596 distinct presentations
in 60 s, yet p95 dispatch to screen was 66.144 ms. Median render time alone
(71.125 us) hid the problem.

| Selection in the recording | Dispatches | Presentations | UI time in named spans | Inside `nextDrawable` |
| --- | ---: | ---: | ---: | ---: |
| [39.375 to 39.695 s](fast.json) | 18 | 17 | 2.364 ms | 0.686 ms (29.00%) |
| [51.342 to 51.670 s](pressure.json) | 19 | 19 | 7.286 ms | 6.250 ms (85.78%) |

![First selection with shorter waits](fast.png)
![Second selection with increased acquisition time](pressure.png)

ev-ui's profiler rendered both UI-thread stack charts. Each JSON includes
the original events starting inside its selection. The profiler fits the
saved events and reports self time over instrumented spans. A presentation
mark tells us when a frame appeared, regardless of UI-thread CPU use.

## What changes the decision

The [clock at 476a076c](https://github.com/cirocosta/ev-ui/blob/476a076cb886f56c0151b41288b39a22d66bb60f/crates/ev-host/src/mac/clock.rs#L179-L203)
uses the recorded bounds of drawable acquisition. A clock frame can
claim a refresh only when acquisition crosses the target and the CPU
work alone would have fit. With three drawables the
[feedback path](https://github.com/cirocosta/ev-ui/blob/476a076cb886f56c0151b41288b39a22d66bb60f/crates/ev-host/src/mac/clock/feedback.rs)
also requires recent acquisition pressure before acting on late receipts.

We replayed the clock against [34 recordings](captures.tsv), with
58,046 draws, of which 58,034 were clock draws. Both the old half-budget
test and the crossing test identified 11,455 clock draws. Checking both
commit end and render end as bounds for the submission timestamp made no
difference. We also tried the following separate inputs.

* **Longer preparation, modeled.** Move acquisition start to at least
  10 ms after dispatch, keeping release and submission times fixed, in
  the two queued controls (15 and 18). For 7,201 eligible waits still
  starting before the target, the half-budget rule found one and the
  crossing rule found all 7,201. This isolates a decision boundary.
* **Three drawables, series 2.** With the recorded inputs from the
  minute above, the earlier receipt code proposed yielding at serial
  2,373. The new policy held off until 3,088 and made 544 receipt reads
  instead of 3,622. Series 11 moved from serial 36 to 37.
* **Two drawables, series 3 and 4.** The new policy made no receipt
  reads. In series 4 the prior policy proposed a skip at serial 618
  even though the two-drawable path was already paced.

These are decisions on fixed inputs. A real skip changes future draws.
For example, in series 1 the prior skip at 36 shortened the queue before
the new rule had a second observation. Varying simulated receipt arrival
by 0, 0.9 and 4 ms produced the same nominations. [Raw results](results.txt)
include all five receipt streams. For separate measurements of display
latency, see the [paired native capture](https://github.com/cirocosta/ev-ui/blob/45dbd4c3a46e6471e37647d1ac161ae3b6544ee3/frame-queue/README.md)
from an earlier revision.

## Reproduce the decisions

From an ev-ui checkout on macOS containing the two revisions, set
`proof` to this directory. With the locked dependencies cached, run
`bash "$proof/replay.sh"`. This adds [one test module](replay.rs) to a
temporary archive. It runs the actual clock and also loads the earlier
feedback code from `c24f98b2`. The test prints the decision counts and
leaves its working directory for inspection. To open a clip, run
`cargo run --locked --release -p ev-ui --example profiler -- load "$proof/pressure.json" --timeline --track 1`.

[rows.tsv.gz](rows.tsv.gz) contains unsigned decimal integers with no
header. The columns are series, zero-based draw index, clock flag, period,
dispatch, target, acquire start, acquire end, commit end, render end and
presentation time. Times are in ns relative to the first dispatch per
series. The period is a duration. For `link`, the target came directly
from the clock. For `phase`, we paired complete FIFO event streams,
estimated the period from median presentation spacing and inferred the
target from display phase. The estimate cannot recover every original
deadline. One incomplete steady stream was excluded.
