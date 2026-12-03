#!/usr/bin/env bash
set -uo pipefail
here=/src/scripts/bench/8h/retest-1614
source "$here/common.sh"
base=/state/bench/8h-2026-12-02-r1614
out=$base/X
test -f "$base/F/exit-status" && test -f "$base/G/end.txt" || exit 2
export DEADLINE BENCH_WORK_ROOT=$base/work
DEADLINE=$(cat "$base/deadline.epoch")
mkdir -p "$out"
preflight || exit $?
baseline > "$out/baseline-before.txt"
cmp "$base/A/baseline-before.txt" "$out/baseline-before.txt" || exit 125
{ date -Is; uptime; df -h /state; } > "$out/start.txt"
result=0
finish() {
    baseline > "$out/baseline-after.txt"
    cmp -s "$out/baseline-before.txt" "$out/baseline-after.txt" || result=125
    { date -Is; uptime; df -h /state; echo "exit=$result"; } > "$out/end.txt"
    echo "$result" > "$out/exit-status"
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
# Four blocks balance each setting once per position.
orders=('4 8 32 16' '8 16 4 32' '16 32 8 4' '32 4 16 8')
for i in 0 1 2 3; do
    for limit in ${orders[$i]}; do
        run_round 100 E3 "restore-b$((i+1))-limit$limit" CT-share-u --mib 1024 --levels 32 --set "restore_concurrency=$limit"
    done
done
for i in 1 2 3 4; do
    limits='8 32'
    (( i % 2 == 0 )) && limits='32 8'
    for limit in $limits; do
        APPENDIX_ENTRY=$here/restore_wave.py run_round 140 E3 "wave-b$i-limit$limit" CT-share-u --mib 1024 --levels 32,32 --set "restore_concurrency=$limit"
    done
done
# Follow the round-to-round variation in the original CT-share-u N=32 PSS.
for i in 1 2 3 4 5 6; do
    case "$i" in
        1) builds='current previous oldcriu';;
        2) builds='previous oldcriu current';;
        3) builds='oldcriu current previous';;
        4) builds='oldcriu previous current';;
        5) builds='previous current oldcriu';;
        6) builds='current oldcriu previous';;
    esac
    if (( i % 2 )); then builds="sequence $builds"; else builds="$builds sequence"; fi
    for build in $builds; do
        bin=/target/release/server
        criu=/state/criu-shared/criu
        commit=1363145
        if [ "$build" = previous ]; then bin=/target/release/server.pre-nonblock; commit=a9023b5; fi
        if [ "$build" = oldcriu ]; then criu=/state/criu-shared/criu.pre0003; fi
        levels=32
        if [ "$build" = sequence ]; then levels=1,8,32; fi
        BENCH_COMMIT=$commit BENCH_SERVER=$bin BENCH_CRIU=$criu APPENDIX_ENTRY=$here/pss_entry.py run_round 140 E3 "pss-b$i-$build" CT-share-u --mib 1024 --levels "$levels" --set restore_concurrency=8
    done
done
for i in 1 2 3 4; do
    gaps='0 750'
    (( i % 2 == 0 )) && gaps='750 0'
    for gap in $gaps; do
        GAP_MS=$gap APPENDIX_ENTRY=$here/gap_entry.py run_round 150 E5 "gap-b$i-ms$gap" CT-share-u --mib 1024 --samples 20
    done
done
# Same 1 GiB runc workload under two pre-dump thresholds.
for i in 1 2 3 4; do
    thresholds='256 4096'
    (( i % 2 == 0 )) && thresholds='4096 256'
    for threshold in $thresholds; do
        run_round 100 E4 "predump-b$i-mb$threshold" CT-runc-u --mib 1024 --levels 1 --set "pre_dump_min_mb=$threshold"
    done
