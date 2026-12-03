#!/usr/bin/env bash
set -uo pipefail
ulimit -c 0
here=/src/scripts/bench/8h
source "$here/common.sh"
phase=${1:?}
base=${2:?}
case "$base" in /state/bench/8h-????-??-??) ;; *) exit 2;; esac
out=$base/$phase
mkdir -p "$out" "$base/work"
export BENCH_WORK_ROOT=$base/work
export DEADLINE
DEADLINE=$(cat "$base/deadline.epoch")
overall=0
start_phase() {
    preflight || exit $?
    date -Is; uptime; df -h /state
    baseline | tee "$out/baseline-before.txt"
    stat -c '%y %n' /target/debug/server /target/release/{server,server.pre-nonblock,aenv,uvm-ublk-daemon}
    for criu in /state/criu-shared/{criu,criu.pre0003}; do "$criu" --version; sha256sum "$criu"; done
}
end_phase() {
    date -Is; uptime; baseline | tee "$out/baseline-after.txt"
    if ! cmp -s "$out/baseline-before.txt" "$out/baseline-after.txt"; then overall=125; fi
    printf '%s\n' "$overall" > "$out/exit-status"
}
run() {
    local tag=$1 exp=$2 profiles=$3 rounds=$4 status
    shift 4
    preflight || { overall=$?; end_phase; exit "$overall"; }
    mkdir -p "$out/$tag"
    { date -Is; uptime; printf '%q ' "$exp" "$profiles" "$rounds" "$@"; printf '\n'; } | tee -a "$out/$tag/driver.log"
    status=0
    bash /src/scripts/benchmark/run.sh "$out/$tag" "$exp" "$profiles" "$rounds" -- "$@" \
        >> "$out/$tag/driver.log" 2>&1 || status=$?
    { date -Is; uptime; printf 'exit=%s\n' "$status"; } >> "$out/$tag/driver.log"
    if [[ "$status" = 125 || "$status" = 124 ]]; then overall=$status; end_phase; exit "$overall"; fi
    if [ "$status" != 0 ] || find "$out/$tag" -name exit-status -exec grep -l -v '^0$' {} + | grep -q .; then
        overall=1
    fi
}
start_phase
profiles=FC,CT-runc-u,CT-share-u
case "$phase" in
    C)
        export BENCH_ENTRYPOINT=$here/fault/entry.py
        export BENCH_SERVER=/target/debug/server BENCH_CLI=/target/debug/aenv
        export BENCH_UBLK=/target/debug/uvm-ublk-daemon
        for fault in container-mount-drive container-pause-seal container-restore persist-paused-record publish-rootfs-delay restack-rewrite-config; do
            spec=$fault'*1'
            case "$fault" in publish-rootfs-delay) spec=$fault=250;; esac
            BENCH_CASE=$fault AENV_FAILPOINTS=$spec run "$fault" E5 CT-share-u 1 --mib 64
        done
        BENCH_CASE=crash run crash E5 CT-share-u 1 --mib 64
        ;;
    D)
        export BENCH_8H_SOAK=1
        run E14 E14 CT-share-u,CT-runc-u 1 --mib 256 --duration-s 2400 --concurrency 16 --sample-period 300
        if (( DEADLINE - $(date +%s) > 10800 )); then
            run E14 E14 FC 1 --mib 256 --duration-s 1200 --concurrency 16 --sample-period 300
        fi
        ;;
    E)
        run E1 E1 "$profiles" 3 --samples 50
        run E1-no-userns E1 CT-runc 3 --samples 50
        run E3 E3 "$profiles" 3 --mib 1024 --levels 1,8,32
        run E4 E4 "$profiles" 3 --mib 1024 --levels 1,4,16
        run E6 E6 "$profiles" 3 --mib 1024 --levels 0,10,100,1000 --samples 5
        run E9 E9 "$profiles" 3 --mib 256 --samples 200
        run E5-current E5 CT-share-u 1 --mib 1024 --samples 50
        BENCH_COMMIT=a9023b5 BENCH_SERVER=/target/release/server.pre-nonblock run E5-before E5 CT-share-u 1 --mib 1024 --samples 50
        BENCH_CRIU=/state/criu-shared/criu.pre0003 run E5-old-criu E5 CT-share-u 1 --mib 1024 --samples 50
        run E5-fc E5 FC 1 --mib 1024 --samples 50
        run E5-runc E5 CT-runc-u 1 --mib 1024 --samples 50
        run E3-concurrency8 E3 CT-share-u 1 --mib 1024 --levels 32 --set restore_concurrency=8
        run E3-concurrency32 E3 CT-share-u 1 --mib 1024 --levels 32 --set restore_concurrency=32
        BENCH_ENTRYPOINT=$here/fault/entry.py BENCH_CASE=store run C10-store E5 CT-share-u 1 --mib 1024 --samples 5
        run E11 E11 "$profiles" 1 --tasks /src/scripts/benchmark/rl/sample-tasks.jsonl --levels 8,16
        run E13 E13 "$profiles" 1 --tasks /src/scripts/benchmark/rl/sample-tasks.jsonl --samples 20
        analyze_status=0
        python3 -B /src/scripts/benchmark/analyze.py "$out" --baseline CT-runc-u || analyze_status=$?
        printf 'exit=%s\n' "$analyze_status" > "$out/analyze-exit"
        ;;
    F)
        run flatten0 E5 CT-share-u 1 --mib 1024 --samples 50 --set dump_flatten_depth=0
        run flatten1 E5 CT-share-u 1 --mib 1024 --samples 50 --set dump_flatten_depth=1
        run shared-off E5 CT-runc-u 1 --mib 1024 --samples 50
        BENCH_ENTRYPOINT=$here/fault/entry.py BENCH_CASE=merge run merge-correctness E5 CT-share-u 1 --mib 1024
        BENCH_ENTRYPOINT=$here/fault/entry.py BENCH_CASE=merge run small-cache E5 CT-share-u 1 --mib 128 --set dump_cache_mb=32
        BENCH_ENTRYPOINT=$here/fault/entry.py BENCH_CASE=kept-merges run kept-merges E5 CT-share-u 1 --mib 128 --set dump_flatten_depth=1
        lazy_status=0
        mkdir -p "$out/lazy"
        CHAIN_PASSES=lazy bash "$here/run-suite.sh" "$out/lazy" userns multinode-chain-runc \
            > "$out/lazy/suite.log" 2>&1 || lazy_status=$?
        if [ "$lazy_status" -ge 124 ]; then overall=$lazy_status
        elif [ "$lazy_status" != 0 ]; then overall=1; fi
        ;;
    *) exit 2;;
esac
end_phase
exit "$overall"
