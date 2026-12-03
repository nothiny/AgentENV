#!/usr/bin/env bash
set -uo pipefail
ulimit -c 0
export TZ=Asia/Shanghai
base=${1:?}
day=${2:?}
deadline=$(cat "$base/deadline.epoch")
exec > "$base/pipeline.log" 2>&1
echo "$$" > "$base/pipeline.pid"
while [ ! -f "$base/B/recheck-exit-status" ]; do
    (( $(date +%s) < deadline - 180 )) || exit 124
    sleep 5
done
if [ "$(cat "$base/B/recheck-exit-status")" -ge 124 ]; then exit 125; fi
for phase in C D E F; do
    listeners=$(ss -H -ltn 'sport = :18000') || exit 125
    [ -z "$listeners" ] || { echo "$listeners"; exit 125; }
    (( $(date +%s) < deadline - 180 )) || exit 124
    out=$base/$phase
    mkdir -p "$out"
    { date -Is; uptime; df -h /var/tmp; } > "$out/host-start.txt"
    status=0
    docker exec -u 0 -e HOME=/root yzd-aenv-ct-dev \
        bash /src/scripts/bench/8h/run-bench-phase.sh "$phase" "/state/bench/8h-$day" \
        > "$out/phase.log" 2>&1 || status=$?
    { date -Is; uptime; printf 'exit=%s\n' "$status"; } > "$out/host-end.txt"
    if [ "$status" -ge 124 ]; then printf '%s\n' "$status" > "$base/pipeline-exit"; exit "$status"; fi
done
date -Is; uptime
echo 0 > "$base/pipeline-exit"