done
for i in 1 2 3 4; do
    depths='0 4 small'
    (( i % 2 == 0 )) && depths='small 4 0'
    for depth in $depths; do
        tag=lazy-b$i-d$depth
        mib=256
        if [ "$depth" = small ]; then tag=small-lazy-b$i-d4; mib=64; fi
        if [ -e "$out/$tag/exit-status" ]; then continue; fi
        if (( DEADLINE - $(date +%s) < 510 )); then
            printf '%s\t%s\tbudget\n' "$(date -Is)" "$tag" >> "$out/skipped.tsv"
            continue
        fi
        preflight || { result=$?; exit "$result"; }
        mkdir -p "$out/$tag"
        status=0
        CHAIN_MIB=$mib CHAIN_PASSES=lazy CHAIN_DELAY_MS=20 bash "$here/run-suite.sh" "$out/$tag" userns multinode-chain-runc > "$out/$tag/suite.log" 2>&1 || status=$?
        printf '%s\t%s\t%s\n' "$(date -Is)" "$tag" "$status" >> "$out/status.tsv"
        if ((status >= 124)); then result=$status; exit "$result"; fi
        if ((status)); then result=1; fi
    done
done
archive_orders=('0 1 3 2' '1 2 0 3' '2 3 1 0' '3 0 2 1')
for i in 0 1 2 3; do
    for setting in ${archive_orders[$i]}; do
        layout=self-contained
        codec=none
        if (( setting >= 2 )); then layout=chain; fi
        if (( setting % 2 )); then codec=zstd; fi
        APPENDIX_ENTRY=$here/archive_entry.py run_round 150 E6 "archive-b$((i+1))-$layout-$codec" CT-share-u --mib 512 --levels 0,10,100,1000 --set "snapshot_dump_layout=$layout" --set "dump_compression=$codec"
    done
done
for i in 1 2 3; do
    APPENDIX_ENTRY=$here/fc_fork_memory.py run_round 75 E4 "fc-fork-memory-b$i" FC --mib 1024 --levels 1,4,16
done
APPENDIX_ENTRY=$here/rl_entry.py run_round 720 E12 e12-first CT-share-u --tasks /src/scripts/benchmark/rl/sample-tasks.jsonl --task-limit 1 --branch 2 --depth 2 --max-live 6
BENCH_COLD_IMAGES=1 APPENDIX_ENTRY=$here/rl_entry.py run_round 900 E12 e12-cold CT-share-u --tasks /src/scripts/benchmark/rl/sample-tasks.jsonl --task-limit 1 --branch 2 --depth 2 --max-live 6 --cache cold
if [ -s "$base/work/rl-seed/ready.json" ]; then
    BENCH_COLD_IMAGES=1 BENCH_USE_RL_SEED=1 APPENDIX_ENTRY=$here/rl_entry.py run_round 300 E12 e12-ready-cache CT-share-u --tasks /src/scripts/benchmark/rl/sample-tasks.jsonl --task-limit 1 --branch 2 --depth 2 --max-live 6
else
    printf '%s\t%s\t%s\n' "$(date -Is)" e12-ready-cache 'verified closed seed unavailable' >> "$out/skipped.tsv"
fi
# Fixed occupancy with matched working sets. Rotate order between fresh service processes.
for block in 1 2 3; do
    case "$block" in
        1) modes='CT-share-u FC CT-runc-u'; writes='0 10 100 1000';;
        2) modes='FC CT-runc-u CT-share-u'; writes='100 1000 0 10';;
        3) modes='CT-runc-u CT-share-u FC'; writes='1000 100 10 0';;
    esac
    for w in $writes; do
        for mode in $modes; do
            tag=density-b$block-w$w-$mode
            available_kib=$(awk '/^MemAvailable:/ {print $2}' /proc/meminfo)
            if ((available_kib < 32*1024*1024)); then
                printf '%s\t%s\tMemAvailable under 32 GiB\n' "$(date -Is)" "$tag" >> "$out/skipped.tsv"
                continue
            fi
            current=$(cat /sys/fs/cgroup/memory.current)
            budget_mib=$((current/1048576 + 24576))
            APPENDIX_ENTRY=$here/density_entry.py run_round 180 E7 "$tag" "$mode" --mib 512 --batch 4 --samples 16 --budget-mib "$budget_mib" --write-permille "$w"
        done
    done
done
exit "$result"
