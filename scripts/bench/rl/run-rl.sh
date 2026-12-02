#!/usr/bin/env bash
set -uo pipefail
ulimit -c 0
export REGCTL_CONFIG=/state/criu-spike/regctl.json
export BENCH_TOOLS_VERSION=0.1.2-dev.3 BENCH_TOOLS_URL="ocidir:///state/tools-oci:{version}"
export BENCH_SERVER=/target/release/server BENCH_CLI=/target/release/aenv BENCH_UBLK=/target/release/uvm-ublk-daemon
export BENCH_CRIU=/state/criu-shared/criu

path=${1:?output subdirectory}
exp=${2:?experiment}
profile=${3:?profile list}
shift 3
case "$path" in smoke|smoke/retry|main|main/retry|main/g8|main/small-tree) ;; *) exit 2;; esac
case "$exp" in E11|E12|E13) ;; *) exit 2;; esac
listeners=$(ss -H -ltn 'sport = :18000') || exit 125
[ -z "$listeners" ] || { echo "STOP: port 18000 is occupied"; exit 125; }

day=${BENCH_DATE:-$(date +%F)}
base=/state/bench/rl-$day
if [ ! -d "$base" ]; then
    mkdir "$base" && chown --reference=/src "$base" || exit 2
fi
export BENCH_WORK_ROOT=/state/bench/evo-$day/work
[ -d "$BENCH_WORK_ROOT" ] || exit 2
out=$base/$path
mkdir -p "$out" || exit 2
exec > >(tee -a "$out/driver.log") 2>&1

run() {
    local exp=$1 prof=$2 status name round_status
    shift 2
    bash /src/scripts/benchmark/run.sh "$out/$exp" "$exp" "$prof" 1 -- "$@"
    status=$?
    if [ "$status" = 125 ]; then echo STOP-125; exit 125; fi
    if [ "$status" = 0 ]; then
        local names
        IFS=, read -ra names <<< "$prof"
        for name in "${names[@]}"; do
            round_status=$(cat "$out/$exp/$name/r1/exit-status") || round_status=1
            [ "$round_status" = 0 ] || status=$round_status
        done
    fi
    echo "== done $exp/$prof status=$status"
    return "$status"
}

tasks=/src/scripts/benchmark/rl/sample-tasks.jsonl
run "$exp" "$profile" --tasks "$tasks" "$@"
