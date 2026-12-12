# Stack profile

`<ev_draw::chunk::ChunkBuilder>::place_lines` (`perf_draw`) accounts for **36.79%** of the current self weight (1236000000 of 3360000000 ns).
The top 5 leaves account for **87.83%**.

## Selection

- **Profile** · `Instruments` · track 1 · `[20000000000..23454999542)` ns · 3360 observations · 0 marks · **3360000000 ns**

Time is statistical sample weight. A system call can include waiting. Check callers before estimating what work you can avoid.
Self weight belongs to the leaf. Inclusive weight counts each symbol once per stack, even in recursion. Shares can overlap across callers.

## Hot spots

| # | Function | Self (ns) | Self share | Inclusive (ns) | Inclusive share |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | `<ev_draw::chunk::ChunkBuilder>::place_lines` (`perf_draw`) | 1236000000 | 36.79% | 2362000000 | 70.30% |
| 2 | `<ev_draw::atlas::Atlas>::glyph_entry` (`perf_draw`) | 1045000000 | 31.10% | 1046000000 | 31.13% |
| 3 | `__proc_info` (`libsystem_kernel.dylib`) | 328000000 | 9.76% | 328000000 | 9.76% |
| 4 | `<ev_draw::chunk::ChunkBuilder>::decorate` (`perf_draw`) | 175000000 | 5.21% | 175000000 | 5.21% |
| 5 | `<ev_draw::chunk::ChunkBuilder>::finish_reusing` (`perf_draw`) | 167000000 | 4.97% | 283000000 | 8.42% |
| 6 | `<ev_draw::chunk::ChunkBuilder>::text` (`perf_draw`) | 122000000 | 3.63% | 2579000000 | 76.76% |
| 7 | `_platform_memmove` (`libsystem_platform.dylib`) | 77000000 | 2.29% | 77000000 | 2.29% |
| 8 | `mach_absolute_time` (`libsystem_kernel.dylib`) | 65000000 | 1.93% | 65000000 | 1.93% |
| 9 | `<ev_gauge::runner::Run>::sample::<ev_draw::chunk::Chunk, ev_draw::perf::chunk_rebuild::{closure#1}>` (`perf_draw`) | 26000000 | 0.77% | 3224000000 | 95.95% |
| 10 | `ev_gauge::cpu::thread_instructions` (`perf_draw`) | 16000000 | 0.48% | 346000000 | 10.30% |

### Heaviest paths to the top leaves

1. **927000000 of 1236000000 ns** · (11 earlier calls) → `<ev_gauge::runner::Run>::sample::<ev_draw::chunk::Chunk, ev_draw::perf::chunk_rebuild::{closure#1}>` → `<ev_draw::chunk::ChunkBuilder>::text` → `<ev_draw::chunk::ChunkBuilder>::place_lines` → `<ev_draw::chunk::ChunkBuilder>::place_lines`
2. **949000000 of 1045000000 ns** · (11 earlier calls) → `<ev_gauge::runner::Run>::sample::<ev_draw::chunk::Chunk, ev_draw::perf::chunk_rebuild::{closure#1}>` → `<ev_draw::chunk::ChunkBuilder>::text` → `<ev_draw::chunk::ChunkBuilder>::place_lines` → `<ev_draw::atlas::Atlas>::glyph_entry`
3. **327000000 of 328000000 ns** · (10 earlier calls) → `ev_draw::perf::chunk_rebuild` → `<ev_gauge::runner::Run>::sample::<ev_draw::chunk::Chunk, ev_draw::perf::chunk_rebuild::{closure#1}>` → `ev_gauge::cpu::thread_instructions` → `__proc_info`
4. **141000000 of 175000000 ns** · (11 earlier calls) → `<ev_gauge::runner::Run>::sample::<ev_draw::chunk::Chunk, ev_draw::perf::chunk_rebuild::{closure#1}>` → `<ev_draw::chunk::ChunkBuilder>::text` → `<ev_draw::chunk::ChunkBuilder>::place_lines` → `<ev_draw::chunk::ChunkBuilder>::decorate`
5. **143000000 of 167000000 ns** · (10 earlier calls) → `ev_draw::perf::chunk_rebuild` → `<ev_gauge::runner::Run>::sample::<ev_draw::chunk::Chunk, ev_draw::perf::chunk_rebuild::{closure#1}>` → `<ev_draw::chunk::ChunkBuilder>::finish_reusing` → `<ev_draw::chunk::ChunkBuilder>::finish_reusing`

Import note · `Time Profiler assigns a statistical weight to each point sample.`

Import note · `Samples without a backtrace appear as [no stack] (7).`

[![Hot spots in the stack inspector](profile.png)](profile.png)

Review labels, notes and screenshots for sensitive information before sharing.
