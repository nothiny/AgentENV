#!/usr/bin/env bash
set -uo pipefail
here=/src/scripts/bench/8h/retest-1614
source "$here/common.sh"
base=/state/bench/8h-2026-12-02-r1614
out=$base/X
ctrl=$out/watermark-control
test -s "$out/exit-status" && test "$(cat "$out/exit-status")" -lt 124 || exit 125
export DEADLINE BENCH_WORK_ROOT=$base/work
DEADLINE=$(cat "$base/deadline.epoch")
mkdir -p "$ctrl"
preflight || exit $?
baseline > "$ctrl/before.txt"
cmp "$ctrl/before.txt" "$base/A/baseline-before.txt" || exit 125
{ date -Is; uptime; df -h /state; } > "$ctrl/start.txt"
result=0
finish() {
    baseline > "$ctrl/after.txt"
    cmp -s "$ctrl/before.txt" "$ctrl/after.txt" || result=125
    { date -Is; uptime; df -h /state; echo "exit=$result"; } > "$ctrl/end.txt"
    echo "$result" > "$ctrl/exit-status"
}
trap finish EXIT
run_round() {
    local reserve=$1 kind=$2 tag=$3 profile=$4 status=0
    shift 4
    if (( DEADLINE - $(date +%s) < reserve + 360 )); then
        printf '%s\t%s\tbudget\n' "$(date -Is)" "$tag" >> "$out/skipped.tsv"
        return
    fi
    if [[ -f "$out/$tag/$profile/r1/exit-status" ]]; then return; fi
    preflight || { result=$?; exit "$result"; }
    mkdir -p "$out/$tag"
    { date -Is; uptime; } > "$out/$tag/start.txt"
    local entry="${APPENDIX_ENTRY:-/src/scripts/benchmark/bench.py}"
    BENCH_ENTRYPOINT="$here/deadline_entry.py" RETEST_ENTRY="$entry" bash /src/scripts/benchmark/run.sh "$out/$tag" "$kind" "$profile" 1 -- "$@" > "$out/$tag/driver.log" 2>&1 || status=$?
    if [[ "$status" = 0 && -f "$out/$tag/$profile/r1/exit-status" ]]; then
        status=$(cat "$out/$tag/$profile/r1/exit-status")
    fi
    { date -Is; uptime; echo "exit=$status"; } > "$out/$tag/end.txt"
    printf '%s\t%s\t%s\n' "$(date -Is)" "$tag" "$status" >> "$out/status.tsv"
    if ((status >= 124)); then result=$status; exit "$result"; fi
    if ((status)); then result=1; fi
}
# Repeat the three cache states in reverse order after the first complete block.
e12_args=(--tasks /src/scripts/benchmark/rl/sample-tasks.jsonl --task-limit 1 --branch 2 --depth 2 --max-live 6)
if [ -s "$base/work/rl-seed/ready.json" ]; then
    BENCH_USE_RL_SEED=1 BENCH_COLD_IMAGES=1 APPENDIX_ENTRY=$here/rl_entry.py run_round 300 E12 e12-b2-ready-cache CT-share-u "${e12_args[@]}"
else
    printf '%s\t%s\tverified OCI cache missing\n' "$(date -Is)" e12-b2-ready-cache >> "$out/skipped.tsv"
fi
BENCH_COLD_IMAGES=1 APPENDIX_ENTRY=$here/rl_entry.py run_round 760 E12 e12-b2-cold CT-share-u "${e12_args[@]}" --cache cold
APPENDIX_ENTRY=$here/rl_entry.py run_round 760 E12 e12-b2-first CT-share-u "${e12_args[@]}"
# A balanced order over six combinations of low watermark and restore limit.
orders=('0 1 5 2 4 3' '1 2 0 3 5 4' '2 3 1 4 0 5' '3 4 2 5 1 0' '4 5 3 0 2 1' '5 0 4 1 3 2')
watermarks=(2 2 16 16 32 32)
limits=(8 32 8 32 8 32)
for block in 0 1 2 3 4 5; do
    for setting in ${orders[$block]}; do
        low=${watermarks[$setting]}
        limit=${limits[$setting]}
        tag=pool-b$((block+1))-w$low-l$limit
        BENCH_NET_LOW=$low APPENDIX_ENTRY=$here/pool_entry.py run_round 150 E3 "$tag" CT-share-u --mib 1024 --levels 32 --set "restore_concurrency=$limit"
    done
done
exit "$result"
