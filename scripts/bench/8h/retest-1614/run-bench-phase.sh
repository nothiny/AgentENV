#!/usr/bin/env bash
set -uo pipefail
ulimit -c 0
here=/src/scripts/bench/8h/retest-1614
source "$here/common.sh"
phase=${1:?}
base=${2:?}
case "$base" in /state/bench/8h-2026-12-02-r1614) ;; *) exit 2;; esac
out=$base/$phase
mkdir -p "$out" "$base/work"
export BENCH_WORK_ROOT=$base/work
export DEADLINE
DEADLINE=$(cat "$base/deadline.epoch")
overall=0
start_phase() {
    preflight || exit $?
    df -h /var/tmp
    date -Is; uptime; df -h /state
    baseline | tee "$out/baseline-before.txt"
    cmp "$base/A/baseline-before.txt" "$out/baseline-before.txt" || exit 125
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
    (( $(date +%s) < DEADLINE - 310 )) || { overall=124; end_phase; exit 124; }
    mkdir -p "$out/$tag"
    { date -Is; uptime; printf '%q ' "$exp" "$profiles" "$rounds" "$@"; printf '\n'; } | tee -a "$out/$tag/driver.log"
    status=0
    RETEST_ENTRY=${BENCH_ENTRYPOINT:-/src/scripts/benchmark/bench.py} BENCH_ENTRYPOINT="$here/deadline_entry.py" \
    bash /src/scripts/benchmark/run.sh "$out/$tag" "$exp" "$profiles" "$rounds" -- "$@" \
        >> "$out/$tag/driver.log" 2>&1 || status=$?
    { date -Is; uptime; printf 'exit=%s\n' "$status"; } >> "$out/$tag/driver.log"
    if [[ "$status" = 125 || "$status" = 124 ]]; then overall=$status; end_phase; exit "$overall"; fi
    if [ "$status" != 0 ] || find "$out/$tag" -name exit-status -exec grep -l -v '^0$' {} + | grep -q .; then
        overall=1
    fi
}
if [ "$phase" = E ] && [ -f "$base/D/native-stop.json" ] && [ ! -f "$base/D/bounded-repeat-exit" ]; then
    cp "$base/D/host-end.txt" "$base/D/initial-host-end.txt"
    cp "$base/E/host-start.txt" "$base/E/dispatch-host-start.txt"
    follow_rc=0
    bash "$here/d-bounded-repeat.sh" || follow_rc=$?
    (( follow_rc < 124 )) || exit "$follow_rc"
    cp "$base/D/bounded-repeat-end.txt" "$base/D/host-end.txt"
    { date -Is; uptime; df -h /state; } > "$base/E/host-start.txt"
