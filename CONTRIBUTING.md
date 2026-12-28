# Contributing to EV UI

## Develop against this checkout

Install Rust using rustup and use the toolchain in `rust-toolchain.toml`. See [platform prerequisites](docs/platforms.md) before running a native example. Keep the workspace lockfile intact unless the change intentionally updates dependencies.

```sh
make check
```

This runs the crate-boundary check, formatting, strict Clippy, Rustdoc and the scripted/unit test suite. It does not require a visible native window.

Run the native checks separately when changing windowing, input, clipboard or presentation:

```sh
make native
```

On macOS this needs a visible, unlocked native display and runs the host integration tests. On Linux it uses Xvfb and software OpenGL; passing here does not establish physical display timing. See [testing and performance](docs/05-testing-and-performance.md) for targeted tests.

## Change behavior with a regression test

Reproduce the failure on the original revision first. Prefer a deterministic scripted-host test for input, layout and focus; add a native check when the failure depends on the actual window system. Test the system at the boundary where the behavior is observable, not just an internal helper.

Keep IDs stable across layout changes, keep application state outside paint work, and avoid allocations, broad invalidation and blocking operations on the frame path. Follow the existing crate boundaries rather than adding a second state or scheduling mechanism.

## Measure performance changes

At 120 Hz a refresh interval is about 8.33 ms. That is a budget for the entire delivery path, not an allowance for one CPU function. Run matched release builds on the same machine, display configuration and workload. Record the baseline and candidate commits, commands, distribution of times, allocations or instructions when relevant, and any correctness controls. Separate CPU preparation, GPU submission and actual presentation. Do not infer physical frame pacing from an offscreen benchmark.

```sh
make perf
```

Use diagnostic examples in the [performance guide](docs/05-testing-and-performance.md) to isolate the phase that changed. For a sampling profile, use [EV Profiler](https://github.com/cirocosta/ev-profiler), retaining the recording configuration and exact workload in the change description. Avoid publishing recordings containing private application data.

## Write documentation that can be tested

- Start with the reader's goal, then show a command or complete example they can run.
- Explain the frame and ownership model before introducing performance-specific APIs.
- Leave precise type and method contracts to Rustdoc; link the source and examples instead of duplicating signatures.
- Keep platform differences, limitations and diagnostic recipes explicit. Do not make performance or compatibility promises that the measurements cannot establish.
- Update examples, links and prose together when an API changes. Use a diagram when it explains a boundary or sequence more clearly than a paragraph.

## Release the workspace

Use the pinned Cargo toolchain. Set `workspace.package.version` and the four internal version requirements in the root `Cargo.toml` together. Refresh `Cargo.lock` with `cargo check --workspace` and commit the release changes.

```sh
make check
cargo publish --workspace --locked --dry-run
```

Inspect the five archives in `target/package/tmp-crate` and the extracted trees in `target/package`. Check the licenses, font files, shaders and gallery sources. Cargo omits the local test-only self-dependency from the packaged `ev-ui` manifest. Enable `probe` when running its tests outside the workspace.

For an approved release, authenticate with `cargo login` and run `cargo publish --workspace --locked` from the clean release commit. Cargo uploads dependencies first. Published versions cannot be overwritten.

If the release is interrupted, check which versions reached crates.io. Running the workspace command again fails because those versions already exist. Name only the missing crates. For example, if `ev-host` and `ev-ui` are missing, run

```sh
cargo publish --locked -p ev-host -p ev-ui
```
