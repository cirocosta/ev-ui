# Stack profile

`submitted` (`worker roundtrip`) accounts for **85.65%** of the current self weight (4525969 of 5284132 ns).
The top 2 leaves account for **100.00%**.

## Selection

- **Profile** · `Chrome Trace` · track 1 · `Submit to report 1 · X11 OpenGL replay 1` · `[0..37583118)` ns · 9 intervals · 0 marks · **5284132 ns**

Intervals contribute only their overlap with the selected window.
Self weight belongs to the leaf. Inclusive weight counts each symbol once per stack, even in recursion. Shares can overlap across callers.

## Hot spots

| # | Function | Self (ns) | Self share | Inclusive (ns) | Inclusive share |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | `submitted` (`worker roundtrip`) | 4525969 | 85.65% | 4525969 | 85.65% |
| 2 | `atlas deferred` (`worker roundtrip`) | 758163 | 14.35% | 758163 | 14.35% |

### Heaviest paths to the top leaves

1. **4525969 of 4525969 ns** · `submitted`
2. **758163 of 758163 ns** · `atlas deferred`

[![Hot spots in the stack inspector](profile.png)](profile.png)

Review labels, notes and screenshots for sensitive information before sharing.
