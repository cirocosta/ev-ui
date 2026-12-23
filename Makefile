.PHONY: check test native perf

check:
	sh scripts/check-crates.sh
	cargo fmt --all --check
	cargo clippy --locked --workspace --all-features --all-targets -- -D warnings
	RUSTDOCFLAGS="-D warnings" cargo doc --locked --workspace --all-features --no-deps
	$(MAKE) test

# mac_window owns the main thread and needs a visible, unlocked display.
test:
	cargo test --locked --workspace --all-features --exclude ev-host
	cargo test --locked --all-features -p ev-host --lib
	cargo test --locked --all-features -p ev-ui --example window_open --example frame_pacing

native:
	cargo test --locked -p ev-host --all-features --test mac_window
	cargo test --locked -p ev-host --all-features --test mac_static_html

perf:
	EV_UI_BASELINE=target/ui-baseline.json cargo run --locked --release -p ev-ui --features perf --example perf
	EV_UI_WINDOW_BASELINE=target/window-baseline.json cargo run --locked --release -p ev-ui --features perf --example perf_window
