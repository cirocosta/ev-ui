# Draft edits and reflow at 672fabfa

All numbers and captures below use **672fabfafb00ce2a899cda0bd9817a4b6ed49ef9** on a shared Mac. The machine had concurrent builds and CPU-heavy background work. Times measure elapsed wall time on the thread driving the frame. Numbers use nearest-rank percentiles. Allocations count Rust allocator requests on that thread, excluding CoreText and Metal internals.

Each hard paragraph contains 63 ASCII bytes and a newline. A five-digit line number makes the lines distinct. The field shows eight rows, 18 pt type, 23 pt line height, with wrap widths of 480 or 560 pt. The single case is a plain wrapped 65,536 byte paragraph. Scripts verify caret and document length after every insertion and deletion, restore the original bytes and check a pointer inside the field.

## Offscreen CPU, CoreText and Metal

The scripted host feeds local text and Backspace events. Each timed frame includes sending an already constructed event, building, laying out, painting and submitting. The GPU wait is outside the sample. The field is settled before each edit position. Six edit pairs and six width changes warm the corresponding samples. Alternating widths get two draws each. Resize means the host size event and first frame. Correction is the next frame when the field sees its newly measured width. Each of the 100 subsequent alternations starts before all pending reflow necessarily settles.


| Draft | Operation | n | p95 us | p99 us | Max us | Max wraps | p95 allocs | Max allocs | p95 bytes |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| 1k | Head | 100 | 77.8 | 89.1 | 95.6 | 1 | 12 | 13 | 6588 |
| 1k | Middle | 100 | 70.1 | 132.2 | 132.8 | 1 | 12 | 13 | 10682 |
| 1k | Tail | 100 | 73.8 | 184.4 | 202.3 | 1 | 12 | 13 | 6588 |
| 1k | Backspace | 300 | 71.8 | 146.8 | 337.1 | 1 | 11 | 11 | 10656 |
| 1k | Resize | 100 | 85.0 | 125.6 | 147.8 | 256 | 2 | 2 | 480 |
| 1k | Correction | 100 | 93.7 | 168.5 | 174.7 | 260 | 11 | 11 | 5250 |
| 10k | Head | 100 | 175.0 | 210.2 | 310.1 | 1 | 12 | 13 | 6588 |
| 10k | Middle | 100 | 146.0 | 190.9 | 276.7 | 1 | 12 | 13 | 10682 |
| 10k | Tail | 100 | 155.5 | 169.3 | 238.2 | 1 | 12 | 13 | 6588 |
| 10k | Backspace | 300 | 151.3 | 177.6 | 243.5 | 1 | 11 | 11 | 10656 |
| 10k | Resize | 100 | 161.8 | 183.2 | 206.4 | 256 | 2 | 2 | 480 |
| 10k | Correction | 100 | 155.6 | 175.7 | 193.5 | 260 | 11 | 11 | 5250 |
| 50k | Head | 100 | 311.3 | 371.5 | 473.1 | 1 | 12 | 13 | 6588 |
| 50k | Middle | 100 | 228.9 | 272.4 | 295.2 | 1 | 12 | 13 | 10682 |
| 50k | Tail | 100 | 148.5 | 166.5 | 925.4 | 1 | 12 | 13 | 6588 |
| 50k | Backspace | 300 | 283.1 | 328.8 | 503.8 | 1 | 11 | 11 | 10656 |
| 50k | Resize | 100 | 159.1 | 173.8 | 199.8 | 256 | 2 | 2 | 480 |
| 50k | Correction | 100 | 157.0 | 173.3 | 191.3 | 260 | 11 | 11 | 5250 |
| 64 KiB single | Head | 100 | 1663.9 | 2732.5 | 2846.9 | 1 | 11 | 12 | 1688821 |
| 64 KiB single | Middle | 100 | 1585.7 | 1802.5 | 1968.5 | 1 | 11 | 12 | 1692915 |
| 64 KiB single | Tail | 100 | 1778.4 | 3047.0 | 12481.8 | 1 | 11 | 12 | 1688821 |
| 64 KiB single | Backspace | 300 | 1700.1 | 2903.0 | 15910.4 | 1 | 10 | 10 | 1692889 |
| 64 KiB single | Resize | 100 | 70.4 | 77.6 | 105.5 | 0 | 1 | 1 | 96 |
| 64 KiB single | Correction | 100 | 315.8 | 326.8 | 380.8 | 1 | 4 | 4 | 57714 |

