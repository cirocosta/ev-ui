# Replay the profiler guide

The [profiler walkthrough](https://github.com/cirocosta/ev-ui/blob/ad75bd9aef4f1af86c54bf3bd2e3034bf5340168/crates/ev-ui/examples/profiler/README.md) produces this [comparison report](frame-cost/README.md) on macOS. These two synthetic runs use one unchanged Release binary, on a shared machine. Each contains 360 warm-up callbacks and 2,000 measured callbacks on the null backend. Both measured zero Rust heap requests during the callbacks. No display was required.

![Profiler displaying its own recording](frame-cost/profile.png)

## Inspect this recording

Download [before.jsonl](before.jsonl) and [after.jsonl](after.jsonl) into one directory and run these commands there with the profiler on your path.

```sh
profiler after.jsonl --compare before.jsonl --report new-comparison
profiler after.jsonl
```

The second command opens the interactive replay on macOS. The report directory must be new. Its two inputs here are time samples from the same build, so the difference between runs illustrates variation. Do not infer a performance improvement or display rate.

The binary has SHA-256 `f60cc999b1bea2802b02d5456bac9f39118abe185efe8e55a555d537e755ec01`. Both runs used the guide's `--benchmark --null --frames 2000 --save FILE` command. I compared the consumer snippets and all source and manifest inputs to the final guide revision. The intervening changes were prose only.
