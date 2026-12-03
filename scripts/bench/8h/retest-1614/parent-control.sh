#!/usr/bin/env bash
set -uo pipefail
here=/src/scripts/bench/8h/retest-1614
source "$here/common.sh"
base=/state/bench/8h-2026-12-02-r1614
out=$base/X
ctrl=$out/parent-pages-control
test -s "$out/watermark-control/exit-status" && test "$(cat "$out/watermark-control/exit-status")" -lt 124 || exit 125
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
orders=('0 10 250 100' '10 100 0 250' '100 250 10 0' '250 0 100 10')
for i in 0 1 2 3; do
    for ratio in ${orders[$i]}; do
        builds='new old'
        (( (i + ratio / 10) % 2 )) && builds='old new'
        for build in $builds; do
            criu=/state/criu-shared/criu
            if [ "$build" = old ]; then criu=/state/criu-shared/criu.pre0003; fi
            tag=parent-b$((i+1))-w$ratio-$build
            available=$(awk '/^MemAvailable:/{print $2}' /proc/meminfo)
            if (( available < 48*1024*1024 )); then
                printf '%s\t%s\tMemAvailable under 48 GiB\n' "$(date -Is)" "$tag" >> "$out/skipped.tsv"
                continue
            fi
            BENCH_PARENT_WRITE=$ratio BENCH_CRIU=$criu APPENDIX_ENTRY=$here/parent_pages.py run_round 180 E3 "$tag" CT-share-u --mib 1024 --levels 32 --set restore_concurrency=8 --set snapshot_dump_layout=chain
        done
    done
done
settings=('0 1 3 2' '1 2 0 3' '2 3 1 0' '3 0 2 1')
for i in 0 1 2 3; do
    for setting in ${settings[$i]}; do
        depth=0
        ratio=0
        if (( setting >= 2 )); then depth=4; fi
        if (( setting % 2 )); then ratio=1000; fi
        tag=rollover-b$((i+1))-d$depth-w$ratio
        BENCH_ARCHIVE_LAST=$ratio APPENDIX_ENTRY=$here/archive_entry.py run_round 150 E6 "$tag" CT-share-u --mib 512 --levels 0,10,100,$ratio --set "snapshot_dump_layout=chain" --set "dump_compression=none" --set "dump_flatten_depth=$depth"
    done
done
mode_orders=('FC CT-runc-u CT-share-u' 'CT-runc-u CT-share-u FC' 'CT-share-u FC CT-runc-u' 'CT-share-u CT-runc-u FC' 'CT-runc-u FC CT-share-u' 'FC CT-share-u CT-runc-u')
group_orders=('8,16,32' '16,32,8' '32,8,16' '32,16,8' '16,8,32' '8,32,16')
for block in 0 1 2 3 4 5; do
    for profile in ${mode_orders[$block]}; do
        tag=rl-scale-b$((block+1))-$profile
        if [ ! -s "$base/work/rl-seed/ready.json" ]; then
            printf '%s\t%s\tverified OCI cache missing\n' "$(date -Is)" "$tag" >> "$out/skipped.tsv"
            continue
        fi
        BENCH_USE_RL_SEED=1 BENCH_COLD_IMAGES=1 BENCH_TASKS=/src/scripts/benchmark/rl/sample-tasks.jsonl APPENDIX_ENTRY=$here/rl_entry.py run_round 300 E11 "$tag" "$profile" --tasks /src/scripts/benchmark/rl/sample-tasks.jsonl --levels "${group_orders[$block]}"
    done
done
for block in 1 2 3 4; do
    modes='plain gdb'
    (( block % 2 == 0 )) && modes='gdb plain'
    for mode in $modes; do
        tag=debug-lazy-b$block-$mode-d4
        if [ -s "$out/$tag/exit-status" ]; then continue; fi
        if (( DEADLINE - $(date +%s) < 510 )); then
            printf '%s\t%s\tbudget\n' "$(date -Is)" "$tag" >> "$out/skipped.tsv"
            continue
        fi
        preflight || { result=$?; exit "$result"; }
        mkdir -p "$out/$tag"
        status=0
        CHAIN_MIB=64 CHAIN_PASSES=lazy CHAIN_DELAY_MS=20 bash "$here/run-suite.sh" "$out/$tag" userns multinode-chain-runc > "$out/$tag/suite.log" 2>&1 || status=$?
        printf '%s\t%s\t%s\n' "$(date -Is)" "$tag" "$status" >> "$out/status.tsv"
        if ((status >= 124)); then result=$status; exit "$result"; fi
        if ((status)); then result=1; fi
    done
done
depth_orders=('0 2 8 4' '2 4 0 8' '4 8 2 0' '8 0 4 2')
for i in 0 1 2 3; do
    for depth in ${depth_orders[$i]}; do
        tag=long-depth-b$((i+1))-d$depth
        GAP_MS=0 APPENDIX_ENTRY=$here/gap_entry.py run_round 160 E5 "$tag" CT-share-u --mib 1024 --samples 50 --set "dump_flatten_depth=$depth"
    done
done
exit "$result"
