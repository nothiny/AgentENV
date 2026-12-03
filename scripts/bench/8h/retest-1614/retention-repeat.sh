#!/usr/bin/env bash
set -euo pipefail
here=/src/scripts/bench/8h/retest-1614
source "$here/common.sh"
b=/state/bench/8h-2026-12-02-r1614
out=$b/F/retention-repeat
export BENCH_WORK_ROOT=$b/work DEADLINE
DEADLINE=$(cat "$b/deadline.epoch")
test -f "$b/F/host-end.txt"
preflight
mkdir -p "$out" "$b/F/kept-merges-small-ninth"
baseline > "$out/before.txt"
cmp "$b/A/baseline-before.txt" "$out/before.txt"
{ date -Is; uptime; df -h /state; } > "$out/start.txt"
rc=0
BENCH_CASE=kept-merges BENCH_NINTH_MIB=16 RETEST_ENTRY=$here/fault/entry.py BENCH_ENTRYPOINT=$here/deadline_entry.py \
bash /src/scripts/benchmark/run.sh "$b/F/kept-merges-small-ninth" E5 CT-share-u 1 -- --mib 128 --set dump_flatten_depth=1 > "$out/driver.log" 2>&1 || rc=$?
if [ "$rc" = 0 ]; then rc=$(cat "$b/F/kept-merges-small-ninth/CT-share-u/r1/exit-status"); fi
baseline > "$out/after.txt"
if ! cmp -s "$out/after.txt" "$out/before.txt"; then rc=125; fi
{ date -Is; uptime; echo "exit=$rc"; } > "$out/end.txt"
echo "$rc" > "$out/exit-status"
exit "$rc"
