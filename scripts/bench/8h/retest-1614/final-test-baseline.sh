#!/usr/bin/env bash
set -euo pipefail
here=/src/scripts/bench/8h/retest-1614
source "$here/common.sh"
base=/state/bench/8h-2026-12-02-r1614
test -r "$base/A/baseline-before.txt"
preflight
ss -H -ltn 'sport = :18000' > "$base/H/final-port.txt"
test ! -s "$base/H/final-port.txt"
baseline > "$base/H/final-baseline.txt"
cmp "$base/A/baseline-before.txt" "$base/H/final-baseline.txt"
# A retained .work directory can be failure evidence. Inventory it before any decision to reclaim it.
find "$base" -xdev -type d -name '.work.*' -prune -print > "$base/H/retained-work.txt"
if [ -s "$base/H/retained-work.txt" ]; then
    echo "private round state remains, inspect the recorded round before removal"
    exit 1
fi
for phase in C D E F X; do
    [ -d "$base/$phase" ] || continue
    while IFS= read -r -d '' directory; do
        safe_remove_dir "$directory"
    done < <(find "$base/$phase" -xdev -mindepth 3 -maxdepth 3 -type d -name '.guest-bin' -print0)
done
for directory in "$base/work/rl-seed" "$base/work/seed-deps" "$base/E/rl-input/python-oci"; do
    if [ -d "$directory" ]; then safe_remove_dir "$directory"; fi
done
if [ -d "$base/work" ] && [ -z "$(ls -A "$base/work")" ]; then
    safe_remove_dir "$base/work"
fi
date -Is
uptime
df -h /state
