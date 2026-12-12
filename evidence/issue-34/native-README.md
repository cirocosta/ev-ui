# Visible Metal depth comparison at 450362f4

Keep the integrated depth path (E). In Gallery, median GPU time fell by 109 us per frame. CPU encoding rose by 1.3 us. The fragmented tiny fixture had a real cost of about 14 us in CPU encoding. The proposed shortcut (G) removes that cost, but it also disables depth on a scene that gains about 130 us of GPU time. The resize trace gives little reason to suppress depth allocations during size changes. It does expose a substantial presentation gap with both settings that warrants a separate live-drag test.

Both builds used commit `450362f4d8860bd6823fedfd95d650add4ecd698` with the supplied local measurement patch. Within each binary, off forces the color-only path through the existing attachment gate. On uses normal eligibility. No renderer shader changed. All samples came from visible, non-key native accessory windows with forced submissions. These traces do not establish performance against an older revision.

## Gallery and fragmentation

E ran off, on, on, off in each scene. Times are p50 / p95 / max in microseconds. Encoding excludes attachment setup. The full frame callback includes drawable acquisition and probe overhead. GPU time comes from command-buffer timestamps. Confirmed counts require a positive drawable presentation timestamp.

| Scene | Depth | Instances | Draws | CPU encode | Full callback | GPU | Confirmed |
|---|---|---:|---:|---:|---:|---:|---:|
| Gallery scroll | off | 1417-2731 | 4 | 5.9 / 7.5 / 9.0 | 363 / 478 / 550 | 297 / 695 / 1901 | 192/192 |
| Gallery scroll | on | 1417-2731 | 6 | 7.2 / 9.1 / 11.1 | 380 / 491 / 551 | 187 / 348 / 1552 | 192/192 |
| Tiny chunks | off | 256 | 256 | 27.2 / 30.8 / 41.5 | 397 / 490 / 574 | 121 / 507 / 1139 | 128/128 |
| Tiny chunks | on | 256 | 512 | 41.5 / 45.9 / 58.0 | 401 / 573 / 609 | 129 / 524 / 1317 | 128/128 |
| Same geometry packed | off | 256 | 1 | 7.1 / 8.4 / 10.0 | 411 / 527 / 596 | 118 / 499 / 1298 | 80/80 |
| Same geometry packed | on | 256 | 2 | 8.4 / 9.9 / 14.5 | 429 / 536 / 648 | 118 / 510 / 1359 | 80/80 |
| Tiny plus eight cards | off | 264 | 264 | 29.0 / 31.8 / 38.3 | 422 / 555 / 665 | 270 / 661 / 1469 | 128/128 |
| Tiny plus eight cards | on | 264 | 528 | 43.3 / 50.5 / 63.6 | 420 / 599 / 647 | 140 / 517 / 535 | 128/128 |

The two opposite-order pairs had median matched GPU deltas of -104 and -107 us on Gallery, +8.75 and +8.75 us on Tiny and -130 and -130 us on Mixed. Tiny's paired median encoding cost was +13.83 and +13.87 us. All these scenes had zero measured driver allocations and no placeholder rows after warm-up. Gallery p95 from callback entry to confirmed presentation was 32.821 ms off and 32.820 ms on. Tiny was 32.824 and 32.822 ms. Lower GPU time did not yield a measured presentation latency advantage at this refresh rate.

## Native resize

The same 68 requests ran four times on Gallery, changing real NSWindow geometry and matching the drawable at 2x on every sample. The host recorded four live-resize starts and ends. The script called the view lifecycle directly. AppKit's own `NSWindow.inLiveResize` and the layer's `presentsWithTransaction` stayed false. A physical edge drag remains unverified.

The table counts the first submitted frame at each new size, plus the final six frames after each release. Times are p50 / p95 / max in us. Each changed size used four draws off and six on, with 1819-1953 instances across the sweep.

| Cadence | Depth | Targets made | CPU encode | Full callback | GPU | Confirmed |
|---|---|---:|---:|---:|---:|---:|
| 1 draw per size | off | 0 | 6.8 / 8.5 / 9.0 | 990 / 1157 / 1270 | 327 / 743 / 1512 | 0/96 |
| 1 draw per size | on | 96 | 8.2 / 9.4 / 16.9 | 971 / 1171 / 2290 | 206 / 578 / 1587 | 0/96 |
| 3 draws per size | off | 0 | 7.1 / 8.1 / 8.3 | 768 / 1008 / 1043 | 320 / 1159 / 1160 | 32/32 |
| 3 draws per size | on | 32 | 8.1 / 9.5 / 9.8 | 776 / 994 / 1028 | 205 / 592 / 1107 | 32/32 |
| 6 draws per size | off | 0 | 6.9 / 7.8 / 7.8 | 799 / 932 / 932 | 288 / 308 / 308 | 8/8 |
| 6 draws per size | on | 8 | 7.2 / 9.7 / 9.7 | 795 / 938 / 938 | 197 / 344 / 344 | 8/8 |
| Settled | off | 0 | 7.0 / 8.5 / 8.5 | 405 / 474 / 474 | 288 / 1479 / 1479 | 12/12 |
| Settled | on | 0 | 8.0 / 11.1 / 11.1 | 388 / 463 / 463 | 186 / 1791 / 1791 | 12/12 |

