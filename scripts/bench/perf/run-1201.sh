#!/usr/bin/env bash
# Phase A (network-lock skip) and B1 (CRIU 0004) measurements, release build.
# Root inside yzd-aenv-ct-dev. STAGE=A|B1|RC
set -uo pipefail
ulimit -c 0
export REGCTL_CONFIG=/state/criu-spike/regctl.json
export BENCH_TOOLS_VERSION=0.1.2-dev.3 BENCH_TOOLS_URL="ocidir:///state/tools-oci:{version}"
export BENCH_SERVER=/target/release/server BENCH_CLI=/target/release/aenv BENCH_UBLK=/target/release/uvm-ublk-daemon
R=${ROUNDS:-3}
run() { local out=$1 exp=$2 prof=$3; shift 3; bash /src/scripts/benchmark/run.sh "$out/$exp" "$exp" "$prof" "$R" -- "$@"; s=$?; [ $s = 125 ] && { echo STOP-125; exit 125; }; echo "== done $out/$exp status=$s"; }
case ${STAGE:?} in
A)
  out=/state/bench/perf-1201-A
  run $out E3 CT-runc-u,CT-share-u --mib 1024 --levels 1,8,32
  run $out E4 CT-runc-u,CT-share-u --mib 1024 --levels 1,4,16
  run $out E5 CT-runc-u,CT-share-u --mib 1024 --samples 10 ;;
RC)
  out=/state/bench/perf-1201-RC
  for rc in 16 32; do bash /src/scripts/benchmark/run.sh "$out/E3-rc$rc" E3 CT-share-u "$R" -- --mib 1024 --levels 8,32 --set restore_concurrency=$rc; echo "== done rc$rc"; done ;;
B1)
  out=/state/bench/perf-1201-B1
  export BENCH_CRIU=/state/criu-b1/criu
  # 0004 alone (no merging), then 0004 + merging (the default depth 4).
  run $out/noflat E5 CT-share-u --mib 1024 --samples 20 --set dump_flatten_depth=0
  run $out/flat E5 CT-share-u --mib 1024 --samples 20
  run $out/noflat E6 CT-share-u --mib 1024 --levels 0,10,100,1000 --samples 2 --set dump_flatten_depth=0
  run $out/flat E6 CT-share-u --mib 1024 --levels 0,10,100,1000 --samples 2 ;;
esac
echo ALL-DONE
