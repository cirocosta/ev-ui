# Opening a second Metal window

The same release binary showed both smooth opening and missed refreshes. All runs here are from one 60 Hz display at 2x. Each case opens a static second window while the primary animates. A primary passes if no interval from just before the open to eight refreshes after its return exceeds 1.5 refreshes. The secondary counts as shown when its own presenter has confirmed at least one serial by close.

| Launch | Median open | Median first frame callback | Primary passed | Secondary shown |
| --- | ---: | ---: | ---: | ---: |
| [Aligned A](aligned-a.json) | 13.185 ms | 1.443 ms | 1/12 | 12/12 |
| [Aligned B](aligned-b.json) | 4.948 ms | 0.804 ms | 12/12 | 12/12 |
| [Aligned with cache](aligned-cache.json) | 4.957 ms | 0.586 ms | 12/12 | 12/12 |
| [Direct timer](timer.json) | 5.234 ms | 0.418 ms | 25/32 | 28/32 |
| [Direct timer with cache](timer-cache.json) | 3.784 ms | 0.438 ms | 25/32 | 31/32 |

| Aligned A | Aligned B |
| --- | --- |
| [![Primary intervals with two-refresh gaps](aligned-a.png)](aligned-a.png) | [![One refresh between primary presentations](aligned-b.png)](aligned-b.png) |

The two aligned controls used exactly the same binary. They show why one successful run cannot settle this issue. Time in a frame callback excludes subsequent display delay. The intervals on track 2 show actual primary presentations. Unrecorded time between measurement windows is blank. Track 1 includes the secondary calls with feedback by serial in the JSON. Direct timer trials 17, 22, 24 and 32 had only explicit drops. This gives no confirmation that the window painted before close. It is not a recording of the user's screen.

| Direct timer | Direct timer with cache |
| --- | --- |
| [![Synchronous calls in the primary control](timer.png)](timer.png) | [![Same spans with the pipeline cache](timer-cache.png)](timer-cache.png) |

I kept the [weak per-thread Metal pipeline cache](cache.patch.gz) out of main. The timer median fell, but primary cadence was identical and one cache trial still had no confirmed display. The aligned medians for B and the cache differed by only 0.009 ms. These are independent runs with substantial between-launch variation. The data do not establish a benefit from adding cache lifetime rules.

## Reproduction details

The [probe](single.rs.gz) and [window adapter](adapter.patch.gz) were byte-identical for both arms. The adapter keeps the fixtures small, click-through and nonactivating. The control used `44e06a1` (tree `6044b5d0fd8b667f31a6516e74016544645575cf`). The cache patch applies on `bb3c4cf`, whose only additional changes were in the profiler example. The commands passed `--native 12 after --all` to open after the primary callback and `--native 32 timer --all` to open directly. Each window was scheduled for closure after 340 ms. The probe passed all frame callbacks to the driver. All five traces contain serials beyond the first submission.

To inspect the recordings use `profiler load FILE --track 2 --timeline --range-ms 0..1450` for the primary, or select track 1 for the secondary. Screenshots were made with ev-ui `a80d0029`. Each trace has its own relative time origin. The exporter verified every span against its original integer nanosecond timestamps.
