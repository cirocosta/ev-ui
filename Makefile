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
	cargo test --locked --all-features -p ev-ui --example window_open --example frame_pacing --example gallery

ifeq ($(shell uname -s),Linux)
native:
	EV_UI_TEST_XVFB=1 SDL_VIDEODRIVER=x11 LIBGL_ALWAYS_SOFTWARE=1 xvfb-run -a -s '-noreset -screen 0 1280x1024x24' cargo test --locked -p ev-draw --features linux-preview --lib linux_egl:: -- --ignored --test-threads=1
	EV_UI_TEST_XVFB=1 SDL_VIDEODRIVER=x11 LIBGL_ALWAYS_SOFTWARE=1 xvfb-run -a -s '-noreset -screen 0 1280x1024x24' cargo run --locked -p ev-ui --features linux-preview,probe --example x11_expose
	cargo build --locked --release -p ev-ui --features linux-preview --example todo_list
	python3 scripts/check-x11.py
else
native:
	cargo test --locked -p ev-host --all-features --test mac_window
	cargo test --locked -p ev-host --all-features --test mac_static_html
endif

perf:
ifeq ($(shell uname -s),Linux)
	EV_UI_BASELINE=target/ui-baseline.json cargo run --locked --release -p ev-ui --features perf,linux-preview --example perf
	cargo build --locked --release -p ev-ui --features linux-preview --example gallery
	LIBGL_ALWAYS_SOFTWARE=1 xvfb-run -a -s '-screen 0 1600x1000x24' target/release/examples/gallery --auto
else
	EV_UI_BASELINE=target/ui-baseline.json cargo run --locked --release -p ev-ui --features perf --example perf
	EV_UI_WINDOW_BASELINE=target/window-baseline.json cargo run --locked --release -p ev-ui --features perf --example perf_window
endif
