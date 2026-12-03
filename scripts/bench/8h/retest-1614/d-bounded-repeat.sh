#!/usr/bin/env bash
set -euo pipefail
here=/src/scripts/bench/8h/retest-1614
source "$here/common.sh"
base=/state/bench/8h-2026-12-02-r1614
out=$base/D
test -f "$out/native-stop.json"
export DEADLINE BENCH_WORK_ROOT=$base/work
DEADLINE=$(cat "$base/deadline.epoch")
preflight
if [ -f "$out/bounded-repeat-exit" ]; then exit "$(cat "$out/bounded-repeat-exit")"; fi
{ date -Is; uptime; df -h /state; } > "$out/bounded-repeat-start.txt"
baseline > "$out/bounded-repeat-before.txt"
cmp "$base/A/baseline-before.txt" "$out/bounded-repeat-before.txt" || exit 125
rc=0
BENCH_8H_SOAK=1 BENCH_ENTRYPOINT="$here/deadline_entry.py" RETEST_ENTRY="$here/soak_entry.py" \
    bash /src/scripts/benchmark/run.sh "$out/E14-bound" E14 CT-share-u 1 -- --mib 256 --duration-s 2400 --concurrency 16 --sample-period 300 > "$out/bounded-repeat.log" 2>&1 || rc=$?
if [ "$rc" = 0 ] && [ -f "$out/E14-bound/CT-share-u/r1/exit-status" ]; then rc=$(cat "$out/E14-bound/CT-share-u/r1/exit-status"); fi
baseline > "$out/bounded-repeat-after.txt"
cmp "$base/A/baseline-before.txt" "$out/bounded-repeat-after.txt" || rc=125
{ date -Is; uptime; df -h /state; echo "exit=$rc"; } > "$out/bounded-repeat-end.txt"
echo "$rc" > "$out/bounded-repeat-exit"
exit "$rc"
