# Opening a second window with bounded startup recovery

The prior build combines 4c9b87667cf3102a8b02dc13af6d5eb64d859884 and 16544431d947560be3ed9388e92520ef3a0a4839, including two bounded fresh-clock retries for an explicitly dropped first submission. Their merged tree is c5664b6b95bd9fc8441d7a24413bdb23fdcaf10d. The proposed build adds the opening change 1ad04d05f12bc2c273a55443dab8b2e566be1a99, producing merged tree a61b29fde7d1ce9ca4df0c7754f771be5814508a. Both merge orders yielded the same tree. The diff of crates/ev-host/src has SHA256 e4669e2956feb3246519cd07dff1c238697a11121cdc5b96d7eb73d72590f7a3. The only other changed library lines are documentation.

The static application consumes all events and never requests another frame. In after, the handler opens just after forwarding the next animation frame to the primary driver. In direct, it opens directly inside the timer. Application source, adapter behavior, window sizes and dependency lockfiles match.

The direct2 pair repeats the full 32-window direct test. One earlier proposed run had a 733.213 ms visibility interruption in the primary, 44 skipped primary draws and 29 of 32 secondary windows with confirmed presentation. Both builds were rerun. The records of the interrupted pair remain in the separate visibility diagnostic.

A single release process opened an animated primary, waited 900 ms and opened static secondaries one at a time. Each was closed after 340 ms. The wait before the next request varied from 240 to 276 ms. A non-key, click-through accessory adapter requested floating windows of 300 by 180 and 240 by 156 logical pixels in opposite upper corners of the visible screen, 8 pixels in from the edges. The host reported widths of 300 and 240 and a backing scale of 2. The traces omit application launch and opening the primary.

Metal feedback came from macOS 27.2.1 on an Apple M6, nominal refresh 16,667,583 ns. Binaries used Rust 1.99.1 release with the perf feature. Other work ran on this machine. Load is the one-minute average at capture time. Small sample sizes and different loads limit comparisons of absolute speed.

Each JSON file has two logical tracks. Secondary UI calls uses measured wall time in WindowConfig::open and each secondary frame callback including Driver::event. Primary intervals shows the elapsed wall time between consecutive positive primary presentations. This spans the last one before entry to open through the first at least eight refreshes after return. These are display intervals. Their durations do not measure CPU work. No request wait is included. The open budget was under one refresh, the primary interval budget at most 1.5 refreshes.

Event arguments identify each secondary submission, cause and feedback before close. A zero serial means no submission. A drop is explicit zero presented time on the Metal receipt. A confirmed presentation requires a positive timestamp. Receipt status alone cannot prove the visual contents. No submitted secondary serial was missing or old enough to be evicted. No consecutive primary timestamps in the selected intervals cross an unknown or missing receipt. All traces reported zero draw evictions and overflows.

| Run | Load | Median open (ms) | Median first frame (ms) | All measured UI calls (ms) | Open within budget | Primary within budget | Secondary confirmed | First drops | Retry 1 | Retry 2 | All criteria |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| single-prior-direct2 | 13.64 | 4.185 | 3.777 | 345.831 | 32/32 | 19/32 | 7/32 | 32 | 32 | 25 | 0/32 |
| single-proposed-direct2 | 15.96 | 4.139 | 0.424 | 190.265 | 32/32 | 27/32 | 32/32 | 28 | 28 | 0 | 27/32 |

Use the sample count N listed in each row with `--native N after --all` for alignment or `--native N timer --all` for direct opens. The harness delivered all callbacks. Regenerate with `python3 export-batch.py SOURCE_FOLDER NEW_OUTPUT_FOLDER CAPTURE [CAPTURE ...]` using each run name above as a capture. The exporter validates ordering, boundaries, per-track non-overlap and nanosecond round trips. input-sha256.txt and trace-sha256.txt identify each input and output.

## SHA256

- single.rs `139e1910d6375faa189d2368ecf6bf8eb4ab9615c976e7d4fd9acbd63b75bbea`
- single-prior `3cc04509fa2bbb9a288bfc8fafae32c520b624119348e7c86b562b20ed852c07`
- single-proposed `1416c0be31af9d1b77bbbfda0f9a82f8d3375e3a5ec1958979421418c64e4474`
