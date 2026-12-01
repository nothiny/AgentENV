#!/usr/bin/env bash
# Ablations after the main matrix. Root inside yzd-aenv-ct-dev.
#  rc32   : restore_concurrency=32
#  nolock : CRIU network-lock skip via /etc/criu/runc.conf (removed afterwards)
set -uo pipefail
export REGCTL_CONFIG=/state/criu-spike/regctl.json
export BENCH_TOOLS_VERSION=0.1.2-dev.3 BENCH_TOOLS_URL="ocidir:///state/tools-oci:{version}"
export BENCH_SERVER=/target/release/server BENCH_CLI=/target/release/aenv BENCH_UBLK=/target/release/uvm-ublk-daemon
out=/state/bench/perf-1130-ablate
R=${ROUNDS:-2}
run() { local name=$1 exp=$2; shift 2; bash /src/scripts/benchmark/run.sh "$out/$name" "$exp" CT-share-u "$R" -- "$@"; s=$?; [ $s = 125 ] && { echo STOP-125; cleanup; exit 125; }; echo "== done $name status=$s"; }
conf=/etc/criu/runc.conf
cleanup() { if [ -f "$conf" ] && grep -q "^# aenv-ablate" "$conf"; then rm -f -- "$conf"; rmdir /etc/criu 2>/dev/null; fi; }
trap cleanup EXIT
[ -e "$conf" ] && { echo "$conf exists; not touching it"; exit 2; }
run E3-rc32 E3 --mib 1024 --levels 1,8,32 --set restore_concurrency=32
run E4-rc32 E4 --mib 1024 --levels 1,4,16 --set restore_concurrency=32
mkdir -p /etc/criu && printf "# aenv-ablate\nnetwork-lock skip\n" > "$conf"
run E3-nolock E3 --mib 1024 --levels 1,8,32
run E4-nolock E4 --mib 1024 --levels 1,4,16
run E3-both E3 --mib 1024 --levels 1,8,32 --set restore_concurrency=32
run E4-both E4 --mib 1024 --levels 1,4,16 --set restore_concurrency=32
cleanup
echo ALL-DONE
