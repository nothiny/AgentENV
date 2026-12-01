#!/usr/bin/env bash
# Final before/after matrix, release build, run at one time so load is shared.
#   new: /state/criu-shared/criu (patches 0001-0005: skip lock, root mapping, merging)
#   old: /state/criu-shared/criu.pre0003 (0001-0002: the startup probes fail, so the
#        server falls back to locking, no merging; restore maps as before)
# Root inside yzd-aenv-ct-dev.
set -uo pipefail
ulimit -c 0
export REGCTL_CONFIG=/state/criu-spike/regctl.json
export BENCH_TOOLS_VERSION=0.1.2-dev.3 BENCH_TOOLS_URL="ocidir:///state/tools-oci:{version}"
export BENCH_SERVER=/target/release/server BENCH_CLI=/target/release/aenv BENCH_UBLK=/target/release/uvm-ublk-daemon
out=/state/bench/perf-1201-final
R=${ROUNDS:-3}
run() { local tag=$1 criu=$2 exp=$3 prof=$4; shift 4
  BENCH_CRIU=$criu bash /src/scripts/benchmark/run.sh "$out/$tag/$exp" "$exp" "$prof" "$R" -- "$@"; s=$?
  [ $s = 125 ] && { echo STOP-125; exit 125; }; echo "== done $tag/$exp status=$s"; }
NEW=/state/criu-shared/criu OLD=/state/criu-shared/criu.pre0003
for exp_args in "E3 --mib 1024 --levels 1,8,32" "E4 --mib 1024 --levels 1,4,16" "E5 --mib 1024 --samples 20" "E6 --mib 1024 --levels 0,10,100,1000 --samples 2"; do
  set -- $exp_args; exp=$1; shift
  run new "$NEW" "$exp" CT-share-u "$@"
  run old "$OLD" "$exp" CT-share-u "$@"
done
run new "$NEW" E3 CT-runc-u,FC --mib 1024 --levels 1,8,32
run new "$NEW" E4 CT-runc-u,FC --mib 1024 --levels 1,4,16
run new "$NEW" E5 CT-runc-u,FC --mib 1024 --samples 20
echo ALL-DONE
