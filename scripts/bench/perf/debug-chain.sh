#!/usr/bin/env bash
# One E5 round (pause/resume chain) with every CRIU restore log kept, and a
# hard-linked copy of one deep dump chain from the cache. Root inside the dev
# container.  debug-chain.sh OUT CRIU [extra bench args]
set -uo pipefail
ulimit -c 0
out=$1 criu=$2; shift 2
case "$out" in /state/bench/*) ;; *) echo "OUT must be under /state/bench"; exit 2;; esac
export REGCTL_CONFIG=/state/criu-spike/regctl.json BENCH_TOOLS_VERSION=0.1.2-dev.3 BENCH_TOOLS_URL="ocidir:///state/tools-oci:{version}"
export BENCH_SERVER=/target/release/server BENCH_CLI=/target/release/aenv BENCH_UBLK=/target/release/uvm-ublk-daemon BENCH_CRIU=$criu
mkdir -p "$out/logs" "$out/chain"
(
  while [ ! -f "$out/stop" ]; do
    for f in $(find "$out"/E5/.work.* -path "*/criu/restore.log" -size +0 2>/dev/null); do
      sum=$(md5sum < "$f" | cut -c1-12); [ -f "$out/logs/$sum.restore.log" ] || cp -f "$f" "$out/logs/$sum.restore.log"
    done
    if [ ! -f "$out/chain/.done" ]; then
      for d in $(find "$out"/E5/.work.*/home/container/dump-cache -maxdepth 1 -name "linked-*" -type d 2>/dev/null); do
        n=0; x=$d; while [ -L "$x/parent" ] && [ $n -lt 20 ]; do x=$x/parent; n=$((n+1)); done
        if [ $n -ge 5 ]; then cp -al "$d" "$out/chain/top" 2>/dev/null && echo $n > "$out/chain/.done"; break; fi
      done
    fi
    sleep 0.3
  done
) &
w=$!
bash /src/scripts/benchmark/run.sh "$out/E5" E5 CT-share-u 1 -- --mib 256 --samples 10 "$@" 2>&1 | tail -2
touch "$out/stop"; wait $w
for f in $(ls -tr "$out"/logs/*.restore.log); do
  awk -v f="$(basename $f)" "/nr_restored_pages:/{r+=\$2} /nr_mapped:/{m+=\$2} /nr_overlaid:/{o+=\$2} /nr_share_read:/{s+=\$2} /Read from parent/{p++} END{print f, \"restored=\" r, \"mapped=\" m, \"overlaid=\" o, \"read=\" s, \"parent_reads=\" p}" "$f"
  tail -1 "$f" | cut -c1-12
done