The 50k cold initial frame took 1.337 s, with 196 subsequent frames to finish 50,001 wraps. A separate instrumented CPU run counted 947 ms inside 50,003 CoreText shape calls out of a 1,008 ms first build, then 11.2 ms combined across 196 refinement frames with zero further shape calls. The fixture is fully prewarmed for the native samples.

## AppKit and Metal

A scratch-only host used accessory mode, orderFront, mouse passthrough and top-left placement. It omitted process activation and stopped on a key-focus event or a 25 s timer. No OS-wide input, desktop capture, or settings changes. The field received scripted events directly through its own driver. The timed steps include local input dispatch and a real window frame. Each draft had 12 insertions in each location, 36 restoring Backspaces and 12 programmatic width changes with their correction frames. The size request itself is a separate step. Each operation has fewer than 100 samples, so p99 equals the maximum.


| Draft | Operation | n | p95 us | p99 us | Max us | Max wraps | p95 allocs | Max allocs | p95 bytes | Reported |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 1k | Insert | 36 | 652.1 | 1084.2 | 1084.2 | 1 | 20 | 24 | 19900 | 24 |
| 1k | Backspace | 36 | 559.4 | 582.1 | 582.1 | 1 | 11 | 13 | 10656 | 22 |
| 1k | Size + correction | 24 | 920.6 | 924.7 | 924.7 | 260 | 11 | 12 | 5250 | 5 |
| 10k | Insert | 36 | 603.4 | 619.3 | 619.3 | 1 | 13 | 15 | 19900 | 7 |
| 10k | Backspace | 36 | 589.5 | 590.1 | 590.1 | 1 | 11 | 11 | 10656 | 9 |
| 10k | Size + correction | 24 | 982.0 | 4476.1 | 4476.1 | 260 | 11 | 11 | 5250 | 3 |
| 50k | Insert | 36 | 527.5 | 867.1 | 867.1 | 1 | 13 | 15 | 19900 | 9 |
| 50k | Backspace | 36 | 518.3 | 520.5 | 520.5 | 1 | 11 | 11 | 10656 | 8 |
| 50k | Size + correction | 24 | 884.6 | 1011.2 | 1011.2 | 260 | 11 | 11 | 5250 | 5 |
| 64 KiB single | Insert | 36 | 1009.8 | 1183.8 | 1183.8 | 1 | 12 | 15 | 1702133 | 23 |
| 64 KiB single | Backspace | 36 | 1034.7 | 7227.9 | 7227.9 | 1 | 10 | 10 | 1692889 | 23 |
| 64 KiB single | Size + correction | 24 | 871.3 | 916.9 | 916.9 | 1 | 4 | 4 | 57714 | 12 |

The first and last screen draw starts were 19.44 s apart. All 931 GPU submissions completed, including 831 screen draws and 100 capture renders. The presenter recorded no skipped draws. Of the 831 screen draws, 316 received display timestamps. The presentation trace evicted 483 pending reports and had 32 more without a timestamp at stop. The 150 timestamped draws among the 384 timed draws had a p95 of 32.820 ms from frame callback start to reported presentation. Missing timestamps prevent drawing conclusions about frame rate or the full latency distribution.

[draft-native-672fabfa.mp4](draft-native-672fabfa.mp4) contains 100 readbacks of the app's own frames in the scripted capture steps. The 12.452 s silent H.264 clip uses a 1280 by 720 canvas, with time between frames clamped to 80-320 ms to trim the unrecorded measurements. Each draft has 25 captures across five widths. Independent decoding verified 100 frames with increasing timestamps and zero audio tracks. SHA-256 is `7d21b47c232725e1ea2e1e84d63efb5c54faeafa8de77a041492b0e754f4a6bb`.

## Remaining costs

The null-renderer CPU probe measured approximately 321M instructions per 1 MiB middle edit. Independent shape and wrap measurements on that paragraph used 278M instructions (including 231M in CoreText) and 42M respectively. Shaping requested 26.2 MB. Splitting a paragraph at spaces changed the glyphs in 19 of 44 font and script checks. In Times New Roman, byte 127 in plain English advanced 4.1748047 pt for the full paragraph and 4.5 pt when shaped in 128-byte sections. Giant edits require an exact backend reuse contract or a separately designed asynchronous publishing policy.

The three CSV files contain the driver samples and presentation trace. The isolated CPU and shape probes are local evidence.
