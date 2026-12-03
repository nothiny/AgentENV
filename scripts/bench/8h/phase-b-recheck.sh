#!/usr/bin/env bash
set -uo pipefail
ulimit -c 0
export TZ=Asia/Shanghai
base=${1:?}
day=${2:?}
deadline=$(cat "$base/deadline.epoch")
out=$base/B
exec > "$out/recheck-driver.log" 2>&1
echo "$$" > "$out/recheck.pid"
while [ ! -f "$out/exit-status" ]; do
    (( $(date +%s) < deadline - 180 )) || exit 124
    sleep 5
done
original=$(cat "$out/exit-status")
if [ "$original" -ge 124 ]; then echo "$original" > "$out/recheck-exit-status"; exit "$original"; fi
date -Is; uptime; df -h /var/tmp
overall=0
for suite in c2 c3-network c3-guest c3-drives c4 review isolation snapshot-runc fork-runc pause-runc; do
    for attempt in 1 2 3 4; do
        (( $(date +%s) < deadline - 180 )) || exit 124
        listeners=$(ss -H -ltn 'sport = :18000') || exit 125
        [ -z "$listeners" ] || { echo "$listeners"; exit 125; }
        rel=B/userns-recheck/$suite/r$attempt
        mkdir -p "$base/$rel"
        status=0
        docker exec -u 0 -e HOME=/root -e DEADLINE="$deadline" yzd-aenv-ct-dev \
            bash /src/scripts/bench/8h/run-suite.sh "/state/bench/8h-$day/$rel" userns "$suite" \
            > "$base/$rel/suite.log" 2>&1 || status=$?
        printf 'userns-recheck\t%s\t%s\t%s\n' "$suite" "$attempt" "$status" | tee -a "$out/status.tsv"
        if [ "$status" -ge 124 ]; then
            date -Is; uptime; echo "$status" > "$out/recheck-exit-status"; exit "$status"
        fi
        if [ "$status" = 0 ] && [ "$attempt" = 1 ]; then break; fi
        if [ "$status" != 0 ]; then overall=1; fi
    done
done
date -Is; uptime
echo "$overall" > "$out/recheck-exit-status"
