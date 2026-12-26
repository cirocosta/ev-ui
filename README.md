# Window-open report comparison

No native windows, display or recorder used in these two source-only reproducers. `old-report.rs` copies the exact report and cadence functions from c061337, with stub monotonic Time and receipt storage. It deliberately fails after proving the old report accepts a synthetic 490 ms secondary presentation against a declared 200 ms horizon. The new candidate's exact cadence module is in `new-cadence.rs`, with the same stub Time and four committed pure tests.

Run on a disposable directory with current project Rust toolchain:
```sh
rustc --edition 2024 old-report.rs -o old-report
./old-report  # expected exit 101 after Ok on old report
rustc --edition 2024 --test new-cadence.rs -o new-tests
./new-tests   # expected four passed
```

Actual macOS release example tests also pass with the normal repository commands. This proves diagnostic classification and comparison consistency only, not native frame cadence.