fi
start_phase
profiles=FC,CT-runc-u,CT-share-u
case "$phase" in
    C)
        export BENCH_ENTRYPOINT=$here/fault/entry.py
        export BENCH_SERVER=/target/debug/server BENCH_CLI=/target/debug/aenv
        export BENCH_UBLK=/target/debug/uvm-ublk-daemon
        if [ "${C_RECHECK:-0}" = 1 ]; then
            overall=1
            BENCH_CASE=crash run crash-retry E5 CT-share-u 1 --mib 64
            BENCH_CASE=mount-control run mount-control E5 CT-share-u 1 --mib 64
            BENCH_CASE=mount-repeat AENV_FAILPOINTS=container-mount-drive:d2 run mount-repeat E5 CT-share-u 1 --mib 64
            end_phase
            exit "$overall"
        fi
        for fault in container-mount-drive container-pause-seal container-restore persist-paused-record publish-rootfs-delay restack-rewrite-config; do
            spec=$fault'*1'
            case "$fault" in container-mount-drive) spec=$fault:d2;; publish-rootfs-delay) spec=$fault=250;; esac
            BENCH_CASE=$fault AENV_FAILPOINTS=$spec run "$fault" E5 CT-share-u 1 --mib 64
        done
        BENCH_CASE=crash run crash E5 CT-share-u 1 --mib 64
        ;;
    D)
        export BENCH_8H_SOAK=1 BENCH_ENTRYPOINT=$here/soak_entry.py
        run E14 E14 CT-share-u,CT-runc-u 1 --mib 256 --duration-s 2400 --concurrency 16 --sample-period 300
        if (( DEADLINE - $(date +%s) > 10800 )); then
            run E14 E14 FC 1 --mib 256 --duration-s 1200 --concurrency 16 --sample-period 300
        fi
        ;;
    E)
        { command -v perf || true; uname -r; cat /proc/sys/kernel/perf_event_paranoid; find /usr/lib/linux-tools /usr/libexec -name perf -type f; } > "$out/perf-availability.txt" 2>&1
        run E1 E1 "$profiles" 3 --samples 50
        run E1-no-userns E1 CT-runc 3 --samples 50
        run E3 E3 "$profiles" 3 --mib 1024 --levels 1,8,32
        run E4 E4 "$profiles" 3 --mib 1024 --levels 1,4,16
        run E6 E6 "$profiles" 3 --mib 1024 --levels 0,10,100,1000 --samples 5
        run E9 E9 "$profiles" 3 --mib 256 --samples 200
        run C10-current-two E6 CT-share-u 3 --mib 1024 --levels 0,10,100,1000 --samples 2
        BENCH_CRIU=/state/criu-shared/criu.pre0003 run C10-old-two E6 CT-share-u 3 --mib 1024 --levels 0,10,100,1000 --samples 2
        evo_rc=0
        BENCH_ENTRYPOINT="$here/deadline_entry.py" BENCH_EVO_OUT="$out" \
            OLD_SERVER=/target/release/server.pre-nonblock OLD_CRIU=/state/criu-shared/criu.pre0003 \
            bash "$here/evo-three.sh" main || evo_rc=$?
        if (( evo_rc >= 124 )); then overall=$evo_rc; end_phase; exit "$evo_rc"; fi
        if (( evo_rc )); then overall=1; fi
        run E5-fc E5 FC 1 --mib 1024 --samples 50
        run E5-runc E5 CT-runc-u 1 --mib 1024 --samples 50
        run E3-concurrency8 E3 CT-share-u 1 --mib 1024 --levels 32 --set restore_concurrency=8
        run E3-concurrency32 E3 CT-share-u 1 --mib 1024 --levels 32 --set restore_concurrency=32
        BENCH_ENTRYPOINT=$here/fault/entry.py BENCH_CASE=store run C10-store E5 CT-share-u 1 --mib 1024 --samples 5
        BENCH_TASKS=/src/scripts/benchmark/rl/sample-tasks.jsonl BENCH_ENTRYPOINT=$here/rl_entry.py run E11 E11 "$profiles" 1 --tasks /src/scripts/benchmark/rl/sample-tasks.jsonl --levels 8,16
        BENCH_TASKS=/src/scripts/benchmark/rl/sample-tasks.jsonl BENCH_ENTRYPOINT=$here/rl_entry.py run E13 E13 "$profiles" 1 --tasks /src/scripts/benchmark/rl/sample-tasks.jsonl --samples 20
        analyze_status=0
        bash "$here/matrix-report.sh" "$out" || analyze_status=$?
        printf 'exit=%s\n' "$analyze_status" > "$out/analyze-exit"
        ;;
    F)
        BENCH_SERVER=/target/debug/server BENCH_UBLK=/target/debug/uvm-ublk-daemon BENCH_CLI=/target/debug/aenv BENCH_ENTRYPOINT=$here/fault/entry.py BENCH_CASE=live-merge run crash-merge-window E5 CT-share-u 1 --mib 1024 --set dump_flatten_depth=1
        run flatten0 E5 CT-share-u 1 --mib 1024 --samples 50 --set dump_flatten_depth=0
        run flatten1 E5 CT-share-u 1 --mib 1024 --samples 50 --set dump_flatten_depth=1
        run shared-off E5 CT-runc-u 1 --mib 1024 --samples 50
        BENCH_ENTRYPOINT=$here/fault/entry.py BENCH_CASE=overlap run overlap E5 CT-share-u 1 --mib 1024 --set dump_flatten_depth=1
        BENCH_ENTRYPOINT=$here/fault/entry.py BENCH_CASE=merge run merge-correctness E5 CT-share-u 1 --mib 1024
        BENCH_ENTRYPOINT=$here/fault/entry.py BENCH_CASE=merge run small-cache E5 CT-share-u 1 --mib 128 --set dump_cache_mb=32
        BENCH_ENTRYPOINT=$here/fault/entry.py BENCH_CASE=kept-merges run kept-merges E5 CT-share-u 1 --mib 128 --set dump_flatten_depth=1
        for layout in lazy lazy-small lazy-old; do
            (( $(date +%s) < DEADLINE - 420 )) || { overall=124; break; }
            lazy_status=0
            mkdir -p "$out/$layout"
            size=256
            [ "$layout" = lazy-small ] && size=64
            CHAIN_MIB=$size CHAIN_PASSES=lazy bash "$here/run-suite.sh" "$out/$layout" userns multinode-chain-runc \
                > "$out/$layout/suite.log" 2>&1 || lazy_status=$?
            if ((lazy_status >= 124)); then overall=$lazy_status; break
            elif ((lazy_status)); then overall=1; fi
        done
        ;;
    *) exit 2;;
esac
end_phase
exit "$overall"
