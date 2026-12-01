#!/usr/bin/env bash
# After C2 (rootfs sync before the frozen window) and the merge triggers
# (after rebase; chains mostly rewritten): E4, E5, E6 with the new CRIU.
set -uo pipefail
ulimit -c 0
export REGCTL_CONFIG=/state/criu-spike/regctl.json
export BENCH_TOOLS_VERSION=0.1.2-dev.3 BENCH_TOOLS_URL="ocidir:///state/tools-oci:{version}"
export BENCH_SERVER=/target/release/server BENCH_CLI=/target/release/aenv BENCH_UBLK=/target/release/uvm-ublk-daemon
export BENCH_CRIU=/state/criu-shared/criu
out=/state/bench/perf-1201-v3
R=${ROUNDS:-3}
for exp_args in "E4 --mib 1024 --levels 1,4,16" "E5 --mib 1024 --samples 20" "E6 --mib 1024 --levels 0,10,100,1000 --samples 2"; do
  set -- $exp_args; exp=$1; shift
  bash /src/scripts/benchmark/run.sh "$out/$exp" "$exp" CT-share-u "$R" -- "$@"; s=$?
  [ $s = 125 ] && { echo STOP-125; exit 125; }; echo "== done $exp status=$s"
done
echo ALL-DONE
