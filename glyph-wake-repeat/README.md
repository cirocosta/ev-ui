# Repeat measurement on the same build

[Original capture and protocol](https://github.com/cirocosta/ev-ui/blob/3c4af3945b402f707a466608aa0c90243f076d9d/glyph-wake/README.md)

## Repeat under load

The second run also exceeded the load threshold of 6. The atlas load was 6.95 and clipping load was 7.19. The same release binary and options produced these measurements. Across both runs, the hot and worker-held lookups used zero Rust allocations. Timing varied with system conditions.

| Measured work per sample | n | p95 us | p99 us | Worst us | Alloc median | Max | Total |
|---|---:|---:|---:|---:|---:|---:|---:|
| Foreground hit x 1,000 | 2,100 | 6.416 | 7.084 | 16.625 | 0 | 0 | 0 |
| One cold 26 px CoreText glyph | 2,100 | 1.917 | 2.792 | 61.375 | 1 | 14 | 3,297 |
| Worker-held glyph x 1,000 | 2,100 | 4.667 | 5.250 | 11.166 | 0 | 0 | 0 |
| Register 128 distinct keys per window | 8,400 | 74.417 | 121.167 | 8105.792 | 0 | 47 | 560 |
| Register 128 shared keys per window | 8,400 | 74.250 | 103.375 | 3620.958 | 0 | 128 | 1,204 |
| Publish 128 unrelated glyphs | 2,100 | 73.500 | 115.292 | 718.209 | 128 | 141 | 269,689 |

The separate eight-thread hit benchmark had a 20.036 ms maximum. The four-window registration benchmark took up to 8.106 ms. These synthetic workloads and the single recovery capture cannot establish a frame latency guarantee. See [repeat atlas results](atlas-second.json) and [repeat clipping results](clips-second.json).
