#!/bin/bash
# Run from the ev-ui source repository on macOS. The test builds in scratch.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
tip=476a076cb886f56c0151b41288b39a22d66bb60f
prior=c24f98b2801ab5ec19bcc4a640c9fa54339e72e5
root="$(git rev-parse --show-toplevel)"
mkdir -p "$root/.agi.local"
work="$(mktemp -d "$root/.agi.local/replay.XXXXXX")"
echo "Building test archive at $work"
git -C "$root" archive "$tip" | tar -xf - -C "$work"
mod="$work/crates/ev-host/src/mac/clock"
mkdir "$mod/replay"
cp "$here/replay.rs" "$mod/replay.rs"
git -C "$root" show "$prior:crates/ev-host/src/mac/clock/feedback.rs" >"$mod/replay/previous.rs"
printf '\n#[cfg(test)]\nmod replay;\n' >> "$mod.rs"
gzip -dc "$here/rows.tsv.gz" > "$work/rows.tsv"
export FRAME_ROWS="$work/rows.tsv"
export CARGO_TARGET_DIR="$work/target"
cd "$work"
cargo test --locked --offline -p ev-host --lib mac::clock::replay::recorded_acquisitions -- --nocapture
