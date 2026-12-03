#!/usr/bin/env bash
set -uo pipefail
ulimit -c 0
export REGCTL_CONFIG=/state/criu-spike/regctl.json
export BENCH_TOOLS_VERSION=0.1.2-dev.3 BENCH_TOOLS_URL="ocidir:///state/tools-oci:{version}"
export BENCH_SERVER=/target/release/server BENCH_CLI=/target/release/aenv BENCH_UBLK=/target/release/uvm-ublk-daemon

mode=${1:?smoke or main}
case "$mode" in smoke|main) ;; *) exit 2;; esac
listeners=$(ss -H -ltn 'sport = :18000') || exit 125
[ -z "$listeners" ] || { echo "STOP: port 18000 is occupied"; exit 125; }
base=${BENCH_EVO_OUT:?}
case "$base" in /state/bench/8h-2026-12-02-r1614/E) ;; *) exit 2;; esac
export BENCH_WORK_ROOT=${base%/E}/work
mkdir -p "$BENCH_WORK_ROOT" || exit 2
out=$base
[ "$mode" = main ] || out=$base/smoke
mkdir -p "$out" || exit 2
exec > >(tee -a "$out/driver-$mode.log") 2>&1

run() {
    local tag=$1 criu=$2 exp=$3 prof=$4 status
    shift 4
    (( $(date +%s) < DEADLINE - 310 )) || return 124
    [ -z "$(ss -H -ltn 'sport = :18000')" ] || return 125
    mkdir -p "$out/$tag"
    { date -Is; uptime; } > "$out/$tag/start.txt"
    BENCH_CRIU=$criu bash /src/scripts/benchmark/run.sh "$out/$tag" "$exp" "$prof" 1 -- "$@"
    status=$?
    if [ "$status" = 125 ]; then echo STOP-125; exit 125; fi
    if [ "$status" = 0 ]; then
        status=$(cat "$out/$tag/$prof/r1/exit-status") || status=1
    fi
    { date -Is; uptime; echo "exit=$status"; } > "$out/$tag/end.txt"
    echo "== done $tag/$exp status=$status"
    return "$status"
}

if [ "$mode" = smoke ]; then
    run new /state/criu-shared/criu E5 CT-share-u --mib 1024 --samples 2
    exit $?
fi
result=0
run E5-current /state/criu-shared/criu E5 CT-share-u --mib 1024 --samples 50 || result=$?
(( result < 124 )) || exit "$result"
rc=0
BENCH_COMMIT=a9023b5 BENCH_SERVER=$OLD_SERVER run E5-before /state/criu-shared/criu E5 CT-share-u --mib 1024 --samples 50 || rc=$?
(( rc < 124 )) || exit "$rc"
if ((rc)); then result=$rc; fi
rc=0
run E5-old-criu "$OLD_CRIU" E5 CT-share-u --mib 1024 --samples 50 || rc=$?
if ((rc)); then result=$rc; fi
exit "$result"
