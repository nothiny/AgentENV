#!/usr/bin/env bash
set -euo pipefail
out=${1:?}
test "$out" = /state/bench/8h-2026-12-02-r1614/E
source /src/scripts/bench/8h/retest-1614/common.sh
w=$(mktemp -d "$out/.matrix-input.XXXXXX")
trap 'safe_remove_dir "$w"' EXIT
: > "$out/matrix-sources.txt"
shopt -s nullglob
for tag in E1 E3 E4 E6 E9; do
    for p in "$out/$tag"/*/r*/{samples,checks}.jsonl; do
        rel=${p#"$out/"}
        dest=$w/$rel
        mkdir -p "$(dirname "$dest")"
        ln -- "$p" "$dest"
        printf '%s\n' "$rel" >> "$out/matrix-sources.txt"
    done
done
python3 -B /src/scripts/benchmark/analyze.py "$w" --baseline CT-runc-u --out "$out/summary"
