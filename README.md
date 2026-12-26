### Cold ordinary-label experiment: hold both alternatives

Exact baseline: EV UI `b56ad9b81d06923ed638f13feb11a9e9e10fe673`. Existing `TextCache` is identity-keyed; an identical short label declared for a different node invokes shaping independently. The deterministic 100/1000-distinct-ID test confirms one backend call per label, then zero on the same IDs in a warm frame. No production change is proposed.

I tested two private alternatives:

1. **Populate the existing Context ShapeCache on eligible misses.** The Mac 1000-repeat ABBA cold p95 fell from 2.589/2.623 ms to 106/105 us, and shapes from 1000 to 1. But the all-unique cold path increased allocation events from 8,044 to 12,222 (+52%) and requested bytes from 1,610,972 to 1,893,092 (+17.5%), with p95 +3–5%. XPS confirmed the allocation regression. **Reject.**
2. **Same-frame adjacent cold-slot hint.** One previous eligible slot, no new map, hash, lock, owned payload, external API or retained cache. Exact content, full style and current-slot validity verified; independent Lines/revisions; no cross-frame reuse, no marked/wrapped/ellipsis labels. Deterministic positive and negative controls passed: equal neighbors share one immutable payload; A/B/A, paint change, wrapped label and next frame do not share. However steady unique/mixed labels slowed on both hosts. **Reject.**

| 1000-label workload | Mac baseline → adjacent prototype | XPS baseline → adjacent prototype |
|---|---:|---:|
| Cold repeated p95 | stable 2.620 ms → 100.6/100.8 us | 5.279/5.537 ms → ~335 us |
| Cold mixed p95 | 2.617/2.618 ms → 1.130/1.141 ms | 5.22/5.26 ms → ~2.29 ms |
| Cold unique allocations | 8,044 → 8,044 | 8,044 → 8,044 |
| Warm unique p50 | 8.04/8.46 us → 9.21/9.13 us | 22.80/22.65 us → ~24.84 us |
| Warm allocation / backend calls | 0 → 0 | 0 → 0 |

Real caller context: EV's commit-body preview caps the displayed lines at six (review/body.rs: PREVIEW_LINES=6, then declares each nonempty line separately). A six-identical-line preview-shaped synthetic case on Mac stable baseline p95 17.0 us → 4.9/5.0 us, 58→33 allocations. Actual repeated previews are possible but uncommon; no evidence of 1000 consecutive identical ordinary labels in existing applications. EV UI Gallery's tabs have unique text, and To-do checkmarks are interleaved with truncating titles so initial cold rows deliberately do not benefit from the adjacent-only hint.

Actual standalone EV Profiler capture (same 1.5 million repeated label requests, owned test-only process, Mac): baseline 3,924 test-thread samples, 3.71 s / 94.50% in `ev_draw::text::shaped::shape`, versus V1 cache 191 test-thread samples and 0.19 s owned test workload, with wrapping now the main cost. This demonstrates the shaping hypothesis, but is not a justification to ignore V1's unique allocation regression. V2 not profiled after failing steady-path gate. CPU text-cache phase only, not whole-frame or physical presentation timing.

Reproducibility: 101 samples each in ABBA order; actual CoreTextShaper on macOS, LinuxShaper/Rustybuzz in XPS Linux preview; Rust thread allocator counts (not native framework allocation or RSS); prebuilt equal-width input and stable ID hints. Build test-only harness with `cargo test --locked --offline --release -j2 -p ev-ui --lib dot_cold_probe:: --no-run` (Linux adds `--features linux-preview`), then invoke exact copied test binary `--exact text_cache::dot_cold_probe::actual_cold_label_distributions --ignored --nocapture`. XPS pinned core14/nice10. Distinct baseline/candidate binaries verified.

- Mac exact adjacent baseline SHA256 `0e00b104d07a9aa71ce8bae086d7902e34c683557443e897fe8cdaddc5d5db25`; candidate `1b3c1d3b05bf68017045115043e42c164c5a645372de2d79e86a2db9b4daed4f`.
- XPS baseline `69e03e418480b6fa0e897c99b6d02f77debb0a550b15200b74eafe4b2708c9e7`; candidate `3c3bbf3fbad3e4aae4cab2e8130d0a7ff2839a456e167edb91ae589bc3737f5b`.
- Actual CPU exports baseline `c55b606a94e68a1a4a84415ce300e7951dd79e8ea6025c55b40cdf00b5a2aa90`, V1 `5621bfc378f13e0df8cb2148a9a0408f4096744afa810d2daaa7de97ebae36e4`.

Keep the existing code unchanged. Reopen implementation only when actual application traces identify frequent expensive duplicate ordinary-label construction and a bounded approach demonstrably leaves unique and steady workloads unaffected. Existing cache is already used by surfaces and grids. No broad cache or atlas rewrite.

The two benchmark patches apply independently to the exact baseline and contain the test-only harness; the adjacent-bench patch includes the rejected prototype. In separate disposable checkouts apply each patch, build the Release test binary and run the same command described above. The standalone rejected-adjacent patch is included solely for audit, not proposed for landing. No actual app/user data or native capture included.
