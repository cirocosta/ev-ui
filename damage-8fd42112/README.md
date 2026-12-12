# Stack profile

`kevent_id` (`libsystem_kernel.dylib`) accounts for **8.14%** of the current self weight (35000000 of 430000000 ns).
The top 5 leaves account for **25.12%**.

## Selection

- **Profile** · `Instruments` · track 1 · `[21500000000..30500000000)` ns · 430 observations · 0 marks · **430000000 ns**

Time is statistical sample weight. A system call can include waiting. Check callers before estimating what work you can avoid.
Self weight belongs to the leaf. Inclusive weight counts each symbol once per stack, even in recursion. Shares can overlap across callers.

## Hot spots

| # | Function | Self (ns) | Self share | Inclusive (ns) | Inclusive share |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | `kevent_id` (`libsystem_kernel.dylib`) | 35000000 | 8.14% | 35000000 | 8.14% |
| 2 | `mach_msg2_trap` (`libsystem_kernel.dylib`) | 21000000 | 4.88% | 21000000 | 4.88% |
| 3 | `__proc_info` (`libsystem_kernel.dylib`) | 19000000 | 4.42% | 19000000 | 4.42% |
| 4 | `<ev_draw::metal::damage::Area>::include_changes` (`perf_window`) | 17000000 | 3.95% | 18000000 | 4.19% |
| 5 | `<ev_draw::metal::frame_buffers::IndexLists>::update` (`perf_window`) | 16000000 | 3.72% | 19000000 | 4.42% |
| 6 | `-[AGXG18GFamilyRenderContext initWithCommandBuffer:descriptor:subEncoderIndex:framebuffer:]` (`AGXMetalG18G`) | 14000000 | 3.26% | 79000000 | 18.37% |
| 7 | `<ev_ui::core::Core>::open` (`perf_window`) | 14000000 | 3.26% | 20000000 | 4.65% |
| 8 | `__semwait_signal` (`libsystem_kernel.dylib`) | 14000000 | 3.26% | 14000000 | 3.26% |
| 9 | `<ev_draw::frame::Frame>::draw_spans` (`perf_window`) | 12000000 | 2.79% | 14000000 | 3.26% |
| 10 | `_platform_memmove` (`libsystem_platform.dylib`) | 12000000 | 2.79% | 12000000 | 2.79% |

### Heaviest paths to the top leaves

1. **35000000 of 35000000 ns** · (21 earlier calls) → `dispatch_source_merge_data` → `_dispatch_event_loop_poke` → `_dispatch_kq_poll` → `kevent_id`
2. **21000000 of 21000000 ns** · (12 earlier calls) → `nanosleep` → `clock_get_time` → `mach_msg2_internal` → `mach_msg2_trap`
3. **19000000 of 19000000 ns** · (10 earlier calls) → `<deduplicated_symbol>` → `ev_gauge::cpu::thread_instructions` → `proc_pidinfo` → `__proc_info`
4. **17000000 of 17000000 ns** · (14 earlier calls) → `<ev_ui::mac::MetalPresenter>::draw` → `<ev_draw::metal::MetalRenderer>::render_to_inner` → `ev_draw::metal::damage::changed` → `<ev_draw::metal::damage::Area>::include_changes`
5. **16000000 of 16000000 ns** · (13 earlier calls) → `<ev_ui::driver::Driver<ev_ui::perf_window::app::Gallery, ev_ui::mac::MetalPresenter>>::run_frame` → `<ev_ui::mac::MetalPresenter>::draw` → `<ev_draw::metal::MetalRenderer>::render_to_inner` → `<ev_draw::metal::frame_buffers::IndexLists>::update`

Import note · `Time Profiler assigns a statistical weight to each point sample.`

Import note · `Samples without a backtrace appear as [no stack] (13).`

[![Hot spots in the stack inspector](profile.png)](profile.png)

Review labels, notes and screenshots for sensitive information before sharing.
