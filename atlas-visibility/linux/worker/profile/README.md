# Stack profile

`submitted` (`worker roundtrip`) accounts for **86.48%** of the current self weight (7886447 of 9119811 ns).
The top 2 leaves account for **100.00%**.

## Selection

- **Profile** · `Chrome Trace` · track 1 · `Submit to report 1 · X11 OpenGL replay 1` · `[0..53690175)` ns · 9 intervals · 0 marks · **9119811 ns**

Intervals contribute only their overlap with the selected window.
Self weight belongs to the leaf. Inclusive weight counts each symbol once per stack, even in recursion. Shares can overlap across callers.

## Hot spots

| # | Function | Self (ns) | Self share | Inclusive (ns) | Inclusive share |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | `submitted` (`worker roundtrip`) | 7886447 | 86.48% | 7886447 | 86.48% |
| 2 | `atlas deferred` (`worker roundtrip`) | 1233364 | 13.52% | 1233364 | 13.52% |

### Heaviest paths to the top leaves

1. **7886447 of 7886447 ns** · `submitted`
2. **1233364 of 1233364 ns** · `atlas deferred`

[![Hot spots in the stack inspector](profile.png)](profile.png)

Review labels, notes and screenshots for sensitive information before sharing.
