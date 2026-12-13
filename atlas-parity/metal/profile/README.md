# Stack profile

`atlas` (`Metal`) accounts for **81.75%** of the current self weight (359750 of 440084 ns).
The top 4 leaves account for **100.00%**.

## Selection

- **Profile** · `Chrome Trace` · track 1 · `Metal render thread 1 · Atlas replay 1` · `[0..3406500)` ns · 15 intervals · 0 marks · **440084 ns**

Intervals contribute only their overlap with the selected window.
Self weight belongs to the leaf. Inclusive weight counts each symbol once per stack, even in recursion. Shares can overlap across callers.

## Hot spots

| # | Function | Self (ns) | Self share | Inclusive (ns) | Inclusive share |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | `atlas` (`Metal`) | 359750 | 81.75% | 359750 | 81.75% |
| 2 | `commit` (`Metal`) | 30917 | 7.03% | 30917 | 7.03% |
| 3 | `command buffer` (`Metal`) | 29167 | 6.63% | 29167 | 6.63% |
| 4 | `encode` (`Metal`) | 20250 | 4.60% | 20250 | 4.60% |

### Heaviest paths to the top leaves

1. **359750 of 359750 ns** · `atlas`
2. **30917 of 30917 ns** · `commit`
3. **29167 of 29167 ns** · `command buffer`
4. **20250 of 20250 ns** · `encode`

[![Hot spots in the stack inspector](profile.png)](profile.png)

Review labels, notes and screenshots for sensitive information before sharing.
