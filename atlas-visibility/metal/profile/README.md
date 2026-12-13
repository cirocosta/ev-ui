# Stack profile

`atlas` (`Metal`) accounts for **78.91%** of the current self weight (286417 of 362958 ns).
The top 4 leaves account for **100.00%**.

## Selection

- **Profile** · `Chrome Trace` · track 1 · `Metal render thread 1 · Atlas replay 1` · `[0..2983667)` ns · 15 intervals · 0 marks · **362958 ns**

Intervals contribute only their overlap with the selected window.
Self weight belongs to the leaf. Inclusive weight counts each symbol once per stack, even in recursion. Shares can overlap across callers.

## Hot spots

| # | Function | Self (ns) | Self share | Inclusive (ns) | Inclusive share |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | `atlas` (`Metal`) | 286417 | 78.91% | 286417 | 78.91% |
| 2 | `command buffer` (`Metal`) | 29124 | 8.02% | 29124 | 8.02% |
| 3 | `commit` (`Metal`) | 28292 | 7.79% | 28292 | 7.79% |
| 4 | `encode` (`Metal`) | 19125 | 5.27% | 19125 | 5.27% |

### Heaviest paths to the top leaves

1. **286417 of 286417 ns** · `atlas`
2. **29124 of 29124 ns** · `command buffer`
3. **28292 of 28292 ns** · `commit`
4. **19125 of 19125 ns** · `encode`

[![Hot spots in the stack inspector](profile.png)](profile.png)

Review labels, notes and screenshots for sensitive information before sharing.
