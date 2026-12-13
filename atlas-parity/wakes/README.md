# Window requests and background wakes during uploads

At `41dabd5e` the stock SDL launcher finished every requested upload and stopped retrying when the app declined a frame. Each probe ran four times on a fresh Xvfb display.

| Probe | Earlier result | Result at `41dabd5e` |
| --- | --- | --- |
| [Direct window request](src/owner.rs) | `8f643fe8` stalled after one stable paint in the [first run](before/owner.log) and [three repeats](before/owner-repeats.log) | [First run](after/owner.log) and [three repeats](after/owner-repeats.log) finished in four stable paints |
| [EventCx control](src/control.rs) | `8f643fe8` finished in the [first run](before/control.log) and [three repeats](before/control-repeats.log) | [First run](after/control.log) and [three repeats](after/control-repeats.log) finished in four stable paints |
| [Declined wake](src/noop.rs) | `3ea5122b` reached the sixteenth replacement in the [first run](before-noop/noop.log) and [three repeats](before-noop/noop-repeats.log) | [First run](after/noop.log) and [three repeats](after/noop-repeats.log) stopped at ten replacements and finished after one independent wake |

The app opens a blank 512 x 384 window. One wake after 250 ms starts replacement paints. Each inserts a fresh 512 x 512 red RGBA image.

The two request probes differ only in one call and its log message. During build 9, `App::after_build` requests one frame through the native window or through `EventCx`. Paint 10 switches to a single green 1 MiB image. The 256 KiB pixel allowance requires four paints to upload it. No further app wake helps it finish. A three-second watchdog ends stalled launches with exit 124.

In the declined-wake probe each replacement also calls `wake()` and `host_wake` returns false. A guard fails with exit 101 on replacement 16. On the fixed build, ten declined callbacks leave the window idle. One independent wake 850 ms after the first replacement requests the green image. The app keeps the image slot stable for four paints.

After the fourth stable paint, ImageMagick samples the central 16 x 16 pixels. Once all 256 pixels are green the observer saves 768 row-major RGB bytes, waits 160 ms and signals the app to check for extra paints and close. These time limits bound the test on software Mesa. They do not measure display latency.

## Verify

Run `sha256sum -c SHA256SUMS` and `python3 verify` from this folder. The [validation log](validation.log) covers all 24 launches and 16 completed samples. The first run for each probe records its source digest. Each build compiles the selected source under the name `owner.rs`.

To repeat the runs, save this directory's absolute path in `proof`. From an ev-ui checkout containing all three commits, run `bash "$proof/reproduce"`. The script checks the Git trees, builds separate archives in a fresh temporary directory, prints its location and checks the results. It requires Git, the project's Rust toolchain and Linux build dependencies, Python 3, SDL2, X11, Xvfb with GLX, Mesa, ImageMagick 7, xdotool and GNU coreutils. See the [installed versions](packages.txt).
