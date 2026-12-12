# Public window_open controls

Each invocation launched a fresh process with the public example from 29e2b48c029e22f6e54d7e3abd4dce55a98ee5d5. Cargo reported no perf feature on ev-ui, ev-draw or ev-host. The standard ev-ui example build includes the probe dev-dependency. Every binary uses the same non-key adapter, sizes and library source as its corresponding repeat capture in conditions.md. Timing includes the request wait. Only the 12-window and 32-window repeat diagnostics trace individual frame callbacks.

Use `--serials` for after and `--direct --serials` for direct. Each invocation printed presentation feedback for every submission and confirmed no missing reports. D denotes an explicit zero-time Metal receipt and S denotes a positive presentation timestamp. A zero exit requires both windows to show, a steady primary before the request and the two timing budgets.

| Build | Mode | Load | First open | Second open | Wait | Request to first confirmed | Max primary gap | Secondary receipts | Exit |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- | ---: |
| prior | after | 10.03 | 28.800ms | 4.869ms | 11.450ms | None | 16.668ms | DDD | 1 |
| prior | direct | 12.67 | 26.945ms | 6.336ms | 2.917µs | None | 16.668ms | DDD | 1 |
| proposed | after | 12.67 | 31.037ms | 5.553ms | 4.002ms | 53.017ms | 16.668ms | DS | 0 |
| proposed | direct | 12.67 | 30.484ms | 4.580ms | 6.417µs | 40.392ms | 16.668ms | DS | 0 |

## SHA256

- public-prior `5b3d9e365232bdb2714fa3062722cce4a0ce255ac9dc62192f5e0af65eeac208`
- public-prior-main-after.log `3a7efa487ba6f4867821f6b44aed984d89ebf4bd03ffb8697243dfbe9815094b`
- public-prior-main-direct.log `1efd92584489382c788a13f01f941d241807bf161207a70b83e2154a9c0a8dba`
- public-proposed `bbb88795dd9f713a47d1a603b5772ad729474dee7bc53367c8b634c35a25a4b4`
- public-proposed-main-after.log `a4f3c05da45eb2fce537a19e3f276c7fe76a8f6989b6e864dc0f8563db8a1c90`
- public-proposed-main-direct.log `9a29194fef44cf66700bf9f53173e325f1181287c1efa145dfc96fc44eaf4c2c`