The 136 depth target creations took 3.542 / 4.750 / 12.458 us on the CPU. Across the entire resize sequence including repeats, the slowest callbacks off/on took 1.591 / 2.290 ms and the slowest GPU frames took 1.512 / 1.997 ms. E frame 815 spent 1.774 ms of that 2.290 ms in nextDrawable and 3.542 us creating depth. At the same size and step, the other on block took 1.005 ms. Frame 837 created the most expensive target and finished its callback in 0.678 ms. These times do not rule out indirect GPU or driver costs.

| Input to first positive at that size | Off p50 / p95 / max (ms) | On p50 / p95 / max (ms) |
|---|---:|---:|
| 1 draw | unavailable | unavailable |
| 3 draws | 46.580 / 46.827 / 46.931 | 46.575 / 46.657 / 46.672 |
| 6 draws | 47.316 / 47.419 / 47.419 | 47.359 / 47.524 / 47.524 |

**Every rapid frame reported zero presentedTime in both settings.** The gap between the last confirmed warm-up and the first confirmed paced frame was 850.060 ms in all four sweeps. A zero receipt provides no confirmed presentation time. The trace alone cannot show which pixels a user saw in that interval.

Every three- and six-draw request confirmed its first serial by the next request or release. Of the additional repeated draws, 0/64 and 28/40 respectively confirmed with each setting. All other receipts were explicit zeros. The first settled serial confirmed 49.04-49.20 ms after release. See `gestures.csv` for worst-frame IDs and `resizes.csv` for all 272 requests.

## G control

G ran on then off in a separate launch. Its preparation-time singleton-area gate bypasses depth for Tiny and Mixed. Packed and Gallery retain depth. Every measured sample confirmed presentation. Figures here are p50 / p95 in us. The G on column describes normal eligibility even where the gate skips depth.

| Scene | Mode | Attachments | Draws | CPU encode | Full callback | GPU |
|---|---|---:|---:|---:|---:|---:|
| Gallery | off | 0/96 | 4 | 5.8 / 7.5 | 350 / 493 | 294 / 685 |
| Gallery | on | 96/96 | 6 | 6.8 / 9.2 | 369 / 492 | 187 / 581 |
| Tiny | off | 0/64 | 256 | 25.4 / 33.8 | 406 / 534 | 121 / 281 |
| Tiny | on | 0/64 | 256 | 25.3 / 28.0 | 342 / 487 | 121 / 516 |
| Packed | off | 0/40 | 1 | 6.2 / 7.2 | 382 / 462 | 118 / 119 |
| Packed | on | 40/40 | 2 | 7.0 / 8.5 | 356 / 424 | 118 / 275 |
| Mixed | off | 0/64 | 264 | 25.2 / 28.5 | 387 / 459 | 425 / 661 |
| Mixed | on | 0/64 | 264 | 25.4 / 28.6 | 429 / 541 | 269 / 660 |

G Mixed uses the same color-only path on both sides. The two GPU medians diverged despite a paired median delta of only -1.7 us. This illustrates the variability in separate blocks, especially on short samples. G removes E's measured encoding premium for Tiny, but its Mixed draw count and missing attachment show why it also discards the optimization for large rounded interiors. The strongest evidence for that lost opportunity is the replicated E Mixed comparison.

## Scope and checks

Apple M6, macOS 27.2.1 (26B131), arm64, rustc 1.99.1, release builds. Both windows ran on December 12, 2026 from 17:31:32 to 17:32:16 UTC. All measured frames used the Clock path with a reported 16.667583 ms interval. One-minute system load averaged 5.61, 5.94 and 5.88 at the boundaries. Concurrent validation could use up to two CPU cores. These short, single-device traces cannot establish tail behavior on other systems.

All 780 E and 264 G pairs matched on point size, drawable dimensions, clock kind, transaction flag, row and offset, instance count and placeholders. Every one of 2,552 forced submissions including warm-up received one GPU completion and one presentation callback. The E launch reported 1487 positive and 353 zero timestamps, G reported 710 positive and 2 zero. The harness skipped three E and two G callbacks before visibility or while waiting for size. No scheduled submission was lost. This measurement checks submission and presentation metadata without reading back pixels.

See `methods.md` for the clock definitions and steps to verify the raw data or rebuild the probes.
