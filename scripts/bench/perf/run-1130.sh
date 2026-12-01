#!/usr/bin/env bash
# Perf matrix for the non-privileged dev container, release binaries.
# Run as root inside yzd-aenv-ct-dev.
set -uo pipefail
export REGCTL_CONFIG=/state/criu-spike/regctl.json
export BENCH_TOOLS_VERSION=0.1.2-dev.3 BENCH_TOOLS_URL="ocidir:///state/tools-oci:{version}"
export BENCH_SERVER=/target/release/server BENCH_CLI=/target/release/aenv BENCH_UBLK=/target/release/uvm-ublk-daemon
out=/state/bench/perf-1130
R=${ROUNDS:-3}
run() { bash /src/scripts/benchmark/run.sh "$out/$1" "$1" "$2" "$R" -- "${@:3}"; s=$?; [ $s = 125 ] && { echo STOP-125; exit 125; }; echo "== done $1 status=$s"; }
run E1 FC,CT-runc,CT-runc-u --samples 20
run E3 FC,CT-runc-u,CT-share-u --mib 1024 --levels 1,8,32
run E4 FC,CT-runc-u,CT-share-u --mib 1024 --levels 1,4,16
run E5 FC,CT-runc-u,CT-share-u --mib 1024 --samples 10
run E6 CT-runc-u,CT-share-u --mib 1024 --levels 0,10,100,1000 --samples 2
run E9 FC,CT-runc,CT-runc-u --mib 256 --samples 50
python3 -B /src/scripts/benchmark/analyze.py "$out" --baseline CT-runc-u
echo ALL-DONE
