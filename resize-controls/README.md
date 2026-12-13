# Resize paths at 60 Hz

These three 10 s native recordings use the [same test overlay](external.patch.gz) on ev-ui `bb3c4cf956c8490d966700bb7867bce2ff72e3c2`. Each shows an animated stripe on the same 2x display. Both moving cases exercise a 380 x 240 to 220 x 150 pt sweep. All three recorded zero live gestures and no missing feedback. This isolates the API path. It leaves the hand-drag question open.

| How the window moved | Shown / drawn | Shown / changed | Dropped | Backing sizes | Largest interval in refreshes |
| --- | ---: | ---: | ---: | ---: | ---: |
| [Fixed](hold.csv.gz) | 600/600 | n/a | 0 | 1 | 1.00003 |
| [Host size request](timer.csv.gz) | 599/599 | 542/542 | 0 | 1 | 1.00003 |
| [External AppKit timer](external.csv.gz) | 37/600 | 9/539 | 563 | 104 | 71.00121 |

| [Window::set_size](timer.json.gz) | [External setFrame:display:](external.json.gz) |
| --- | --- |
| [![Host size requests](timer.png)](timer.png) | [![External resize requests](external.png)](external.png) |

The external callback checks that neither the host nor the handler is borrowed. It calls AppKit directly, outside the programmatic size request and live-resize paths. It does not synthesize a drag. A policy change for every external resize would need separate evidence.

Download either Chrome trace above or the [fixed control](hold.json.gz). Open with `profiler load FILE --track 1 --timeline --range-ms 0..3200` using ev-ui `a80d0029`. Track 1 shows time between successive confirmed presentations. Labels round to whole refreshes. Track 2 shows the duration of each driver callback, labeled by eventual presentation status. Callback timing and presentation timing refer to different points in a frame.

[Full results](recheck.json) use the active rows and the next receipt's refresh period. Each CSV includes a further 24 rows for draining feedback. I shifted all nonzero absolute timestamps in a file together so that its first dispatch is at 1 s. Trace time starts at that dispatch. The binary SHA-256 was `5168f9f30676eeb3f2d587005466483a3dd6a82df00c7289f3e9f838f45e03ce`.
