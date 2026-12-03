#!/usr/bin/env bash
set -uo pipefail
here=/src/scripts/bench/8h/retest-1614
source "$here/common.sh"
base=/state/bench/8h-2026-12-02-r1614
out=$base/E/rl-retry
mkdir -p "$out"
export BENCH_WORK_ROOT=$base/work DEADLINE
DEADLINE=$(cat "$base/deadline.epoch")
test -s "$base/F/exit-status" && test -s "$base/E/exit-status" || exit 2
preflight || exit $?
baseline > "$out/before.txt"
cmp "$out/before.txt" "$base/A/baseline-before.txt" || exit 125
{ date -Is; uptime; df -h /state; } > "$out/start.txt"
rc=0
finish() {
    baseline > "$out/after.txt"
    cmp -s "$out/before.txt" "$out/after.txt" || rc=125
    { date -Is; uptime; echo "exit=$rc"; } > "$out/end.txt"
    echo "$rc" > "$out/exit-status"
}
trap finish EXIT
run_one() {
    local tag=$1 exp=$2 profile=$3 entry=$4 status=0
    shift 4
    local d=$base/E/$tag
    preflight || return $?
    if [ -s "$d/$profile/r1/exit-status" ]; then return "$(cat "$d/$profile/r1/exit-status")"; fi
    mkdir -p "$d/$profile"
    { date -Is; uptime; } > "$d/$profile/host-start.txt"
    RETEST_ENTRY="$entry" BENCH_ENTRYPOINT="$here/deadline_entry.py" bash /src/scripts/benchmark/run.sh "$d" "$exp" "$profile" 1 -- "$@" > "$d/$profile/driver.log" 2>&1 || status=$?
    if [[ "$status" = 0 && -s "$d/$profile/r1/exit-status" ]]; then status=$(cat "$d/$profile/r1/exit-status"); fi
    { date -Is; uptime; echo "exit=$status"; } > "$d/$profile/host-end.txt"
    return "$status"
}
for exp in E11 E13; do
    for profile in FC CT-runc-u CT-share-u; do
        original=$base/E/$exp/$profile/r1/exit-status
        if [ -s "$original" ] && [[ "$(cat "$original")" = 0 ]]; then continue; fi
        if [ ! -f "$base/work/rl-seed/ready.json" ]; then
            run_one rl-seed-prep E1 CT-share-u "$here/seed_image.py" --samples 1 || { rc=$?; exit "$rc"; }
            test -f "$base/work/rl-seed/ready.json" || { rc=1; exit 1; }
        fi
        args=(--tasks /src/scripts/benchmark/rl/sample-tasks.jsonl)
        if [ "$exp" = E11 ]; then args+=(--levels 8,16); else args+=(--samples 20); fi
        result=0
        BENCH_COLD_IMAGES=1 BENCH_USE_RL_SEED=1 BENCH_TASKS=/src/scripts/benchmark/rl/sample-tasks.jsonl run_one "$exp-cached" "$exp" "$profile" "$here/rl_entry.py" "${args[@]}" || result=$?
        printf '%s\t%s\t%s\t%s\n' "$(date -Is)" "$exp" "$profile" "$result" >> "$out/status.tsv"
        if (( result >= 124 )); then rc=$result; exit "$rc"; fi
        if (( result )); then rc=$result; fi
    done
done
exit "$rc"
