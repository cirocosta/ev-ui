#!/bin/sh
# keep the drawing and host APIs independent, including Linux-only edges.
set -eu

check_crate() {
    tree=$(cargo tree --locked -p "$1" --target all --all-features \
        --edges normal,build,dev --prefix none)
    printf '%s\n' "$tree" | awk -v name="$1" -v allowed="^($2)\$" '
        $1 ~ /^ev-/ && $1 !~ allowed { print name " depends on " $1 > "/dev/stderr"; bad = 1 }
        END { exit bad }'
}

check_crate ev-fonts 'ev-fonts'
check_crate ev-gauge 'ev-gauge'
check_crate ev-draw 'ev-draw|ev-fonts|ev-gauge'
check_crate ev-host 'ev-host|ev-gauge'
check_crate ev-ui 'ev-ui|ev-draw|ev-host|ev-gauge|ev-fonts'

# examples share dev-dependency features. keep counters out of perf runs.
features=$(cargo tree --locked -p ev-ui --features perf --depth 0 \
    --prefix none --format '{f}')
case ",$features," in
    *,probe,*) echo 'ev-ui examples enable probe counters' >&2; exit 1 ;;
esac
